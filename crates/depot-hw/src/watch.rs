//! Opt-in hotplug watcher (`lamproom display watch` / `lamproom-display.service`).
//!
//! On Niri, binds `zwlr_output_manager_v1` (read-only) with `wl_output` fallback
//! because Niri 26.04 IPC emits no output hotplug events. On Sway, listens to
//! `SUBSCRIBE ["output"]`. Coalesces bursts with `debounce_ms` (default 1500ms)
//! to survive FROSTYARCH's G9 KVM HPD standby bounces.

#[cfg(target_os = "linux")]
use crate::backend::BackendKind;
use crate::backend::CompositorBackend;
use crate::guard::PendingDisplayTx;
use crate::model::HardwareConfig;
use crate::profile::{
    find_matching_profile_preferring, outputs_match_rules, resolve_profile_for_live,
};
use crate::status::HwBarStatus;
use anyhow::Result;
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

/// Evaluates connected outputs once and optionally switches profiles.
pub fn settle_once(backend: &dyn CompositorBackend) -> Result<Option<String>> {
    // Never fight an active 15-second rollback test.
    if PendingDisplayTx::load().is_some_and(|tx| tx.secs_left() > 0) {
        return Ok(None);
    }

    let cfg = HardwareConfig::load();
    let live = backend.query_outputs()?;
    let matched = find_matching_profile_preferring(
        &cfg.displays.profiles,
        &live,
        cfg.displays.active_profile.as_deref(),
    );
    let matched_name = matched.map(|p| p.name.clone());

    let mut applied_name = None;
    if cfg.displays.auto_switch
        && let Some(profile) = matched
        && let Some(rules) = resolve_profile_for_live(profile, &live)
        && !outputs_match_rules(&live, &rules)
    {
        backend.apply_outputs_transient(&rules)?;
        let _ = backend.validate_and_write_displays(&rules)?;
        applied_name = Some(profile.name.clone());
    }

    let conflicts = crate::backend::active_conflicts(backend, &cfg);
    let _ = HwBarStatus::update(|st| {
        st.active_profile = matched_name
            .clone()
            .or_else(|| cfg.displays.active_profile.clone());
        st.conflict_summary = conflicts
            .first()
            .map(|c| format!("{}: {}", c.key, c.detail));
    });

    Ok(applied_name.or(matched_name))
}

#[cfg(target_os = "linux")]
pub fn run_watch(backend: &dyn CompositorBackend) -> Result<()> {
    let _ = settle_once(backend);
    match backend.kind() {
        BackendKind::Niri | BackendKind::Hyprland | BackendKind::Lamproom => watch_wayland(backend),
        BackendKind::Sway => watch_sway(backend),
    }
}

#[cfg(not(target_os = "linux"))]
pub fn run_watch(_backend: &dyn CompositorBackend) -> Result<()> {
    anyhow::bail!("lamproom display watch requires Linux Wayland")
}

#[cfg(target_os = "linux")]
fn debounce_duration() -> Duration {
    let ms = HardwareConfig::load()
        .displays
        .debounce_ms
        .clamp(250, 10_000);
    Duration::from_millis(ms)
}

#[cfg(target_os = "linux")]
fn watch_wayland(backend: &dyn CompositorBackend) -> Result<()> {
    use std::os::fd::AsRawFd;
    use wayland_client::protocol::{wl_output, wl_registry};
    use wayland_client::{Connection, Dispatch, QueueHandle, event_created_child};
    use wayland_protocols_wlr::output_management::v1::client::{
        zwlr_output_head_v1, zwlr_output_manager_v1, zwlr_output_mode_v1,
    };

    struct State {
        dirty: bool,
        last_event: Option<Instant>,
        has_wlr_mgr: bool,
        _mgr: Option<zwlr_output_manager_v1::ZwlrOutputManagerV1>,
    }

    impl State {
        fn bump(&mut self) {
            self.dirty = true;
            self.last_event = Some(Instant::now());
        }
    }

    impl Dispatch<wl_registry::WlRegistry, ()> for State {
        fn event(
            state: &mut Self,
            reg: &wl_registry::WlRegistry,
            event: wl_registry::Event,
            _: &(),
            _: &Connection,
            qh: &QueueHandle<Self>,
        ) {
            match event {
                wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } => {
                    if interface == "zwlr_output_manager_v1" && !state.has_wlr_mgr {
                        let v = version.min(4);
                        let mgr = reg.bind::<zwlr_output_manager_v1::ZwlrOutputManagerV1, _, _>(
                            name,
                            v,
                            qh,
                            (),
                        );
                        state._mgr = Some(mgr);
                        state.has_wlr_mgr = true;
                    } else if interface == "wl_output" && !state.has_wlr_mgr {
                        state.bump();
                    }
                }
                wl_registry::Event::GlobalRemove { .. } if !state.has_wlr_mgr => {
                    state.bump();
                }
                _ => {}
            }
        }
    }

    impl Dispatch<zwlr_output_manager_v1::ZwlrOutputManagerV1, ()> for State {
        fn event(
            state: &mut Self,
            _: &zwlr_output_manager_v1::ZwlrOutputManagerV1,
            event: zwlr_output_manager_v1::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match event {
                zwlr_output_manager_v1::Event::Done { .. }
                | zwlr_output_manager_v1::Event::Head { .. } => state.bump(),
                zwlr_output_manager_v1::Event::Finished => {}
                _ => {}
            }
        }

        event_created_child!(State, zwlr_output_manager_v1::ZwlrOutputManagerV1, [
            zwlr_output_manager_v1::EVT_HEAD_OPCODE => (zwlr_output_head_v1::ZwlrOutputHeadV1, ()),
        ]);
    }

    impl Dispatch<zwlr_output_head_v1::ZwlrOutputHeadV1, ()> for State {
        fn event(
            state: &mut Self,
            _: &zwlr_output_head_v1::ZwlrOutputHeadV1,
            event: zwlr_output_head_v1::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if matches!(event, zwlr_output_head_v1::Event::Finished) {
                state.bump();
            }
        }

        event_created_child!(State, zwlr_output_head_v1::ZwlrOutputHeadV1, [
            zwlr_output_head_v1::EVT_MODE_OPCODE => (zwlr_output_mode_v1::ZwlrOutputModeV1, ()),
        ]);
    }

    impl Dispatch<zwlr_output_mode_v1::ZwlrOutputModeV1, ()> for State {
        fn event(
            _: &mut Self,
            _: &zwlr_output_mode_v1::ZwlrOutputModeV1,
            _: zwlr_output_mode_v1::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    impl Dispatch<wl_output::WlOutput, ()> for State {
        fn event(
            _: &mut Self,
            _: &wl_output::WlOutput,
            _: wl_output::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    let conn = Connection::connect_to_env()?;
    let display = conn.display();
    let mut queue = conn.new_event_queue::<State>();
    let qh = queue.handle();
    let _registry = display.get_registry(&qh, ());

    let mut state = State {
        dirty: false,
        last_event: None,
        has_wlr_mgr: false,
        _mgr: None,
    };

    // Initial topology enumeration; clear startup dirty flag since settle_once already ran.
    queue.roundtrip(&mut state)?;
    queue.roundtrip(&mut state)?;
    state.dirty = false;
    state.last_event = None;

    loop {
        queue.dispatch_pending(&mut state)?;
        let _ = conn.flush();

        let timeout_ms: libc::c_int = if state.dirty {
            let wait = debounce_duration();
            let elapsed = state.last_event.map_or(wait, |t| t.elapsed());
            if elapsed >= wait {
                state.dirty = false;
                state.last_event = None;
                if let Err(e) = settle_once(backend) {
                    eprintln!("lamproom-display: settle failed: {e:#}");
                }
                continue;
            }
            (wait - elapsed).as_millis().clamp(10, 10_000) as libc::c_int
        } else {
            -1
        };

        let Some(guard) = conn.prepare_read() else {
            continue;
        };
        let fd = guard.connection_fd().as_raw_fd();
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let rc = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
        if rc > 0 {
            if pfd.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 {
                return Ok(());
            }
            if guard.read().is_err() {
                return Ok(());
            }
        } else {
            drop(guard);
            if rc < 0 && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                return Ok(());
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn watch_sway(backend: &dyn CompositorBackend) -> Result<()> {
    use std::io::{Read, Write};
    use std::os::fd::AsRawFd;
    use std::os::unix::net::UnixStream;

    let sock =
        bar_anchor::sway::socket().ok_or_else(|| anyhow::anyhow!("SWAYSOCK not available"))?;
    let mut stream = UnixStream::connect(&sock)?;
    let payload = br#"["output"]"#;
    let mut msg = Vec::with_capacity(14 + payload.len());
    msg.extend_from_slice(b"i3-ipc");
    msg.extend_from_slice(&(payload.len() as u32).to_ne_bytes());
    msg.extend_from_slice(&bar_anchor::sway::SUBSCRIBE.to_ne_bytes());
    msg.extend_from_slice(payload);
    stream.write_all(&msg)?;

    // Consume subscribe reply.
    let mut hdr = [0u8; 14];
    stream.read_exact(&mut hdr)?;
    let len = u32::from_ne_bytes([hdr[6], hdr[7], hdr[8], hdr[9]]) as usize;
    let mut reply = vec![0u8; len.min(65536)];
    stream.read_exact(&mut reply)?;

    let mut dirty = false;
    let mut last_event: Option<Instant> = None;
    let fd = stream.as_raw_fd();

    loop {
        let timeout_ms: libc::c_int = if dirty {
            let wait = debounce_duration();
            let elapsed = last_event.map_or(wait, |t| t.elapsed());
            if elapsed >= wait {
                dirty = false;
                last_event = None;
                if let Err(e) = settle_once(backend) {
                    eprintln!("lamproom-display: sway settle failed: {e:#}");
                }
                continue;
            }
            (wait - elapsed).as_millis().clamp(10, 10_000) as libc::c_int
        } else {
            -1
        };

        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let rc = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
        if rc > 0 {
            if pfd.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 {
                return Ok(());
            }
            if stream.read_exact(&mut hdr).is_err() {
                return Ok(());
            }
            let ev_len = u32::from_ne_bytes([hdr[6], hdr[7], hdr[8], hdr[9]]) as usize;
            let mut ev_body = vec![0u8; ev_len.min(1024 * 1024)];
            if stream.read_exact(&mut ev_body).is_err() {
                return Ok(());
            }
            dirty = true;
            last_event = Some(Instant::now());
        } else if rc < 0
            && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted
        {
            return Ok(());
        }
    }
}

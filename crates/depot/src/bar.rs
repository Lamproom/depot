//! `lamproom bar`: Waybar / Gantry JSON stream for the Depot workbench lamp.

#[cfg(target_os = "linux")]
use depot_core::watch as watcher;

use anyhow::Result;
use bar_anchor::palette::{self, ThemeId};
use depot_core::portal::{PortalStatus, portal_status_path};
use depot_hw::model::hw_status_path;
use depot_hw::status::HwBarStatus;
use serde::Serialize;
use std::io::Write;
use std::path::PathBuf;
use std::time::SystemTime;

const ICON: &str = "\u{2699}\u{fe0e}";

#[derive(Debug, Serialize)]
struct LampJson {
    text: String,
    alt: &'static str,
    class: &'static str,
    tooltip: String,
}

fn lamp_line(id: ThemeId, hw: &HwBarStatus, portal: &PortalStatus) -> String {
    let mode = if id.is_light() { "light" } else { "dark" };
    let profile = hw.active_profile.as_deref().unwrap_or("unmatched");
    let mut portal_note = String::new();
    if !portal.active_inhibits.is_empty() {
        portal_note.push_str(&format!(
            "\nInhibits: {} active",
            portal.active_inhibits.len()
        ));
    }
    if let Some(err) = portal.shortcuts_error.as_deref() {
        portal_note.push_str(&format!("\nPortal shortcuts: {err}"));
    }
    let doc = if let Some(secs) = hw.revert_secs_left() {
        let summary = hw
            .revert_summary
            .as_deref()
            .unwrap_or("Display changes awaiting confirmation");
        LampJson {
            text: format!("{ICON} {secs}s"),
            alt: "revert",
            class: "caution",
            tooltip: format!(
                "Depot: Keep display changes? ({secs}s left)\n{summary}{portal_note}\nClick: open workbench to Keep or Revert"
            ),
        }
    } else if let Some(issue) = hw
        .validation_error
        .as_deref()
        .or(hw.conflict_summary.as_deref())
    {
        LampJson {
            text: format!("{ICON} err"),
            alt: "error",
            class: "stop",
            tooltip: format!(
                "Depot: {} ({mode}) · {profile}\n{issue}{portal_note}\nClick: workbench · Right: next theme · Middle: dark/light",
                id.label()
            ),
        }
    } else {
        LampJson {
            text: ICON.to_owned(),
            alt: mode,
            class: mode,
            tooltip: format!(
                "Depot: {} ({mode}) · {profile}{portal_note}\nClick: workbench · Right: next theme · Middle: dark/light",
                id.label()
            ),
        }
    };
    serde_json::to_string(&doc).expect("lamp json serializes")
}

fn file_stamp(path: Option<&std::path::Path>) -> (Option<SystemTime>, Option<u64>) {
    let Some(p) = path else {
        return (None, None);
    };
    match std::fs::metadata(p) {
        Ok(m) => (m.modified().ok(), Some(m.len())),
        Err(_) => (None, None),
    }
}

fn emit_line(out: &mut impl Write, line: &str) -> Result<bool> {
    match writeln!(out, "{line}").and_then(|()| out.flush()) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn emit_if_changed(out: &mut impl Write, last_line: &mut String) -> Result<bool> {
    let mut hw = HwBarStatus::load();
    if let Ok(backend) = depot_hw::detect_backend() {
        let cfg = depot_hw::model::HardwareConfig::load();
        hw.conflict_summary = depot_hw::backend::active_conflicts(backend.as_ref(), &cfg)
            .first()
            .map(|c| format!("{}: {}", c.key, c.detail));
    }
    let portal = PortalStatus::load();
    let line = lamp_line(palette::active_theme(), &hw, &portal);
    if line != *last_line {
        if !emit_line(out, &line)? {
            return Ok(false);
        }
        *last_line = line;
    }
    Ok(true)
}

fn watch_paths() -> Vec<PathBuf> {
    let mut paths = Vec::with_capacity(4);
    if let Some(t) = palette::theme_json_path() {
        paths.push(t);
    }
    paths.push(hw_status_path());
    paths.push(portal_status_path());
    if let Ok(backend) = depot_hw::detect_backend()
        && let Some(cfg) = backend.main_config_path()
    {
        paths.push(cfg);
    }
    paths
}

#[cfg(not(target_os = "linux"))]
pub fn run(args: &[String]) -> Result<i32> {
    if args.iter().any(|a| matches!(a.as_str(), "-h" | "--help")) {
        println!("usage: lamproom bar");
        return Ok(0);
    }
    let paths = watch_paths();
    let mut out = std::io::stdout().lock();
    let mut last_stamps: Option<Vec<_>> = None;
    let mut last_line = String::new();

    loop {
        let stamps: Vec<_> = paths.iter().map(|p| file_stamp(Some(p))).collect();
        if last_stamps.as_ref() != Some(&stamps) {
            last_stamps = Some(stamps);
            if !emit_if_changed(&mut out, &mut last_line)? {
                return Ok(0);
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(300));
    }
}

#[cfg(target_os = "linux")]
pub fn run(args: &[String]) -> Result<i32> {
    use std::os::fd::AsRawFd;

    if args.iter().any(|a| matches!(a.as_str(), "-h" | "--help")) {
        println!("usage: lamproom bar");
        return Ok(0);
    }
    let paths = watch_paths();
    let mut out = std::io::stdout().lock();
    let stdout_fd = out.as_raw_fd();
    let mut last_line = String::new();

    let Ok(mut watch) = watcher::Watcher::new_many(paths.clone()) else {
        let mut last_stamps: Option<Vec<_>> = None;
        loop {
            let stamps: Vec<_> = paths.iter().map(|p| file_stamp(Some(p))).collect();
            if last_stamps.as_ref() != Some(&stamps) {
                last_stamps = Some(stamps);
                if !emit_if_changed(&mut out, &mut last_line)? {
                    return Ok(0);
                }
            }
            if watcher::poll_stdout(stdout_fd, 300) {
                return Ok(0);
            }
        }
    };

    // Arm watches before the initial read so concurrent writes are not missed.
    let mut last_stamps: Vec<_> = paths.iter().map(|p| file_stamp(Some(p))).collect();
    if !emit_if_changed(&mut out, &mut last_line)? {
        return Ok(0);
    }

    loop {
        // Wake every 500ms while a revert countdown is active so seconds tick down.
        let poll_ms = if HwBarStatus::load().revert_secs_left().is_some() {
            500
        } else {
            -1
        };
        match watch.wait(stdout_fd, poll_ms) {
            watcher::WaitOutcome::StdoutClosed | watcher::WaitOutcome::Cancelled => return Ok(0),
            watcher::WaitOutcome::Changed { rebuild } => {
                if rebuild {
                    watch.rebuild();
                }
                last_stamps = paths.iter().map(|p| file_stamp(Some(p))).collect();
                if !emit_if_changed(&mut out, &mut last_line)? {
                    return Ok(0);
                }
            }
            watcher::WaitOutcome::Timeout => {
                watch.rebuild();
                let stamps: Vec<_> = paths.iter().map(|p| file_stamp(Some(p))).collect();
                if last_stamps != stamps || HwBarStatus::load().revert_secs_left().is_some() {
                    last_stamps = stamps;
                }
                if !emit_if_changed(&mut out, &mut last_line)? {
                    return Ok(0);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emits_dark_light_revert_and_error_states() {
        let dark: serde_json::Value = serde_json::from_str(&lamp_line(
            ThemeId::Nord,
            &HwBarStatus::default(),
            &PortalStatus::default(),
        ))
        .unwrap();
        assert_eq!(dark["text"], ICON);
        assert_eq!(dark["class"], "dark");
        assert_eq!(dark["alt"], "dark");
        assert!(dark["tooltip"].as_str().unwrap().contains("Depot: Nord"));

        let light: serde_json::Value = serde_json::from_str(&lamp_line(
            ThemeId::Latte,
            &HwBarStatus::default(),
            &PortalStatus::default(),
        ))
        .unwrap();
        assert_eq!(light["class"], "light");
        assert_eq!(light["alt"], "light");

        let revert_st = HwBarStatus {
            revert_token: Some("tok".into()),
            revert_deadline_epoch_ms: Some(depot_hw::model::now_epoch_ms() + 11_000),
            revert_summary: Some("DP-2 -> 120Hz".into()),
            ..Default::default()
        };
        let rev: serde_json::Value = serde_json::from_str(&lamp_line(
            ThemeId::Nord,
            &revert_st,
            &PortalStatus::default(),
        ))
        .unwrap();
        assert_eq!(rev["class"], "caution");
        assert!(rev["text"].as_str().unwrap().starts_with(ICON));

        let err_st = HwBarStatus {
            conflict_summary: Some("input: inline block".into()),
            ..Default::default()
        };
        let err: serde_json::Value =
            serde_json::from_str(&lamp_line(ThemeId::Nord, &err_st, &PortalStatus::default()))
                .unwrap();
        assert_eq!(err["class"], "stop");
        assert_eq!(err["text"], format!("{ICON} err"));
    }
}

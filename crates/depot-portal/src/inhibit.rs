//! `org.freedesktop.impl.portal.Inhibit` forwarding `IDLE` holds through a
//! single refcounted Layover `audition` socket connection (preserving manual
//! `layover hold` timers) and `SUSPEND`/`LOGOUT` holds to `logind`.

use crate::linux::{DONE, PORTAL_PATH, SessionObject, Vardict, caller, only_owner, opt_str, owned};
use depot_core::portal::{ActiveInhibit, now_epoch_ms};
use depot_core::text::clean;
use std::collections::HashMap;
use std::io::Write;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use zbus::{Connection, OwnedFd, OwnedObjectPath, Variant, interface, message::Header};

const FLAG_LOGOUT: u32 = 1;
const FLAG_SWITCH: u32 = 2;
const FLAG_SUSPEND: u32 = 4;
const FLAG_IDLE: u32 = 8;

const MAX_INHIBITS: usize = 64;

struct InhibitEntry {
    handle: String,
    owner: String,
    app_id: String,
    flags: u32,
    reason: String,
    started_epoch_ms: u64,
    _logind_fd: Option<OwnedFd>,
}

struct MonitorEntry {
    owner: String,
    session_handle: String,
}

#[derive(Default)]
struct InhibitState {
    holds: HashMap<String, InhibitEntry>,
    monitors: HashMap<String, MonitorEntry>,
    idle_count: usize,
    layover_conn: Option<UnixStream>,
    last_locked: bool,
}

type ChangeCb = Arc<dyn Fn() + Send + Sync>;

#[derive(Clone, Default)]
pub struct InhibitBackend {
    state: Arc<Mutex<InhibitState>>,
    on_change: Arc<Mutex<Option<ChangeCb>>>,
}

impl InhibitBackend {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_on_change(&self, cb: Arc<dyn Fn() + Send + Sync>) {
        *self.on_change.lock().unwrap_or_else(|e| e.into_inner()) = Some(cb);
    }

    fn notify_change(&self) {
        if let Some(cb) = self
            .on_change
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            cb();
        }
    }

    pub fn active_list(&self) -> Vec<ActiveInhibit> {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut out: Vec<ActiveInhibit> = guard
            .holds
            .values()
            .map(|e| ActiveInhibit {
                handle: e.handle.clone(),
                app_id: e.app_id.clone(),
                flags: e.flags,
                reason: e.reason.clone(),
                started_epoch_ms: e.started_epoch_ms,
            })
            .collect();
        out.sort_by_key(|a| a.started_epoch_ms);
        out
    }

    pub fn last_locked(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last_locked
    }

    pub async fn release_handle(&self, conn: &Connection, handle: &str) -> bool {
        let removed = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let Some(entry) = guard.holds.remove(handle) else {
                return false;
            };
            if entry.flags & FLAG_IDLE != 0 && guard.idle_count > 0 {
                guard.idle_count -= 1;
                if guard.idle_count == 0 {
                    guard.layover_conn.take();
                }
            }
            drop(entry);
            true
        };
        if removed {
            let _ = conn
                .object_server()
                .remove::<InhibitRequestObject, _>(handle)
                .await;
            self.notify_change();
        }
        removed
    }

    pub async fn close_monitor(&self, conn: &Connection, session_handle: &str, emit_closed: bool) {
        let removed = self
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .monitors
            .remove(session_handle)
            .is_some();
        if removed {
            if emit_closed {
                let _ = conn
                    .emit_signal(
                        None::<&str>,
                        session_handle,
                        "org.freedesktop.impl.portal.Session",
                        "Closed",
                        &(),
                    )
                    .await;
            }
            let _ = conn
                .object_server()
                .remove::<SessionObject, _>(session_handle)
                .await;
        }
    }

    pub async fn cleanup_owner(&self, conn: &Connection, bus_name: &str) {
        let (hold_handles, monitor_handles) = {
            let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let holds: Vec<String> = guard
                .holds
                .iter()
                .filter(|(_, e)| e.owner == bus_name)
                .map(|(h, _)| h.clone())
                .collect();
            let mons: Vec<String> = guard
                .monitors
                .iter()
                .filter(|(_, e)| e.owner == bus_name)
                .map(|(h, _)| h.clone())
                .collect();
            (holds, mons)
        };
        for h in hold_handles {
            self.release_handle(conn, &h).await;
        }
        for s in monitor_handles {
            self.close_monitor(conn, &s, false).await;
        }
    }

    pub async fn release_all(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.holds.clear();
        guard.idle_count = 0;
        guard.layover_conn.take();
        guard.monitors.clear();
    }

    pub async fn sync_lock_state(&self, conn: &Connection, locked: bool) {
        let handles = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if guard.last_locked == locked {
                return;
            }
            guard.last_locked = locked;
            guard
                .monitors
                .values()
                .map(|m| m.session_handle.clone())
                .collect::<Vec<_>>()
        };
        if let Ok(iface) = conn.object_server().interface::<_, Self>(PORTAL_PATH).await {
            let emitter = iface.signal_emitter();
            for session_handle in handles {
                emit_state_changed(emitter, &session_handle, locked, 1).await;
            }
        }
        self.notify_change();
    }
}

struct InhibitRequestObject {
    backend: InhibitBackend,
    handle: String,
    owner: String,
}

#[interface(name = "org.freedesktop.impl.portal.Request")]
impl InhibitRequestObject {
    async fn close(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> zbus::fdo::Result<()> {
        only_owner(&header, &self.owner)?;
        self.backend.release_handle(conn, &self.handle).await;
        Ok(())
    }
}

fn layover_socket_path() -> Option<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(|d| PathBuf::from(d).join("layover/daemon.sock"))
}

fn connect_layover_audition() -> Option<UnixStream> {
    let path = layover_socket_path()?;
    if !path.exists() {
        return None;
    }
    let mut stream = UnixStream::connect(&path).ok()?;
    let _ = stream.set_write_timeout(Some(std::time::Duration::from_secs(1)));
    stream.write_all(b"{\"cmd\":\"audition\"}\n").ok()?;
    let _ = stream.flush();
    Some(stream)
}

async fn acquire_logind_inhibit(flags: u32, app_id: &str, reason: &str) -> Option<OwnedFd> {
    if std::env::var_os("DEPOT_PORTAL_NO_LOGIND").is_some() {
        return None;
    }
    let mut what_parts = Vec::new();
    if flags & FLAG_IDLE != 0 {
        what_parts.push("idle");
    }
    if flags & FLAG_SUSPEND != 0 {
        what_parts.push("sleep");
    }
    if flags & (FLAG_LOGOUT | FLAG_SWITCH) != 0 {
        what_parts.push("shutdown");
    }
    if what_parts.is_empty() {
        return None;
    }
    let what = what_parts.join(":");
    let who = if app_id.is_empty() {
        "Lamproom app".to_owned()
    } else {
        clean(app_id, 64)
    };
    let why = if reason.is_empty() {
        "Application inhibit request".to_owned()
    } else {
        clean(reason, 120)
    };

    let sys = zbus::connection::Builder::system()
        .method_timeout(std::time::Duration::from_secs(2))
        .build()
        .await
        .ok()?;
    let reply = sys
        .call_method(
            Some("org.freedesktop.login1"),
            "/org/freedesktop/login1",
            Some("org.freedesktop.login1.Manager"),
            "Inhibit",
            &(what, who, why, "block"),
        )
        .await
        .ok()?;
    reply.body().deserialize::<OwnedFd>().ok()
}

async fn emit_state_changed(
    emitter: &zbus::object_server::SignalEmitter<'_>,
    session_handle: &str,
    screensaver_active: bool,
    session_state: u32,
) {
    let mut state = Vardict::new();
    state.insert(
        "screensaver-active".into(),
        owned(Variant::from(screensaver_active)),
    );
    state.insert("session-state".into(), owned(Variant::from(session_state)));
    if let Ok(path) = OwnedObjectPath::try_from(session_handle.to_owned()) {
        let _ = InhibitBackend::state_changed(emitter, path, state).await;
    }
}

#[interface(name = "org.freedesktop.impl.portal.Inhibit")]
impl InhibitBackend {
    #[allow(clippy::too_many_arguments)]
    async fn inhibit(
        &self,
        handle: OwnedObjectPath,
        app_id: String,
        _window: String,
        flags: u32,
        options: Vardict,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) {
        let handle_str = handle.as_str().to_owned();
        let owner = caller(&header).unwrap_or_default().to_owned();
        let reason = opt_str(&options, "reason")
            .map(|r| clean(&r, 160))
            .unwrap_or_default();
        let clean_app = clean(&app_id, 120);

        let logind_fd = acquire_logind_inhibit(flags, &clean_app, &reason).await;

        let accepted = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if guard.holds.len() >= MAX_INHIBITS || guard.holds.contains_key(&handle_str) {
                false
            } else {
                if flags & FLAG_IDLE != 0 {
                    guard.idle_count += 1;
                    if guard.idle_count == 1 && guard.layover_conn.is_none() {
                        guard.layover_conn = connect_layover_audition();
                    }
                }
                guard.holds.insert(
                    handle_str.clone(),
                    InhibitEntry {
                        handle: handle_str.clone(),
                        owner: owner.clone(),
                        app_id: clean_app,
                        flags,
                        reason,
                        started_epoch_ms: now_epoch_ms(),
                        _logind_fd: logind_fd,
                    },
                );
                true
            }
        };

        if !accepted {
            return;
        }
        let req_obj = InhibitRequestObject {
            backend: self.clone(),
            handle: handle_str.clone(),
            owner,
        };
        if !matches!(
            conn.object_server().at(handle_str.as_str(), req_obj).await,
            Ok(None)
        ) {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = guard.holds.remove(&handle_str)
                && entry.flags & FLAG_IDLE != 0
                && guard.idle_count > 0
            {
                guard.idle_count -= 1;
                if guard.idle_count == 0 {
                    guard.layover_conn.take();
                }
            }
            return;
        }
        self.notify_change();
    }

    async fn create_monitor(
        &self,
        _handle: OwnedObjectPath,
        session_handle: OwnedObjectPath,
        _app_id: String,
        _window: String,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> u32 {
        let sh = session_handle.as_str().to_owned();
        let owner = caller(&header).unwrap_or_default().to_owned();
        let locked = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if guard.monitors.len() >= MAX_INHIBITS || guard.monitors.contains_key(&sh) {
                return crate::linux::FAILED;
            }
            guard.monitors.insert(
                sh.clone(),
                MonitorEntry {
                    owner: owner.clone(),
                    session_handle: sh.clone(),
                },
            );
            guard.last_locked
        };
        let backend = self.clone();
        let sh_close = sh.clone();
        let sess_obj = SessionObject::new(owner, move |c| {
            let b = backend.clone();
            let s = sh_close.clone();
            Box::pin(async move {
                b.close_monitor(&c, &s, false).await;
            })
        });
        if !matches!(
            conn.object_server().at(sh.as_str(), sess_obj).await,
            Ok(None)
        ) {
            self.state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .monitors
                .remove(&sh);
            return crate::linux::FAILED;
        }

        if let Ok(iface) = conn.object_server().interface::<_, Self>(PORTAL_PATH).await {
            emit_state_changed(iface.signal_emitter(), &sh, locked, 1).await;
        }
        DONE
    }

    async fn query_end_response(&self, _session_handle: OwnedObjectPath) {}

    #[zbus(signal)]
    async fn state_changed(
        emitter: &zbus::object_server::SignalEmitter<'_>,
        session_handle: OwnedObjectPath,
        state: Vardict,
    ) -> zbus::Result<()>;

    #[zbus(property, name = "version")]
    async fn version(&self) -> u32 {
        1
    }
}

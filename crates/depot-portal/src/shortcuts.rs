//! `org.freedesktop.impl.portal.GlobalShortcuts` (version 2) with Niri
//! `config.kdl` conflict protection, Signal-Box approval modal, atomic
//! validated `niri-shortcuts.kdl` drop-in, and lock-screen trigger suppression.

use crate::dialog_runner::{self, CancelOutcome};
use crate::linux::{
    CANCELLED, DONE, FAILED, PORTAL_PATH, RequestObject, SessionObject, Vardict, caller, owned,
};
use depot_core::portal::chord::{
    canonicalize_niri_chord, chords_eq, niri_to_xdg_description, xdg_trigger_to_niri,
};
use depot_core::portal::desktop;
use depot_core::portal::dialog_ipc::{
    ApprovedShortcut, GlobalShortcutsSpec, PortalDialogRequest, PortalDialogResponse,
    ProtectedBindEntry, ShortcutConflict, ShortcutRequestItem,
};
use depot_core::portal::{
    ActiveShortcutEntry, ActiveShortcutSession, PortalConfig, PortalGrants, ShortcutGrant,
    is_safe_id, now_epoch_ms,
};
use depot_core::text::clean;
use depot_hw::backend::CompositorBackend;
use depot_hw::niri::{self, ExistingBind, ManagedShortcutBind};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc};
use zbus::{Connection, OwnedObjectPath, Variant, interface, message::Header};

const MAX_SESSIONS: usize = 64;

type ShortcutList = Vec<(String, Vardict)>;

#[derive(Clone)]
struct BoundShortcut {
    id: String,
    description: String,
    chord: String,
    preferred_trigger: String,
    persist: bool,
}

struct ShortcutSession {
    owner: String,
    app_id: String,
    handle: String,
    bindings: Vec<BoundShortcut>,
}

struct ActiveShortcutDialog {
    owner: String,
    session_handle: String,
    cancel_tx: mpsc::Sender<()>,
    dialog: Arc<dialog_runner::DialogHandle>,
}

#[derive(Default)]
struct ShortcutsState {
    sessions: HashMap<String, ShortcutSession>,
    active_dialogs: HashMap<String, ActiveShortcutDialog>,
    grants: PortalGrants,
    suppressed_while_locked: u64,
    last_kdl_valid: bool,
    last_kdl_error: Option<String>,
    include_present: bool,
}

type ChangeCb = Arc<dyn Fn() + Send + Sync>;

#[derive(Clone)]
pub struct GlobalShortcutsBackend {
    state: Arc<Mutex<ShortcutsState>>,
    kdl_lock: Arc<Mutex<()>>,
    on_change: Arc<Mutex<Option<ChangeCb>>>,
}

pub struct ShortcutsSnapshot {
    pub kdl_valid: bool,
    pub include_present: bool,
    pub error: Option<String>,
    pub count: usize,
    pub suppressed_while_locked: u64,
    pub sessions: Vec<ActiveShortcutSession>,
}

fn is_roadbed_session_for(
    roadbed_socket_env: Option<&std::ffi::OsStr>,
    kind: Option<bar_anchor::Compositor>,
) -> bool {
    roadbed_socket_env.is_some_and(|v| !v.is_empty())
        || kind == Some(bar_anchor::Compositor::Roadbed)
}

fn is_roadbed_session() -> bool {
    let env_sock = std::env::var_os("ROADBED_SOCKET");
    if env_sock.as_deref().is_some_and(|v| !v.is_empty()) {
        return true;
    }
    is_roadbed_session_for(env_sock.as_deref(), bar_anchor::compositor_kind())
}

fn active_main_config_path() -> Option<PathBuf> {
    if is_roadbed_session() {
        depot_hw::roadbed::RoadbedBackend.main_config_path()
    } else {
        depot_hw::niri::NiriBackend.main_config_path()
    }
}

impl GlobalShortcutsBackend {
    pub fn new() -> Self {
        let grants = PortalGrants::load();
        let include_present = active_main_config_path()
            .filter(|p| p.exists())
            .is_some_and(|p| niri::has_shortcuts_include(&p));
        Self {
            state: Arc::new(Mutex::new(ShortcutsState {
                sessions: HashMap::new(),
                active_dialogs: HashMap::new(),
                grants,
                suppressed_while_locked: 0,
                last_kdl_valid: true,
                last_kdl_error: None,
                include_present,
            })),
            kdl_lock: Arc::new(Mutex::new(())),
            on_change: Arc::new(Mutex::new(None)),
        }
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

    pub fn snapshot(&self) -> ShortcutsSnapshot {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let include_present = active_main_config_path()
            .filter(|p| p.exists())
            .is_some_and(|p| niri::has_shortcuts_include(&p));
        let sessions: Vec<ActiveShortcutSession> = guard
            .sessions
            .values()
            .map(|s| ActiveShortcutSession {
                session_handle: s.handle.clone(),
                app_id: s.app_id.clone(),
                shortcuts: s
                    .bindings
                    .iter()
                    .map(|b| ActiveShortcutEntry {
                        id: b.id.clone(),
                        description: b.description.clone(),
                        chord: b.chord.clone(),
                        persist: b.persist,
                    })
                    .collect(),
            })
            .collect();
        let count = collect_managed_binds_locked(&guard).len();
        ShortcutsSnapshot {
            kdl_valid: guard.last_kdl_valid,
            include_present,
            error: guard.last_kdl_error.clone(),
            count,
            suppressed_while_locked: guard.suppressed_while_locked,
            sessions,
        }
    }

    pub fn refresh_kdl(&self) {
        let _kdl_guard = self.kdl_lock.lock().unwrap_or_else(|e| e.into_inner());
        let binds = {
            let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            collect_managed_binds_locked(&guard)
        };
        let roadbed = is_roadbed_session();
        let main_cfg = if roadbed {
            depot_hw::roadbed::RoadbedBackend.main_config_path()
        } else {
            depot_hw::niri::NiriBackend.main_config_path()
        };
        let validator = if roadbed { "roadbed" } else { "niri" };
        let include_present = main_cfg
            .as_deref()
            .filter(|p| p.exists())
            .is_some_and(niri::has_shortcuts_include);
        let res = niri::validate_and_write_shortcuts_with(&binds, main_cfg.as_deref(), validator)
            .and_then(|_| {
                if roadbed {
                    depot_hw::roadbed::RoadbedBackend.reload_config()?;
                } else if std::env::var_os("NIRI_SOCKET").is_some_and(|v| !v.is_empty()) {
                    // Only ask Niri to reload when a real compositor socket is present.
                    depot_hw::niri::NiriBackend.reload_config()?;
                }
                Ok(())
            });
        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.include_present = include_present;
            match res {
                Ok(()) => {
                    guard.last_kdl_valid = true;
                    guard.last_kdl_error = None;
                }
                Err(e) => {
                    guard.last_kdl_valid = false;
                    guard.last_kdl_error = Some(format!("{e:#}"));
                }
            }
        }
        drop(_kdl_guard);
        self.notify_change();
    }

    pub async fn trigger(
        &self,
        conn: &Connection,
        app_id: &str,
        shortcut_id: &str,
        release: bool,
    ) -> Result<String, String> {
        let locked = is_session_locked();
        if PortalConfig::load().suppress_shortcuts_when_locked && locked {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.suppressed_while_locked += 1;
            drop(guard);
            self.notify_change();
            return Ok("suppressed (session locked)".into());
        }

        let handles: Vec<String> = {
            let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .sessions
                .values()
                .filter(|s| s.app_id == app_id && s.bindings.iter().any(|b| b.id == shortcut_id))
                .map(|s| s.handle.clone())
                .collect()
        };
        if handles.is_empty() {
            return Err(format!(
                "no live shortcut session for {app_id}:{shortcut_id}"
            ));
        }
        let iface = conn
            .object_server()
            .interface::<_, Self>(PORTAL_PATH)
            .await
            .map_err(|e| format!("{e}"))?;
        let emitter = iface.signal_emitter();
        let ts = now_epoch_ms();
        for sh in &handles {
            let Ok(path) = OwnedObjectPath::try_from(sh.clone()) else {
                continue;
            };
            if release {
                if let Err(e) =
                    Self::deactivated(emitter, path, shortcut_id, ts, Vardict::new()).await
                {
                    eprintln!("lamproom-portal: Deactivated emit failed: {e}");
                }
            } else {
                if let Err(e) =
                    Self::activated(emitter, path.clone(), shortcut_id, ts, Vardict::new()).await
                {
                    eprintln!("lamproom-portal: Activated emit failed: {e}");
                }
                // Niri 26.04 emits press-only binds; send paired Deactivated 50ms later
                // unless caller sent an explicit release event.
                let conn_rel = conn.clone();
                let sh_rel = sh.clone();
                let sc_rel = shortcut_id.to_owned();
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                    zbus::block_on(async move {
                        if let Ok(iface) = conn_rel
                            .object_server()
                            .interface::<_, GlobalShortcutsBackend>(PORTAL_PATH)
                            .await
                            && let Ok(p) = OwnedObjectPath::try_from(sh_rel)
                        {
                            let _ = GlobalShortcutsBackend::deactivated(
                                iface.signal_emitter(),
                                p,
                                &sc_rel,
                                now_epoch_ms(),
                                Vardict::new(),
                            )
                            .await;
                        }
                    });
                });
            }
        }
        Ok(format!("triggered {} session(s)", handles.len()))
    }

    pub async fn revoke(
        &self,
        conn: &Connection,
        app_id: &str,
        shortcut_id: Option<&str>,
    ) -> Result<usize, String> {
        let mut changed_sessions: Vec<(String, ShortcutList)> = Vec::new();
        let removed_count = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let mut removed = 0usize;
            if let Some(list) = guard.grants.shortcuts.get_mut(app_id) {
                let before = list.len();
                match shortcut_id {
                    Some(sid) => list.retain(|g| g.id != sid),
                    None => list.clear(),
                }
                removed += before.saturating_sub(list.len());
                if list.is_empty() {
                    guard.grants.shortcuts.remove(app_id);
                }
            }
            for sess in guard.sessions.values_mut().filter(|s| s.app_id == app_id) {
                let before = sess.bindings.len();
                match shortcut_id {
                    Some(sid) => sess.bindings.retain(|b| b.id != sid),
                    None => sess.bindings.clear(),
                }
                let diff = before.saturating_sub(sess.bindings.len());
                if diff > 0 {
                    removed += diff;
                    changed_sessions.push((sess.handle.clone(), encode_shortcuts(&sess.bindings)));
                }
            }
            let _ = guard.grants.save();
            removed
        };

        self.refresh_kdl();
        if !changed_sessions.is_empty()
            && let Ok(iface) = conn.object_server().interface::<_, Self>(PORTAL_PATH).await
        {
            let emitter = iface.signal_emitter();
            for (sh, list) in changed_sessions {
                if let Ok(path) = OwnedObjectPath::try_from(sh) {
                    let _ = Self::shortcuts_changed(emitter, path, list).await;
                }
            }
        }
        Ok(removed_count)
    }

    fn cancel_dialog_entries(entries: Vec<(mpsc::Sender<()>, Arc<dialog_runner::DialogHandle>)>) {
        for (tx, dlg) in entries {
            let _ = tx.send(());
            dlg.cancel();
        }
    }

    pub fn cancel_owner(&self, bus_name: &str) {
        let entries: Vec<_> = self
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active_dialogs
            .values()
            .filter(|d| d.owner == bus_name)
            .map(|d| (d.cancel_tx.clone(), d.dialog.clone()))
            .collect();
        Self::cancel_dialog_entries(entries);
    }

    pub fn cancel_all(&self) {
        let entries: Vec<_> = self
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active_dialogs
            .values()
            .map(|d| (d.cancel_tx.clone(), d.dialog.clone()))
            .collect();
        Self::cancel_dialog_entries(entries);
    }

    pub async fn close_session(&self, conn: &Connection, handle: &str, emit_closed: bool) {
        let (removed, dialog_entries) = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let removed = guard.sessions.remove(handle);
            let entries: Vec<_> = guard
                .active_dialogs
                .values()
                .filter(|d| d.session_handle == handle)
                .map(|d| (d.cancel_tx.clone(), d.dialog.clone()))
                .collect();
            (removed, entries)
        };
        Self::cancel_dialog_entries(dialog_entries);
        if let Some(sess) = removed {
            let had_ephemeral = sess.bindings.iter().any(|b| !b.persist);
            if emit_closed {
                let _ = conn
                    .emit_signal(
                        None::<&str>,
                        handle,
                        "org.freedesktop.impl.portal.Session",
                        "Closed",
                        &(),
                    )
                    .await;
            }
            let _ = conn
                .object_server()
                .remove::<SessionObject, _>(handle)
                .await;
            if had_ephemeral {
                self.refresh_kdl();
            } else {
                self.notify_change();
            }
        }
    }

    pub async fn cleanup_owner(&self, conn: &Connection, bus_name: &str) {
        self.cancel_owner(bus_name);
        let handles: Vec<String> = {
            let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .sessions
                .iter()
                .filter(|(_, s)| s.owner == bus_name)
                .map(|(h, _)| h.clone())
                .collect()
        };
        for h in handles {
            self.close_session(conn, &h, false).await;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_approved_bindings(
        &self,
        session_handle: &str,
        app_id: &str,
        configure_mode: bool,
        persist: bool,
        approved: &[ApprovedShortcut],
        raw_reqs: &[ShortcutRequestItem],
        protected: &[ExistingBind],
    ) -> Result<ShortcutList, String> {
        let mut accepted = Vec::new();
        let mut seen_chords = std::collections::HashSet::new();
        let mut seen_ids = std::collections::HashSet::new();
        let mut skipped_ids = std::collections::HashSet::new();

        for item in approved {
            if item.skipped {
                skipped_ids.insert(item.id.clone());
                continue;
            }
            let Some(canon) = canonicalize_niri_chord(&item.chord) else {
                return Err(format!("invalid chord {:?}", item.chord));
            };
            if !is_safe_id(&item.id) {
                return Err(format!("unsafe shortcut id {:?}", item.id));
            }
            if !seen_ids.insert(item.id.clone()) {
                return Err(format!("duplicate shortcut id {:?}", item.id));
            }
            if !seen_chords.insert(canon.to_ascii_lowercase()) {
                return Err(format!("duplicate chord {canon} within request"));
            }
            // Defense in depth: never bind over a protected config.kdl bind.
            if protected.iter().any(|p| chords_eq(&p.canonical, &canon)) {
                return Err(format!(
                    "chord {canon} conflicts with a protected compositor bind"
                ));
            }
            let pref = raw_reqs
                .iter()
                .find(|r| r.id == item.id)
                .map(|r| r.preferred_trigger.clone())
                .unwrap_or_default();
            accepted.push(BoundShortcut {
                id: item.id.clone(),
                description: clean(&item.description, 120),
                chord: canon,
                preferred_trigger: pref,
                persist,
            });
        }

        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if !guard.sessions.contains_key(session_handle) {
                return Err("shortcut session is no longer active".into());
            }

            // Compute the exact post-mutation grants and target-session bindings
            // without mutating `guard`, then check the merged managed bind set
            // (matching `collect_managed_binds_locked`) for any duplicate chord.
            let next_grants_for_app: Vec<ShortcutGrant> = if !persist {
                guard
                    .grants
                    .shortcuts
                    .get(app_id)
                    .cloned()
                    .unwrap_or_default()
            } else {
                let mut merged = if configure_mode {
                    Vec::new()
                } else {
                    guard
                        .grants
                        .shortcuts
                        .get(app_id)
                        .cloned()
                        .unwrap_or_default()
                        .into_iter()
                        .filter(|g| !skipped_ids.contains(&g.id) && !seen_ids.contains(&g.id))
                        .collect::<Vec<_>>()
                };
                for b in &accepted {
                    merged.push(ShortcutGrant {
                        id: b.id.clone(),
                        description: b.description.clone(),
                        chord: b.chord.clone(),
                        preferred_trigger: b.preferred_trigger.clone(),
                        persist: true,
                        granted_at_epoch_ms: now_epoch_ms(),
                    });
                }
                merged
            };

            let next_sess_bindings: Vec<BoundShortcut> = if configure_mode {
                accepted.clone()
            } else {
                let mut merged = guard
                    .sessions
                    .get(session_handle)
                    .map(|s| s.bindings.clone())
                    .unwrap_or_default();
                merged.retain(|b| !skipped_ids.contains(&b.id) && !seen_ids.contains(&b.id));
                merged.extend(accepted.clone());
                merged
            };

            let mut post: std::collections::BTreeMap<(String, String), String> =
                std::collections::BTreeMap::new();
            for (aid, list) in &guard.grants.shortcuts {
                if aid != app_id {
                    for g in list {
                        post.insert((aid.clone(), g.id.clone()), g.chord.clone());
                    }
                }
            }
            for g in &next_grants_for_app {
                post.insert((app_id.to_owned(), g.id.clone()), g.chord.clone());
            }
            for sess in guard.sessions.values() {
                if sess.handle != session_handle {
                    for b in &sess.bindings {
                        post.insert((sess.app_id.clone(), b.id.clone()), b.chord.clone());
                    }
                }
            }
            for b in &next_sess_bindings {
                post.insert((app_id.to_owned(), b.id.clone()), b.chord.clone());
            }

            let mut by_chord: HashMap<String, (String, String)> = HashMap::new();
            for ((aid, sid), chord) in &post {
                let key = chord.to_ascii_lowercase();
                if let Some((other_app, other_id)) = by_chord.get(&key) {
                    return Err(format!(
                        "chord {chord} conflicts between {other_app}:{other_id} and {aid}:{sid}"
                    ));
                }
                by_chord.insert(key, (aid.clone(), sid.clone()));
            }

            if let Some(sess) = guard.sessions.get_mut(session_handle) {
                sess.bindings = next_sess_bindings;
            }
            if persist {
                if next_grants_for_app.is_empty() {
                    guard.grants.shortcuts.remove(app_id);
                } else {
                    guard
                        .grants
                        .shortcuts
                        .insert(app_id.to_owned(), next_grants_for_app);
                }
                let _ = guard.grants.save();
            }
        }
        self.refresh_kdl();
        Ok(encode_shortcuts(&accepted))
    }
}

fn collect_managed_binds_locked(state: &ShortcutsState) -> Vec<ManagedShortcutBind> {
    let mut map: std::collections::BTreeMap<(String, String), ManagedShortcutBind> =
        std::collections::BTreeMap::new();
    for (app_id, grants) in &state.grants.shortcuts {
        for g in grants {
            map.insert(
                (app_id.clone(), g.id.clone()),
                ManagedShortcutBind {
                    app_id: app_id.clone(),
                    shortcut_id: g.id.clone(),
                    description: g.description.clone(),
                    chord: g.chord.clone(),
                },
            );
        }
    }
    for sess in state.sessions.values() {
        for b in &sess.bindings {
            map.insert(
                (sess.app_id.clone(), b.id.clone()),
                ManagedShortcutBind {
                    app_id: sess.app_id.clone(),
                    shortcut_id: b.id.clone(),
                    description: b.description.clone(),
                    chord: b.chord.clone(),
                },
            );
        }
    }
    map.into_values().collect()
}

fn encode_shortcuts(binds: &[BoundShortcut]) -> ShortcutList {
    binds
        .iter()
        .map(|b| {
            let mut props = Vardict::new();
            props.insert(
                "description".into(),
                owned(Variant::from(b.description.clone())),
            );
            props.insert(
                "trigger_description".into(),
                owned(Variant::from(niri_to_xdg_description(&b.chord))),
            );
            (b.id.clone(), props)
        })
        .collect()
}

fn encode_grants(grants: &[ShortcutGrant]) -> ShortcutList {
    grants
        .iter()
        .map(|g| {
            let mut props = Vardict::new();
            props.insert(
                "description".into(),
                owned(Variant::from(g.description.clone())),
            );
            props.insert(
                "trigger_description".into(),
                owned(Variant::from(niri_to_xdg_description(&g.chord))),
            );
            (g.id.clone(), props)
        })
        .collect()
}

fn collect_other_app_binds_locked(
    state: &ShortcutsState,
    app_id: &str,
) -> Vec<(String, String, String)> {
    let mut map = std::collections::BTreeMap::new();
    for (aid, list) in &state.grants.shortcuts {
        if aid != app_id {
            for g in list {
                map.insert((aid.clone(), g.id.clone()), g.chord.clone());
            }
        }
    }
    for sess in state.sessions.values() {
        if sess.app_id != app_id {
            for b in &sess.bindings {
                map.insert((sess.app_id.clone(), b.id.clone()), b.chord.clone());
            }
        }
    }
    map.into_iter()
        .map(|((aid, id), chord)| (aid, id, chord))
        .collect()
}

fn collect_same_app_binds_locked(state: &ShortcutsState, app_id: &str) -> Vec<(String, String)> {
    let mut map = std::collections::BTreeMap::new();
    if let Some(list) = state.grants.shortcuts.get(app_id) {
        for g in list {
            map.insert(g.id.clone(), g.chord.clone());
        }
    }
    for sess in state.sessions.values().filter(|s| s.app_id == app_id) {
        for b in &sess.bindings {
            map.insert(b.id.clone(), b.chord.clone());
        }
    }
    map.into_iter().collect()
}

fn classify_conflict(
    app_id: &str,
    shortcut_id: &str,
    chord: &str,
    protected: &[ExistingBind],
    other_app_binds: &[(String, String, String)],
    same_app_binds: &[(String, String)],
) -> ShortcutConflict {
    let Some(canon) = canonicalize_niri_chord(chord) else {
        return ShortcutConflict::Clear;
    };
    if let Some(p) = protected.iter().find(|b| chords_eq(&b.canonical, &canon)) {
        return ShortcutConflict::Protected {
            file: p.file.display().to_string(),
            line: p.line,
            title: p.title.clone().unwrap_or_default(),
            action: clean(&p.action, 80),
        };
    }
    if let Some((other_app, other_id, _)) = other_app_binds
        .iter()
        .find(|(a, _, c)| a != app_id && chords_eq(c, &canon))
    {
        return ShortcutConflict::CrossApp {
            app_id: other_app.clone(),
            shortcut_id: other_id.clone(),
        };
    }
    if let Some((existing_id, _)) = same_app_binds
        .iter()
        .find(|(id, c)| id != shortcut_id && chords_eq(c, &canon))
    {
        return ShortcutConflict::CrossApp {
            app_id: app_id.to_owned(),
            shortcut_id: existing_id.clone(),
        };
    }
    ShortcutConflict::Clear
}

fn load_protected_binds() -> Vec<ExistingBind> {
    active_main_config_path()
        .filter(|p| p.exists())
        .map(|p| niri::parse_binds_file(&p))
        .unwrap_or_default()
}

pub fn layover_lock_path() -> Option<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(|d| PathBuf::from(d).join("layover/lock.pid"))
}

fn proc_comm_is(pid: u32, expected: &str) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/comm"))
        .ok()
        .is_some_and(|c| c.trim() == expected)
}

pub fn is_session_locked() -> bool {
    use std::ffi::CString;
    use std::io::Read;
    use std::os::fd::FromRawFd;
    use std::os::unix::ffi::OsStrExt;

    let Some(pid_path) = layover_lock_path() else {
        return false;
    };
    let Ok(cpath) = CString::new(pid_path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: open with O_NOFOLLOW | O_NONBLOCK avoids symlink following and blocking on non-regular files.
    let fd = unsafe {
        libc::open(
            cpath.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
        )
    };
    if fd < 0 {
        return false;
    }
    // SAFETY: fd is freshly opened and owned by this scope.
    let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
    if !file.metadata().is_ok_and(|m| m.is_file()) {
        return false;
    }

    // Probe flock non-blockingly with LOCK_SH so concurrent readers never block
    // each other; if layover-lock holds LOCK_EX, this fails with EWOULDBLOCK.
    let lock_rc = unsafe { libc::flock(fd, libc::LOCK_SH | libc::LOCK_NB) };
    if lock_rc == 0 {
        unsafe {
            libc::flock(fd, libc::LOCK_UN);
        }
        return false;
    }
    let err = std::io::Error::last_os_error();
    if err.raw_os_error() != Some(libc::EWOULDBLOCK) && err.raw_os_error() != Some(libc::EAGAIN) {
        return false;
    }

    let mut buf = [0u8; 64];
    let n = file.read(&mut buf).unwrap_or(0);
    let text = String::from_utf8_lossy(&buf[..n]);
    let mut lines = text.lines();
    let Some(pid) = lines.next().and_then(|l| l.trim().parse::<u32>().ok()) else {
        return false;
    };
    let state = lines.next().map(str::trim);
    state == Some("locked") || proc_comm_is(pid, "layover-lock")
}

fn parse_requested_shortcuts(raw: &[(String, Vardict)]) -> Vec<(String, String, String)> {
    raw.iter()
        .filter_map(|(id, props)| {
            if !is_safe_id(id) {
                return None;
            }
            let desc = props
                .get("description")
                .and_then(|v| match &**v {
                    Variant::Str(s) => Some(clean(s.as_str(), 120)),
                    _ => None,
                })
                .unwrap_or_else(|| id.clone());
            let pref = props
                .get("preferred_trigger")
                .and_then(|v| match &**v {
                    Variant::Str(s) => Some(s.as_str().to_owned()),
                    _ => None,
                })
                .unwrap_or_default();
            Some((id.clone(), desc, pref))
        })
        .collect()
}

#[interface(name = "org.freedesktop.impl.portal.GlobalShortcuts")]
impl GlobalShortcutsBackend {
    async fn create_session(
        &self,
        _handle: OwnedObjectPath,
        session_handle: OwnedObjectPath,
        app_id: String,
        _options: Vardict,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> (u32, Vardict) {
        let sh = session_handle.as_str().to_owned();
        let owner = caller(&header).unwrap_or_default().to_owned();
        let clean_app = clean(&app_id, 120);
        if clean_app.is_empty() || !is_safe_id(&clean_app) {
            return (FAILED, Vardict::new());
        }
        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if guard.sessions.len() >= MAX_SESSIONS || guard.sessions.contains_key(&sh) {
                return (FAILED, Vardict::new());
            }
            guard.sessions.insert(
                sh.clone(),
                ShortcutSession {
                    owner: owner.clone(),
                    app_id: clean_app,
                    handle: sh.clone(),
                    bindings: Vec::new(),
                },
            );
        }
        let backend = self.clone();
        let sh_close = sh.clone();
        let sess_obj = SessionObject::new(owner, move |c| {
            let b = backend.clone();
            let s = sh_close.clone();
            Box::pin(async move {
                b.close_session(&c, &s, false).await;
            })
        });
        if !matches!(
            conn.object_server().at(sh.as_str(), sess_obj).await,
            Ok(None)
        ) {
            self.state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .sessions
                .remove(&sh);
            return (FAILED, Vardict::new());
        }
        self.notify_change();
        (DONE, Vardict::new())
    }

    #[allow(clippy::too_many_arguments)]
    async fn bind_shortcuts(
        &self,
        handle: OwnedObjectPath,
        session_handle: OwnedObjectPath,
        shortcuts: Vec<(String, Vardict)>,
        _parent_window: String,
        _options: Vardict,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> (u32, Vardict) {
        let sh = session_handle.as_str().to_owned();
        let owner = caller(&header).unwrap_or_default().to_owned();
        let app_id = {
            let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let Some(sess) = guard.sessions.get(&sh) else {
                return (FAILED, Vardict::new());
            };
            if sess.owner != owner {
                return (FAILED, Vardict::new());
            }
            sess.app_id.clone()
        };

        let requested = parse_requested_shortcuts(&shortcuts);
        if requested.is_empty() {
            return (DONE, Vardict::new());
        }

        let protected = load_protected_binds();
        let (existing_grants, other_app_binds, same_app_binds) = {
            let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let own = guard
                .grants
                .shortcuts
                .get(&app_id)
                .cloned()
                .unwrap_or_default();
            let others = collect_other_app_binds_locked(&guard, &app_id);
            let same = collect_same_app_binds_locked(&guard, &app_id);
            (own, others, same)
        };

        let mut items = Vec::with_capacity(requested.len());
        let mut all_preapproved = true;
        for (id, desc, pref) in requested {
            let saved = existing_grants.iter().find(|g| g.id == id);
            let proposed = saved
                .map(|g| g.chord.clone())
                .or_else(|| xdg_trigger_to_niri(&pref))
                .unwrap_or_default();
            let conflict = classify_conflict(
                &app_id,
                &id,
                &proposed,
                &protected,
                &other_app_binds,
                &same_app_binds,
            );
            let already_granted = saved.is_some()
                && !proposed.is_empty()
                && matches!(conflict, ShortcutConflict::Clear);
            if !already_granted {
                all_preapproved = false;
            }
            items.push(ShortcutRequestItem {
                id,
                description: desc,
                preferred_trigger: pref,
                proposed_chord: proposed,
                conflict,
                already_granted,
            });
        }

        if all_preapproved {
            let auto: Vec<ApprovedShortcut> = items
                .iter()
                .map(|it| ApprovedShortcut {
                    id: it.id.clone(),
                    description: it.description.clone(),
                    chord: it.proposed_chord.clone(),
                    skipped: false,
                })
                .collect();
            return match self
                .apply_approved_bindings(&sh, &app_id, false, true, &auto, &items, &protected)
            {
                Ok(list) => {
                    let mut results = Vardict::new();
                    results.insert("shortcuts".into(), owned(Variant::from(list)));
                    (DONE, results)
                }
                Err(e) => {
                    eprintln!("lamproom-portal: auto-bind failed: {e}");
                    (FAILED, Vardict::new())
                }
            };
        }

        self.run_shortcuts_dialog(
            conn,
            handle.as_str(),
            &owner,
            &sh,
            &app_id,
            false,
            items,
            protected,
        )
        .await
    }

    async fn list_shortcuts(
        &self,
        _handle: OwnedObjectPath,
        session_handle: OwnedObjectPath,
        #[zbus(header)] header: Header<'_>,
    ) -> (u32, Vardict) {
        let sh = session_handle.as_str();
        let owner = caller(&header).unwrap_or_default();
        let encoded = {
            let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let Some(sess) = guard.sessions.get(sh) else {
                return (FAILED, Vardict::new());
            };
            if sess.owner != owner {
                return (FAILED, Vardict::new());
            }
            if !sess.bindings.is_empty() {
                encode_shortcuts(&sess.bindings)
            } else if let Some(grants) = guard.grants.shortcuts.get(&sess.app_id) {
                encode_grants(grants)
            } else {
                Vec::new()
            }
        };
        let mut results = Vardict::new();
        results.insert("shortcuts".into(), owned(Variant::from(encoded)));
        (DONE, results)
    }

    async fn configure_shortcuts(
        &self,
        session_handle: OwnedObjectPath,
        _parent_window: String,
        _options: Vardict,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) {
        let sh = session_handle.as_str().to_owned();
        let owner = caller(&header).unwrap_or_default().to_owned();
        let (app_id, existing, other_app_binds) = {
            let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let Some(sess) = guard.sessions.get(&sh) else {
                return;
            };
            if sess.owner != owner {
                return;
            }
            let others = collect_other_app_binds_locked(&guard, &sess.app_id);
            let binds = if !sess.bindings.is_empty() {
                sess.bindings.clone()
            } else {
                guard
                    .grants
                    .shortcuts
                    .get(&sess.app_id)
                    .map(|list| {
                        list.iter()
                            .map(|g| BoundShortcut {
                                id: g.id.clone(),
                                description: g.description.clone(),
                                chord: g.chord.clone(),
                                preferred_trigger: g.preferred_trigger.clone(),
                                persist: true,
                            })
                            .collect()
                    })
                    .unwrap_or_default()
            };
            (sess.app_id.clone(), binds, others)
        };
        let protected = load_protected_binds();
        let items: Vec<ShortcutRequestItem> = existing
            .into_iter()
            .map(|b| {
                let conflict =
                    classify_conflict(&app_id, &b.id, &b.chord, &protected, &other_app_binds, &[]);
                ShortcutRequestItem {
                    id: b.id,
                    description: b.description,
                    preferred_trigger: b.preferred_trigger,
                    proposed_chord: b.chord,
                    conflict,
                    already_granted: true,
                }
            })
            .collect();
        static CFG_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let cfg_handle = format!(
            "/org/freedesktop/portal/desktop/configure/{}-{}",
            now_epoch_ms(),
            CFG_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        let backend = self.clone();
        let conn_bg = conn.clone();
        let _ = std::thread::Builder::new()
            .name("portal-sc-cfg".into())
            .spawn(move || {
                zbus::block_on(async move {
                    let (code, results) = backend
                        .run_shortcuts_dialog(
                            &conn_bg,
                            &cfg_handle,
                            &owner,
                            &sh,
                            &app_id,
                            true,
                            items,
                            protected,
                        )
                        .await;
                    if code == DONE
                        && let Some(sc) = results.get("shortcuts")
                        && let Ok(list) = ShortcutList::try_from(sc.clone())
                        && let Ok(iface) = conn_bg
                            .object_server()
                            .interface::<_, GlobalShortcutsBackend>(PORTAL_PATH)
                            .await
                        && let Ok(path) = OwnedObjectPath::try_from(sh)
                    {
                        let _ = GlobalShortcutsBackend::shortcuts_changed(
                            iface.signal_emitter(),
                            path,
                            list,
                        )
                        .await;
                    }
                });
            });
    }

    #[zbus(signal)]
    async fn activated(
        emitter: &zbus::object_server::SignalEmitter<'_>,
        session_handle: OwnedObjectPath,
        shortcut_id: &str,
        timestamp: u64,
        options: Vardict,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn deactivated(
        emitter: &zbus::object_server::SignalEmitter<'_>,
        session_handle: OwnedObjectPath,
        shortcut_id: &str,
        timestamp: u64,
        options: Vardict,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn shortcuts_changed(
        emitter: &zbus::object_server::SignalEmitter<'_>,
        session_handle: OwnedObjectPath,
        shortcuts: ShortcutList,
    ) -> zbus::Result<()>;

    #[zbus(property, name = "version")]
    async fn version(&self) -> u32 {
        2
    }
}

impl GlobalShortcutsBackend {
    #[allow(clippy::too_many_arguments)]
    async fn run_shortcuts_dialog(
        &self,
        conn: &Connection,
        handle_str: &str,
        owner: &str,
        session_handle: &str,
        app_id: &str,
        configure_mode: bool,
        items: Vec<ShortcutRequestItem>,
        protected: Vec<ExistingBind>,
    ) -> (u32, Vardict) {
        let (other_app_binds, same_app_binds) = {
            let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let others = collect_other_app_binds_locked(&guard, app_id);
            let same = collect_same_app_binds_locked(&guard, app_id);
            (others, same)
        };
        let app_name = desktop::lookup_app(app_id)
            .map(|d| d.name)
            .unwrap_or_else(|| app_id.to_owned());
        let spec = PortalDialogRequest::GlobalShortcuts(GlobalShortcutsSpec {
            app_id: clean(app_id, 120),
            app_name: clean(&app_name, 80),
            configure_mode,
            suppress_when_locked: PortalConfig::load().suppress_shortcuts_when_locked,
            shortcuts: items.clone(),
            protected_binds: protected
                .iter()
                .map(|p| ProtectedBindEntry {
                    canonical: p.canonical.clone(),
                    file: p.file.display().to_string(),
                    line: p.line,
                    title: p.title.clone().unwrap_or_default(),
                    action: clean(&p.action, 80),
                })
                .collect(),
            other_app_binds,
            same_app_binds,
        });

        let (cancel_tx, cancel_rx) = mpsc::channel();
        let exported = if !configure_mode {
            let req_obj = RequestObject::new(owner.to_owned(), cancel_tx.clone());
            if !matches!(conn.object_server().at(handle_str, req_obj).await, Ok(None)) {
                return (FAILED, Vardict::new());
            }
            true
        } else {
            false
        };

        let (dlg, resp_rx) = match dialog_runner::spawn_dialog("global-shortcuts", &spec) {
            Ok(pair) => pair,
            Err(e) => {
                if exported {
                    let _ = conn
                        .object_server()
                        .remove::<RequestObject, _>(handle_str)
                        .await;
                }
                eprintln!("lamproom-portal: global-shortcuts dialog spawn failed: {e:#}");
                return (FAILED, Vardict::new());
            }
        };

        let registered = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if guard.sessions.contains_key(session_handle) {
                guard.active_dialogs.insert(
                    handle_str.to_owned(),
                    ActiveShortcutDialog {
                        owner: owner.to_owned(),
                        session_handle: session_handle.to_owned(),
                        cancel_tx,
                        dialog: dlg.clone(),
                    },
                );
                true
            } else {
                false
            }
        };
        if !registered {
            dlg.cancel();
            if exported {
                let _ = conn
                    .object_server()
                    .remove::<RequestObject, _>(handle_str)
                    .await;
            }
            return (FAILED, Vardict::new());
        }

        let (done_tx, done_rx) = async_channel::bounded(1);
        std::thread::spawn(move || {
            let outcome = dialog_runner::wait_with_cancel(&dlg, resp_rx, cancel_rx);
            let _ = done_tx.send_blocking(outcome);
        });
        let outcome = done_rx.recv().await;

        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active_dialogs
            .remove(handle_str);
        if exported {
            let _ = conn
                .object_server()
                .remove::<RequestObject, _>(handle_str)
                .await;
        }

        match outcome {
            Ok(Ok(CancelOutcome::Response(PortalDialogResponse::GlobalShortcuts {
                approved: true,
                persist,
                bindings,
            }))) => match self.apply_approved_bindings(
                session_handle,
                app_id,
                configure_mode,
                persist,
                &bindings,
                &items,
                &protected,
            ) {
                Ok(encoded) => {
                    let mut results = Vardict::new();
                    results.insert("shortcuts".into(), owned(Variant::from(encoded)));
                    (DONE, results)
                }
                Err(e) => {
                    eprintln!("lamproom-portal: shortcut approval rejected: {e}");
                    (FAILED, Vardict::new())
                }
            },
            Ok(Ok(CancelOutcome::Response(_))) | Ok(Ok(CancelOutcome::Cancelled)) => {
                (CANCELLED, Vardict::new())
            }
            Ok(Err(e)) => {
                eprintln!("lamproom-portal: global-shortcuts error: {e:#}");
                (FAILED, Vardict::new())
            }
            Err(_) => (FAILED, Vardict::new()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn detects_roadbed_session_from_env_or_compositor_kind() {
        assert!(is_roadbed_session_for(
            Some(OsStr::new("/run/user/1000/roadbed.wayland-1.1.sock")),
            None
        ));
        assert!(is_roadbed_session_for(
            Some(OsStr::new("/run/user/1000/roadbed.wayland-1.1.sock")),
            Some(bar_anchor::Compositor::Niri)
        ));
        assert!(is_roadbed_session_for(
            None,
            Some(bar_anchor::Compositor::Roadbed)
        ));
        assert!(is_roadbed_session_for(
            Some(OsStr::new("")),
            Some(bar_anchor::Compositor::Roadbed)
        ));
        assert!(!is_roadbed_session_for(
            Some(OsStr::new("")),
            Some(bar_anchor::Compositor::Niri)
        ));
        assert!(!is_roadbed_session_for(None, None));
    }
}

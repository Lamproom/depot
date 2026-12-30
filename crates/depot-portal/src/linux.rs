//! D-Bus runtime, `NameOwnerChanged` cleanup, control socket server,
//! lock-state monitor, status writer, and clean SIGTERM/SIGINT teardown.

use crate::access::AccessBackend;
use crate::appchooser::AppChooserBackend;
use crate::inhibit::InhibitBackend;
use crate::settings::SettingsBackend;
use crate::shortcuts::{GlobalShortcutsBackend, is_session_locked, layover_lock_path};
use anyhow::{Context, Result, bail};
use depot_core::portal::ipc::{PermissionEntry, PortalCtlReply, PortalCtlRequest};
use depot_core::portal::{PortalStatus, now_epoch_ms, portal_socket_path, portal_status_path};
use depot_core::watch::{WaitOutcome, Watcher};
use futures_core::Stream;
use std::collections::HashMap;
use std::future::Future;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::net::UnixListener;
use std::pin::Pin;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::time::Duration;
use zbus::message::{Header, Type as MessageType};
use zbus::{
    Connection, DBusError, MatchRule, Message, MessageStream, OwnedVariant, Variant, interface,
};

pub const DEFAULT_BUS_NAME: &str = "org.freedesktop.impl.portal.desktop.lamproom";
pub const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";

pub const DONE: u32 = 0;
pub const CANCELLED: u32 = 1;
pub const FAILED: u32 = 2;

pub type Vardict = HashMap<String, OwnedVariant>;

#[derive(DBusError, Debug)]
#[zbus(prefix = "org.freedesktop.portal.Error")]
pub enum PortalError {
    #[zbus(error)]
    ZBus(zbus::Error),
    NotFound(String),
}

pub fn owned(v: Variant<'_>) -> OwnedVariant {
    OwnedVariant::try_from(v).expect("variant converts to OwnedVariant")
}

pub fn opt_str(options: &Vardict, key: &str) -> Option<String> {
    match options.get(key).map(|v| &**v) {
        Some(Variant::Str(s)) => Some(s.as_str().to_owned()),
        _ => None,
    }
}

pub fn caller<'a>(header: &'a Header<'_>) -> Option<&'a str> {
    header.sender().map(|s| s.as_str())
}

pub fn only_owner(header: &Header<'_>, owner: &str) -> zbus::fdo::Result<()> {
    if caller(header) == Some(owner) {
        return Ok(());
    }
    Err(zbus::fdo::Error::AccessDenied(
        "only the caller that created this object may close it".into(),
    ))
}

pub struct RequestObject {
    owner: String,
    cancel: std::sync::Mutex<Option<std::sync::mpsc::Sender<()>>>,
}

impl RequestObject {
    pub fn new(owner: String, cancel: std::sync::mpsc::Sender<()>) -> Self {
        Self {
            owner,
            cancel: std::sync::Mutex::new(Some(cancel)),
        }
    }
}

#[interface(name = "org.freedesktop.impl.portal.Request")]
impl RequestObject {
    async fn close(&self, #[zbus(header)] header: Header<'_>) -> zbus::fdo::Result<()> {
        only_owner(&header, &self.owner)?;
        if let Some(tx) = self.cancel.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = tx.send(());
        }
        Ok(())
    }
}

type CloseFn = Box<dyn Fn(Connection) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

pub struct SessionObject {
    owner: String,
    on_close: CloseFn,
}

impl SessionObject {
    pub fn new(
        owner: String,
        on_close: impl Fn(Connection) -> Pin<Box<dyn Future<Output = ()> + Send>>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        Self {
            owner,
            on_close: Box::new(on_close),
        }
    }
}

#[interface(name = "org.freedesktop.impl.portal.Session")]
impl SessionObject {
    async fn close(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> zbus::fdo::Result<()> {
        only_owner(&header, &self.owner)?;
        (self.on_close)(conn.clone()).await;
        Ok(())
    }

    #[zbus(signal)]
    async fn closed(emitter: &zbus::object_server::SignalEmitter<'_>) -> zbus::Result<()>;

    #[zbus(property, name = "version")]
    async fn version(&self) -> u32 {
        1
    }
}

static QUIT_FD: AtomicI32 = AtomicI32::new(-1);
static BUS_LOST: AtomicBool = AtomicBool::new(false);

extern "C" fn on_quit(_: libc::c_int) {
    let fd = QUIT_FD.load(Ordering::Relaxed);
    if fd >= 0 {
        // SAFETY: write(2) is async-signal-safe.
        unsafe {
            libc::write(fd, b"q".as_ptr().cast(), 1);
        }
    }
}

fn setup_quit_pipe() -> Result<(libc::c_int, libc::c_int)> {
    let mut fds = [0; 2];
    // SAFETY: pipe2 writes two valid fds on success.
    unsafe {
        if libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) != 0 {
            return Err(std::io::Error::last_os_error()).context("creating shutdown pipe");
        }
        QUIT_FD.store(fds[1], Ordering::Relaxed);
        let handler = on_quit as extern "C" fn(libc::c_int);
        for sig in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            libc::signal(sig, handler as libc::sighandler_t);
        }
    }
    Ok((fds[0], fds[1]))
}

#[derive(Clone)]
struct Hub {
    settings: SettingsBackend,
    appchooser: AppChooserBackend,
    access: AccessBackend,
    inhibit: InhibitBackend,
    shortcuts: GlobalShortcutsBackend,
}

impl Hub {
    fn build_status(&self) -> PortalStatus {
        let s = self.settings.snapshot();
        let sc = self.shortcuts.snapshot();
        PortalStatus {
            pid: std::process::id(),
            version: env!("CARGO_PKG_VERSION").into(),
            active_theme: s.theme.as_str().into(),
            color_scheme: s.color_scheme,
            accent_rgb: s.accent_rgb,
            text_scaling_factor: s.text_scaling_factor,
            sync_drawer_scale: s.sync_drawer_scale,
            high_contrast: s.high_contrast,
            reduced_motion: s.reduced_motion,
            shortcuts_kdl_valid: sc.kdl_valid,
            shortcuts_include_present: sc.include_present,
            shortcuts_error: sc.error,
            shortcuts_count: sc.count,
            suppressed_while_locked: sc.suppressed_while_locked,
            locked: is_session_locked(),
            active_inhibits: self.inhibit.active_list(),
            active_shortcut_sessions: sc.sessions,
            updated_epoch_ms: now_epoch_ms(),
        }
    }

    fn write_status(&self) {
        let _ = self.build_status().save();
    }
}

async fn next_msg(stream: &mut MessageStream) -> Option<Message> {
    loop {
        let item = std::future::poll_fn(|cx| Pin::new(&mut *stream).poll_next(cx)).await?;
        if let Ok(m) = item {
            return Some(m);
        }
    }
}

async fn hear_departures(hub: Hub, conn: Connection, mut stream: MessageStream) {
    while let Some(msg) = next_msg(&mut stream).await {
        let Ok((name, _, _)) = msg.body().deserialize::<(String, String, String)>() else {
            continue;
        };
        hub.appchooser.cancel_owner(&name);
        hub.access.cancel_owner(&name);
        hub.inhibit.cleanup_owner(&conn, &name).await;
        hub.shortcuts.cleanup_owner(&conn, &name).await;
    }
    // The stream ends only with the connection. Nobody can call this process
    // any more, and it would otherwise outlive its bus for good.
    BUS_LOST.store(true, Ordering::Relaxed);
    on_quit(0);
}

/// Quits once another process owns the name: every call goes there now.
async fn hear_name_lost(mut stream: MessageStream) {
    if next_msg(&mut stream).await.is_some() {
        eprintln!("lamproom-portal: another process took the D-Bus name, quitting");
        on_quit(0);
    }
}

/// Which file a path names, to tell our socket from one bound there later.
fn file_id(path: &std::path::Path) -> Option<(u64, u64)> {
    let m = std::fs::symlink_metadata(path).ok()?;
    Some((m.dev(), m.ino()))
}

fn spawn_ctl_socket(hub: Hub, conn: Connection) -> Result<std::path::PathBuf> {
    let sock_path = portal_socket_path();
    if let Some(parent) = sock_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // A second portal (a test on another bus, say) must not take the running
    // one's socket away. Only a socket nobody answers is left over.
    if std::os::unix::net::UnixStream::connect(&sock_path).is_ok() {
        anyhow::bail!("another lamproom-portal answers on {}", sock_path.display());
    }
    let _ = std::fs::remove_file(&sock_path);
    let listener = UnixListener::bind(&sock_path)
        .with_context(|| format!("binding {}", sock_path.display()))?;
    let _ = std::fs::set_permissions(&sock_path, std::fs::Permissions::from_mode(0o600));
    let _ = listener.set_nonblocking(false);

    std::thread::Builder::new()
        .name("portal-ctl".into())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                let (hub, conn) = (hub.clone(), conn.clone());
                std::thread::spawn(move || {
                    let mut reader = BufReader::new(stream.try_clone().unwrap_or(stream));
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        return;
                    }
                    let reply = match serde_json::from_str::<PortalCtlRequest>(&line) {
                        Ok(req) => zbus::block_on(handle_ctl(&hub, &conn, req)),
                        Err(e) => PortalCtlReply::err(format!("bad request: {e}")),
                    };
                    let mut out = reader.into_inner();
                    if let Ok(mut json) = serde_json::to_string(&reply) {
                        json.push('\n');
                        let _ = out.write_all(json.as_bytes());
                        let _ = out.flush();
                    }
                });
            }
        })?;
    Ok(sock_path)
}

async fn handle_ctl(hub: &Hub, conn: &Connection, req: PortalCtlRequest) -> PortalCtlReply {
    match req {
        PortalCtlRequest::Status => PortalCtlReply {
            ok: true,
            status: Some(hub.build_status()),
            ..Default::default()
        },
        PortalCtlRequest::ReloadSettings => {
            let _ = hub.settings.reload_and_emit(conn).await;
            hub.write_status();
            PortalCtlReply {
                ok: true,
                status: Some(hub.build_status()),
                ..Default::default()
            }
        }
        PortalCtlRequest::Trigger {
            app_id,
            shortcut_id,
            release,
        } => match hub
            .shortcuts
            .trigger(conn, &app_id, &shortcut_id, release)
            .await
        {
            Ok(msg) => PortalCtlReply {
                ok: true,
                message: Some(msg),
                ..Default::default()
            },
            Err(e) => PortalCtlReply::err(e),
        },
        PortalCtlRequest::RevokeShortcut {
            app_id,
            shortcut_id,
        } => match hub
            .shortcuts
            .revoke(conn, &app_id, shortcut_id.as_deref())
            .await
        {
            Ok(n) => PortalCtlReply {
                ok: true,
                message: Some(format!("revoked {n} shortcut binding(s)")),
                status: Some(hub.build_status()),
                ..Default::default()
            },
            Err(e) => PortalCtlReply::err(e),
        },
        PortalCtlRequest::ReleaseInhibit { handle } => {
            let ok = hub.inhibit.release_handle(conn, &handle).await;
            PortalCtlReply {
                ok,
                error: (!ok).then(|| format!("no active inhibit at {handle}")),
                status: Some(hub.build_status()),
                ..Default::default()
            }
        }
        PortalCtlRequest::ListPermissions => match list_permission_store(conn).await {
            Ok(entries) => PortalCtlReply {
                ok: true,
                permissions: entries,
                ..Default::default()
            },
            Err(e) => PortalCtlReply::err(e),
        },
        PortalCtlRequest::RevokePermission { table, id, app_id } => {
            match revoke_permission_store(conn, &table, &id, &app_id).await {
                Ok(()) => PortalCtlReply {
                    ok: true,
                    message: Some(format!("revoked {table}/{id} for {app_id}")),
                    ..Default::default()
                },
                Err(e) => PortalCtlReply::err(e),
            }
        }
    }
}

async fn list_permission_store(conn: &Connection) -> Result<Vec<PermissionEntry>, String> {
    const STORE_BUS: &str = "org.freedesktop.impl.portal.PermissionStore";
    const STORE_PATH: &str = "/org/freedesktop/impl/portal/PermissionStore";
    let mut out = Vec::new();
    for table in [
        "screencast",
        "global-shortcuts",
        "background",
        "screenshot",
        "camera",
        "microphone",
        "location",
    ] {
        let Ok(ids_msg) = conn
            .call_method(
                Some(STORE_BUS),
                STORE_PATH,
                Some(STORE_BUS),
                "List",
                &(table,),
            )
            .await
        else {
            continue;
        };
        let Ok(ids) = ids_msg.body().deserialize::<Vec<String>>() else {
            continue;
        };
        for id in ids {
            let Ok(lookup_msg) = conn
                .call_method(
                    Some(STORE_BUS),
                    STORE_PATH,
                    Some(STORE_BUS),
                    "Lookup",
                    &(table, id.as_str()),
                )
                .await
            else {
                continue;
            };
            let Ok((perms, _data)) = lookup_msg
                .body()
                .deserialize::<(HashMap<String, Vec<String>>, OwnedVariant)>()
            else {
                continue;
            };
            for (app_id, pvec) in perms {
                out.push(PermissionEntry {
                    table: table.to_owned(),
                    id: id.clone(),
                    app_id,
                    permissions: pvec,
                });
            }
        }
    }
    out.sort_by(|a, b| (&a.table, &a.app_id, &a.id).cmp(&(&b.table, &b.app_id, &b.id)));
    Ok(out)
}

async fn revoke_permission_store(
    conn: &Connection,
    table: &str,
    id: &str,
    app_id: &str,
) -> Result<(), String> {
    const STORE_BUS: &str = "org.freedesktop.impl.portal.PermissionStore";
    const STORE_PATH: &str = "/org/freedesktop/impl/portal/PermissionStore";
    conn.call_method(
        Some(STORE_BUS),
        STORE_PATH,
        Some(STORE_BUS),
        "DeletePermission",
        &(table, id, app_id),
    )
    .await
    .map(|_| ())
    .map_err(|e| format!("{e}"))
}

fn spawn_lock_monitor(
    hub: Hub,
    conn: Connection,
    cancel_fd: libc::c_int,
) -> Option<std::thread::JoinHandle<()>> {
    let lock_path = layover_lock_path()?;
    let mut watch = Watcher::new_many(vec![lock_path]).ok()?;
    std::thread::Builder::new()
        .name("portal-lock-watch".into())
        .spawn(move || {
            loop {
                match watch.wait_with_cancel(cancel_fd, -1) {
                    WaitOutcome::Cancelled | WaitOutcome::StdoutClosed => return,
                    WaitOutcome::Changed { rebuild } => {
                        if rebuild {
                            watch.rebuild();
                        }
                        let locked = is_session_locked();
                        if locked != hub.inhibit.last_locked() {
                            zbus::block_on(hub.inhibit.sync_lock_state(&conn, locked));
                        }
                    }
                    WaitOutcome::Timeout => {
                        watch.rebuild();
                    }
                }
            }
        })
        .ok()
}

fn run_inner() -> Result<()> {
    let bus_name = std::env::var("DEPOT_PORTAL_BUS_NAME")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_BUS_NAME.to_owned());

    let (quit_r, quit_w) = setup_quit_pipe()?;
    let settings = SettingsBackend::new();
    let appchooser = AppChooserBackend::default();
    let access = AccessBackend::default();
    let inhibit = InhibitBackend::new();
    let shortcuts = GlobalShortcutsBackend::new();
    let hub = Hub {
        settings: settings.clone(),
        appchooser: appchooser.clone(),
        access: access.clone(),
        inhibit: inhibit.clone(),
        shortcuts: shortcuts.clone(),
    };
    let on_change: Arc<dyn Fn() + Send + Sync> = {
        let hub = hub.clone();
        Arc::new(move || hub.write_status())
    };
    inhibit.set_on_change(on_change.clone());
    shortcuts.set_on_change(on_change.clone());

    let (conn, departures, name_lost) = zbus::block_on(async {
        let conn = zbus::connection::Builder::session()
            .method_timeout(Duration::from_secs(5))
            .serve_at(PORTAL_PATH, settings.clone())
            .serve_at(PORTAL_PATH, appchooser.clone())
            .serve_at(PORTAL_PATH, access.clone())
            .serve_at(PORTAL_PATH, inhibit.clone())
            .serve_at(PORTAL_PATH, shortcuts.clone())
            .build()
            .await?;
        let rule = MatchRule::builder()
            .msg_type(MessageType::Signal)
            .sender("org.freedesktop.DBus")
            .interface("org.freedesktop.DBus")
            .member("NameOwnerChanged")
            .arg(2, "")
            .build()?;
        let departures = MessageStream::for_match_rule(rule, &conn, None).await?;
        let rule = MatchRule::builder()
            .msg_type(MessageType::Signal)
            .sender("org.freedesktop.DBus")
            .interface("org.freedesktop.DBus")
            .member("NameLost")
            .arg(0, bus_name.as_str())
            .build()?;
        let name_lost = MessageStream::for_match_rule(rule, &conn, None).await?;
        zbus::Result::Ok((conn, departures, name_lost))
    })
    .context("connecting to session bus")?;

    let watcher_handle = settings.spawn_watcher(conn.clone(), quit_r, on_change);
    let lock_watch_handle = spawn_lock_monitor(hub.clone(), conn.clone(), quit_r);
    {
        let (hub, conn) = (hub.clone(), conn.clone());
        std::thread::Builder::new()
            .name("portal-departures".into())
            .spawn(move || zbus::block_on(hear_departures(hub, conn, departures)))?;
    }
    std::thread::Builder::new()
        .name("portal-name".into())
        .spawn(move || zbus::block_on(hear_name_lost(name_lost)))?;

    let flags = zbus::fdo::RequestNameFlags::DO_NOT_QUEUE;
    match zbus::block_on(conn.request_name_with_flags(bus_name.as_str(), flags)) {
        Ok(zbus::fdo::RequestNameReply::PrimaryOwner) => {}
        Ok(_) | Err(zbus::Error::NameTaken) => {
            unsafe {
                libc::write(quit_w, b"q".as_ptr().cast(), 1);
            }
            if let Some(handle) = watcher_handle {
                let _ = handle.join();
            }
            if let Some(handle) = lock_watch_handle {
                let _ = handle.join();
            }
            bail!("another process already owns {bus_name}");
        }
        Err(e) => {
            unsafe {
                libc::write(quit_w, b"q".as_ptr().cast(), 1);
            }
            if let Some(handle) = watcher_handle {
                let _ = handle.join();
            }
            if let Some(handle) = lock_watch_handle {
                let _ = handle.join();
            }
            return Err(e).with_context(|| format!("requesting D-Bus name {bus_name}"));
        }
    }

    let sock_path = spawn_ctl_socket(hub.clone(), conn.clone())?;
    let sock_id = file_id(&sock_path);
    hub.write_status();
    eprintln!(
        "lamproom-portal: {} serving {bus_name} (sock {})",
        env!("CARGO_PKG_VERSION"),
        sock_path.display()
    );

    // Block until a signal, a lost bus or a lost name writes to quit_w. Leave the byte
    // unread so the watcher threads also observe POLLIN and exit.
    let mut fds = [libc::pollfd {
        fd: quit_r,
        events: libc::POLLIN,
        revents: 0,
    }];
    loop {
        let rc = unsafe { libc::poll(fds.as_mut_ptr(), 1, -1) };
        if rc > 0 {
            break;
        }
        if rc < 0 && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            break;
        }
    }

    if let Some(handle) = watcher_handle {
        let _ = handle.join();
    }
    if let Some(handle) = lock_watch_handle {
        let _ = handle.join();
    }
    hub.appchooser.cancel_all();
    hub.access.cancel_all();
    hub.shortcuts.cancel_all();
    zbus::block_on(hub.inhibit.release_all());
    if sock_id.is_some() && file_id(&sock_path) == sock_id {
        // The socket goes last: a new portal starts once nothing answers on it.
        let _ = std::fs::remove_file(portal_status_path());
        let _ = std::fs::remove_file(&sock_path);
    }
    if BUS_LOST.load(Ordering::Relaxed) {
        // A failure, so systemd starts a fresh one if the bus comes back.
        bail!("the session bus is gone");
    }
    // The pipe stays open: a late signal or thread may still write to it.
    Ok(())
}

pub fn run() -> ExitCode {
    match run_inner() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("lamproom-portal: error: {e:#}");
            ExitCode::from(1)
        }
    }
}

//! Upgrade-aware, safety-gated rolling live reload (`lamproom-session reload`).

use crate::{env, teardown, util};
use anyhow::{Result, bail};
use bar_anchor::catalog::{self, ServiceTier};
use depot_core::proc::{self, ProcEntry};
use depot_core::session::{ReloadAction, ReloadReport};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const GANTRY_UNIT: &str = "gantry.service";
const PORTAL_UNIT: &str = "lamproom-portal.service";

/// One systemd unit a reload may restart.
struct Unit {
    id: &'static str,
    /// The app `--app` names it by.
    app: &'static str,
    unit: &'static str,
    socket: Option<&'static str>,
    wave: u8,
}

/// Every unit in restart order: daemons first, then those that depend on them.
/// Gantry comes later, after the drawers.
fn managed_units() -> Vec<Unit> {
    let depot = |id, unit, socket| Unit {
        id,
        app: "depot",
        unit,
        socket,
        wave: 1,
    };
    let mut units: Vec<Unit> = catalog::APPS
        .iter()
        .filter_map(|s| {
            let wave = match s.service_tier {
                ServiceTier::UserInfra | ServiceTier::ShellCore => 1,
                ServiceTier::ShellDependent => 2,
                ServiceTier::BarHost | ServiceTier::OnDemand => return None,
            };
            Some(Unit {
                id: s.id,
                app: s.id,
                unit: s.service?,
                socket: s.daemon_socket,
                wave,
            })
        })
        .collect();
    units.push(depot("lamproom-polkit", "lamproom-polkit.service", None));
    units.push(depot(
        "lamproom-portal",
        PORTAL_UNIT,
        Some("lamproom/portal.sock"),
    ));
    units.push(depot("lamproom-display", "lamproom-display.service", None));
    units.sort_by_key(|u| u.wave);
    units
}

pub fn reload_cli(args: &[String]) -> Result<i32> {
    let mut all = false;
    let mut dry_run = false;
    let mut as_json = false;
    let mut filter_app: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--upgraded" => {}
            "--all" => all = true,
            "--dry-run" => dry_run = true,
            "--json" => as_json = true,
            "--app" => {
                i += 1;
                let Some(id) = args.get(i) else {
                    bail!("--app requires an app id");
                };
                if catalog::find(id).is_none() {
                    bail!("unknown app '{id}'");
                }
                filter_app = Some(id.clone());
            }
            "-h" | "--help" => {
                println!(
                    "usage: lamproom-session reload [--upgraded | --all | --app <id>] [--dry-run] [--json]"
                );
                return Ok(0);
            }
            other => bail!("unknown flag '{other}' for reload"),
        }
        i += 1;
    }

    ensure_runtime_dir();
    let units = managed_units();
    let mut names: Vec<&str> = units.iter().map(|u| u.unit).collect();
    names.push(GANTRY_UNIT);
    let states = proc::query_user_units(&names);
    if states.is_empty() {
        bail!("cannot reach the systemd user manager, so nothing was reloaded");
    }
    let active = |unit: &str| states.get(unit).is_some_and(|s| s.is_active());
    let main_pid = |unit: &str| states.get(unit).and_then(|s| s.main_pid);
    // Judged by the daemon itself: a stale `yard bar` or `coupler watch`
    // elsewhere says nothing about the daemon of the same app. Deleted system
    // shared libraries in `/proc/<pid>/maps` count too (glibc/gtk4 upgrades).
    let stale = |unit: &str| main_pid(unit).is_some_and(proc::proc_stale);
    let wants = |app: &str| filter_app.as_deref().is_none_or(|f| f == app);

    let stale_procs = proc::find_stale_procs(&own_procs());
    let mut run = Reload::new(dry_run);

    if wants("depot") {
        for pid in stale_portal_strays(main_pid(PORTAL_UNIT)) {
            // SIGKILL: before 0.9.0 a portal told to quit deleted the control
            // socket, which by now is the running portal's.
            run.stop_stray("lamproom-portal", pid, libc::SIGKILL, 1);
        }
    }

    // Stale daemons that are not the main process of a unit above: started by
    // hand, by a lamp, by a test, or by a unit outside the catalog. They go
    // first, since a daemon told to quit may remove the socket it shares with
    // the unit's daemon.
    let main_pids: HashSet<u32> = names.iter().filter_map(|u| main_pid(u)).collect();
    let mut cleared = BTreeMap::new();
    for (spec, p) in proc::find_daemons(&stale_procs) {
        if main_pids.contains(&p.pid) || !wants(spec.id) {
            continue;
        }
        if holds_grants(spec.id, &p) {
            // Its grants live in memory only; it exits by itself once idle.
            let reason = "preserving active Signal Box grants";
            run.defer(spec.id, None, reason.into(), 1);
            continue;
        }
        if let Some(reason) = hold(spec.id) {
            let reason = format!("stray daemon pid {}: {reason}", p.pid);
            run.defer(spec.id, spec.service, reason, 1);
            continue;
        }
        if let Some(unit) = unit_led_by(p.pid) {
            run.restart(spec.id, &unit, None, 1);
            continue;
        }
        if run.stop_stray(spec.id, p.pid, libc::SIGTERM, 1) {
            cleared.insert(spec.id, spec);
        }
    }
    // Only once every stray is gone, or the next one to quit could remove the
    // socket of the unit just restarted.
    for spec in cleared.into_values() {
        if let Some(unit) = spec.service
            && util::unit_is_enabled(unit)
            && !(util::unit_is_active(unit) && answers(spec.daemon_socket))
        {
            run.restart(spec.id, unit, spec.daemon_socket, 1);
        }
    }

    for u in &units {
        let due = wants(u.app) && (filter_app.is_some() || all || stale(u.unit));
        if !due || !active(u.unit) {
            continue;
        }
        if let Some(reason) = hold(u.id) {
            run.defer(u.id, Some(u.unit), reason, u.wave);
            continue;
        }
        run.restart(u.id, u.unit, u.socket, u.wave);
    }

    for p in &stale_procs {
        if p.args.get(1).map(String::as_str) == Some("portal")
            && let Some(spec) = spec_of(p)
            && wants(spec.id)
        {
            let reason = format!(
                "portal pid {} may hold a screen share or a file dialog; D-Bus starts the new version after it exits",
                p.pid
            );
            run.defer(spec.id, None, reason, 2);
        }
    }

    // Resident drawers; the next open starts the new version.
    let mut closing = Vec::new();
    for (spec, p) in proc::find_drawers(&stale_procs) {
        if !wants(spec.id) {
            continue;
        }
        let id = format!("{}-board", spec.id);
        if let Some(unit) = unit_led_by(p.pid) {
            run.restart(&id, &unit, None, 3);
        } else if run.signal(&id, p.pid, libc::SIGTERM, 3) {
            closing.push(p.pid);
        }
    }
    wait_gone(&closing);

    // `gantry reload` keeps lamps whose config did not change, so stale lamps
    // need a restart of the bar.
    let in_gantry = |p: &ProcEntry| proc::unit_of(p.pid).as_deref() == Some(GANTRY_UNIT);
    let stale_lamps = stale_lamp_ids(&stale_procs, in_gantry);
    if active(GANTRY_UNIT)
        && should_restart_gantry(filter_app.as_deref(), all, stale(GANTRY_UNIT), &stale_lamps)
    {
        match gantry_hold(&own_procs(), in_gantry) {
            Some(reason) => run.defer("gantry", Some(GANTRY_UNIT), reason, 4),
            None => run.restart("gantry", GANTRY_UNIT, Some("gantry/gantry.sock"), 4),
        }
    }

    if !dry_run {
        run.report.swept_sockets = util::sweep_stale_drawer_sockets();
    }
    print_report(&run.report, as_json)?;

    // After the report: this stops the reload itself.
    let mut ok = run.report.failed.is_empty();
    for unit in &run.last {
        if !util::systemctl_user_quiet(&["restart", "--no-block", unit]) {
            eprintln!("lamproom-session: systemctl --user restart {unit} failed");
            ok = false;
        }
    }
    Ok(if ok { 0 } else { 1 })
}

fn print_report(report: &ReloadReport, as_json: bool) -> Result<()> {
    if as_json {
        println!("{}", serde_json::to_string_pretty(report)?);
        return Ok(());
    }
    if report.restarted.is_empty() && report.deferred.is_empty() && report.failed.is_empty() {
        println!("no stale Lamproom processes require reload.");
    }
    let prefix = if report.dry_run { "would " } else { "" };
    for a in &report.restarted {
        let w = a.wave.map(|n| format!("wave {n}: ")).unwrap_or_default();
        println!("{prefix}restart  {w}{:<16} ({})", a.id, a.reason);
    }
    for a in &report.deferred {
        println!("defer    {:<16} ({})", a.id, a.reason);
    }
    for a in &report.failed {
        println!("fail     {:<16} ({})", a.id, a.reason);
    }
    if report.swept_sockets > 0 {
        println!("swept    {} stale drawer socket(s)", report.swept_sockets);
    }
    Ok(())
}

/// The restarts of one reload and what came of them.
struct Reload {
    report: ReloadReport,
    /// The unit this reload runs in, say a terminal or an updater. Restarting
    /// it ends the reload, so it waits in `last`.
    own_unit: Option<String>,
    last: Vec<String>,
    /// Units already restarted, whatever came of it.
    done: HashSet<String>,
    prepared: bool,
}

impl Reload {
    fn new(dry_run: bool) -> Self {
        Self {
            report: ReloadReport {
                restarted: Vec::new(),
                deferred: Vec::new(),
                failed: Vec::new(),
                swept_sockets: 0,
                dry_run,
            },
            own_unit: proc::unit_of(std::process::id()),
            last: Vec::new(),
            done: HashSet::new(),
            prepared: false,
        }
    }

    fn defer(&mut self, id: &str, unit: Option<&str>, reason: String, wave: u8) {
        self.report
            .deferred
            .push(action(id, unit, format!("deferred: {reason}"), wave));
    }

    fn restart(&mut self, id: &str, unit: &str, socket: Option<&str>, wave: u8) {
        if !self.done.insert(unit.to_owned()) {
            return;
        }
        let done = |reason: String| action(id, Some(unit), reason, wave);
        if self.report.dry_run {
            let reason = format!("would restart {unit}");
            self.report.restarted.push(done(reason));
            return;
        }
        self.prepare();
        if self.own_unit.as_deref() == Some(unit) {
            self.last.push(unit.to_owned());
            let reason = format!("restarting {unit} last, since this reload runs inside it");
            self.report.restarted.push(done(reason));
            return;
        }
        match restart_unit(unit, socket) {
            Ok(reason) => self.report.restarted.push(done(reason)),
            Err(reason) => self.report.failed.push(done(reason)),
        }
    }

    /// Signals `pid` and records it. `false` when it still runs untouched.
    fn signal(&mut self, id: &str, pid: u32, sig: libc::c_int, wave: u8) -> bool {
        if self.report.dry_run {
            let reason = format!("would stop stale pid {pid}");
            self.report.restarted.push(action(id, None, reason, wave));
            return false;
        }
        match signal_seen(pid, sig) {
            Ok(true) => {}
            // It quit by itself since the scan.
            Ok(false) => return true,
            Err(e) => {
                let reason = format!("cannot stop stale pid {pid}: {e}");
                self.report.failed.push(action(id, None, reason, wave));
                return false;
            }
        }
        let reason = format!("stopped stale pid {pid}");
        self.report.restarted.push(action(id, None, reason, wave));
        true
    }

    fn stop_stray(&mut self, id: &str, pid: u32, sig: libc::c_int, wave: u8) -> bool {
        let sent = self.signal(id, pid, sig, wave);
        if sent {
            wait_gone(&[pid]);
        }
        sent
    }

    /// Gives restarted units what `lamproom-session` would have given them,
    /// for a session some other manager started.
    fn prepare(&mut self) {
        if std::mem::replace(&mut self.prepared, true) {
            return;
        }
        let manager = proc::query_user_environment();
        // Skip markers of a profile that is no longer running would keep the
        // units they name from starting again.
        if manager.get("LAMPROOM_SESSION").map(String::as_str) != Some("1") {
            teardown::clear_profile_skip_markers();
        }
        let missing = missing_display_env(&manager, &env::current_env_map());
        if let Err(e) = env::export_env(&missing) {
            eprintln!("lamproom-session: warning: {e:#}");
        }
    }
}

fn action(id: &str, unit: Option<&str>, reason: String, wave: u8) -> ReloadAction {
    ReloadAction {
        id: id.into(),
        unit: unit.map(str::to_owned),
        reason,
        wave: Some(wave),
    }
}

/// The display variables to hand to a user manager that has no Wayland display.
/// Units check `ConditionEnvironment=WAYLAND_DISPLAY`, so without it a restart
/// would only stop them.
fn missing_display_env(
    manager: &BTreeMap<String, String>,
    own: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let set =
        |env: &BTreeMap<String, String>| env.get("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
    if set(manager) || !set(own) {
        return BTreeMap::new();
    }
    [
        "WAYLAND_DISPLAY",
        "DISPLAY",
        "NIRI_SOCKET",
        "ROADBED_SOCKET",
        "ROADBED_SHELL_SOCKET",
        "SWAYSOCK",
        "HYPRLAND_INSTANCE_SIGNATURE",
        "XDG_CURRENT_DESKTOP",
    ]
    .into_iter()
    .filter(|k| manager.get(*k).is_none_or(String::is_empty))
    .filter_map(|k| Some((k.to_owned(), own.get(k).filter(|v| !v.is_empty())?.clone())))
    .collect()
}

/// `ssh` and cron give no `XDG_RUNTIME_DIR`, and `systemctl --user` needs it.
fn ensure_runtime_dir() {
    if util::xdg_runtime_dir().is_some() {
        return;
    }
    let dir = PathBuf::from(format!("/run/user/{}", unsafe { libc::getuid() }));
    if dir.is_dir() {
        // SAFETY: nothing has started a thread yet.
        unsafe { std::env::set_var("XDG_RUNTIME_DIR", dir) };
    }
}

/// Why an app's daemon must keep running for now.
fn hold(id: &str) -> Option<String> {
    match id {
        "logbook" => util::logbook_hold(),
        "layover" if layover_lock_active() => Some("session lock screen is active".into()),
        _ => None,
    }
}

/// Signal Box keeps its grants in the memory of `broker grantd`. `broker board
/// serve`, the panel's server, holds none.
fn holds_grants(id: &str, p: &ProcEntry) -> bool {
    id == "broker" && p.args.get(1).map(String::as_str) == Some("grantd")
}

/// Restarting the bar ends everything in its control group, which may include
/// a daemon that one of its lamps started.
fn gantry_hold(procs: &[ProcEntry], in_gantry: impl Fn(&ProcEntry) -> bool) -> Option<String> {
    proc::find_daemons(procs)
        .into_iter()
        .filter(|(_, p)| in_gantry(p))
        .find_map(|(spec, p)| {
            if holds_grants(spec.id, &p) {
                return Some("preserving active Signal Box grants held inside the bar".into());
            }
            hold(spec.id)
        })
}

/// The suite processes of this user; another user's are not ours to judge.
fn own_procs() -> Vec<ProcEntry> {
    let uid = unsafe { libc::getuid() };
    let mut procs = proc::scan_snapshot().suite_procs;
    procs.retain(|p| proc::uid_of(p.pid) == Some(uid));
    procs
}

/// Signals a process this reload saw earlier. `Ok(false)` when it is gone, also
/// when its pid now belongs to a process that started after this reload did.
fn signal_seen(pid: u32, sig: libc::c_int) -> std::io::Result<bool> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    let gone_or = |e: std::io::Error| match e.raw_os_error() {
        Some(libc::ESRCH) => Ok(false),
        _ => Err(e),
    };
    // SAFETY: takes integers only and returns a new descriptor, or -1.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0) };
    if fd < 0 {
        return gone_or(std::io::Error::last_os_error());
    }
    // SAFETY: the kernel just gave us this descriptor.
    let fd = unsafe { OwnedFd::from_raw_fd(fd as libc::c_int) };
    // The descriptor pins the process, so what holds now holds for the signal.
    let own_start = proc::start_ticks(std::process::id());
    if proc::start_ticks(pid).is_none_or(|t| own_start.is_none_or(|own| t > own)) {
        return Ok(false);
    }
    // SAFETY: a null siginfo makes this a plain kill().
    let rc = unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            fd.as_raw_fd(),
            sig,
            std::ptr::null::<libc::siginfo_t>(),
            0,
        )
    };
    if rc != 0 {
        return gone_or(std::io::Error::last_os_error());
    }
    Ok(true)
}

/// The service `pid` is the main process of, if systemd can restart it.
fn unit_led_by(pid: u32) -> Option<String> {
    let unit = proc::unit_of(pid).filter(|u| u.ends_with(".service"))?;
    let states = proc::query_user_units(&[unit.as_str()]);
    (states.get(&unit)?.main_pid == Some(pid)).then_some(unit)
}

/// Whether a daemon answers on its socket; one without a socket always does.
fn answers(socket: Option<&str>) -> bool {
    match (util::xdg_runtime_dir(), socket) {
        (Some(rt), Some(rel)) => proc::socket_alive(&rt.join(rel)),
        _ => true,
    }
}

fn wait_gone(pids: &[u32]) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline
        && pids
            .iter()
            .any(|p| Path::new(&format!("/proc/{p}")).exists())
    {
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn spec_of(p: &ProcEntry) -> Option<&'static catalog::AppSpec> {
    let name = p
        .args
        .first()
        .and_then(|a| Path::new(a).file_name())
        .and_then(|s| s.to_str())
        .unwrap_or(p.comm.as_str());
    catalog::APPS
        .iter()
        .find(|s| s.binary == name || s.board_binary == Some(name))
}

fn stale_lamp_ids(
    stale_procs: &[ProcEntry],
    in_gantry: impl Fn(&ProcEntry) -> bool,
) -> HashSet<&'static str> {
    stale_procs
        .iter()
        .filter(|p| p.args.get(1).map(String::as_str) == Some("bar") && in_gantry(p))
        .filter_map(|p| spec_of(p).map(|s| s.id))
        .collect()
}

fn should_restart_gantry(
    filter_app: Option<&str>,
    all: bool,
    gantry_stale: bool,
    stale_lamps: &HashSet<&'static str>,
) -> bool {
    match filter_app {
        None => all || gantry_stale || !stale_lamps.is_empty(),
        Some("gantry") => true,
        Some(id) => stale_lamps.contains(id),
    }
}

/// Restarts `unit` and reports it only once it runs. `systemctl restart` also
/// succeeds when a start condition kept the unit down or it died right away.
fn restart_unit(unit: &str, socket: Option<&str>) -> Result<String, String> {
    if !util::systemctl_user_quiet(&["restart", unit]) {
        // Restarts close together run into systemd's start limit.
        util::systemctl_user_quiet(&["reset-failed", unit]);
        if !util::systemctl_user_quiet(&["restart", unit]) {
            return Err(format!("systemctl --user restart {unit} failed"));
        }
    }
    let answers = match (util::xdg_runtime_dir(), socket) {
        (Some(rt), Some(rel)) => util::wait_for_socket(&rt.join(rel), Duration::from_secs(4)),
        _ => {
            std::thread::sleep(Duration::from_millis(200));
            true
        }
    };
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let states = proc::query_user_units(&[unit]);
        let state = states.get(unit).cloned().unwrap_or_default();
        if state.is_active() {
            break;
        }
        let name = state.active_state.unwrap_or_else(|| "unknown".into());
        if name != "activating" || Instant::now() >= deadline {
            let result = state.result.unwrap_or_else(|| "unknown".into());
            return Err(format!(
                "{unit} did not come back after its restart: {name}, result {result}"
            ));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(if answers {
        format!("restarted {unit}")
    } else {
        format!(
            "restarted {unit} (socket wait timed out: {})",
            socket.unwrap_or_default()
        )
    })
}

fn layover_lock_active() -> bool {
    let Some(rt) = util::xdg_runtime_dir() else {
        return false;
    };
    let Ok(raw) = std::fs::read_to_string(rt.join("layover/lock.pid")) else {
        return false;
    };
    lock_holder(&raw).is_some_and(|pid| PathBuf::from(format!("/proc/{pid}")).exists())
}

/// The pid in Layover's lock file. Once the compositor has locked, a second
/// line says `locked`.
fn lock_holder(text: &str) -> Option<u32> {
    text.lines().next()?.trim().parse().ok()
}

/// Portals of an older version that outlived the bus they served (0.8 did not
/// notice it was gone).
fn stale_portal_strays(unit_pid: Option<u32>) -> Vec<u32> {
    let Ok(rd) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    rd.flatten()
        .filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok())
        .filter(|pid| Some(*pid) != unit_pid)
        .filter(|pid| {
            std::fs::read_to_string(format!("/proc/{pid}/comm"))
                .is_ok_and(|c| c.trim() == "lamproom-portal")
        })
        .filter(|pid| {
            std::fs::read_link(format!("/proc/{pid}/exe"))
                .is_ok_and(|p| p.to_string_lossy() == "/usr/bin/lamproom-portal (deleted)")
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proc_entry(pid: u32, args: &[&str]) -> ProcEntry {
        ProcEntry {
            pid,
            rss_kib: 1024,
            comm: String::new(),
            args: args.iter().map(|a| (*a).to_owned()).collect(),
            deleted_exe: true,
            deleted_libs: false,
            build_tree: false,
        }
    }

    #[test]
    fn a_locked_session_is_seen_in_layovers_lock_file() {
        assert_eq!(lock_holder("4242\nlocked\n"), Some(4242));
        assert_eq!(lock_holder("4242"), Some(4242));
        assert_eq!(lock_holder(""), None);
    }

    #[test]
    fn only_the_bars_own_stale_lamps_restart_gantry() {
        let procs = [
            proc_entry(1, &["/usr/bin/yard", "bar"]),
            proc_entry(2, &["/usr/bin/coupler", "watch"]),
            // A lamp some test started, not a child of the bar.
            proc_entry(3, &["/usr/bin/tablet", "bar"]),
        ];
        let lamps = stale_lamp_ids(&procs, |p| p.pid != 3);
        assert_eq!(lamps, HashSet::from(["switchyard"]));

        let none = HashSet::new();
        assert!(should_restart_gantry(None, false, false, &lamps));
        assert!(!should_restart_gantry(None, false, false, &none));
        assert!(should_restart_gantry(None, false, true, &none));
        assert!(should_restart_gantry(
            Some("switchyard"),
            false,
            false,
            &lamps
        ));
        assert!(!should_restart_gantry(Some("coupler"), false, true, &lamps));
        assert!(should_restart_gantry(Some("gantry"), false, false, &none));
    }

    #[test]
    fn only_signal_box_grants_hold_the_bar_not_its_panel_server() {
        let panel = proc_entry(1, &["/usr/bin/broker", "board", "serve"]);
        let grants = proc_entry(2, &["/usr/bin/broker", "grantd"]);
        assert_eq!(gantry_hold(std::slice::from_ref(&panel), |_| true), None);
        let procs = [panel, grants];
        assert!(gantry_hold(&procs, |_| true).is_some());
        assert_eq!(gantry_hold(&procs, |p| p.pid != 2), None);
    }

    #[test]
    fn a_pid_reused_since_the_reload_began_is_not_signalled() {
        std::thread::sleep(Duration::from_millis(30));
        let mut child = std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .unwrap();
        let sent = signal_seen(child.id(), libc::SIGKILL);
        let alive = child.try_wait().unwrap().is_none();
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(alive && matches!(sent, Ok(false)));
        // Reaped, so the pid is free: gone, not a failure.
        assert!(matches!(signal_seen(child.id(), libc::SIGKILL), Ok(false)));
    }

    #[test]
    fn a_display_is_handed_only_to_a_manager_without_one() {
        let env = |pairs: &[(&str, &str)]| -> BTreeMap<String, String> {
            pairs
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect()
        };
        let own = env(&[("WAYLAND_DISPLAY", "wayland-9"), ("HOME", "/h")]);
        assert_eq!(
            missing_display_env(&env(&[]), &own),
            env(&[("WAYLAND_DISPLAY", "wayland-9")])
        );
        let manager = env(&[("WAYLAND_DISPLAY", "wayland-1")]);
        assert!(missing_display_env(&manager, &own).is_empty());
    }

    #[test]
    fn deleted_shared_libs_trigger_reload_while_preserving_holds() {
        let mut grantd = proc_entry(10, &["/usr/bin/broker", "grantd"]);
        grantd.deleted_exe = false;
        grantd.deleted_libs = true;
        let mut lamp = proc_entry(11, &["/usr/bin/rh", "bar"]);
        lamp.deleted_exe = false;
        lamp.deleted_libs = true;
        let mut build = proc_entry(12, &["/home/n/target/debug/rh", "bar"]);
        build.deleted_exe = false;
        build.deleted_libs = true;
        build.build_tree = true;

        let stale = proc::find_stale_procs(&[grantd, lamp, build]);
        assert_eq!(stale.len(), 2);
        let lamps = stale_lamp_ids(&stale, |p| p.pid == 11);
        assert_eq!(lamps, HashSet::from(["roundhouse"]));
        assert!(should_restart_gantry(None, false, false, &lamps));
        assert!(gantry_hold(&stale, |p| p.pid == 10).is_some());
    }
}

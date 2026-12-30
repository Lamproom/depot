//! Cross-platform process, PATH-shadowing, systemd unit, and runtime socket inspection helpers.

use bar_anchor::catalog::{self, AppSpec};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize)]
pub struct ProcEntry {
    pub pid: u32,
    pub rss_kib: u64,
    pub comm: String,
    pub args: Vec<String>,
    pub deleted_exe: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub deleted_libs: bool,
    /// Runs from a cargo `target/` directory: a build or a test, not the desktop's.
    #[serde(skip)]
    pub build_tree: bool,
}

#[derive(Debug, Clone, Default)]
pub struct ProcSnapshot {
    pub suite_procs: Vec<ProcEntry>,
    pub gantry_running: bool,
    pub waybar_running: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UnitState {
    pub id: String,
    pub active_state: Option<String>,
    pub sub_state: Option<String>,
    pub unit_file_state: Option<String>,
    pub slice: Option<String>,
    pub result: Option<String>,
    pub exec_main_status: Option<i32>,
    pub main_pid: Option<u32>,
}

impl UnitState {
    pub fn is_enabled(&self) -> bool {
        matches!(
            self.unit_file_state.as_deref(),
            Some(
                "enabled"
                    | "enabled-runtime"
                    | "alias"
                    | "static"
                    | "indirect"
                    | "generated"
                    | "transient"
            )
        )
    }

    pub fn is_active(&self) -> bool {
        self.active_state.as_deref() == Some("active")
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct PathShadow {
    pub binary: &'static str,
    pub local_path: PathBuf,
    pub system_path: PathBuf,
}

#[derive(Debug, Clone, Serialize)]
pub struct DuplicateBar {
    pub app: &'static str,
    pub binary: &'static str,
    pub procs: Vec<ProcEntry>,
}

/// Returns the first executable matching `bin` on `$PATH` (plus `~/.local/bin` and `/usr/bin`).
pub fn find_in_path(bin: &str) -> Option<PathBuf> {
    let dirs = search_dirs();
    find_in_dirs(&dirs, bin)
}

pub fn search_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        let local = PathBuf::from(home).join(".local/bin");
        if !dirs.contains(&local) {
            dirs.push(local);
        }
    }
    #[cfg(unix)]
    {
        let usr_bin = PathBuf::from("/usr/bin");
        if !dirs.contains(&usr_bin) {
            dirs.push(usr_bin);
        }
    }
    dirs
}

pub fn find_in_dirs(dirs: &[PathBuf], bin: &str) -> Option<PathBuf> {
    for dir in dirs {
        let candidate = dir.join(bin);
        if is_executable(&candidate) {
            return Some(candidate);
        }
        #[cfg(windows)]
        {
            let exe = dir.join(format!("{bin}.exe"));
            if is_executable(&exe) {
                return Some(exe);
            }
        }
    }
    None
}

#[cfg(unix)]
pub fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && (m.permissions().mode() & 0o111 != 0))
}

#[cfg(not(unix))]
pub fn is_executable(path: &Path) -> bool {
    path.is_file()
}

/// Extra suite binaries outside `bar_anchor::catalog::APPS` checked for PATH shadowing.
pub const EXTRA_SUITE_BINARIES: &[&str] = &["lamproom-session", "lamproom-polkit"];

/// Checks whether `local_bin/<bin>` exists alongside `usr_bin/<bin>`.
pub fn find_path_shadows(local_bin: &Path, usr_bin: &Path) -> Vec<PathShadow> {
    let mut out = Vec::new();
    for spec in catalog::APPS {
        for bin in [Some(spec.binary), spec.board_binary].into_iter().flatten() {
            let local = local_bin.join(bin);
            let sys = usr_bin.join(bin);
            if is_executable(&local) && is_executable(&sys) {
                out.push(PathShadow {
                    binary: bin,
                    local_path: local,
                    system_path: sys,
                });
            }
        }
    }
    for &bin in EXTRA_SUITE_BINARIES {
        let local = local_bin.join(bin);
        let sys = usr_bin.join(bin);
        if is_executable(&local) && is_executable(&sys) {
            out.push(PathShadow {
                binary: bin,
                local_path: local,
                system_path: sys,
            });
        }
    }
    out
}

fn program_name_from_args(args: &[String]) -> Option<&str> {
    let first = args.first()?;
    Path::new(first).file_name().and_then(|s| s.to_str())
}

fn proc_program_name(p: &ProcEntry) -> Option<&str> {
    if let Some(name) = program_name_from_args(&p.args) {
        return Some(name);
    }
    (!p.comm.is_empty()).then_some(p.comm.as_str())
}

#[cfg(any(target_os = "linux", test))]
pub fn is_suite_name(name: &str) -> bool {
    catalog::APPS
        .iter()
        .any(|s| s.binary == name || s.board_binary == Some(name))
}

#[cfg(test)]
pub fn is_suite_proc(p: &ProcEntry) -> bool {
    proc_program_name(p).is_some_and(is_suite_name)
}

/// Returns suite processes whose executable was replaced/unlinked since start (`(deleted)`).
pub fn find_deleted_exes(procs: &[ProcEntry]) -> Vec<ProcEntry> {
    procs
        .iter()
        .filter(|p| p.deleted_exe && !p.build_tree)
        .cloned()
        .collect()
}

/// Returns suite processes whose executable or mapped system shared libraries
/// were replaced/unlinked since start (`(deleted)`).
pub fn find_stale_procs(procs: &[ProcEntry]) -> Vec<ProcEntry> {
    procs
        .iter()
        .filter(|p| (p.deleted_exe || p.deleted_libs) && !p.build_tree)
        .cloned()
        .collect()
}

#[cfg(any(target_os = "linux", test))]
fn in_target_dir(path: &Path) -> bool {
    path.components().any(|c| c.as_os_str() == "target")
}

/// The flags after `<app> bar`, each with its value, in one order: `--a 1 --b`
/// and `--b --a=1` are the same lamp.
fn bar_flags(args: &[String]) -> Vec<String> {
    let mut flags: Vec<String> = Vec::new();
    for arg in args.iter().skip(2) {
        match flags.last_mut() {
            Some(flag) if !arg.starts_with('-') && !flag.contains('=') => {
                flag.push('=');
                flag.push_str(arg);
            }
            _ => flags.push(arg.clone()),
        }
    }
    flags.sort();
    flags.dedup();
    flags
}

/// Detects lamps running more than once. One app may show several lamps, such
/// as `coupler bar` and `coupler bar --drives`, so its flags tell them apart.
pub fn find_duplicate_bars(procs: &[ProcEntry]) -> Vec<DuplicateBar> {
    let mut by_lamp: BTreeMap<(&'static str, Vec<String>), Vec<ProcEntry>> = BTreeMap::new();
    for p in procs {
        let Some(name) = proc_program_name(p) else {
            continue;
        };
        let is_bar = p.args.get(1).is_some_and(|a| a == "bar");
        if !is_bar || p.build_tree {
            continue;
        }
        if let Some(spec) = catalog::lamps().find(|s| s.binary == name) {
            by_lamp
                .entry((spec.id, bar_flags(&p.args)))
                .or_default()
                .push(p.clone());
        }
    }
    by_lamp
        .into_iter()
        .filter_map(|((id, _), list)| {
            if list.len() > 1 {
                let spec = catalog::find(id)?;
                Some(DuplicateBar {
                    app: spec.id,
                    binary: spec.binary,
                    procs: list,
                })
            } else {
                None
            }
        })
        .collect()
}

/// Lists active resident drawer (`*-board`) processes.
pub fn find_drawers(procs: &[ProcEntry]) -> Vec<(&'static AppSpec, ProcEntry)> {
    let mut out = Vec::new();
    for p in procs {
        let Some(name) = proc_program_name(p) else {
            continue;
        };
        if let Some(spec) = catalog::lamps().find(|s| s.board_binary == Some(name)) {
            out.push((spec, p.clone()));
        }
    }
    out.sort_by_key(|(s, p)| (s.id, p.pid));
    out
}

/// Lists running daemon (`daemon`, `serve`, `grantd`, `board serve`) processes.
pub fn find_daemons(procs: &[ProcEntry]) -> Vec<(&'static AppSpec, ProcEntry)> {
    let mut out = Vec::new();
    for p in procs {
        let Some(name) = proc_program_name(p) else {
            continue;
        };
        let sub = p.args.get(1).map(String::as_str);
        let is_daemon = matches!(sub, Some("daemon" | "serve" | "grantd"))
            || (name == "broker"
                && p.args.get(1).map(String::as_str) == Some("board")
                && p.args.get(2).map(String::as_str) == Some("serve"));
        if is_daemon && let Some(spec) = catalog::APPS.iter().find(|s| s.binary == name) {
            out.push((spec, p.clone()));
        }
    }
    out.sort_by_key(|(s, p)| (s.id, p.pid));
    out
}

/// Sums unique PID RSS across `procs` so duplicate references never double-count.
pub fn total_rss_kib(procs: &[ProcEntry]) -> u64 {
    let mut seen: HashMap<u32, u64> = HashMap::new();
    for p in procs {
        seen.entry(p.pid).or_insert(p.rss_kib);
    }
    seen.values().sum()
}

/// Collects suite processes and running bar hosts in a single `/proc` pass.
#[cfg(target_os = "linux")]
pub fn scan_snapshot() -> ProcSnapshot {
    let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(4096) as u64;
    scan_proc_dir(Path::new("/proc"), page_size)
}

#[cfg(not(target_os = "linux"))]
pub fn scan_snapshot() -> ProcSnapshot {
    ProcSnapshot::default()
}

#[cfg(any(target_os = "linux", test))]
pub fn scan_proc_dir(proc_root: &Path, page_size: u64) -> ProcSnapshot {
    let Ok(rd) = std::fs::read_dir(proc_root) else {
        return ProcSnapshot::default();
    };
    let kib_per_page = (page_size / 1024).max(1);
    let mut snap = ProcSnapshot::default();
    for entry in rd.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let Ok(pid) = name.parse::<u32>() else {
            continue;
        };
        let dir = entry.path();
        let Ok(raw_cmd) = std::fs::read(dir.join("cmdline")) else {
            continue;
        };
        let args: Vec<String> = raw_cmd
            .split(|b| *b == 0)
            .filter(|s| !s.is_empty())
            .map(|s| String::from_utf8_lossy(s).into_owned())
            .collect();
        if args.is_empty() {
            continue;
        }
        let mut comm_loaded: Option<String> = None;
        let prog = match program_name_from_args(&args) {
            Some(n) => Some(n),
            None => {
                let c = std::fs::read_to_string(dir.join("comm"))
                    .map(|s| s.trim().to_owned())
                    .unwrap_or_default();
                comm_loaded = Some(c);
                comm_loaded.as_deref().filter(|s| !s.is_empty())
            }
        };
        let Some(prog) = prog else {
            continue;
        };
        if prog == "gantry-bar" {
            snap.gantry_running = true;
        } else if prog == "waybar" {
            snap.waybar_running = true;
        }
        if !is_suite_name(prog) {
            continue;
        }
        let comm = comm_loaded.unwrap_or_else(|| {
            std::fs::read_to_string(dir.join("comm"))
                .map(|s| s.trim().to_owned())
                .unwrap_or_default()
        });
        let rss_kib = std::fs::read_to_string(dir.join("statm"))
            .ok()
            .and_then(|s| s.split_whitespace().nth(1)?.parse::<u64>().ok())
            .map(|pages| pages * kib_per_page)
            .unwrap_or(0);
        let build_tree = [
            std::fs::read_link(dir.join("exe")).ok(),
            args.first().map(PathBuf::from),
        ]
        .iter()
        .flatten()
        .any(|p| in_target_dir(p));
        let deleted_exe = exe_replaced_in(&dir);
        let deleted_libs = deleted_libs_in(&dir);
        snap.suite_procs.push(ProcEntry {
            pid,
            rss_kib,
            comm,
            args,
            deleted_exe,
            deleted_libs,
            build_tree,
        });
    }
    snap
}

/// Whether the program `pid` runs was replaced on disk since it started.
pub fn exe_replaced(pid: u32) -> bool {
    exe_replaced_in(&PathBuf::from(format!("/proc/{pid}")))
}

/// Whether `/proc/<pid>/maps` text references a deleted system shared library.
pub fn maps_has_deleted_shared_lib(maps: &str) -> bool {
    for line in maps.lines() {
        let mut rest = line;
        let mut fields = 0;
        while fields < 5 {
            rest = rest.trim_start();
            let Some(pos) = rest.find(char::is_whitespace) else {
                rest = "";
                break;
            };
            rest = &rest[pos..];
            fields += 1;
        }
        if fields < 5 {
            continue;
        }
        let path = rest.trim();
        let Some(raw) = path.strip_suffix(" (deleted)") else {
            continue;
        };
        let in_sys_lib = raw.starts_with("/usr/lib/")
            || raw.starts_with("/usr/lib64/")
            || raw.starts_with("/lib/")
            || raw.starts_with("/lib64/");
        if in_sys_lib && (raw.ends_with(".so") || raw.contains(".so.")) {
            return true;
        }
    }
    false
}

#[cfg(any(target_os = "linux", test))]
fn deleted_libs_in(dir: &Path) -> bool {
    std::fs::read_to_string(dir.join("maps")).is_ok_and(|maps| maps_has_deleted_shared_lib(&maps))
}

/// Whether `pid` has a mapped system shared library replaced on disk since start.
#[cfg(target_os = "linux")]
pub fn has_deleted_libs(pid: u32) -> bool {
    deleted_libs_in(&PathBuf::from(format!("/proc/{pid}")))
}

#[cfg(not(target_os = "linux"))]
pub fn has_deleted_libs(_pid: u32) -> bool {
    false
}

/// Whether `pid` runs a replaced executable or maps a deleted system shared library.
pub fn proc_stale(pid: u32) -> bool {
    exe_replaced(pid) || has_deleted_libs(pid)
}

fn exe_replaced_in(dir: &Path) -> bool {
    match std::fs::read_link(dir.join("exe")) {
        Ok(p) => p.to_string_lossy().ends_with(" (deleted)"),
        // A process that guards its memory (`lamproom-polkit`, `broker grantd`)
        // hides its exe from us, so compare times instead.
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            installed_since_start(dir).unwrap_or(false)
        }
        Err(_) => false,
    }
}

#[cfg(target_os = "linux")]
fn installed_since_start(dir: &Path) -> Option<bool> {
    use std::os::unix::fs::MetadataExt;
    let cmdline = std::fs::read(dir.join("cmdline")).ok()?;
    let exe = PathBuf::from(String::from_utf8_lossy(cmdline.split(|b| *b == 0).next()?).as_ref());
    if !exe.is_absolute() {
        return None;
    }
    let ticks = start_ticks_in(dir)?;
    let boot: i64 = std::fs::read_to_string(dir.parent()?.join("stat"))
        .ok()?
        .lines()
        .find_map(|l| l.strip_prefix("btime "))?
        .trim()
        .parse()
        .ok()?;
    let per_sec = unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1);
    // Both clocks are rounded to a second.
    Some(std::fs::metadata(exe).ok()?.ctime() > boot + ticks / per_sec + 1)
}

#[cfg(not(target_os = "linux"))]
fn installed_since_start(_dir: &Path) -> Option<bool> {
    None
}

/// When `pid` started, in clock ticks since boot. A pid that is reused gets a
/// later one.
pub fn start_ticks(pid: u32) -> Option<i64> {
    start_ticks_in(&PathBuf::from(format!("/proc/{pid}")))
}

fn start_ticks_in(dir: &Path) -> Option<i64> {
    // Field 22; the fields after the name start at field 3.
    let stat = std::fs::read_to_string(dir.join("stat")).ok()?;
    let fields = stat.rsplit_once(')')?.1;
    fields.split_whitespace().nth(19)?.parse().ok()
}

/// The user `pid` runs as. The owner of `/proc/<pid>` does not tell: it is root
/// for a process that guards its memory.
pub fn uid_of(pid: u32) -> Option<u32> {
    std::fs::read_to_string(format!("/proc/{pid}/status"))
        .ok()?
        .lines()
        .find_map(|l| l.strip_prefix("Uid:"))?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

/// The systemd unit (service or scope) whose control group holds `pid`.
pub fn unit_of(pid: u32) -> Option<String> {
    let raw = std::fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
    unit_in_cgroup(&raw)
}

fn unit_in_cgroup(raw: &str) -> Option<String> {
    raw.lines()
        .find_map(|l| l.strip_prefix("0::"))?
        .rsplit('/')
        .find(|s| s.ends_with(".service") || s.ends_with(".scope"))
        .map(str::to_owned)
}

/// Queries systemd user units in one batched `systemctl --user show` invocation.
#[cfg(target_os = "linux")]
pub fn query_user_units(units: &[&str]) -> HashMap<String, UnitState> {
    let unique = dedup_units(units);
    if unique.is_empty() {
        return HashMap::new();
    }
    let Ok(out) = std::process::Command::new("systemctl")
        .args([
            "--user",
            "show",
            "--property=Id,ActiveState,SubState,UnitFileState,Slice,Result,ExecMainStatus,MainPID",
            "--no-pager",
        ])
        .args(&unique)
        .output()
    else {
        return HashMap::new();
    };
    if !out.status.success() {
        return HashMap::new();
    }
    parse_systemctl_show(&String::from_utf8_lossy(&out.stdout), &unique)
}

#[cfg(not(target_os = "linux"))]
pub fn query_user_units(_units: &[&str]) -> HashMap<String, UnitState> {
    HashMap::new()
}

/// Parses `systemctl --user show-environment` into a key-value map.
#[cfg(target_os = "linux")]
pub fn query_user_environment() -> BTreeMap<String, String> {
    let Ok(out) = std::process::Command::new("systemctl")
        .args(["--user", "show-environment"])
        .output()
    else {
        return BTreeMap::new();
    };
    if !out.status.success() {
        return BTreeMap::new();
    }
    parse_env_lines(&String::from_utf8_lossy(&out.stdout))
}

#[cfg(not(target_os = "linux"))]
pub fn query_user_environment() -> BTreeMap<String, String> {
    BTreeMap::new()
}

pub fn parse_env_lines(text: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for line in text.lines() {
        if let Some((k, v)) = line.split_once('=')
            && !k.is_empty()
        {
            map.insert(k.to_owned(), v.to_owned());
        }
    }
    map
}

#[cfg(any(target_os = "linux", test))]
fn dedup_units<'a>(units: &[&'a str]) -> Vec<&'a str> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for &unit in units {
        if seen.insert(unit) {
            out.push(unit);
        }
    }
    out
}

#[cfg(any(target_os = "linux", test))]
pub fn parse_systemctl_show(output: &str, requested: &[&str]) -> HashMap<String, UnitState> {
    let mut stanzas = Vec::new();
    let mut current: Option<UnitState> = None;

    for line in output.lines() {
        if line.trim().is_empty() {
            if let Some(st) = current.take() {
                stanzas.push(st);
            }
            continue;
        }
        let Some((key, val)) = line.split_once('=') else {
            continue;
        };
        let st = current.get_or_insert_with(UnitState::default);
        match key {
            "Id" => st.id = val.to_owned(),
            "ActiveState" if !val.is_empty() => st.active_state = Some(val.to_owned()),
            "SubState" if !val.is_empty() => st.sub_state = Some(val.to_owned()),
            "UnitFileState" if !val.is_empty() => st.unit_file_state = Some(val.to_owned()),
            "Slice" if !val.is_empty() => st.slice = Some(val.to_owned()),
            "Result" if !val.is_empty() => st.result = Some(val.to_owned()),
            "ExecMainStatus" if !val.is_empty() => st.exec_main_status = val.parse().ok(),
            "MainPID" => st.main_pid = val.parse().ok().filter(|p| *p != 0),
            _ => {}
        }
    }
    if let Some(st) = current {
        stanzas.push(st);
    }

    let mut map = HashMap::new();
    if stanzas.len() == requested.len() {
        for (&req, st) in requested.iter().zip(stanzas) {
            map.insert(req.to_owned(), st);
        }
    } else {
        for st in stanzas {
            if !st.id.is_empty() {
                map.insert(st.id.clone(), st);
            }
        }
    }
    map
}

#[cfg(unix)]
pub fn drawer_socket_dir() -> Option<PathBuf> {
    if let Some(ov) = std::env::var_os("BAR_ANCHOR_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(ov).join("drawers"));
    }
    std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(|d| PathBuf::from(d).join("bar-anchor").join("drawers"))
}

#[cfg(not(unix))]
pub fn drawer_socket_dir() -> Option<PathBuf> {
    None
}

#[cfg(unix)]
pub fn socket_alive(path: &Path) -> bool {
    std::os::unix::net::UnixStream::connect(path).is_ok()
}

#[cfg(not(unix))]
pub fn socket_alive(_path: &Path) -> bool {
    false
}

pub fn gantry_socket_path() -> Option<PathBuf> {
    #[cfg(unix)]
    {
        std::env::var_os("XDG_RUNTIME_DIR")
            .filter(|v| !v.is_empty())
            .map(|d| PathBuf::from(d).join("gantry").join("gantry.sock"))
    }
    #[cfg(not(unix))]
    {
        None
    }
}

pub fn detect_daypress_theme() -> Option<bar_anchor::palette::ThemeId> {
    let home = std::env::var_os("HOME").map(PathBuf::from)?;
    let state_base = std::env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local/state"));
    let cfg_base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"));
    detect_daypress_theme_in(&state_base, &cfg_base)
}

pub fn detect_daypress_theme_in(
    state_base: &Path,
    cfg_base: &Path,
) -> Option<bar_anchor::palette::ThemeId> {
    use bar_anchor::palette::ThemeId;
    if let Ok(raw) = std::fs::read_to_string(state_base.join("daypress/state.json"))
        && let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw)
        && let Some(name) = v.get("theme_override").and_then(|x| x.as_str())
    {
        // "lamproom" follows the suite, so it is never a theme of its own.
        if name == "lamproom" {
            return None;
        }
        if let Some(id) = ThemeId::parse(name) {
            return Some(id);
        }
    }
    if let Ok(raw) = std::fs::read_to_string(cfg_base.join("daypress/config.toml")) {
        for line in raw.lines() {
            let t = line.split('#').next().unwrap_or("").trim();
            if let Some(rest) = t.strip_prefix("theme") {
                let rest = rest.trim_start();
                if let Some(val) = rest.strip_prefix('=') {
                    let unquoted = val.trim().trim_matches('"').trim_matches('\'');
                    if let Some(id) = ThemeId::parse(unquoted) {
                        return Some(id);
                    }
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_proc(pid: u32, args: &[&str], deleted_exe: bool) -> ProcEntry {
        ProcEntry {
            pid,
            rss_kib: 4096,
            comm: args
                .first()
                .and_then(|a| Path::new(a).file_name()?.to_str())
                .unwrap_or("")
                .to_owned(),
            args: args.iter().map(|s| (*s).to_owned()).collect(),
            deleted_exe,
            deleted_libs: false,
            build_tree: args.first().is_some_and(|a| in_target_dir(Path::new(a))),
        }
    }

    #[test]
    fn scans_proc_dir_single_pass_and_filters_suite() {
        let dir = std::env::temp_dir().join(format!("depot-proc-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);

        let p_rh = dir.join("100");
        std::fs::create_dir_all(&p_rh).unwrap();
        std::fs::write(p_rh.join("cmdline"), b"/usr/bin/rh\0bar\0").unwrap();
        std::fs::write(p_rh.join("comm"), "rh\n").unwrap();
        std::fs::write(p_rh.join("statm"), "100 50 10 0 0 0 0\n").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("/usr/bin/rh (deleted)", p_rh.join("exe")).unwrap();

        let p_gantry = dir.join("101");
        std::fs::create_dir_all(&p_gantry).unwrap();
        std::fs::write(p_gantry.join("cmdline"), b"/usr/bin/gantry-bar\0").unwrap();
        std::fs::write(p_gantry.join("comm"), "gantry-bar\n").unwrap();
        std::fs::write(p_gantry.join("statm"), "200 75 10 0 0 0 0\n").unwrap();

        let p_waybar = dir.join("102");
        std::fs::create_dir_all(&p_waybar).unwrap();
        std::fs::write(p_waybar.join("cmdline"), b"/usr/bin/waybar\0").unwrap();

        let p_other = dir.join("103");
        std::fs::create_dir_all(&p_other).unwrap();
        std::fs::write(p_other.join("cmdline"), b"/usr/bin/unrelated\0").unwrap();
        std::fs::write(p_other.join("statm"), "999 999\n").unwrap();

        let p_non_pid = dir.join("self");
        std::fs::create_dir_all(&p_non_pid).unwrap();

        let snap = scan_proc_dir(&dir, 4096);
        assert!(snap.gantry_running);
        assert!(snap.waybar_running);
        assert_eq!(snap.suite_procs.len(), 2);

        let rh = snap.suite_procs.iter().find(|p| p.pid == 100).unwrap();
        assert_eq!(rh.rss_kib, 200);
        assert!(is_suite_proc(rh));
        #[cfg(unix)]
        assert!(rh.deleted_exe);

        let gantry = snap.suite_procs.iter().find(|p| p.pid == 101).unwrap();
        assert_eq!(gantry.rss_kib, 300);
        assert!(!gantry.deleted_exe);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_batched_systemctl_show_output_with_extended_fields() {
        let req = dedup_units(&[
            "switchyard.service",
            "alias-unit.service",
            "switchyard.service",
            "missing.service",
        ]);
        assert_eq!(
            req,
            vec![
                "switchyard.service",
                "alias-unit.service",
                "missing.service"
            ]
        );

        let sample = "\
Id=switchyard.service
ActiveState=active
SubState=running
UnitFileState=enabled
Slice=session-lamproom.slice
Result=success
ExecMainStatus=0

Id=canonical.service
ActiveState=inactive
SubState=dead
UnitFileState=disabled
Slice=app.slice
Result=exit-code
ExecMainStatus=1

Id=missing.service
ActiveState=inactive
SubState=dead
UnitFileState=
Slice=
Result=success
ExecMainStatus=0
";
        let map = parse_systemctl_show(sample, &req);
        assert_eq!(map.len(), 3);
        let sw = map.get("switchyard.service").unwrap();
        assert!(sw.is_enabled());
        assert!(sw.is_active());
        assert_eq!(sw.sub_state.as_deref(), Some("running"));
        assert_eq!(sw.slice.as_deref(), Some("session-lamproom.slice"));
        assert_eq!(sw.result.as_deref(), Some("success"));
        assert_eq!(sw.exec_main_status, Some(0));

        // Matched by position so alias names resolve even when Id differs.
        let alias = map.get("alias-unit.service").unwrap();
        assert_eq!(alias.id, "canonical.service");
        assert!(!alias.is_enabled());
        assert!(!alias.is_active());
        assert_eq!(alias.slice.as_deref(), Some("app.slice"));
        assert_eq!(alias.result.as_deref(), Some("exit-code"));
        assert_eq!(alias.exec_main_status, Some(1));

        let missing = map.get("missing.service").unwrap();
        assert_eq!(missing.active_state.as_deref(), Some("inactive"));
        assert_eq!(missing.unit_file_state, None);
        assert_eq!(missing.slice, None);
        assert!(!missing.is_enabled());

        // Fallback to Id lookup when stanza count differs from request list.
        let partial = "Id=switchyard.service\nActiveState=failed\nUnitFileState=static\n";
        let fallback = parse_systemctl_show(partial, &req);
        let sw_fb = fallback.get("switchyard.service").unwrap();
        assert_eq!(sw_fb.active_state.as_deref(), Some("failed"));
        assert!(sw_fb.is_enabled());
        assert!(!sw_fb.is_active());
    }

    #[test]
    fn parses_env_lines_cleanly() {
        let map = parse_env_lines("WAYLAND_DISPLAY=wayland-1\nEMPTY=\nNOEQ\nFOO=a=b\n");
        assert_eq!(
            map.get("WAYLAND_DISPLAY").map(String::as_str),
            Some("wayland-1")
        );
        assert_eq!(map.get("EMPTY").map(String::as_str), Some(""));
        assert_eq!(map.get("FOO").map(String::as_str), Some("a=b"));
        assert!(!map.contains_key("NOEQ"));
    }

    #[test]
    fn detects_duplicate_bars_and_deleted_exes() {
        let procs = vec![
            mk_proc(10, &["/usr/bin/broker", "bar"], false),
            mk_proc(20, &["/usr/bin/broker", "bar"], true),
            mk_proc(30, &["/usr/bin/rh", "bar"], false),
        ];
        let dups = find_duplicate_bars(&procs);
        assert_eq!(dups.len(), 1);
        assert_eq!(dups[0].app, "broker");
        assert_eq!(dups[0].procs.len(), 2);
        let stale = find_deleted_exes(&procs);
        assert_eq!(stale.len(), 1);
        assert_eq!(stale[0].pid, 20);
    }

    #[test]
    fn two_lamps_of_one_app_are_not_duplicates() {
        let coupler = "/usr/bin/coupler";
        let mut procs = vec![
            mk_proc(1, &[coupler, "bar"], false),
            mk_proc(2, &[coupler, "bar", "--drives"], false),
            mk_proc(3, &["/home/n/tablet/target/debug/tablet", "bar"], false),
            mk_proc(4, &["/usr/bin/tablet", "bar"], false),
        ];
        assert!(find_duplicate_bars(&procs).is_empty());

        procs.push(mk_proc(5, &[coupler, "bar", "--drives"], false));
        let dups = find_duplicate_bars(&procs);
        assert_eq!(dups.len(), 1);
        let pids: Vec<u32> = dups[0].procs.iter().map(|p| p.pid).collect();
        assert_eq!(pids, [2, 5]);

        let args = |a: &[&str]| mk_proc(0, a, false).args;
        assert_eq!(
            bar_flags(&args(&["x", "bar", "--on", "DP-2", "--short"])),
            bar_flags(&args(&["x", "bar", "--short", "--on=DP-2"]))
        );
    }

    #[test]
    fn detects_daypress_theme_from_json_and_toml() {
        let dir = std::env::temp_dir().join(format!("depot-dp-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("state/daypress")).unwrap();
        std::fs::create_dir_all(dir.join("cfg/daypress")).unwrap();
        std::fs::write(
            dir.join("cfg/daypress/config.toml"),
            "theme = \"catppuccin\" # comment\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("state/daypress/state.json"),
            r#"{"theme_override":null}"#,
        )
        .unwrap();
        assert_eq!(
            detect_daypress_theme_in(&dir.join("state"), &dir.join("cfg")),
            Some(bar_anchor::palette::ThemeId::Catppuccin)
        );
        std::fs::write(
            dir.join("state/daypress/state.json"),
            r#"{"theme_override":"warm-paper"}"#,
        )
        .unwrap();
        assert_eq!(
            detect_daypress_theme_in(&dir.join("state"), &dir.join("cfg")),
            Some(bar_anchor::palette::ThemeId::Paper)
        );
        std::fs::write(
            dir.join("state/daypress/state.json"),
            r#"{"theme_override":"lamproom"}"#,
        )
        .unwrap();
        assert_eq!(
            detect_daypress_theme_in(&dir.join("state"), &dir.join("cfg")),
            None
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn finds_path_shadows() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("depot-shadow-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let local = dir.join("local");
        let sys = dir.join("sys");
        std::fs::create_dir_all(&local).unwrap();
        std::fs::create_dir_all(&sys).unwrap();
        for p in [
            local.join("rh"),
            sys.join("rh"),
            sys.join("yard"),
            local.join("lamproom-session"),
            sys.join("lamproom-session"),
        ] {
            std::fs::write(&p, "#!/bin/sh\n").unwrap();
            let mut perms = std::fs::metadata(&p).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&p, perms).unwrap();
        }
        let shadows = find_path_shadows(&local, &sys);
        let names: Vec<&str> = shadows.iter().map(|s| s.binary).collect();
        assert_eq!(names, vec!["rh", "lamproom-session"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn maps_detects_only_deleted_system_shared_libs() {
        let clean = "\
7fc706a00000-7fc706dc2000 r--p 00000000 00:23 1132071 /usr/lib/libgtk-4.so.1.1800.0
7fc70e774000-7fc70e778000 r--p 00000000 00:23 2159520 /usr/lib/libnss_systemd.so.2
7fc70e800000-7fc70ea52000 rw-s 00000000 00:01 99 /memfd:wayland-cursor (deleted)
7fc70ea52000-7fc70ea73000 r--p 00000000 00:24 12 /tmp/plugin.so (deleted)
7fc70ea73000-7fc70ea93000 r--p 00000000 00:23 44 /usr/share/icons/hicolor/icon-theme.cache (deleted)
7fc70ea93000-7fc70eab3000 r--p 00000000 00:23 45 /usr/lib/locale/locale-archive (deleted)
7fc70eab3000-7fc70ead3000 rw-p 00000000 00:00 0
";
        assert!(!maps_has_deleted_shared_lib(clean));

        let gtk_upgraded = format!(
            "{clean}7fc70f000000-7fc70f100000 r-xp 00000000 00:23 1132099 /usr/lib/libgtk-4.so.1.1800.0 (deleted)\n"
        );
        assert!(maps_has_deleted_shared_lib(&gtk_upgraded));

        let glibc_upgraded =
            "7fc70f000000-7fc70f100000 r-xp 00000000 00:23 123 /lib64/libc.so.6 (deleted)\n";
        assert!(maps_has_deleted_shared_lib(glibc_upgraded));

        let unversioned_so = "7fc70f000000-7fc70f100000 r-xp 00000000 00:23 124 /usr/lib/gtk-4.0/modules/libfoo.so (deleted)\n";
        assert!(maps_has_deleted_shared_lib(unversioned_so));

        let dir = std::env::temp_dir().join(format!("depot-maps-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let p = dir.join("200");
        std::fs::create_dir_all(&p).unwrap();
        std::fs::write(p.join("cmdline"), b"/usr/bin/gantry-bar\0").unwrap();
        std::fs::write(p.join("comm"), "gantry-bar\n").unwrap();
        std::fs::write(p.join("statm"), "100 50 10 0 0 0 0\n").unwrap();
        std::fs::write(p.join("maps"), &gtk_upgraded).unwrap();
        let snap = scan_proc_dir(&dir, 4096);
        assert_eq!(snap.suite_procs.len(), 1);
        assert!(!snap.suite_procs[0].deleted_exe);
        assert!(snap.suite_procs[0].deleted_libs);
        assert_eq!(find_stale_procs(&snap.suite_procs).len(), 1);
        assert!(find_deleted_exes(&snap.suite_procs).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

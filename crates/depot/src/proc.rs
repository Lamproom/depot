//! Cross-platform process, PATH-shadowing, and runtime socket inspection helpers.

use bar_anchor::catalog::{self, AppSpec};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize)]
pub struct ProcEntry {
    pub pid: u32,
    pub ppid: u32,
    pub rss_kib: u64,
    pub comm: String,
    pub args: Vec<String>,
    pub exe: Option<String>,
    pub deleted_exe: bool,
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

/// Checks whether `~/.local/bin/<bin>` exists alongside `/usr/bin/<bin>`.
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
    out
}

/// All running suite-related processes matching any Lamproom binary or board binary.
pub fn scan_suite_procs() -> Vec<ProcEntry> {
    let all = list_procs();
    filter_suite_procs(&all)
}

pub fn filter_suite_procs(all: &[ProcEntry]) -> Vec<ProcEntry> {
    all.iter().filter(|p| is_suite_proc(p)).cloned().collect()
}

fn proc_program_name(p: &ProcEntry) -> Option<&str> {
    if let Some(first) = p.args.first()
        && let Some(name) = Path::new(first).file_name().and_then(|s| s.to_str())
    {
        return Some(name);
    }
    (!p.comm.is_empty()).then_some(p.comm.as_str())
}

pub fn is_suite_proc(p: &ProcEntry) -> bool {
    let Some(name) = proc_program_name(p) else {
        return false;
    };
    catalog::APPS
        .iter()
        .any(|s| s.binary == name || s.board_binary == Some(name))
}

/// Returns suite processes whose executable was replaced/unlinked since start (`(deleted)`).
pub fn find_deleted_exes(procs: &[ProcEntry]) -> Vec<ProcEntry> {
    procs.iter().filter(|p| p.deleted_exe).cloned().collect()
}

/// Detects duplicate `<bin> bar` child trees across the suite.
pub fn find_duplicate_bars(procs: &[ProcEntry]) -> Vec<DuplicateBar> {
    let mut by_bin: BTreeMap<&'static str, Vec<ProcEntry>> = BTreeMap::new();
    for p in procs {
        let Some(name) = proc_program_name(p) else {
            continue;
        };
        let is_bar = p.args.get(1).is_some_and(|a| a == "bar");
        if !is_bar {
            continue;
        }
        if let Some(spec) = catalog::lamps().find(|s| s.binary == name) {
            by_bin.entry(spec.id).or_default().push(p.clone());
        }
    }
    by_bin
        .into_iter()
        .filter_map(|(id, list)| {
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

/// Inspects whether `gantry-bar` and/or `waybar` are running.
pub fn bar_hosts_running() -> (bool, bool) {
    let all = list_procs();
    let gantry = all
        .iter()
        .any(|p| proc_program_name(p) == Some("gantry-bar"));
    let waybar = all.iter().any(|p| proc_program_name(p) == Some("waybar"));
    (gantry, waybar)
}

#[cfg(target_os = "linux")]
pub fn list_procs() -> Vec<ProcEntry> {
    let Ok(rd) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(4096) as u64;
    let mut out = Vec::new();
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
        let comm = std::fs::read_to_string(dir.join("comm"))
            .map(|s| s.trim().to_owned())
            .unwrap_or_default();
        let ppid = std::fs::read_to_string(dir.join("stat"))
            .ok()
            .and_then(|s| parse_stat_ppid(&s))
            .unwrap_or(0);
        let rss_kib = std::fs::read_to_string(dir.join("statm"))
            .ok()
            .and_then(|s| s.split_whitespace().nth(1)?.parse::<u64>().ok())
            .map(|pages| pages * (page_size / 1024))
            .unwrap_or(0);
        let exe = std::fs::read_link(dir.join("exe"))
            .ok()
            .map(|p| p.to_string_lossy().into_owned());
        let deleted_exe = exe.as_deref().is_some_and(|s| s.ends_with(" (deleted)"));
        out.push(ProcEntry {
            pid,
            ppid,
            rss_kib,
            comm,
            args,
            exe,
            deleted_exe,
        });
    }
    out
}

#[cfg(not(target_os = "linux"))]
pub fn list_procs() -> Vec<ProcEntry> {
    Vec::new()
}

#[cfg(any(target_os = "linux", test))]
fn parse_stat_ppid(stat: &str) -> Option<u32> {
    let close = stat.rfind(')')?;
    let rest = stat.get(close + 2..)?;
    rest.split_whitespace().nth(1)?.parse().ok()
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
        && let Some(id) = v
            .get("theme_override")
            .and_then(|x| x.as_str())
            .and_then(ThemeId::parse)
    {
        return Some(id);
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

    fn mk_proc(pid: u32, ppid: u32, args: &[&str], deleted_exe: bool) -> ProcEntry {
        ProcEntry {
            pid,
            ppid,
            rss_kib: 4096,
            comm: args
                .first()
                .and_then(|a| Path::new(a).file_name()?.to_str())
                .unwrap_or("")
                .to_owned(),
            args: args.iter().map(|s| (*s).to_owned()).collect(),
            exe: Some("/usr/bin/test".into()),
            deleted_exe,
        }
    }

    #[test]
    fn parses_proc_stat_ppid_with_spaces_in_comm() {
        assert_eq!(parse_stat_ppid("1234 (my proc) S 999 1234"), Some(999));
    }

    #[test]
    fn detects_duplicate_bars_and_deleted_exes() {
        let procs = vec![
            mk_proc(10, 1, &["/usr/bin/broker", "bar"], false),
            mk_proc(20, 2, &["/usr/bin/broker", "bar"], true),
            mk_proc(30, 1, &["/usr/bin/rh", "bar"], false),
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
        for p in [local.join("rh"), sys.join("rh"), sys.join("yard")] {
            std::fs::write(&p, "#!/bin/sh\n").unwrap();
            let mut perms = std::fs::metadata(&p).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&p, perms).unwrap();
        }
        let shadows = find_path_shadows(&local, &sys);
        assert_eq!(shadows.len(), 1);
        assert_eq!(shadows[0].binary, "rh");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

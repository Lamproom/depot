//! `lamproom bar`: Waybar / Gantry JSON stream for the Depot workbench lamp.

use anyhow::Result;
use bar_anchor::palette::{self, ThemeId};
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

fn lamp_line(id: ThemeId, hw: &HwBarStatus) -> String {
    let mode = if id.is_light() { "light" } else { "dark" };
    let profile = hw.active_profile.as_deref().unwrap_or("unmatched");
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
                "Depot: Keep display changes? ({secs}s left)\n{summary}\nClick: open workbench to Keep or Revert"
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
                "Depot: {} ({mode}) · {profile}\n{issue}\nClick: workbench · Right: next theme · Middle: dark/light",
                id.label()
            ),
        }
    } else {
        LampJson {
            text: ICON.to_owned(),
            alt: mode,
            class: mode,
            tooltip: format!(
                "Depot: {} ({mode}) · {profile}\nClick: workbench · Right: next theme · Middle: dark/light",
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
    let line = lamp_line(palette::active_theme(), &hw);
    if line != *last_line {
        if !emit_line(out, &line)? {
            return Ok(false);
        }
        *last_line = line;
    }
    Ok(true)
}

fn watch_paths() -> Vec<PathBuf> {
    let mut paths = Vec::with_capacity(3);
    if let Some(t) = palette::theme_json_path() {
        paths.push(t);
    }
    paths.push(hw_status_path());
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
            watcher::WaitOutcome::StdoutClosed => return Ok(0),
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

#[cfg(target_os = "linux")]
mod watcher {
    use std::collections::HashMap;
    use std::ffi::{CString, OsStr, OsString};
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Component, Path, PathBuf};

    const SELF_EVENTS: u32 =
        libc::IN_DELETE_SELF | libc::IN_MOVE_SELF | libc::IN_IGNORED | libc::IN_UNMOUNT;
    const STRUCTURAL_EVENTS: u32 =
        libc::IN_CREATE | libc::IN_MOVED_TO | libc::IN_DELETE | libc::IN_MOVED_FROM;
    const DIR_EVENTS: u32 = libc::IN_CLOSE_WRITE
        | libc::IN_MODIFY
        | libc::IN_ATTRIB
        | STRUCTURAL_EVENTS
        | libc::IN_DELETE_SELF
        | libc::IN_MOVE_SELF;
    const ANCESTOR_EVENTS: u32 = STRUCTURAL_EVENTS | libc::IN_DELETE_SELF | libc::IN_MOVE_SELF;
    const FILE_EVENTS: u32 = libc::IN_CLOSE_WRITE
        | libc::IN_MODIFY
        | libc::IN_ATTRIB
        | libc::IN_DELETE_SELF
        | libc::IN_MOVE_SELF;
    const POLL_CLOSED: libc::c_short = libc::POLLHUP | libc::POLLERR | libc::POLLNVAL;

    pub enum WaitOutcome {
        StdoutClosed,
        Changed { rebuild: bool },
        Timeout,
    }

    #[derive(Default)]
    struct WatchEntry {
        names: Vec<OsString>,
        ancestor_names: Vec<OsString>,
        is_file: bool,
        mask: u32,
    }

    impl WatchEntry {
        fn merge_from(&mut self, other: &WatchSpec) {
            for name in &other.names {
                if !self.names.contains(name) {
                    self.names.push(name.clone());
                }
            }
            for name in &other.ancestor_names {
                if !self.ancestor_names.contains(name) {
                    self.ancestor_names.push(name.clone());
                }
            }
            self.is_file |= other.is_file;
            self.mask |= other.mask;
        }
    }

    #[derive(Default)]
    struct WatchSpec {
        names: Vec<OsString>,
        ancestor_names: Vec<OsString>,
        is_file: bool,
        mask: u32,
    }

    pub struct Watcher {
        fd: OwnedFd,
        targets: Vec<PathBuf>,
        watches: HashMap<libc::c_int, WatchEntry>,
    }

    impl Watcher {
        #[cfg(test)]
        pub fn new(target: PathBuf) -> io::Result<Self> {
            Self::new_many(vec![target])
        }

        pub fn new_many(targets: Vec<PathBuf>) -> io::Result<Self> {
            let raw = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
            if raw < 0 {
                return Err(io::Error::last_os_error());
            }
            let fd = unsafe { OwnedFd::from_raw_fd(raw) };
            let mut this = Self {
                fd,
                targets,
                watches: HashMap::new(),
            };
            this.rebuild();
            Ok(this)
        }

        pub fn rebuild(&mut self) {
            let mut specs: HashMap<PathBuf, WatchSpec> = HashMap::new();
            for target in &self.targets {
                add_target_specs(&mut specs, target);
                if let Ok(canon) = std::fs::canonicalize(target) {
                    if canon != *target {
                        add_target_specs(&mut specs, &canon);
                    }
                } else if std::fs::symlink_metadata(target)
                    .is_ok_and(|m| m.file_type().is_symlink())
                    && let Ok(raw_link) = std::fs::read_link(target)
                {
                    let base = target
                        .parent()
                        .filter(|p| !p.as_os_str().is_empty())
                        .unwrap_or_else(|| Path::new("."));
                    let resolved = if raw_link.is_absolute() {
                        normalize_path(&raw_link)
                    } else {
                        normalize_path(&base.join(raw_link))
                    };
                    if resolved != *target {
                        add_target_specs(&mut specs, &resolved);
                    }
                }
            }

            let mut next: HashMap<libc::c_int, WatchEntry> = HashMap::new();
            for (path, spec) in specs {
                let Ok(cpath) = CString::new(path.as_os_str().as_bytes()) else {
                    continue;
                };
                let wd = unsafe {
                    libc::inotify_add_watch(self.fd.as_raw_fd(), cpath.as_ptr(), spec.mask)
                };
                if wd < 0 {
                    continue;
                }
                let entry = next.entry(wd).or_default();
                let prev_mask = entry.mask;
                entry.merge_from(&spec);
                if prev_mask != 0 && entry.mask != spec.mask {
                    let _ = unsafe {
                        libc::inotify_add_watch(self.fd.as_raw_fd(), cpath.as_ptr(), entry.mask)
                    };
                }
            }

            for old_wd in self.watches.keys() {
                if !next.contains_key(old_wd) {
                    unsafe {
                        libc::inotify_rm_watch(self.fd.as_raw_fd(), *old_wd);
                    }
                }
            }
            self.watches = next;
        }

        pub fn wait(
            &mut self,
            stdout_fd: libc::c_int,
            fallback_timeout_ms: libc::c_int,
        ) -> WaitOutcome {
            loop {
                let timeout = if self.watches.is_empty() {
                    if fallback_timeout_ms > 0 {
                        fallback_timeout_ms
                    } else {
                        300
                    }
                } else {
                    fallback_timeout_ms
                };
                let mut fds = [
                    libc::pollfd {
                        fd: stdout_fd,
                        events: 0,
                        revents: 0,
                    },
                    libc::pollfd {
                        fd: self.fd.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                ];
                let rc =
                    unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) };
                if rc < 0 {
                    let err = io::Error::last_os_error();
                    if err.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    return WaitOutcome::Timeout;
                }
                if fds[0].revents & POLL_CLOSED != 0 {
                    return WaitOutcome::StdoutClosed;
                }
                if rc == 0 {
                    return WaitOutcome::Timeout;
                }
                if fds[1].revents & (libc::POLLIN | POLL_CLOSED) != 0 {
                    let (changed, rebuild) = self.drain_events();
                    if changed || rebuild {
                        return WaitOutcome::Changed { rebuild };
                    }
                }
            }
        }

        pub fn drain_events(&mut self) -> (bool, bool) {
            #[repr(C, align(8))]
            struct AlignedBuf([u8; 4096]);

            let mut buf = AlignedBuf([0u8; 4096]);
            let header_size = std::mem::size_of::<libc::inotify_event>();
            let mut changed = false;
            let mut rebuild = false;

            loop {
                let n = unsafe {
                    libc::read(
                        self.fd.as_raw_fd(),
                        buf.0.as_mut_ptr().cast::<libc::c_void>(),
                        buf.0.len(),
                    )
                };
                if n < 0 {
                    let err = io::Error::last_os_error();
                    if err.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    break;
                }
                if n == 0 {
                    break;
                }
                let n = n as usize;
                let mut offset = 0usize;
                while offset + header_size <= n {
                    let ev = unsafe {
                        std::ptr::read_unaligned(
                            buf.0.as_ptr().add(offset).cast::<libc::inotify_event>(),
                        )
                    };
                    let name_start = offset + header_size;
                    let name_end = name_start.saturating_add(ev.len as usize);
                    if name_end > n {
                        break;
                    }
                    let name = if ev.len > 0 {
                        let raw = &buf.0[name_start..name_end];
                        let trimmed = raw.split(|&b| b == 0).next().unwrap_or(&[]);
                        (!trimmed.is_empty()).then(|| OsStr::from_bytes(trimmed))
                    } else {
                        None
                    };

                    if ev.wd < 0 || ev.mask & libc::IN_Q_OVERFLOW != 0 {
                        changed = true;
                        rebuild = true;
                    } else if let Some(entry) = self.watches.get(&ev.wd) {
                        if ev.mask & SELF_EVENTS != 0 {
                            changed = true;
                            rebuild = true;
                        }
                        if entry.is_file {
                            changed = true;
                        }
                        if let Some(name) = name {
                            if entry.names.iter().any(|w| w.as_os_str() == name) {
                                changed = true;
                                if ev.mask & STRUCTURAL_EVENTS != 0 {
                                    rebuild = true;
                                }
                            }
                            if entry.ancestor_names.iter().any(|w| w.as_os_str() == name) {
                                changed = true;
                                rebuild = true;
                            }
                        }
                        if ev.mask & libc::IN_IGNORED != 0 {
                            self.watches.remove(&ev.wd);
                        }
                    }

                    offset = name_end;
                }
            }
            (changed, rebuild)
        }
    }

    pub fn poll_stdout(stdout_fd: libc::c_int, timeout_ms: libc::c_int) -> bool {
        let mut fds = [libc::pollfd {
            fd: stdout_fd,
            events: 0,
            revents: 0,
        }];
        loop {
            let rc = unsafe { libc::poll(fds.as_mut_ptr(), 1, timeout_ms) };
            if rc < 0 {
                if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return false;
            }
            return fds[0].revents & POLL_CLOSED != 0;
        }
    }

    fn normalize_path(path: &Path) -> PathBuf {
        let mut out = PathBuf::new();
        for comp in path.components() {
            match comp {
                Component::CurDir => {}
                Component::ParentDir => {
                    out.pop();
                }
                other => out.push(other.as_os_str()),
            }
        }
        out
    }

    fn add_target_specs(specs: &mut HashMap<PathBuf, WatchSpec>, path: &Path) {
        let Some(name) = path.file_name().map(OsStr::to_os_string) else {
            return;
        };
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));

        if parent.is_dir() {
            let spec = specs.entry(parent.to_path_buf()).or_default();
            if !spec.names.contains(&name) {
                spec.names.push(name);
            }
            spec.mask |= DIR_EVENTS;
        } else {
            let mut cur = parent;
            while let Some(next_name) = cur.file_name().map(OsStr::to_os_string) {
                let Some(up) = cur.parent() else {
                    break;
                };
                let up_dir = if up.as_os_str().is_empty() {
                    Path::new(".")
                } else {
                    up
                };
                if up_dir.is_dir() {
                    let spec = specs.entry(up_dir.to_path_buf()).or_default();
                    if !spec.ancestor_names.contains(&next_name) {
                        spec.ancestor_names.push(next_name);
                    }
                    spec.mask |= ANCESTOR_EVENTS;
                    break;
                }
                cur = up_dir;
            }
        }

        if path.is_file() {
            let spec = specs.entry(path.to_path_buf()).or_default();
            spec.is_file = true;
            spec.mask |= FILE_EVENTS;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emits_dark_light_revert_and_error_states() {
        let dark: serde_json::Value =
            serde_json::from_str(&lamp_line(ThemeId::Nord, &HwBarStatus::default())).unwrap();
        assert_eq!(dark["text"], ICON);
        assert_eq!(dark["class"], "dark");
        assert_eq!(dark["alt"], "dark");
        assert!(dark["tooltip"].as_str().unwrap().contains("Depot: Nord"));

        let light: serde_json::Value =
            serde_json::from_str(&lamp_line(ThemeId::Latte, &HwBarStatus::default())).unwrap();
        assert_eq!(light["class"], "light");
        assert_eq!(light["alt"], "light");

        let revert_st = HwBarStatus {
            revert_token: Some("tok".into()),
            revert_deadline_epoch_ms: Some(depot_hw::model::now_epoch_ms() + 11_000),
            revert_summary: Some("DP-2 -> 120Hz".into()),
            ..Default::default()
        };
        let rev: serde_json::Value =
            serde_json::from_str(&lamp_line(ThemeId::Nord, &revert_st)).unwrap();
        assert_eq!(rev["class"], "caution");
        assert!(rev["text"].as_str().unwrap().starts_with(ICON));

        let err_st = HwBarStatus {
            conflict_summary: Some("input: inline block".into()),
            ..Default::default()
        };
        let err: serde_json::Value =
            serde_json::from_str(&lamp_line(ThemeId::Nord, &err_st)).unwrap();
        assert_eq!(err["class"], "stop");
        assert_eq!(err["text"], format!("{ICON} err"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn poll_stdout_detects_pipe_hangup() {
        let mut fds = [0 as libc::c_int; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        let (read_fd, write_fd) = (fds[0], fds[1]);
        unsafe {
            libc::close(read_fd);
        }
        assert!(watcher::poll_stdout(write_fd, 200));
        unsafe {
            libc::close(write_fd);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn watcher_tracks_missing_dir_atomic_rename_and_symlink() {
        let base = std::env::temp_dir().join(format!("depot-bar-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();

        let state_dir = base.join("state/lamproom");
        let target = state_dir.join("theme.json");
        let mut watch = watcher::Watcher::new(target.clone()).unwrap();

        // Wait on an unrelated dummy pipe write-end so wait() only returns on inotify.
        let mut fds = [0 as libc::c_int; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        let (rfd, wfd) = (fds[0], fds[1]);

        // Creating the missing nested directory triggers a rebuild to watch state_dir.
        std::fs::create_dir_all(&state_dir).unwrap();
        match watch.wait(wfd, 500) {
            watcher::WaitOutcome::Changed { rebuild: true } => watch.rebuild(),
            _ => panic!("expected Changed(rebuild=true) after creating parent dir"),
        }

        // Atomic rename into theme.json triggers Changed.
        let tmp = state_dir.join(".theme.json.tmp");
        std::fs::write(&tmp, r#"{"theme":"gruvbox"}"#).unwrap();
        std::fs::rename(&tmp, &target).unwrap();
        match watch.wait(wfd, 500) {
            watcher::WaitOutcome::Changed { rebuild } => {
                if rebuild {
                    watch.rebuild();
                }
            }
            _ => panic!("expected Changed after atomic rename"),
        }

        // Deleting the watched parent dir triggers rebuild back to an ancestor watch.
        std::fs::remove_dir_all(&state_dir).unwrap();
        match watch.wait(wfd, 500) {
            watcher::WaitOutcome::Changed { rebuild: true } => watch.rebuild(),
            _ => panic!("expected Changed(rebuild=true) after removing parent dir"),
        }

        // Symlinked target updated via atomic rename in real dir triggers Changed.
        let real_dir = base.join("dotfiles");
        std::fs::create_dir_all(&real_dir).unwrap();
        std::fs::create_dir_all(&state_dir).unwrap();
        let real_file = real_dir.join("theme.json");
        std::fs::write(&real_file, r#"{"theme":"nord"}"#).unwrap();
        std::os::unix::fs::symlink(&real_file, &target).unwrap();
        watch.rebuild();
        let real_tmp = real_dir.join(".theme.json.tmp");
        std::fs::write(&real_tmp, r#"{"theme":"latte"}"#).unwrap();
        std::fs::rename(&real_tmp, &real_file).unwrap();
        match watch.wait(wfd, 500) {
            watcher::WaitOutcome::Changed { .. } => {}
            _ => panic!("expected Changed after atomic rename of symlink target"),
        }

        unsafe {
            libc::close(rfd);
            libc::close(wfd);
        }
        let _ = std::fs::remove_dir_all(&base);
    }
}

//! Zero-dependency Linux `inotify` watcher tracking missing parent directories,
//! atomic rename replacements, and symlinked config targets.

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
    Cancelled,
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
            } else if std::fs::symlink_metadata(target).is_ok_and(|m| m.file_type().is_symlink())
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
            let wd =
                unsafe { libc::inotify_add_watch(self.fd.as_raw_fd(), cpath.as_ptr(), spec.mask) };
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
            let rc = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) };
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

    /// Waits for either a file change, a timeout, or readability/hangup on `cancel_fd`.
    pub fn wait_with_cancel(
        &mut self,
        cancel_fd: libc::c_int,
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
                    fd: cancel_fd,
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: self.fd.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            let rc = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) };
            if rc < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return WaitOutcome::Timeout;
            }
            if fds[0].revents & (libc::POLLIN | POLL_CLOSED) != 0 {
                return WaitOutcome::Cancelled;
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

    /// Waits for a file change or timeout without an auxiliary fd.
    #[allow(dead_code)]
    pub fn wait_only(&mut self, fallback_timeout_ms: libc::c_int) -> WaitOutcome {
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
            let mut fds = [libc::pollfd {
                fd: self.fd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            }];
            let rc = unsafe { libc::poll(fds.as_mut_ptr(), 1, timeout) };
            if rc < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return WaitOutcome::Timeout;
            }
            if rc == 0 {
                return WaitOutcome::Timeout;
            }
            if fds[0].revents & (libc::POLLIN | POLL_CLOSED) != 0 {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn poll_stdout_detects_pipe_hangup() {
        let mut fds = [0 as libc::c_int; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        let (read_fd, write_fd) = (fds[0], fds[1]);
        unsafe {
            libc::close(read_fd);
        }
        assert!(poll_stdout(write_fd, 200));
        unsafe {
            libc::close(write_fd);
        }
    }

    #[test]
    fn watcher_tracks_missing_dir_atomic_rename_and_symlink() {
        let base = std::env::temp_dir().join(format!("depot-core-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();

        let state_dir = base.join("state/lamproom");
        let target = state_dir.join("theme.json");
        let mut watch = Watcher::new(target.clone()).unwrap();

        let mut fds = [0 as libc::c_int; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        let (rfd, wfd) = (fds[0], fds[1]);

        std::fs::create_dir_all(&state_dir).unwrap();
        match watch.wait(wfd, 500) {
            WaitOutcome::Changed { rebuild: true } => watch.rebuild(),
            _ => panic!("expected Changed(rebuild=true) after creating parent dir"),
        }

        let tmp = state_dir.join(".theme.json.tmp");
        std::fs::write(&tmp, r#"{"theme":"gruvbox"}"#).unwrap();
        std::fs::rename(&tmp, &target).unwrap();
        match watch.wait(wfd, 500) {
            WaitOutcome::Changed { rebuild } => {
                if rebuild {
                    watch.rebuild();
                }
            }
            _ => panic!("expected Changed after atomic rename"),
        }

        std::fs::remove_dir_all(&state_dir).unwrap();
        match watch.wait(wfd, 500) {
            WaitOutcome::Changed { rebuild: true } => watch.rebuild(),
            _ => panic!("expected Changed(rebuild=true) after removing parent dir"),
        }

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
            WaitOutcome::Changed { .. } => {}
            _ => panic!("expected Changed after atomic rename of symlink target"),
        }

        unsafe {
            libc::close(rfd);
            libc::close(wfd);
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn wait_with_cancel_wakes_when_pipe_written() {
        let mut fds = [0 as libc::c_int; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        let (rfd, wfd) = (fds[0], fds[1]);
        let target =
            std::env::temp_dir().join(format!("depot-watch-cancel-{}", std::process::id()));
        let mut watch = Watcher::new(target).unwrap();
        unsafe {
            libc::write(wfd, b"x".as_ptr().cast(), 1);
        }
        assert!(matches!(
            watch.wait_with_cancel(rfd, 500),
            WaitOutcome::Cancelled
        ));
        unsafe {
            libc::close(rfd);
            libc::close(wfd);
        }
    }
}

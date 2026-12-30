//! Small shared helpers for `lamproom-session` (timeouts, socket polling,
//! timestamps, and systemd helpers).

use std::io::Read;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn now_epoch_s() -> u64 {
    now_epoch_ms() / 1000
}

pub fn make_session_id() -> String {
    format!("{}-{}", now_epoch_s(), std::process::id())
}

pub fn xdg_runtime_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

pub fn wait_for_socket(path: &Path, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if UnixStream::connect(path).is_ok() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Runs a command with a timeout and returns `(exit_code, stdout, stderr)`.
pub fn run_cmd_timeout_split(
    prog: &str,
    args: &[&str],
    timeout: Duration,
) -> Result<(i32, String, String), String> {
    let mut child = Command::new(prog)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to spawn {prog}: {e}"))?;

    let (tx, rx) = std::sync::mpsc::channel();
    let mut expected = 0usize;
    if let Some(mut out) = child.stdout.take() {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = out.read_to_end(&mut buf);
            let _ = tx.send((false, String::from_utf8_lossy(&buf).into_owned()));
        });
        expected += 1;
    }
    if let Some(mut err) = child.stderr.take() {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = err.read_to_end(&mut buf);
            let _ = tx.send((true, String::from_utf8_lossy(&buf).into_owned()));
        });
        expected += 1;
    } else {
        drop(tx);
    }

    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut stdout = String::new();
                let mut stderr = String::new();
                for _ in 0..expected {
                    let wait = deadline
                        .saturating_duration_since(Instant::now())
                        .max(Duration::from_millis(50));
                    match rx.recv_timeout(wait) {
                        Ok((false, s)) => stdout = s,
                        Ok((true, s)) => stderr = s,
                        Err(_) => break,
                    }
                }
                return Ok((status.code().unwrap_or(1), stdout, stderr));
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("{prog} timed out after {} ms", timeout.as_millis()));
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => return Err(format!("wait error for {prog}: {e}")),
        }
    }
}

pub fn run_cmd_timeout(
    prog: &str,
    args: &[&str],
    timeout: Duration,
) -> Result<(i32, String), String> {
    let (code, stdout, stderr) = run_cmd_timeout_split(prog, args, timeout)?;
    let combined = if stderr.trim().is_empty() {
        stdout
    } else if stdout.trim().is_empty() {
        stderr
    } else {
        format!("{stdout}\n{stderr}")
    };
    Ok((code, combined))
}

pub fn systemctl_user(args: &[&str]) -> std::io::Result<std::process::ExitStatus> {
    Command::new("systemctl")
        .arg("--user")
        .args(args)
        .stdin(Stdio::null())
        .status()
}

pub fn systemctl_user_quiet(args: &[&str]) -> bool {
    Command::new("systemctl")
        .arg("--user")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Checks whether a systemd user unit reports `ActiveState=active`.
pub fn unit_is_active(unit: &str) -> bool {
    systemctl_user_quiet(&["is-active", "--quiet", unit])
}

/// Checks whether a systemd user unit is enabled or statically available.
pub fn unit_is_enabled(unit: &str) -> bool {
    let units = depot_core::proc::query_user_units(&[unit]);
    units.get(unit).is_some_and(|s| s.is_enabled())
}

/// Ensures `gantry` visibility matches `want_visible` (idempotent around `gantry toggle`).
pub fn set_gantry_visible(want_visible: bool) -> Result<(), String> {
    if depot_core::proc::find_in_path("gantry").is_none() {
        return Ok(());
    }
    let Ok((0, out)) = run_cmd_timeout("gantry", &["status", "--json"], Duration::from_secs(2))
    else {
        return Ok(());
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&out) else {
        return Ok(());
    };
    if let Some(cur) = val.get("visible").and_then(|v| v.as_bool())
        && cur != want_visible
    {
        let _ = Command::new("gantry")
            .arg("toggle")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    Ok(())
}

/// Reads whether Logbook currently has a live meeting or screen recording.
pub fn logbook_active_recording() -> Option<String> {
    logbook_recording().ok().flatten()
}

/// Why a running Logbook daemon must not be stopped now, if it must not. A
/// status that cannot be read counts as a recording: right after an upgrade
/// the new command may not understand the old daemon.
pub fn logbook_hold() -> Option<String> {
    logbook_recording().unwrap_or_else(|e| {
        Some(format!(
            "cannot tell whether Logbook is recording ({e}); restart logbook.service yourself once it is idle"
        ))
    })
}

fn logbook_recording() -> Result<Option<String>, String> {
    if depot_core::proc::find_in_path("logbook").is_none() {
        return Ok(None);
    }
    let (code, out, err) =
        run_cmd_timeout_split("logbook", &["status", "--json"], Duration::from_secs(2))?;
    if code != 0 {
        let detail = depot_core::text::clean(&err, 80);
        return Err(format!("status exited {code}: {detail}"));
    }
    parse_logbook_recording(&out)
}

fn parse_logbook_recording(raw: &str) -> Result<Option<String>, String> {
    let v: serde_json::Value =
        serde_json::from_str(raw).map_err(|e| format!("invalid logbook status JSON: {e}"))?;
    let meeting = v.get("meeting").is_some_and(|x| !x.is_null());
    let screen = v.get("screen").is_some_and(|x| !x.is_null());
    let saving = v
        .get("saving")
        .and_then(|x| x.as_array())
        .is_some_and(|a| !a.is_empty());
    Ok(match (meeting, screen, saving) {
        (true, true, _) => Some("meeting and screen recording in progress".into()),
        (true, false, _) => Some("meeting recording in progress".into()),
        (false, true, _) => Some("screen recording in progress".into()),
        (false, false, true) => Some("recording is still saving".into()),
        _ => None,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CouplerFlushCheck {
    NotInstalled,
    Ok { count: usize, labels: Vec<String> },
    Indeterminate(String),
}

/// Parses Coupler `status --json` stdout for flushing removable drives and
/// returns `(count, sanitized_labels)`, or `Err` if JSON is malformed.
pub fn parse_coupler_flushing_drives(raw: &str) -> Result<(usize, Vec<String>), String> {
    let v = serde_json::from_str::<serde_json::Value>(raw)
        .map_err(|e| format!("invalid coupler status JSON: {e}"))?;
    let count =
        v.get("flushing_drives")
            .and_then(|x| x.as_u64())
            .ok_or_else(|| "missing integer flushing_drives field".to_owned())? as usize;
    let mut labels = Vec::new();
    if let Some(arr) = v.get("drives").and_then(|x| x.as_array()) {
        for d in arr {
            let state = d.get("state").and_then(|s| s.as_str()).unwrap_or_default();
            if state.eq_ignore_ascii_case("flushing") {
                let raw_lbl = d
                    .get("label")
                    .or_else(|| d.get("name"))
                    .or_else(|| d.get("id"))
                    .and_then(|s| s.as_str())
                    .unwrap_or_default();
                let cleaned = depot_core::text::clean(raw_lbl, 48);
                if !cleaned.is_empty() {
                    labels.push(cleaned);
                }
            }
        }
    }
    Ok((count, labels))
}

/// Queries whether Coupler is currently flushing writes to any removable drive,
/// parsing stdout only so stderr warnings never break JSON parsing.
pub fn coupler_flushing_drives() -> CouplerFlushCheck {
    if depot_core::proc::find_in_path("coupler").is_none() {
        return CouplerFlushCheck::NotInstalled;
    }
    match run_cmd_timeout_split("coupler", &["status", "--json"], Duration::from_secs(2)) {
        Ok((0, stdout, _stderr)) => match parse_coupler_flushing_drives(&stdout) {
            Ok((count, labels)) => CouplerFlushCheck::Ok { count, labels },
            Err(e) => CouplerFlushCheck::Indeterminate(e),
        },
        Ok((rc, _stdout, stderr)) => {
            let detail = depot_core::text::clean(&stderr, 80);
            if detail.is_empty() {
                CouplerFlushCheck::Indeterminate(format!("coupler status exited {rc}"))
            } else {
                CouplerFlushCheck::Indeterminate(format!("coupler status exited {rc}: {detail}"))
            }
        }
        Err(e) => CouplerFlushCheck::Indeterminate(e),
    }
}

/// Removes `.sock` files nobody answers in `$XDG_RUNTIME_DIR/bar-anchor/drawers/`.
pub fn sweep_stale_drawer_sockets() -> usize {
    depot_core::proc::drawer_socket_dir().map_or(0, |dir| sweep_sockets_in(&dir))
}

fn sweep_sockets_in(dir: &Path) -> usize {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut removed = 0usize;
    for entry in rd.flatten() {
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("sock")
            || depot_core::proc::socket_alive(&path)
        {
            continue;
        }
        // A drawer holds `<name>.lock` for as long as it lives, also while it
        // is about to listen. Taking it first keeps a starting drawer's socket.
        let Ok(lock) = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path.with_extension("lock"))
        else {
            continue;
        };
        if lock.try_lock().is_ok()
            && !depot_core::proc::socket_alive(&path)
            && std::fs::remove_file(&path).is_ok()
        {
            removed += 1;
        }
    }
    removed
}

/// Removes `bar-click.json` under `$XDG_RUNTIME_DIR/bar-anchor/` during teardown.
pub fn remove_bar_click_file() {
    if let Some(rt) = xdg_runtime_dir() {
        let _ = std::fs::remove_file(rt.join("bar-anchor").join("bar-click.json"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    #[test]
    fn a_status_logbook_cannot_give_is_never_read_as_idle() {
        assert_eq!(parse_logbook_recording(r#"{"meeting":null}"#), Ok(None));
        assert!(parse_logbook_recording(r#"{"meeting":{}}"#).is_ok_and(|r| r.is_some()));
        assert!(parse_logbook_recording("old daemon").is_err());
    }

    #[test]
    fn the_sweep_spares_a_drawer_that_is_starting() {
        let dir = std::env::temp_dir().join(format!("depot-sweep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sock = |name: &str| dir.join(format!("{name}.sock"));
        // Dropping a listener leaves a socket that nobody answers.
        drop(UnixListener::bind(sock("gone")).unwrap());
        drop(UnixListener::bind(sock("starting")).unwrap());
        let _live = UnixListener::bind(sock("live")).unwrap();
        let held = std::fs::File::create(dir.join("starting.lock")).unwrap();
        held.lock().unwrap();

        assert_eq!(sweep_sockets_in(&dir), 1);
        assert!(!sock("gone").exists());
        assert!(sock("starting").exists());
        assert!(sock("live").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

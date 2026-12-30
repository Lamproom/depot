//! Guarded, ordered teardown for logout, reboot, poweroff, and suspend.

use crate::env;
use crate::recovery;
use crate::util;
use anyhow::{Context, Result, bail};
use bar_anchor::wm;
use depot_core::session::{self, GuardBlocker, PreflightReport, SessionConfig};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopAction {
    Logout,
    Reboot,
    Poweroff,
    Suspend,
}

impl StopAction {
    pub fn parse(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "logout" | "exit" => Ok(Self::Logout),
            "reboot" | "restart" => Ok(Self::Reboot),
            "poweroff" | "shutdown" => Ok(Self::Poweroff),
            "suspend" | "sleep" => Ok(Self::Suspend),
            other => bail!("unknown action '{other}' (expected logout, reboot, poweroff, suspend)"),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Logout => "logout",
            Self::Reboot => "reboot",
            Self::Poweroff => "poweroff",
            Self::Suspend => "suspend",
        }
    }

    fn terminates_user_infra(self) -> bool {
        matches!(self, Self::Reboot | Self::Poweroff)
    }
}

pub fn preflight_cli(args: &[String]) -> Result<i32> {
    let mut action = StopAction::Logout;
    let mut as_json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--action" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    action = StopAction::parse(v)?;
                } else {
                    bail!("--action requires a value");
                }
            }
            "--json" => as_json = true,
            "-h" | "--help" => {
                println!(
                    "usage: lamproom-session preflight [--action logout|reboot|poweroff|suspend] [--json]"
                );
                return Ok(0);
            }
            other => bail!("unknown flag '{other}' for preflight"),
        }
        i += 1;
    }

    let report = collect_preflight(action);
    if as_json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!("action: {} (ok={})", report.action, report.ok);
        for b in &report.blockers {
            println!("  blocker  {:<12} {}", b.source, b.message);
        }
        for w in &report.warnings {
            println!("  warning  {:<12} {}", w.source, w.message);
        }
    }
    Ok(if report.ok { 0 } else { 2 })
}

pub fn stop_cli(args: &[String]) -> Result<i32> {
    let mut action = StopAction::Logout;
    let mut flush = false;
    let mut force = false;
    let mut dry_run = false;
    let mut detached = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--action" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    action = StopAction::parse(v)?;
                } else {
                    bail!("--action requires a value");
                }
            }
            "--flush" => flush = true,
            "--force" => force = true,
            "--dry-run" => dry_run = true,
            "--detached" => detached = true,
            "-h" | "--help" => {
                println!(
                    "usage: lamproom-session stop [--action logout|reboot|poweroff|suspend] [--flush] [--force] [--dry-run]"
                );
                return Ok(0);
            }
            other => bail!("unknown flag '{other}' for stop"),
        }
        i += 1;
    }

    let cfg = SessionConfig::load();
    let report = collect_preflight(action);

    if dry_run {
        println!("dry-run stop ({}):", action.as_str());
        for b in &report.blockers {
            println!("  blocker: {} - {}", b.source, b.message);
        }
        for w in &report.warnings {
            println!("  warning: {} - {}", w.source, w.message);
        }
        if action == StopAction::Suspend {
            println!("  would run: systemctl suspend");
        } else {
            println!(
                "  would close open compositor windows (grace {}s)",
                cfg.security.grace_close_secs
            );
            if flush || force {
                println!(
                    "  would flush active logbook recording (up to {}s)",
                    cfg.security.logbook_flush_secs
                );
            }
            if cfg.security.revoke_grants_on_logout {
                println!("  would run: broker revoke --all");
            }
            if action.terminates_user_infra() {
                println!("  would run: systemctl {}", action.as_str());
            } else {
                println!("  would stop lamproom-apps.target and lamproom-shell.target");
                println!("  would exit compositor and start lamproom-shutdown.target");
                println!(
                    "  would sweep stale drawer sockets, clear profile-skip markers, and unset session env"
                );
            }
        }
        return Ok(0);
    }

    // Check blockers unless --force (or --flush when only a Logbook recording blocks).
    let unresolved: Vec<&GuardBlocker> = report
        .blockers
        .iter()
        .filter(|b| !(force || (flush && b.resolvable_with_flush)))
        .collect();
    if !unresolved.is_empty() {
        let mut lines = Vec::with_capacity(unresolved.len());
        for b in unresolved {
            let line = format!("blocked ({}): {}", b.source, b.message);
            eprintln!("{line}");
            lines.push(line);
        }
        let body = lines.join("\n");
        notify_desktop(&body);
        return Ok(2);
    }

    if action == StopAction::Suspend {
        let status = Command::new("systemctl").arg("suspend").status()?;
        return Ok(status.code().unwrap_or(1));
    }

    // Re-exec into an independent transient systemd unit outside session targets
    // so closing our terminal or stopping gantry.service never kills teardown.
    if !detached && depot_core::proc::find_in_path("systemd-run").is_some() {
        let exe = std::env::current_exe().context("cannot determine lamproom-session path")?;
        let unit = format!("lamproom-stop-{}", std::process::id());
        let mut cmd = Command::new("systemd-run");
        cmd.args([
            "--user",
            "--collect",
            "--slice=background.slice",
            "--service-type=exec",
            "--no-block",
        ]);
        cmd.arg(format!("--unit={unit}"));
        cmd.arg("--");
        cmd.arg(exe);
        cmd.args(["stop", "--detached", "--action", action.as_str()]);
        if flush {
            cmd.arg("--flush");
        }
        if force {
            cmd.arg("--force");
        }
        let status = cmd
            .stdin(Stdio::null())
            .status()
            .context("failed to detach lamproom-session stop via systemd-run")?;
        if !status.success() {
            bail!("systemd-run failed with {status}");
        }
        return Ok(0);
    }

    unsafe {
        libc::signal(libc::SIGHUP, libc::SIG_IGN);
    }

    // 1. Gracefully close GUI windows so browsers/editors persist state cleanly.
    close_windows_gracefully(Duration::from_secs(cfg.security.grace_close_secs));

    // 2. Flush active Logbook recording if requested/forced.
    if (flush || force) && util::logbook_active_recording().is_some() {
        let _ = util::run_cmd_timeout("logbook", &["stop"], Duration::from_secs(5));
        let deadline = Instant::now() + Duration::from_secs(cfg.security.logbook_flush_secs);
        while Instant::now() < deadline && util::logbook_active_recording().is_some() {
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    // 3. Revoke active Signal Box grants before tearing down the session.
    revoke_grants_if_configured(&cfg);

    // 4. For reboot/poweroff, invoke systemctl BEFORE exiting the compositor so
    // the logind session remains active for polkit (allow_active=yes).
    if action == StopAction::Reboot || action == StopAction::Poweroff {
        let verb = action.as_str();
        match Command::new("systemctl").arg(verb).output() {
            Ok(out) if out.status.success() => return Ok(0),
            Ok(out) => {
                let stderr = String::from_utf8_lossy(&out.stderr);
                let detail = stderr.trim();
                let msg = if detail.is_empty() {
                    format!("systemctl {verb} exited with {}", out.status)
                } else {
                    format!("systemctl {verb} failed: {detail}")
                };
                eprintln!("lamproom-session: error: {msg}");
                notify_desktop(&msg);
                return Ok(out.status.code().unwrap_or(1));
            }
            Err(e) => {
                let msg = format!("failed to run systemctl {verb}: {e}");
                eprintln!("lamproom-session: error: {msg}");
                notify_desktop(&msg);
                return Ok(1);
            }
        }
    }

    // 5. Logout: stop session-scoped apps and shell daemons.
    let _ = util::systemctl_user_quiet(&["stop", "lamproom-apps.target"]);
    let _ = util::systemctl_user_quiet(&["stop", "lamproom-shell.target"]);

    // 6. Ask compositor to exit cleanly, falling back to stopping the compositor unit.
    if wm::exit_session().is_err() {
        let _ = util::systemctl_user_quiet(&["stop", "lamproom-compositor@*.service"]);
    }

    // 7. Trigger shutdown target, clean stale runtime files, unset session env.
    let _ = util::systemctl_user_quiet(&[
        "start",
        "--job-mode=replace-irreversibly",
        "lamproom-shutdown.target",
    ]);
    util::sweep_stale_drawer_sockets();
    util::remove_bar_click_file();
    clear_profile_skip_markers();
    env::unset_session_env();
    Ok(0)
}

/// Revokes all active Signal Box (`credential-broker`) grants when configured.
/// Logs failures rather than discarding them silently.
pub fn revoke_grants_if_configured(cfg: &SessionConfig) {
    if !cfg.security.revoke_grants_on_logout {
        return;
    }
    if depot_core::proc::find_in_path("broker").is_none() {
        return;
    }
    match util::run_cmd_timeout("broker", &["revoke", "--all"], Duration::from_secs(3)) {
        Ok((0, _)) => {}
        Ok((rc, out)) => {
            eprintln!(
                "lamproom-session: warning: broker revoke --all exited {rc}: {}",
                out.trim()
            );
        }
        Err(e) => {
            eprintln!("lamproom-session: warning: failed to revoke Signal Box grants: {e}");
        }
    }
}

/// Clears per-profile systemd skip marker files so fallback sessions see every enabled unit.
pub fn clear_profile_skip_markers() {
    if let Some(dir) = session::profile_skip_dir() {
        let _ = std::fs::remove_dir_all(dir);
    }
}

pub fn collect_preflight(action: StopAction) -> PreflightReport {
    let mut blockers = Vec::new();
    let mut warnings = Vec::new();

    // Switchyard jobs: only running/building jobs block reboot/poweroff; queued jobs warn.
    let (running_jobs, queued_jobs) = query_switchyard_jobs().unwrap_or_else(|| {
        warnings.push(GuardBlocker {
            source: "switchyard".into(),
            message: "Switchyard did not say what it runs: a build may be going".into(),
            resolvable_with_flush: false,
        });
        Default::default()
    });
    if !running_jobs.is_empty() {
        let summary = if running_jobs.len() == 1 {
            format!("{} is running", running_jobs[0])
        } else {
            format!(
                "{} and {} more Switchyard jobs are running",
                running_jobs[0],
                running_jobs.len() - 1
            )
        };
        let item = GuardBlocker {
            source: "switchyard".into(),
            message: if action.terminates_user_infra() {
                format!("{summary} (will be killed by {})", action.as_str())
            } else {
                format!("{summary} (task units survive logout via KillMode=process)")
            },
            resolvable_with_flush: false,
        };
        if action.terminates_user_infra() {
            blockers.push(item);
        } else {
            warnings.push(item);
        }
    }
    if !queued_jobs.is_empty() {
        warnings.push(GuardBlocker {
            source: "switchyard".into(),
            message: format!("{} queued Switchyard job(s)", queued_jobs.len()),
            resolvable_with_flush: false,
        });
    }

    // Logbook live recordings.
    if let Some(rec) = util::logbook_active_recording() {
        blockers.push(GuardBlocker {
            source: "logbook".into(),
            message: format!("{rec} (pass --flush to stop and save)"),
            resolvable_with_flush: true,
        });
    }

    // Roundhouse active package upgrade blocks logout, reboot, AND poweroff
    // because closing the update terminal SIGHUPs pacman mid-transaction.
    if action != StopAction::Suspend && roundhouse_update_active() {
        blockers.push(GuardBlocker {
            source: "roundhouse".into(),
            message: "package update transaction (`rh updates run`) is in progress".into(),
            resolvable_with_flush: false,
        });
    }

    // Coupler flushing removable drives blocks logout, reboot, poweroff, AND suspend
    // so dirty pages finish syncing before hardware power loss or unmount.
    match util::coupler_flushing_drives() {
        util::CouplerFlushCheck::NotInstalled => {}
        util::CouplerFlushCheck::Ok { count, labels } if count > 0 => {
            let detail = if !labels.is_empty() {
                format!(
                    "{count} removable drive(s) still flushing writes ({})",
                    labels.join(", ")
                )
            } else {
                format!("{count} removable drive(s) still flushing writes")
            };
            blockers.push(GuardBlocker {
                source: "coupler".into(),
                message: detail,
                resolvable_with_flush: false,
            });
        }
        util::CouplerFlushCheck::Ok { .. } => {}
        util::CouplerFlushCheck::Indeterminate(reason) => {
            warnings.push(GuardBlocker {
                source: "coupler".into(),
                message: format!("could not verify removable drive flush state ({reason})"),
                resolvable_with_flush: false,
            });
        }
    }

    // Signal Box active grants.
    if let Some(n) = count_broker_active_grants()
        && n > 0
    {
        warnings.push(GuardBlocker {
            source: "broker".into(),
            message: format!("{n} active grant(s) will be revoked on {}", action.as_str()),
            resolvable_with_flush: false,
        });
    }

    let ok = blockers.is_empty();
    PreflightReport {
        action: action.as_str().into(),
        ok,
        blockers,
        warnings,
    }
}

/// What Switchyard runs and what it has queued; None when it is installed and
/// does not say, which is not the same as nothing.
fn query_switchyard_jobs() -> Option<(Vec<String>, Vec<String>)> {
    if depot_core::proc::find_in_path("yard").is_none() {
        return Some((Vec::new(), Vec::new()));
    }
    let Ok((0, out)) = util::run_cmd_timeout("yard", &["ls", "--json"], Duration::from_secs(2))
    else {
        return None;
    };
    let val = serde_json::from_str::<serde_json::Value>(&out).ok()?;
    let arr = val.as_array()?;
    let mut running = Vec::new();
    let mut queued = Vec::new();
    for t in arr {
        let name = t
            .get("label")
            .or_else(|| t.get("id"))
            .and_then(|s| s.as_str())
            .map(str::to_owned);
        let Some(name) = name else { continue };
        match t.get("phase").and_then(|p| p.as_str()) {
            Some("building" | "running") => running.push(name),
            Some("queued" | "waiting") => queued.push(name),
            _ => {}
        }
    }
    Some((running, queued))
}

fn notify_desktop(body: &str) {
    if !recovery::is_tty() && depot_core::proc::find_in_path("notify-send").is_some() {
        let _ = Command::new("notify-send")
            .args(["Lamproom session", body])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

fn roundhouse_update_active() -> bool {
    let state = std::env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")));
    if let Some(path) = state.map(|s| s.join("roundhouse/update-run.json"))
        && let Ok(raw) = std::fs::read_to_string(path)
    {
        return update_run_json_live(&raw, Path::new("/proc"));
    }
    false
}

/// Checks whether a Roundhouse `update-run.json` describes a live process,
/// matching `rh`'s own `live()` check (state + pid + `/proc/<pid>/stat` starttime).
pub fn update_run_json_live(raw: &str, proc_root: &Path) -> bool {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(raw) else {
        return false;
    };
    let live_state = matches!(
        v.get("state").and_then(|s| s.as_str()),
        Some("queued" | "running" | "waiting")
    );
    if !live_state {
        return false;
    }
    let pid = v.get("pid").and_then(|p| p.as_u64()).unwrap_or(0);
    if pid == 0 {
        return false;
    }
    let pid_start = v.get("pid_start").and_then(|p| p.as_u64()).unwrap_or(0);
    let stat_path = proc_root.join(pid.to_string()).join("stat");
    let Ok(stat) = std::fs::read_to_string(stat_path) else {
        return false;
    };
    let Some(actual_start) = parse_proc_stat_starttime(&stat) else {
        return false;
    };
    pid_start == 0 || actual_start == pid_start
}

/// Parses field 22 (`starttime`) from `/proc/<pid>/stat` (the 20th field after `)`).
pub fn parse_proc_stat_starttime(stat: &str) -> Option<u64> {
    let (_, after) = stat.rsplit_once(')')?;
    // Field 3 is the first whitespace token after `)`; field 22 is index 19 (0-based).
    after.split_whitespace().nth(19)?.parse::<u64>().ok()
}

fn count_broker_active_grants() -> Option<usize> {
    depot_core::proc::find_in_path("broker")?;
    let (0, out) =
        util::run_cmd_timeout("broker", &["ls", "--json"], Duration::from_secs(2)).ok()?
    else {
        return None;
    };
    let arr = serde_json::from_str::<serde_json::Value>(&out).ok()?;
    let count = arr
        .as_array()?
        .iter()
        .filter(|e| e.get("granted").and_then(|g| g.as_bool()) == Some(true))
        .count();
    Some(count)
}

fn close_windows_gracefully(grace: Duration) {
    let Ok(wins) = wm::windows() else {
        return;
    };
    for w in wins {
        if w.mapped && !w.id.is_empty() {
            let _ = wm::close(&wm::WindowTarget::Id(w.id));
        }
    }
    let deadline = Instant::now() + grace;
    while Instant::now() < deadline {
        match wm::windows() {
            Ok(list) if list.iter().all(|w| !w.mapped) => break,
            Ok(_) => std::thread::sleep(Duration::from_millis(150)),
            Err(_) => break,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_proc_stat_starttime_and_validates_live_update_run() {
        // Fake comm with spaces and parentheses, followed by fields 3..22.
        let stat = "42 (rh (upd)) S 1 42 42 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 987654 100\n";
        assert_eq!(parse_proc_stat_starttime(stat), Some(987654));

        let dir = std::env::temp_dir().join(format!("depot-upd-live-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("42")).unwrap();
        std::fs::write(dir.join("42/stat"), stat).unwrap();

        let live = r#"{"state":"running","pid":42,"pid_start":987654}"#;
        let queued = r#"{"state":"queued","pid":42,"pid_start":987654}"#;
        let stale_pid = r#"{"state":"running","pid":999,"pid_start":987654}"#;
        let reused_pid = r#"{"state":"running","pid":42,"pid_start":111111}"#;
        // Regression: after an update finishes or fails, `rh` stays alive at
        // "Press Enter to close this window" with a live PID and non-active state.
        let done = r#"{"state":"finished","pid":42,"pid_start":987654}"#;
        let failed = r#"{"state":"failed","pid":42,"pid_start":987654}"#;

        assert!(update_run_json_live(live, &dir));
        assert!(update_run_json_live(queued, &dir));
        assert!(!update_run_json_live(stale_pid, &dir));
        assert!(!update_run_json_live(reused_pid, &dir));
        assert!(!update_run_json_live(done, &dir));
        assert!(!update_run_json_live(failed, &dir));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_coupler_flushing_drives_safely() {
        let none = r#"{"flushing_drives":0,"drives":[]}"#;
        assert_eq!(util::parse_coupler_flushing_drives(none), Ok((0, vec![])));

        let one = r#"{"flushing_drives":1,"drives":[{"state":"flushing","label":"SD\nCARD"},{"state":"mounted","label":"USB"}]}"#;
        assert_eq!(
            util::parse_coupler_flushing_drives(one),
            Ok((1, vec!["SD CARD".to_owned()]))
        );

        let two_no_labels = r#"{"flushing_drives":2,"drives":[]}"#;
        assert_eq!(
            util::parse_coupler_flushing_drives(two_no_labels),
            Ok((2, vec![]))
        );

        assert!(util::parse_coupler_flushing_drives("not json").is_err());
        assert!(util::parse_coupler_flushing_drives(r#"{"drives":[]}"#).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn split_cmd_keeps_stderr_out_of_json_and_reports_timeout() {
        let (code, stdout, stderr) = util::run_cmd_timeout_split(
            "sh",
            &[
                "-c",
                r#"printf 'warning on stderr\n' >&2; printf '{"flushing_drives":1,"drives":[{"state":"flushing","label":"SD CARD"}]}'"#,
            ],
            Duration::from_secs(2),
        )
        .unwrap();
        assert_eq!(code, 0);
        assert!(stderr.contains("warning on stderr"));
        assert_eq!(
            util::parse_coupler_flushing_drives(&stdout),
            Ok((1, vec!["SD CARD".to_owned()]))
        );

        let timeout_err =
            util::run_cmd_timeout_split("sh", &["-c", "sleep 2"], Duration::from_millis(80))
                .unwrap_err();
        assert!(timeout_err.contains("timed out"));
    }
}

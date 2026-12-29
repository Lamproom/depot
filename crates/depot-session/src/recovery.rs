//! Crash recording, partial teardown, and interactive TTY recovery screen.

use crate::compositor::CompositorKind;
use crate::env;
use crate::teardown;
use crate::util;
use anyhow::Result;
use depot_core::session::{self, CrashRecord, SessionConfig};
use std::io::{self, Write};
use std::process::Command;
use std::time::Duration;

pub enum RecoveryChoice {
    Retry,
    Safe,
    Quit,
}

pub fn is_tty() -> bool {
    unsafe { libc::isatty(libc::STDIN_FILENO) == 1 }
}

pub struct CrashInfo<'a> {
    pub kind: CompositorKind,
    pub profile: &'a str,
    pub exit_code: Option<i32>,
    pub result: &'a str,
    pub summary: &'a str,
    pub validation_err: Option<&'a str>,
    pub compositor_started: bool,
}

/// Logs the crash, captures compositor journal tail + config validation output,
/// and stops graphical targets while keeping headless user daemons running.
pub fn record_and_cleanup(cfg: &SessionConfig, info: &CrashInfo<'_>) {
    let now_s = util::now_epoch_s();
    if let Some(path) = session::crashes_path() {
        let mut records = session::prune_crashes(now_s, session::read_crashes(&path));
        records.push(CrashRecord {
            timestamp_epoch_s: now_s,
            compositor: info.kind.as_str().into(),
            profile: info.profile.into(),
            exit_code: info.exit_code,
            result: info.result.into(),
            summary: info.summary.into(),
        });
        let _ = session::write_crashes(&path, &records);
    }

    let unit = info.kind.unit_name();
    let journal = util::run_cmd_timeout(
        "journalctl",
        &["--user", "-u", &unit, "-n", "40", "--no-pager"],
        Duration::from_secs(3),
    )
    .map(|(_, out)| out)
    .unwrap_or_default();

    if let Some(log_path) = session::last_crash_log_path() {
        let mut body = String::new();
        body.push_str(&format!(
            "=== lamproom-session crash report ===\ntimestamp: {now_s}\ncompositor: {}\nprofile: {}\nresult: {}\nexit_code: {:?}\nsummary: {}\n",
            info.kind.as_str(),
            info.profile,
            info.result,
            info.exit_code,
            info.summary
        ));
        if let Some(val) = info.validation_err {
            body.push_str(&format!("\n--- config validation ---\n{val}\n"));
        }
        if !journal.trim().is_empty() {
            body.push_str(&format!("\n--- journal ({unit}) ---\n{journal}\n"));
        }
        let _ = session::write_atomic(&log_path, body.as_bytes());
    }

    if !info.compositor_started {
        teardown::clear_profile_skip_markers();
        return;
    }

    // Revoke active grants and stop graphical targets only; keep default.target alive.
    teardown::revoke_grants_if_configured(cfg);
    let _ = util::systemctl_user_quiet(&["stop", "lamproom-apps.target"]);
    let _ = util::systemctl_user_quiet(&["stop", "lamproom-shell.target"]);
    let _ = util::systemctl_user_quiet(&[
        "start",
        "--job-mode=replace-irreversibly",
        "lamproom-shutdown.target",
    ]);
    util::sweep_stale_drawer_sockets();
    util::remove_bar_click_file();
    teardown::clear_profile_skip_markers();
    env::unset_session_env();
}

pub fn prompt_after_crash(
    kind: CompositorKind,
    profile: &str,
    summary: &str,
    validation_err: Option<&str>,
) -> Result<RecoveryChoice> {
    let unit = kind.unit_name();
    loop {
        println!();
        println!("============================================================");
        println!(
            "  lamproom-session recovery ({}, profile={profile})",
            kind.as_str()
        );
        println!("============================================================");
        println!("  {summary}");
        if let Some(err) = validation_err {
            println!("\nConfig validation error:\n{err}");
        }
        if let Ok((_, tail)) = util::run_cmd_timeout(
            "journalctl",
            &["--user", "-u", &unit, "-n", "15", "--no-pager"],
            Duration::from_secs(2),
        ) && !tail.trim().is_empty()
        {
            println!("\nLast journal lines ({unit}):\n{}", tail.trim());
        }
        if let Some(log_path) = session::last_crash_log_path() {
            println!("\nFull report: {}", log_path.display());
        }
        println!();
        println!("  [r] Retry '{profile}' session");
        println!("  [s] Start 'safe' mode (minimal compositor + terminal)");
        println!("  [l] View full compositor journal");
        println!("  [d] Run `lamproom doctor --fast`");
        println!("  [q] Drop to shell prompt (prevents autologin loop)");
        print!("\nChoice [r/s/l/d/q]: ");
        io::stdout().flush()?;

        let mut line = String::new();
        if io::stdin().read_line(&mut line)? == 0 {
            return Ok(RecoveryChoice::Quit);
        }
        match line.trim().to_ascii_lowercase().as_str() {
            "r" => return Ok(RecoveryChoice::Retry),
            "s" => return Ok(RecoveryChoice::Safe),
            "l" => {
                let pager = std::env::var("PAGER").unwrap_or_else(|_| "less".into());
                let _ = Command::new("sh")
                    .args([
                        "-c",
                        &format!("journalctl --user -u '{unit}' -n 200 --no-pager | {pager}"),
                    ])
                    .status();
            }
            "d" => {
                let _ = Command::new("lamproom").args(["doctor", "--fast"]).status();
            }
            "q" | "" => return Ok(RecoveryChoice::Quit),
            _ => println!("Unknown choice."),
        }
    }
}

//! Unified `app.slice` transient scope launcher (`lamproom-session run`).

use anyhow::{Context, Result, bail};
use bar_anchor::wm;
use depot_core::session::{AppEntry, expand_value};
use std::collections::BTreeMap;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub fn sanitize_unit_id(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('-');
    if trimmed.is_empty() {
        "app".into()
    } else {
        trimmed.chars().take(48).collect()
    }
}

pub fn run_cli(args: &[String]) -> Result<i32> {
    let mut id: Option<String> = None;
    let mut cwd: Option<String> = None;
    let mut wait_window: Option<String> = None;
    let mut retries: u32 = 1;
    let mut timeout_secs: u64 = 15;
    let mut cmd_args: Vec<String> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--" => {
                cmd_args.extend_from_slice(&args[i + 1..]);
                break;
            }
            "--id" => {
                i += 1;
                id = args.get(i).cloned();
            }
            "--cwd" => {
                i += 1;
                cwd = args.get(i).cloned();
            }
            "--wait-window" => {
                i += 1;
                wait_window = args.get(i).cloned();
            }
            "--retries" => {
                i += 1;
                retries = args
                    .get(i)
                    .and_then(|s| s.parse().ok())
                    .context("--retries requires a positive integer")?;
            }
            "--timeout" => {
                i += 1;
                timeout_secs = args
                    .get(i)
                    .and_then(|s| s.parse().ok())
                    .context("--timeout requires a positive integer")?;
            }
            "-h" | "--help" => {
                println!(
                    "usage: lamproom-session run [--id <name>] [--cwd <dir>] [--wait-window <app-id>] [--retries <n>] [--timeout <secs>] -- <cmd> [args...]"
                );
                return Ok(0);
            }
            other => {
                bail!("unknown flag '{other}' for lamproom-session run (use `--` before command)")
            }
        }
        i += 1;
    }

    if cmd_args.is_empty() {
        bail!("run requires a command after `--`");
    }
    let derived_id = id.unwrap_or_else(|| {
        Path::new(&cmd_args[0])
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("app")
            .to_owned()
    });
    let entry = AppEntry {
        id: derived_id,
        cmd: cmd_args,
        cwd,
        env: BTreeMap::new(),
        delay_ms: None,
        wait_window: wait_window.map(|app_id| depot_core::session::WindowWait {
            app_id,
            retries: retries.max(1),
            timeout_secs: timeout_secs.max(1),
        }),
    };
    let env_map: BTreeMap<String, String> = std::env::vars().collect();
    launch_app_entry(&entry, &env_map)?;
    Ok(0)
}

/// Launches `entry` directly inside a transient `app.slice` systemd scope.
/// When `entry.wait_window` is set, retries spawning until a matching window
/// maps on the compositor.
pub fn launch_app_entry(entry: &AppEntry, env_map: &BTreeMap<String, String>) -> Result<()> {
    if entry.cmd.is_empty() {
        bail!("empty command for app '{}'", entry.id);
    }
    if let Some(delay) = entry.delay_ms
        && delay > 0
    {
        std::thread::sleep(Duration::from_millis(delay));
    }

    let expanded_cmd: Vec<String> = entry
        .cmd
        .iter()
        .map(|arg| expand_value(arg, env_map))
        .collect();
    let prog = &expanded_cmd[0];
    let prog_exists = if prog.contains('/') {
        Path::new(prog).is_file()
    } else {
        depot_core::proc::find_in_path(prog).is_some()
    };
    if !prog_exists {
        bail!("app '{}' executable not found: {prog}", entry.id);
    }
    let expanded_cwd = entry
        .cwd
        .as_deref()
        .map(|d| expand_value(d, env_map))
        .filter(|d| Path::new(d).is_dir());

    let unit_base = sanitize_unit_id(&entry.id);
    let attempts = entry
        .wait_window
        .as_ref()
        .map(|w| w.retries.max(1))
        .unwrap_or(1);
    let wait_timeout = entry
        .wait_window
        .as_ref()
        .map(|w| Duration::from_secs(w.timeout_secs.max(1)))
        .unwrap_or(Duration::ZERO);
    let before_win_ids: std::collections::HashSet<String> = if entry.wait_window.is_some() {
        wm::windows()
            .unwrap_or_default()
            .into_iter()
            .map(|w| w.id)
            .collect()
    } else {
        std::collections::HashSet::new()
    };

    for attempt in 1..=attempts {
        // Avoid stale nvim listen sockets on retry when command passes `--listen <path>`.
        if attempt > 1
            && let Some(pos) = expanded_cmd.iter().position(|a| a == "--listen")
            && let Some(sock) = expanded_cmd.get(pos + 1)
        {
            let _ = std::fs::remove_file(sock);
        }

        let unit = format!(
            "app-lamproom-{unit_base}-{}-{attempt}.scope",
            std::process::id()
        );
        let mut cmd = if depot_core::proc::find_in_path("systemd-run").is_some() {
            let mut c = Command::new("systemd-run");
            c.args([
                "--user",
                "--scope",
                "--quiet",
                "--collect",
                "--slice=app.slice",
            ]);
            c.arg(format!("--unit={unit}"));
            c.arg("--");
            c.args(&expanded_cmd);
            c
        } else {
            let mut c = Command::new(&expanded_cmd[0]);
            c.args(&expanded_cmd[1..]);
            c
        };

        if let Some(ref dir) = expanded_cwd {
            cmd.current_dir(dir);
        }
        for (k, v) in &entry.env {
            cmd.env(k, expand_value(v, env_map));
        }
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        let mut child = cmd
            .spawn()
            .with_context(|| format!("failed to launch app '{}'", entry.id))?;
        let Some(ref ww) = entry.wait_window else {
            // Catch immediate launch failures instead of blindly reporting ok.
            let check_until = Instant::now() + Duration::from_millis(200);
            while Instant::now() < check_until {
                if let Ok(Some(status)) = child.try_wait() {
                    if !status.success() {
                        bail!("app '{}' exited immediately with {status}", entry.id);
                    }
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            return Ok(());
        };

        let deadline = Instant::now() + wait_timeout;
        let mut mapped = false;
        while Instant::now() < deadline {
            if let Ok(Some(_)) = child.try_wait() {
                break;
            }
            if let Ok(wins) = wm::windows()
                && wins.iter().any(|w| {
                    !before_win_ids.contains(&w.id)
                        && (w.app_id.eq_ignore_ascii_case(&ww.app_id)
                            || w.initial_app_id.eq_ignore_ascii_case(&ww.app_id))
                })
            {
                mapped = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        if mapped {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            return Ok(());
        }
        let _ = child.kill();
        let _ = child.wait();
    }

    bail!(
        "app '{}' never mapped window '{}' after {} attempt(s)",
        entry.id,
        entry
            .wait_window
            .as_ref()
            .map(|w| w.app_id.as_str())
            .unwrap_or(""),
        attempts
    )
}

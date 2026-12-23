//! `lamproom doctor [--json] [--fast] [--app <id>]`

use crate::proc;
use anyhow::{Result, bail};
use bar_anchor::catalog::{self, AppSpec};
use bar_anchor::palette;
use serde::Serialize;
use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Ok,
    Warn,
    Fail,
    Info,
}

#[derive(Debug, Clone, Serialize)]
pub struct Check {
    pub name: String,
    pub level: Level,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct AppCheck {
    pub id: String,
    pub name: String,
    pub command: String,
    pub level: Level,
    pub duration_ms: u64,
    pub summary: String,
    pub output: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fallback_used: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DoctorReport {
    pub ok: bool,
    pub shared: Vec<Check>,
    pub apps: Vec<AppCheck>,
    pub total_ms: u64,
}

pub fn run(args: &[String]) -> Result<i32> {
    let mut as_json = false;
    let mut fast = false;
    let mut filter_app: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => as_json = true,
            "--fast" => fast = true,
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
                println!("usage: lamproom doctor [--json] [--fast] [--app <id>]");
                return Ok(0);
            }
            other => bail!("unknown flag '{other}' for lamproom doctor"),
        }
        i += 1;
    }

    let t0 = Instant::now();
    let shared = if filter_app.is_none() {
        run_shared_checks()
    } else {
        Vec::new()
    };

    let selected: Vec<&'static AppSpec> = catalog::APPS
        .iter()
        .filter(|s| match filter_app.as_deref() {
            Some(f) => s.id == f,
            // Shared checks already cover depot's theme, bar host, and drawers.
            None => s.id != "depot",
        })
        .collect();

    let timeout = if fast {
        Duration::from_secs(5)
    } else {
        Duration::from_secs(10)
    };
    let apps: Vec<AppCheck> = std::thread::scope(|scope| {
        let handles: Vec<_> = selected
            .into_iter()
            .map(|spec| scope.spawn(move || check_app(spec, fast, timeout)))
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().expect("doctor worker thread panicked"))
            .collect()
    });

    let has_fail = shared.iter().any(|c| c.level == Level::Fail)
        || apps.iter().any(|a| a.level == Level::Fail);
    let report = DoctorReport {
        ok: !has_fail,
        shared,
        apps,
        total_ms: t0.elapsed().as_millis() as u64,
    };

    if as_json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print_report(&report);
    }
    Ok(if report.ok { 0 } else { 1 })
}

fn run_shared_checks() -> Vec<Check> {
    let mut out = Vec::new();
    let comp = bar_anchor::compositor();
    out.push(match comp {
        Some(c) => Check {
            name: "compositor".into(),
            level: Level::Ok,
            detail: c.into(),
        },
        None => Check {
            name: "compositor".into(),
            level: Level::Warn,
            detail: "no Wayland compositor IPC detected".into(),
        },
    });

    let (gantry, waybar) = proc::bar_hosts_running();
    out.push(match (gantry, waybar) {
        (true, false) => Check {
            name: "bar host".into(),
            level: Level::Ok,
            detail: "gantry-bar running".into(),
        },
        (false, true) => Check {
            name: "bar host".into(),
            level: Level::Ok,
            detail: "waybar running".into(),
        },
        (true, true) => Check {
            name: "bar host".into(),
            level: Level::Warn,
            detail: "both gantry-bar and waybar are running".into(),
        },
        (false, false) => Check {
            name: "bar host".into(),
            level: Level::Warn,
            detail: "neither gantry-bar nor waybar is running".into(),
        },
    });

    let suite_procs = proc::scan_suite_procs();
    let stale = proc::find_deleted_exes(&suite_procs);
    if stale.is_empty() {
        out.push(Check {
            name: "binaries".into(),
            level: Level::Ok,
            detail: "no running suite process uses a deleted binary".into(),
        });
    } else {
        let items: Vec<String> = stale
            .iter()
            .map(|p| format!("{}({})", p.comm, p.pid))
            .collect();
        out.push(Check {
            name: "binaries".into(),
            level: Level::Warn,
            detail: format!("stale after upgrade (restart needed): {}", items.join(", ")),
        });
    }

    let dups = proc::find_duplicate_bars(&suite_procs);
    if dups.is_empty() {
        out.push(Check {
            name: "bar procs".into(),
            level: Level::Ok,
            detail: "no duplicate `<app> bar` processes".into(),
        });
    } else {
        let parts: Vec<String> = dups
            .iter()
            .map(|d| {
                let rss = proc::total_rss_kib(&d.procs) as f64 / 1024.0;
                format!("{} x{} ({:.1} MiB)", d.app, d.procs.len(), rss)
            })
            .collect();
        out.push(Check {
            name: "bar procs".into(),
            level: Level::Warn,
            detail: format!("duplicate bar streams: {}", parts.join(", ")),
        });
    }

    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        let shadows = proc::find_path_shadows(
            &home.join(".local/bin"),
            PathBuf::from("/usr/bin").as_path(),
        );
        if shadows.is_empty() {
            out.push(Check {
                name: "PATH shadow".into(),
                level: Level::Ok,
                detail: "no ~/.local/bin binaries shadow /usr/bin".into(),
            });
        } else {
            let names: Vec<&str> = shadows.iter().map(|s| s.binary).collect();
            out.push(Check {
                name: "PATH shadow".into(),
                level: Level::Warn,
                detail: format!("~/.local/bin shadows /usr/bin: {}", names.join(", ")),
            });
        }
    }

    let theme_id = palette::active_theme();
    let json_ok = palette::theme_json_path().is_some_and(|p| p.exists());
    let css_ok = palette::theme_css_path().is_some_and(|p| p.exists());
    let dp_theme = proc::detect_daypress_theme();
    if json_ok && css_ok {
        let detail = match dp_theme {
            Some(dp) if dp != theme_id => {
                format!(
                    "bar-anchor={}, daypress={} (run `lamproom theme {}` to sync)",
                    theme_id.as_str(),
                    dp.as_str(),
                    theme_id.as_str()
                )
            }
            Some(dp) => format!("synced ({})", dp.as_str()),
            None => format!("active ({})", theme_id.as_str()),
        };
        out.push(Check {
            name: "theme".into(),
            level: if dp_theme.is_some_and(|d| d != theme_id) {
                Level::Warn
            } else {
                Level::Ok
            },
            detail,
        });
    } else {
        out.push(Check {
            name: "theme".into(),
            level: Level::Info,
            detail: format!(
                "default ({}); run `lamproom theme nord` to write shared files",
                theme_id.as_str()
            ),
        });
    }

    if let Some(dir) = proc::drawer_socket_dir()
        && let Ok(rd) = std::fs::read_dir(&dir)
    {
        let mut stale_socks = Vec::new();
        for entry in rd.flatten() {
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) == Some("sock")
                && !proc::socket_alive(&path)
                && let Some(name) = path.file_name().and_then(|s| s.to_str())
            {
                stale_socks.push(name.to_owned());
            }
        }
        stale_socks.sort();
        if stale_socks.is_empty() {
            out.push(Check {
                name: "drawers".into(),
                level: Level::Ok,
                detail: "no stale drawer sockets".into(),
            });
        } else {
            out.push(Check {
                name: "drawers".into(),
                level: Level::Warn,
                detail: format!("stale sockets: {}", stale_socks.join(", ")),
            });
        }
    }

    #[cfg(target_os = "linux")]
    {
        if let Ok(out_cmd) = Command::new("systemctl")
            .args(["--user", "--failed", "--no-legend", "--plain"])
            .output()
            && out_cmd.status.success()
        {
            let failed_units: Vec<String> = String::from_utf8_lossy(&out_cmd.stdout)
                .lines()
                .filter_map(|line| {
                    let unit = line.split_whitespace().next()?;
                    catalog::APPS
                        .iter()
                        .any(|s| s.service == Some(unit))
                        .then(|| unit.to_owned())
                })
                .collect();
            if failed_units.is_empty() {
                out.push(Check {
                    name: "systemd".into(),
                    level: Level::Ok,
                    detail: "no failed suite user units".into(),
                });
            } else {
                out.push(Check {
                    name: "systemd".into(),
                    level: Level::Fail,
                    detail: format!("failed user units: {}", failed_units.join(", ")),
                });
            }
        }
    }

    out
}

fn check_app(spec: &'static AppSpec, fast: bool, timeout: Duration) -> AppCheck {
    let primary_str = spec.doctor_cmd.join(" ");
    if proc::find_in_path(spec.binary).is_none() {
        return AppCheck {
            id: spec.id.into(),
            name: spec.name.into(),
            command: primary_str,
            level: Level::Info,
            duration_ms: 0,
            summary: "not installed".into(),
            output: String::new(),
            fallback_used: None,
        };
    }

    // `layover doctor` makes a network probe against Immich (~340ms); --fast skips it.
    if fast && spec.id == "layover" {
        return AppCheck {
            id: spec.id.into(),
            name: spec.name.into(),
            command: primary_str,
            level: Level::Info,
            duration_ms: 0,
            summary: "skipped (--fast: network probe)".into(),
            output: String::new(),
            fallback_used: None,
        };
    }

    let t0 = Instant::now();
    let res = run_with_timeout(spec.doctor_cmd, timeout);
    let mut fallback_used = None;
    let final_res = match res {
        Ok((rc, output))
            if rc != 0
                && !spec.fallback_doctor_cmd.is_empty()
                && looks_like_missing_subcommand(rc, &output) =>
        {
            fallback_used = Some(spec.fallback_doctor_cmd.join(" "));
            run_with_timeout(spec.fallback_doctor_cmd, timeout)
        }
        other => other,
    };
    let duration_ms = t0.elapsed().as_millis() as u64;

    match final_res {
        Ok((0, output)) => {
            let level = if output
                .lines()
                .any(|l| l.trim_start().starts_with("warn") || l.contains("warn:"))
            {
                Level::Warn
            } else {
                Level::Ok
            };
            AppCheck {
                id: spec.id.into(),
                name: spec.name.into(),
                command: primary_str,
                level,
                duration_ms,
                summary: summarize_output(&output, "ok"),
                output,
                fallback_used,
            }
        }
        Ok((rc, output)) => AppCheck {
            id: spec.id.into(),
            name: spec.name.into(),
            command: primary_str,
            level: Level::Fail,
            duration_ms,
            summary: summarize_output(&output, &format!("exit {rc}")),
            output,
            fallback_used,
        },
        Err(msg) => AppCheck {
            id: spec.id.into(),
            name: spec.name.into(),
            command: primary_str,
            level: Level::Fail,
            duration_ms,
            summary: msg.clone(),
            output: msg,
            fallback_used,
        },
    }
}

fn looks_like_missing_subcommand(rc: i32, output: &str) -> bool {
    if rc == 64 {
        return true;
    }
    let low = output.to_ascii_lowercase();
    low.contains("unknown command")
        || low.contains("unknown subcommand")
        || low.contains("unrecognized subcommand")
        || low.contains("unexpected argument")
}

fn summarize_output(output: &str, fallback: &str) -> String {
    let lines: Vec<&str> = output
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if let Some(bad) = lines
        .iter()
        .find(|l| l.starts_with("fail") || l.starts_with("error"))
    {
        return (*bad).chars().take(72).collect();
    }
    if let Some(w) = lines.iter().find(|l| l.starts_with("warn")) {
        return (*w).chars().take(72).collect();
    }
    lines
        .first()
        .map(|l| (*l).chars().take(72).collect())
        .unwrap_or_else(|| fallback.to_owned())
}

fn run_with_timeout(cmd: &[&str], timeout: Duration) -> Result<(i32, String), String> {
    let Some((prog, args)) = cmd.split_first() else {
        return Err("empty command".into());
    };
    let mut child = Command::new(prog)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to spawn {prog}: {e}"))?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut stdout = String::new();
                let mut stderr = String::new();
                if let Some(mut s) = child.stdout.take() {
                    let _ = s.read_to_string(&mut stdout);
                }
                if let Some(mut s) = child.stderr.take() {
                    let _ = s.read_to_string(&mut stderr);
                }
                let combined = if stderr.trim().is_empty() {
                    stdout
                } else if stdout.trim().is_empty() {
                    stderr
                } else {
                    format!("{stdout}\n{stderr}")
                };
                return Ok((status.code().unwrap_or(1), combined.trim().to_owned()));
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("timed out after {}s", timeout.as_secs()));
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => return Err(format!("wait error: {e}")),
        }
    }
}

fn level_tag(level: Level) -> &'static str {
    match level {
        Level::Ok => "ok  ",
        Level::Warn => "warn",
        Level::Fail => "fail",
        Level::Info => "info",
    }
}

fn print_report(report: &DoctorReport) {
    if !report.shared.is_empty() {
        println!("shared checks:");
        for c in &report.shared {
            println!("  {}  {:<12} {}", level_tag(c.level), c.name, c.detail);
        }
        println!();
    }
    println!("apps ({} ms total):", report.total_ms);
    for a in &report.apps {
        let fb = a
            .fallback_used
            .as_deref()
            .map(|s| format!(" [via {s}]"))
            .unwrap_or_default();
        println!(
            "  {}  {:<12} {:>4} ms  {}{}",
            level_tag(a.level),
            a.id,
            a.duration_ms,
            a.summary,
            fb
        );
    }
    let issues: Vec<&AppCheck> = report
        .apps
        .iter()
        .filter(|a| matches!(a.level, Level::Fail | Level::Warn) && !a.output.is_empty())
        .collect();
    if !issues.is_empty() {
        println!("\ndetails:");
        for a in issues {
            println!("--- {} ({}) ---", a.id, level_tag(a.level).trim());
            for line in a.output.lines() {
                if line.starts_with("fail")
                    || line.starts_with("warn")
                    || line.starts_with("error")
                    || a.level == Level::Fail
                {
                    println!("  {line}");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_missing_subcommand_messages() {
        assert!(looks_like_missing_subcommand(64, "usage"));
        assert!(looks_like_missing_subcommand(
            1,
            "unknown command \"doctor\""
        ));
        assert!(!looks_like_missing_subcommand(1, "daemon is down"));
    }

    #[test]
    fn summarizes_failures_first() {
        let out = "ok config\nwarn cache stale\nfail daemon stopped\n";
        assert_eq!(summarize_output(out, "ok"), "fail daemon stopped");
    }
}

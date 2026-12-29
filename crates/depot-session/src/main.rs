//! `lamproom-session`: deterministic session manager for the Lamproom desktop stack.

#[cfg(target_os = "linux")]
mod compositor;
#[cfg(target_os = "linux")]
mod env;
#[cfg(target_os = "linux")]
mod mode;
#[cfg(target_os = "linux")]
mod recovery;
#[cfg(target_os = "linux")]
mod reload;
#[cfg(target_os = "linux")]
mod run;
#[cfg(target_os = "linux")]
mod setup;
#[cfg(target_os = "linux")]
mod stages;
#[cfg(target_os = "linux")]
mod teardown;
#[cfg(target_os = "linux")]
mod util;

use anyhow::Result;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match dispatch(&args) {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            eprintln!("error: {e:#}");
            std::process::exit(1);
        }
    }
}

fn dispatch(args: &[String]) -> Result<i32> {
    let Some(sub) = args.first().map(String::as_str) else {
        print_help();
        return Ok(0);
    };
    let rest = &args[1..];
    match sub {
        "-V" | "--version" | "version" => {
            println!("lamproom-session {}", env!("CARGO_PKG_VERSION"));
            Ok(0)
        }
        "-h" | "--help" | "help" => {
            print_help();
            Ok(0)
        }
        #[cfg(target_os = "linux")]
        "start" => stages::start_cli(rest),
        #[cfg(target_os = "linux")]
        "stop" => teardown::stop_cli(rest),
        #[cfg(target_os = "linux")]
        "preflight" => teardown::preflight_cli(rest),
        #[cfg(target_os = "linux")]
        "status" => status_cli(rest),
        #[cfg(target_os = "linux")]
        "timeline" => timeline_cli(rest),
        #[cfg(target_os = "linux")]
        "reload" => reload::reload_cli(rest),
        #[cfg(target_os = "linux")]
        "mode" => mode::run_cli(rest),
        #[cfg(target_os = "linux")]
        "run" => run::run_cli(rest),
        #[cfg(target_os = "linux")]
        "setup" => setup::setup_cli(rest),
        #[cfg(target_os = "linux")]
        "_compositor-exec" => {
            let Some(kind) = rest.first() else {
                anyhow::bail!("_compositor-exec requires a compositor name");
            };
            let mut profile = None;
            let mut i = 1;
            while i < rest.len() {
                if rest[i] == "--profile" {
                    i += 1;
                    profile = rest.get(i).map(String::as_str);
                }
                i += 1;
            }
            compositor::exec_compositor(kind, profile)
        }
        #[cfg(target_os = "linux")]
        "_stage2-wait" => stages::stage2_wait(),
        #[cfg(target_os = "linux")]
        "_daypress-apply" => stages::daypress_apply(),
        #[cfg(target_os = "linux")]
        "_stage3-launch" => stages::stage3_launch(),
        #[cfg(target_os = "linux")]
        "_wait-dep" => {
            let (Some(unit), Some(sock)) = (rest.first(), rest.get(1)) else {
                anyhow::bail!("_wait-dep requires <unit> <socket-rel-path>");
            };
            stages::wait_dep(unit, sock)
        }
        #[cfg(not(target_os = "linux"))]
        other => {
            let _ = rest;
            anyhow::bail!("lamproom-session '{other}' is only supported on Linux");
        }
        #[cfg(target_os = "linux")]
        other => anyhow::bail!("unknown command '{other}'; run 'lamproom-session --help'"),
    }
}

#[cfg(target_os = "linux")]
fn status_cli(args: &[String]) -> Result<i32> {
    let mut as_json = false;
    for arg in args {
        match arg.as_str() {
            "--json" => as_json = true,
            "-h" | "--help" => {
                println!("usage: lamproom-session status [--json]");
                return Ok(0);
            }
            other => anyhow::bail!("unknown flag '{other}' for status"),
        }
    }
    let tl =
        depot_core::session::timeline_path().and_then(|p| depot_core::session::read_timeline(&p));
    let drift = depot_core::session::audit_session_slices();
    let summary = depot_core::session::SessionStatusSummary {
        active: std::env::var_os("LAMPROOM_SESSION_ID").is_some_and(|v| !v.is_empty()),
        profile: std::env::var("LAMPROOM_SESSION_PROFILE")
            .ok()
            .or_else(|| tl.as_ref().map(|t| t.profile.clone())),
        compositor: std::env::var("XDG_CURRENT_DESKTOP")
            .ok()
            .or_else(|| tl.as_ref().map(|t| t.compositor.clone()))
            .or_else(|| bar_anchor::compositor().map(str::to_owned)),
        session_id: std::env::var("LAMPROOM_SESSION_ID")
            .ok()
            .or_else(|| tl.as_ref().map(|t| t.session_id.clone())),
        boot_total_ms: tl.as_ref().map(|t| t.total_ms),
        slice_drift_count: drift.len(),
    };
    if as_json {
        println!("{}", serde_json::to_string_pretty(&summary)?);
    } else {
        println!("active     : {}", if summary.active { "yes" } else { "no" });
        if let Some(p) = &summary.profile {
            println!("profile    : {p}");
        }
        if let Some(c) = &summary.compositor {
            println!("compositor : {c}");
        }
        if let Some(ms) = summary.boot_total_ms {
            println!("boot total : {ms} ms");
        }
        if summary.slice_drift_count > 0 {
            let names: Vec<String> = drift
                .iter()
                .map(|d| format!("{} ({})", d.unit, d.slice))
                .collect();
            println!("slice drift: {}", names.join(", "));
        } else {
            println!("slice drift: none");
        }
    }
    Ok(0)
}

#[cfg(target_os = "linux")]
fn timeline_cli(args: &[String]) -> Result<i32> {
    let mut as_json = false;
    let mut show_history = false;
    for arg in args {
        match arg.as_str() {
            "--json" => as_json = true,
            "--history" => show_history = true,
            "-h" | "--help" => {
                println!("usage: lamproom-session timeline [--json] [--history]");
                return Ok(0);
            }
            other => anyhow::bail!("unknown flag '{other}' for timeline"),
        }
    }
    let history = depot_core::session::history_path()
        .map(|p| depot_core::session::read_history(&p))
        .unwrap_or_default();
    if show_history {
        if as_json {
            println!("{}", serde_json::to_string_pretty(&history)?);
        } else if history.is_empty() {
            println!("no boot history recorded yet.");
        } else {
            for h in &history {
                println!(
                    "{}  {:<6}  {:<8}  {:>5} ms  warn={} fail={}",
                    h.session_id, h.profile, h.compositor, h.total_ms, h.warnings, h.failures
                );
            }
        }
        return Ok(0);
    }
    let Some(tl) =
        depot_core::session::timeline_path().and_then(|p| depot_core::session::read_timeline(&p))
    else {
        println!("no boot timeline recorded for this session yet.");
        return Ok(0);
    };
    if as_json {
        println!("{}", serde_json::to_string_pretty(&tl)?);
    } else {
        print!(
            "{}",
            depot_core::session::format_timeline_waterfall(&tl, &history)
        );
    }
    Ok(0)
}

fn print_help() {
    println!(
        "lamproom-session {} - session orchestrator for the Lamproom desktop stack\n\n\
         Usage:\n  \
           lamproom-session start [--profile <name>] [--compositor <name>] [--no-recovery]\n  \
           lamproom-session stop [--action logout|reboot|poweroff|suspend] [--flush] [--force] [--dry-run]\n  \
           lamproom-session preflight [--action logout|reboot|poweroff|suspend] [--json]\n  \
           lamproom-session status [--json]\n  \
           lamproom-session timeline [--json] [--history]\n  \
           lamproom-session reload [--upgraded | --all | --app <id>] [--dry-run] [--json]\n  \
           lamproom-session mode [<desk|game|safe|name>] [--json]\n  \
           lamproom-session run [--id <name>] [--cwd <dir>] [--wait-window <app-id>] -- <cmd> [args...]\n  \
           lamproom-session setup [--apply] [--json]\n  \
           lamproom-session --version\n",
        env!("CARGO_PKG_VERSION")
    );
}

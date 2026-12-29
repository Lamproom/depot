//! `lamproom status [--json]`

use crate::proc;
use anyhow::{Result, bail};
use bar_anchor::catalog;
use bar_anchor::palette;
use serde::Serialize;
use std::process::Command;

#[derive(Debug, Clone, Serialize)]
pub struct DrawerStatus {
    pub id: String,
    pub pid: u32,
    pub rss_mib: f64,
    pub socket_alive: bool,
    pub deleted_exe: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct DaemonStatus {
    pub id: String,
    pub pid: u32,
    pub rss_mib: f64,
    pub deleted_exe: bool,
    pub unit: Option<String>,
    pub unit_state: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SuiteStatus {
    pub theme: String,
    pub daypress_theme: Option<String>,
    pub bar_host: String,
    pub gantry: Option<serde_json::Value>,
    pub daemons: Vec<DaemonStatus>,
    pub drawers: Vec<DrawerStatus>,
    pub duplicate_bars: Vec<String>,
    pub deleted_exe_pids: Vec<String>,
    pub total_rss_mib: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<depot_core::session::SessionStatusSummary>,
}

pub fn run(args: &[String]) -> Result<i32> {
    let mut as_json = false;
    for arg in args {
        match arg.as_str() {
            "--json" => as_json = true,
            "-h" | "--help" => {
                println!("usage: lamproom status [--json]");
                return Ok(0);
            }
            other => bail!("unknown flag '{other}' for lamproom status"),
        }
    }

    let snap = proc::scan_snapshot();
    let procs = snap.suite_procs;
    let (gantry_up, waybar_up) = (snap.gantry_running, snap.waybar_running);
    let bar_host = match (gantry_up, waybar_up) {
        (true, false) => "gantry",
        (false, true) => "waybar",
        (true, true) => "gantry+waybar",
        (false, false) => "none",
    }
    .to_owned();

    let gantry_json = if gantry_up && proc::find_in_path("gantry").is_some() {
        Command::new("gantry")
            .args(["status", "--json"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| serde_json::from_slice::<serde_json::Value>(&o.stdout).ok())
    } else {
        None
    };

    let sock_dir = proc::drawer_socket_dir();
    let drawers: Vec<DrawerStatus> = proc::find_drawers(&procs)
        .into_iter()
        .map(|(spec, p)| {
            let alive = sock_dir
                .as_ref()
                .zip(spec.drawer_socket)
                .is_some_and(|(d, name)| proc::socket_alive(&d.join(format!("{name}.sock"))));
            DrawerStatus {
                id: spec.id.into(),
                pid: p.pid,
                rss_mib: p.rss_kib as f64 / 1024.0,
                socket_alive: alive,
                deleted_exe: p.deleted_exe,
            }
        })
        .collect();

    let daemon_entries = proc::find_daemons(&procs);
    let daemon_units: Vec<&str> = daemon_entries
        .iter()
        .filter_map(|(spec, _)| spec.service)
        .collect();
    let unit_states = proc::query_user_units(&daemon_units);
    let daemons: Vec<DaemonStatus> = daemon_entries
        .into_iter()
        .map(|(spec, p)| {
            let unit_state = spec
                .service
                .and_then(|u| unit_states.get(u))
                .and_then(|s| s.active_state.clone());
            DaemonStatus {
                id: spec.id.into(),
                pid: p.pid,
                rss_mib: p.rss_kib as f64 / 1024.0,
                deleted_exe: p.deleted_exe,
                unit: spec.service.map(str::to_owned),
                unit_state,
            }
        })
        .collect();

    let duplicate_bars: Vec<String> = proc::find_duplicate_bars(&procs)
        .into_iter()
        .map(|d| {
            format!(
                "{} x{} ({:.1} MiB)",
                d.app,
                d.procs.len(),
                proc::total_rss_kib(&d.procs) as f64 / 1024.0
            )
        })
        .collect();

    let deleted_exe_pids: Vec<String> = proc::find_deleted_exes(&procs)
        .into_iter()
        .map(|p| format!("{}({})", p.comm, p.pid))
        .collect();

    let total_rss_mib = proc::total_rss_kib(&procs) as f64 / 1024.0;
    let session_summary = {
        let tl = depot_core::session::timeline_path()
            .and_then(|p| depot_core::session::read_timeline(&p));
        let drift = depot_core::session::audit_session_slices();
        let active = std::env::var_os("LAMPROOM_SESSION_ID").is_some_and(|v| !v.is_empty());
        (active || tl.is_some() || !drift.is_empty()).then(|| {
            depot_core::session::SessionStatusSummary {
                active,
                profile: std::env::var("LAMPROOM_SESSION_PROFILE")
                    .ok()
                    .or_else(|| tl.as_ref().map(|t| t.profile.clone())),
                compositor: std::env::var("XDG_CURRENT_DESKTOP")
                    .ok()
                    .or_else(|| tl.as_ref().map(|t| t.compositor.clone())),
                session_id: std::env::var("LAMPROOM_SESSION_ID")
                    .ok()
                    .or_else(|| tl.as_ref().map(|t| t.session_id.clone())),
                boot_total_ms: tl.as_ref().map(|t| t.total_ms),
                slice_drift_count: drift.len(),
            }
        })
    };
    let status = SuiteStatus {
        theme: palette::active_theme().as_str().into(),
        daypress_theme: proc::detect_daypress_theme().map(|t| t.as_str().into()),
        bar_host,
        gantry: gantry_json,
        daemons,
        drawers,
        duplicate_bars,
        deleted_exe_pids,
        total_rss_mib,
        session: session_summary,
    };

    if as_json {
        println!("{}", serde_json::to_string_pretty(&status)?);
    } else {
        println!(
            "theme     : {}{}",
            status.theme,
            match &status.daypress_theme {
                Some(dp) if dp != &status.theme => format!(" (daypress={dp})"),
                _ => String::new(),
            }
        );
        println!("bar host  : {}", status.bar_host);
        if let Some(g) = &status.gantry
            && let (Some(ver), Some(cnt), Some(rss)) = (
                g.get("version").and_then(|v| v.as_str()),
                g.get("total_lamp_procs").and_then(|v| v.as_u64()),
                g.get("total_lamp_rss_kib").and_then(|v| v.as_u64()),
            )
        {
            println!(
                "gantry    : {ver} ({cnt} lamps, {:.1} MiB)",
                rss as f64 / 1024.0
            );
        }
        println!("total RSS : {:.1} MiB", status.total_rss_mib);
        println!(
            "installed : {}/{} apps",
            count_installed(),
            catalog::APPS.len()
        );
        if !status.daemons.is_empty() {
            println!("\ndaemons ({}):", status.daemons.len());
            for d in &status.daemons {
                let flag = if d.deleted_exe { " [stale]" } else { "" };
                let unit = d.unit_state.as_deref().unwrap_or("-");
                println!(
                    "  {:<12} pid={:<8} {:>6.1} MiB  unit={}{}",
                    d.id, d.pid, d.rss_mib, unit, flag
                );
            }
        }
        if !status.drawers.is_empty() {
            println!("\ndrawers ({}):", status.drawers.len());
            for d in &status.drawers {
                let flag = if d.deleted_exe { " [stale]" } else { "" };
                println!(
                    "  {:<12} pid={:<8} {:>6.1} MiB  sock={}{}",
                    d.id,
                    d.pid,
                    d.rss_mib,
                    if d.socket_alive { "up" } else { "down" },
                    flag
                );
            }
        }
        if !status.duplicate_bars.is_empty() {
            println!(
                "\nduplicate bar streams: {}",
                status.duplicate_bars.join(", ")
            );
        }
        if !status.deleted_exe_pids.is_empty() {
            println!("stale binaries: {}", status.deleted_exe_pids.join(", "));
        }
        if let Some(s) = &status.session {
            println!(
                "session   : active={} profile={} boot={}ms slice_drift={}",
                s.active,
                s.profile.as_deref().unwrap_or("-"),
                s.boot_total_ms
                    .map(|m| m.to_string())
                    .unwrap_or_else(|| "-".into()),
                s.slice_drift_count
            );
        }
    }
    Ok(0)
}

fn count_installed() -> usize {
    catalog::APPS
        .iter()
        .filter(|s| proc::find_in_path(s.binary).is_some())
        .count()
}

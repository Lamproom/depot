//! Upgrade-aware, safety-gated rolling live reload (`lamproom-session reload`).

use crate::util;
use anyhow::{Result, bail};
use bar_anchor::catalog::{self, AppSpec, ServiceTier};
use depot_core::proc;
use depot_core::session::{ReloadAction, ReloadReport};
use std::collections::HashSet;
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub fn reload_cli(args: &[String]) -> Result<i32> {
    let mut all = false;
    let mut dry_run = false;
    let mut as_json = false;
    let mut filter_app: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--upgraded" => {}
            "--all" => all = true,
            "--dry-run" => dry_run = true,
            "--json" => as_json = true,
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
                println!(
                    "usage: lamproom-session reload [--upgraded | --all | --app <id>] [--dry-run] [--json]"
                );
                return Ok(0);
            }
            other => bail!("unknown flag '{other}' for reload"),
        }
        i += 1;
    }

    let snap = proc::scan_snapshot();
    let stale_ids = collect_stale_app_ids(&snap.suite_procs);
    let stale_bar_child = snap
        .suite_procs
        .iter()
        .any(|p| p.deleted_exe && p.args.get(1).map(String::as_str) == Some("bar"));
    let stale_bar_ids = collect_stale_bar_app_ids(&snap.suite_procs);
    let stale_daemons = proc::find_daemons(&snap.suite_procs)
        .into_iter()
        .filter(|(_, p)| p.deleted_exe)
        .collect::<Vec<_>>();
    let stale_drawers = proc::find_drawers(&snap.suite_procs)
        .into_iter()
        .filter(|(_, p)| p.deleted_exe)
        .collect::<Vec<_>>();
    let recording = util::logbook_active_recording();
    let screen_locked = layover_lock_active();

    let wants_app = |spec: &AppSpec| -> bool {
        if let Some(ref f) = filter_app {
            return spec.id == f;
        }
        if all {
            return true;
        }
        stale_ids.contains(spec.id)
    };

    let mut report = ReloadReport {
        restarted: Vec::new(),
        deferred: Vec::new(),
        failed: Vec::new(),
        dry_run,
    };
    let rt = util::xdg_runtime_dir();
    let mut handled_units: HashSet<&'static str> = HashSet::new();

    // Never revoke or restart credential-broker grantd during an upgrade reload.
    if stale_ids.contains("broker") {
        report.deferred.push(ReloadAction {
            id: "broker".into(),
            unit: None,
            reason: "preserving active Signal Box grants".into(),
            wave: None,
        });
    }

    // Wave 1: UserInfra (switchyard, KillMode=process keeps build units alive) + ShellCore + polkit.
    let mut lamp_binary_changed = false;
    for spec in catalog::APPS {
        if !matches!(
            spec.service_tier,
            ServiceTier::UserInfra | ServiceTier::ShellCore
        ) {
            continue;
        }
        if !wants_app(spec) {
            continue;
        }
        let Some(unit) = spec.service else {
            continue;
        };
        if spec.id == "logbook"
            && let Some(ref rec) = recording
        {
            handled_units.insert(unit);
            report.deferred.push(ReloadAction {
                id: spec.id.into(),
                unit: Some(unit.into()),
                reason: format!("deferred: {rec}"),
                wave: Some(1),
            });
            continue;
        }
        if spec.id == "layover" && screen_locked {
            handled_units.insert(unit);
            report.deferred.push(ReloadAction {
                id: spec.id.into(),
                unit: Some(unit.into()),
                reason: "deferred: session lock screen is active".into(),
                wave: Some(1),
            });
            continue;
        }
        if !util::unit_is_active(unit) {
            continue;
        }
        handled_units.insert(unit);
        lamp_binary_changed = true;
        restart_unit_or_record(
            &mut report,
            spec.id,
            unit,
            spec.daemon_socket,
            rt.as_deref(),
            1,
            dry_run,
        );
    }

    // Check lamproom-polkit.service if stale.
    if filter_app.is_none()
        && (all || polkit_exe_deleted())
        && util::unit_is_active("lamproom-polkit.service")
    {
        restart_unit_or_record(
            &mut report,
            "lamproom-polkit",
            "lamproom-polkit.service",
            None,
            rt.as_deref(),
            1,
            dry_run,
        );
    }

    // Check lamproom-portal.service if stale.
    if filter_app.is_none()
        && (all || portal_exe_deleted())
        && util::unit_is_active("lamproom-portal.service")
    {
        restart_unit_or_record(
            &mut report,
            "lamproom-portal",
            "lamproom-portal.service",
            Some("lamproom/portal.sock"),
            rt.as_deref(),
            1,
            dry_run,
        );
    }

    // Check daypress.service if stale (outside bar_anchor::catalog service field).
    if (filter_app.as_deref() == Some("daypress")
        || (filter_app.is_none() && (all || stale_ids.contains("daypress"))))
        && !handled_units.contains("daypress.service")
        && util::unit_is_active("daypress.service")
    {
        handled_units.insert("daypress.service");
        lamp_binary_changed = true;
        restart_unit_or_record(
            &mut report,
            "daypress",
            "daypress.service",
            Some("daypress/daemon.sock"),
            rt.as_deref(),
            1,
            dry_run,
        );
    }

    // Wave 2: Dependents (points after coupler).
    for spec in catalog::APPS {
        if spec.service_tier != ServiceTier::ShellDependent || !wants_app(spec) {
            continue;
        }
        let Some(unit) = spec.service else {
            continue;
        };
        if !util::unit_is_active(unit) {
            continue;
        }
        handled_units.insert(unit);
        lamp_binary_changed = true;
        restart_unit_or_record(
            &mut report,
            spec.id,
            unit,
            spec.daemon_socket,
            rt.as_deref(),
            2,
            dry_run,
        );
    }

    // Handle stale daemons running outside their systemd unit (e.g., bar-spawned
    // `rh daemon` or stray `lineside`/`tablet` daemons).
    for (spec, p) in stale_daemons {
        if spec.id == "broker" {
            continue;
        }
        if filter_app.as_deref().is_some_and(|f| f != spec.id) {
            continue;
        }
        if spec.service.is_some_and(|u| handled_units.contains(u))
            || (spec.id == "daypress" && handled_units.contains("daypress.service"))
        {
            continue;
        }
        if spec.id == "logbook"
            && let Some(ref rec) = recording
        {
            report.deferred.push(ReloadAction {
                id: spec.id.into(),
                unit: spec.service.map(str::to_owned),
                reason: format!("deferred stray daemon pid {}: {rec}", p.pid),
                wave: Some(2),
            });
            continue;
        }
        if spec.id == "layover" && screen_locked {
            report.deferred.push(ReloadAction {
                id: spec.id.into(),
                unit: spec.service.map(str::to_owned),
                reason: format!("deferred stray daemon pid {}: session locked", p.pid),
                wave: Some(2),
            });
            continue;
        }
        let unit_enabled = spec.service.is_some_and(util::unit_is_enabled);
        lamp_binary_changed = true;
        if dry_run {
            let reason = if unit_enabled {
                format!(
                    "would SIGTERM stray daemon pid {} and start {}",
                    p.pid,
                    spec.service.unwrap_or("")
                )
            } else {
                format!("would SIGTERM stray daemon pid {}", p.pid)
            };
            report.restarted.push(ReloadAction {
                id: spec.id.into(),
                unit: spec.service.map(str::to_owned),
                reason,
                wave: Some(2),
            });
            continue;
        }
        let rc = unsafe { libc::kill(p.pid as libc::pid_t, libc::SIGTERM) };
        if rc != 0 {
            report.failed.push(ReloadAction {
                id: spec.id.into(),
                unit: spec.service.map(str::to_owned),
                reason: format!("failed to SIGTERM stray daemon pid {}", p.pid),
                wave: Some(2),
            });
            continue;
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline && PathBuf::from(format!("/proc/{}", p.pid)).exists() {
            std::thread::sleep(Duration::from_millis(50));
        }
        if let Some(unit) = spec.service
            && unit_enabled
        {
            restart_unit_or_record(
                &mut report,
                spec.id,
                unit,
                spec.daemon_socket,
                rt.as_deref(),
                2,
                false,
            );
        } else {
            report.restarted.push(ReloadAction {
                id: spec.id.into(),
                unit: None,
                reason: format!("stopped stray daemon pid {}", p.pid),
                wave: Some(2),
            });
        }
    }

    // Wave 3: Resident drawers (`*-board`) running deleted binaries.
    for (spec, p) in stale_drawers {
        if filter_app.as_deref().is_some_and(|f| f != spec.id) {
            continue;
        }
        if spec.id == "switchyard" && util::unit_is_active("switchyard-board.service") {
            restart_unit_or_record(
                &mut report,
                "switchyard-board",
                "switchyard-board.service",
                None,
                rt.as_deref(),
                3,
                dry_run,
            );
            continue;
        }
        let reason = format!("SIGTERM stale drawer pid {}", p.pid);
        if dry_run {
            report.restarted.push(ReloadAction {
                id: format!("{}-board", spec.id),
                unit: None,
                reason,
                wave: Some(3),
            });
        } else {
            let rc = unsafe { libc::kill(p.pid as libc::pid_t, libc::SIGTERM) };
            if rc == 0 {
                report.restarted.push(ReloadAction {
                    id: format!("{}-board", spec.id),
                    unit: None,
                    reason,
                    wave: Some(3),
                });
            } else {
                report.failed.push(ReloadAction {
                    id: format!("{}-board", spec.id),
                    unit: None,
                    reason: format!("failed to SIGTERM pid {}", p.pid),
                    wave: Some(3),
                });
            }
        }
    }

    // Wave 4: Restart `gantry.service` when gantry itself, any lamp binary, or
    // any `<app> bar` child is stale (`gantry reload` does not respawn unchanged-config lamps).
    let gantry_stale = stale_ids.contains("gantry");
    if util::unit_is_active("gantry.service")
        && should_restart_gantry(
            filter_app.as_deref(),
            all,
            gantry_stale,
            stale_bar_child,
            lamp_binary_changed,
            &stale_bar_ids,
        )
    {
        restart_unit_or_record(
            &mut report,
            "gantry",
            "gantry.service",
            Some("gantry/gantry.sock"),
            rt.as_deref(),
            4,
            dry_run,
        );
    }

    if as_json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else if report.restarted.is_empty() && report.deferred.is_empty() && report.failed.is_empty()
    {
        println!("no stale Lamproom processes require reload.");
    } else {
        let prefix = if dry_run { "would " } else { "" };
        for a in &report.restarted {
            let w = a.wave.map(|n| format!("wave {n}: ")).unwrap_or_default();
            println!("{prefix}restart  {w}{:<16} ({})", a.id, a.reason);
        }
        for a in &report.deferred {
            println!("defer    {:<16} ({})", a.id, a.reason);
        }
        for a in &report.failed {
            println!("fail     {:<16} ({})", a.id, a.reason);
        }
    }
    Ok(if report.failed.is_empty() { 0 } else { 1 })
}

fn collect_stale_app_ids(procs: &[proc::ProcEntry]) -> HashSet<&'static str> {
    let mut out = HashSet::new();
    for p in procs {
        if !p.deleted_exe {
            continue;
        }
        let name = p
            .args
            .first()
            .and_then(|a| std::path::Path::new(a).file_name())
            .and_then(|s| s.to_str())
            .unwrap_or(p.comm.as_str());
        if let Some(spec) = catalog::APPS
            .iter()
            .find(|s| s.binary == name || s.board_binary == Some(name))
        {
            out.insert(spec.id);
        }
    }
    out
}

fn collect_stale_bar_app_ids(procs: &[proc::ProcEntry]) -> HashSet<&'static str> {
    let mut out = HashSet::new();
    for p in procs {
        if !p.deleted_exe || p.args.get(1).map(String::as_str) != Some("bar") {
            continue;
        }
        let name = p
            .args
            .first()
            .and_then(|a| std::path::Path::new(a).file_name())
            .and_then(|s| s.to_str())
            .unwrap_or(p.comm.as_str());
        if let Some(spec) = catalog::APPS
            .iter()
            .find(|s| s.binary == name || s.board_binary == Some(name))
        {
            out.insert(spec.id);
        }
    }
    out
}

fn should_restart_gantry(
    filter_app: Option<&str>,
    all: bool,
    gantry_stale: bool,
    any_stale_bar_child: bool,
    lamp_binary_changed: bool,
    stale_bar_ids: &HashSet<&'static str>,
) -> bool {
    match filter_app {
        None => all || gantry_stale || any_stale_bar_child || lamp_binary_changed,
        Some("gantry") => true,
        Some(id) => stale_bar_ids.contains(id),
    }
}

fn restart_unit_or_record(
    report: &mut ReloadReport,
    id: &str,
    unit: &str,
    sock_rel: Option<&str>,
    rt: Option<&std::path::Path>,
    wave: u8,
    dry_run: bool,
) {
    if dry_run {
        report.restarted.push(ReloadAction {
            id: id.into(),
            unit: Some(unit.into()),
            reason: format!("would restart {unit}"),
            wave: Some(wave),
        });
        return;
    }
    let ok = util::systemctl_user_quiet(&["restart", unit]);
    if !ok {
        report.failed.push(ReloadAction {
            id: id.into(),
            unit: Some(unit.into()),
            reason: format!("systemctl --user restart {unit} failed"),
            wave: Some(wave),
        });
        return;
    }
    let mut reason = format!("restarted {unit}");
    if let (Some(rt), Some(rel)) = (rt, sock_rel)
        && !util::wait_for_socket(&rt.join(rel), Duration::from_secs(4))
    {
        reason = format!("restarted {unit} (socket wait timed out: {rel})");
    }
    report.restarted.push(ReloadAction {
        id: id.into(),
        unit: Some(unit.into()),
        reason,
        wave: Some(wave),
    });
}

fn layover_lock_active() -> bool {
    let Some(rt) = util::xdg_runtime_dir() else {
        return false;
    };
    let Ok(raw) = std::fs::read_to_string(rt.join("layover/lock.pid")) else {
        return false;
    };
    lock_holder(&raw).is_some_and(|pid| PathBuf::from(format!("/proc/{pid}")).exists())
}

/// The pid in Layover's lock file. Once the compositor has locked, a second
/// line says `locked`.
fn lock_holder(text: &str) -> Option<u32> {
    text.lines().next()?.trim().parse().ok()
}

fn polkit_exe_deleted() -> bool {
    named_exe_deleted("lamproom-polkit")
}

fn portal_exe_deleted() -> bool {
    named_exe_deleted("lamproom-portal")
}

fn named_exe_deleted(target: &str) -> bool {
    let Ok(rd) = std::fs::read_dir("/proc") else {
        return false;
    };
    for entry in rd.flatten() {
        let dir = entry.path();
        let Ok(comm) = std::fs::read_to_string(dir.join("comm")) else {
            continue;
        };
        if comm.trim() == target
            && std::fs::read_link(dir.join("exe"))
                .ok()
                .is_some_and(|p| p.to_string_lossy().ends_with(" (deleted)"))
        {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_locked_session_is_seen_in_layovers_lock_file() {
        assert_eq!(lock_holder("4242\nlocked\n"), Some(4242));
        assert_eq!(lock_holder("4242"), Some(4242));
        assert_eq!(lock_holder(""), None);
    }

    #[test]
    fn collects_stale_bar_app_ids_and_gates_gantry_restart() {
        let app = catalog::APPS
            .iter()
            .find(|s| s.id != "gantry")
            .expect("catalog should contain a non-gantry app");
        let other = catalog::APPS
            .iter()
            .find(|s| s.id != "gantry" && s.id != app.id)
            .expect("catalog should contain a second non-gantry app");
        let procs = vec![
            proc::ProcEntry {
                pid: 100,
                rss_kib: 1024,
                comm: app.binary.into(),
                args: vec![format!("/usr/bin/{}", app.binary), "bar".into()],
                deleted_exe: true,
                build_tree: false,
            },
            proc::ProcEntry {
                pid: 101,
                rss_kib: 1024,
                comm: other.binary.into(),
                args: vec![format!("/usr/bin/{}", other.binary), "daemon".into()],
                deleted_exe: true,
                build_tree: false,
            },
        ];

        let stale_bar = collect_stale_bar_app_ids(&procs);
        assert!(stale_bar.contains(app.id));
        assert!(!stale_bar.contains(other.id));

        assert!(should_restart_gantry(
            Some(app.id),
            false,
            false,
            false,
            false,
            &stale_bar
        ));
        assert!(!should_restart_gantry(
            Some(other.id),
            false,
            false,
            true,
            true,
            &stale_bar
        ));
        assert!(should_restart_gantry(
            Some("gantry"),
            false,
            false,
            false,
            false,
            &stale_bar
        ));
        assert!(should_restart_gantry(
            None, false, false, true, false, &stale_bar
        ));
        assert!(!should_restart_gantry(
            None, false, false, false, false, &stale_bar
        ));
    }
}

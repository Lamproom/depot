//! `lamproom setup [--apply] [--app <id>]`

use crate::proc;
use anyhow::{Result, bail};
use bar_anchor::catalog;
#[cfg(target_os = "linux")]
use std::process::Command;

pub fn run(args: &[String]) -> Result<i32> {
    let mut apply = false;
    let mut filter_app: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--apply" => apply = true,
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
                println!("usage: lamproom setup [--apply] [--app <id>]");
                return Ok(0);
            }
            other => bail!("unknown flag '{other}' for lamproom setup"),
        }
        i += 1;
    }

    let mut manual_hints: Vec<(&'static str, &'static str)> = Vec::new();
    let mut changed = false;

    let selected: Vec<&'static bar_anchor::catalog::AppSpec> = catalog::APPS
        .iter()
        .filter(|spec| filter_app.as_deref().is_none_or(|f| spec.id == f))
        .filter(|spec| proc::find_in_path(spec.binary).is_some())
        .collect();
    let units: Vec<&str> = selected.iter().filter_map(|spec| spec.service).collect();
    let unit_states = proc::query_user_units(&units);

    for spec in selected {
        if let Some(unit) = spec.service {
            let (enabled, active) = unit_states
                .get(unit)
                .map_or((false, false), |s| (s.is_enabled(), s.is_active()));
            let state = match (enabled, active) {
                (true, true) => "enabled, active",
                (false, true) => "disabled, active",
                (true, false) => "enabled, inactive",
                (false, false) => "disabled, inactive",
            };
            let wanted = spec.auto_enable_service && !(enabled && active) && uses_service(spec.id);
            if apply && wanted {
                changed = true;
                match enable_and_start(unit) {
                    Ok(()) => println!("enabled  {:<12} {unit}", spec.id),
                    Err(e) => println!("fail     {:<12} {unit}: {e}", spec.id),
                }
            } else {
                let tag = if wanted { "pending " } else { "ok      " };
                println!("{tag} {:<12} {unit} ({state})", spec.id);
            }
        }
        if let Some(hint) = spec.setup_hint {
            manual_hints.push((spec.name, hint));
        }
    }

    if apply && changed {
        reload_user_daemon();
    }

    #[cfg(target_os = "linux")]
    if proc::find_in_path("lamproom-portal").is_some() {
        let conf_ok = depot_core::portal::PortalsConf::load().is_some_and(|c| {
            c.effective_backend("Settings").first().map(String::as_str) == Some("lamproom")
        });
        if !conf_ok {
            manual_hints.push((
                "Portals",
                "set org.freedesktop.impl.portal.Settings=lamproom in ~/.config/xdg-desktop-portal/niri-portals.conf",
            ));
        }
        manual_hints.push((
            "Portal unit",
            "systemctl --user enable --now lamproom-portal.service",
        ));
    }
    #[cfg(target_os = "linux")]
    if proc::find_in_path("lamproom-session").is_some() {
        manual_hints.push(("Session", "lamproom session setup --apply"));
    }
    #[cfg(target_os = "linux")]
    if let Ok(backend) = depot_hw::detect_backend() {
        let conflicts = backend.detect_conflicts();
        if !conflicts.is_empty() {
            manual_hints.push((
                "Depot HW",
                "add compositor includes (run `lamproom input conflicts` for exact lines)",
            ));
        }
        manual_hints.push((
            "Hotplug",
            "optional: systemctl --user enable --now lamproom-display.service",
        ));
    }

    if !manual_hints.is_empty() {
        println!("\nmanual / one-time steps:");
        for (name, hint) in manual_hints {
            println!("  {name:<12} {hint}");
        }
    }
    if !apply {
        println!("\nrun `lamproom setup --apply` to enable pending user services.");
    }
    Ok(0)
}

/// Whether `id` needs its service as configured: Daypress has no use for its
/// wallpaper daemon when a command of the user's draws the wallpaper.
fn uses_service(id: &str) -> bool {
    if id != "daypress" {
        return true;
    }
    let status = std::process::Command::new("daypress")
        .args(["status", "--json"])
        .output();
    status.map_or(true, |out| !draws_by_command(&out.stdout))
}

/// `daypress status --json` before 0.9 is an error without JSON: not by command.
fn draws_by_command(status: &[u8]) -> bool {
    serde_json::from_slice::<serde_json::Value>(status)
        .is_ok_and(|v| v["wallpaper"]["backend"] == "command")
}

#[cfg(target_os = "linux")]
fn enable_and_start(unit: &str) -> Result<()> {
    let status = Command::new("systemctl")
        .args(["--user", "enable", "--now", unit])
        .status()?;
    if !status.success() {
        bail!("systemctl exited with {status}");
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn enable_and_start(_unit: &str) -> Result<()> {
    bail!("systemd user units are Linux-only")
}

#[cfg(target_os = "linux")]
fn reload_user_daemon() {
    let _ = Command::new("systemctl")
        .args(["--user", "daemon-reload"])
        .status();
}

#[cfg(not(target_os = "linux"))]
fn reload_user_daemon() {}

#[cfg(test)]
mod tests {
    #[test]
    fn a_wallpaper_command_needs_no_daemon() {
        use super::draws_by_command;
        assert!(draws_by_command(br#"{"wallpaper":{"backend":"command"}}"#));
        assert!(!draws_by_command(br#"{"wallpaper":{"backend":"builtin"}}"#));
        assert!(!draws_by_command(b"error: unknown option"));
    }
}

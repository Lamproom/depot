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

    for spec in catalog::APPS {
        if filter_app.as_deref().is_some_and(|f| spec.id != f) {
            continue;
        }
        if proc::find_in_path(spec.binary).is_none() {
            continue;
        }
        if let Some(unit) = spec.service {
            let (enabled, active) = unit_status(unit);
            let state = match (enabled, active) {
                (true, true) => "enabled, active",
                (false, true) => "disabled, active",
                (true, false) => "enabled, inactive",
                (false, false) => "disabled, inactive",
            };
            if apply && spec.auto_enable_service && !(enabled && active) {
                changed = true;
                match enable_and_start(unit) {
                    Ok(()) => println!("enabled  {:<12} {unit}", spec.id),
                    Err(e) => println!("fail     {:<12} {unit}: {e}", spec.id),
                }
            } else {
                let tag = if spec.auto_enable_service && !(enabled && active) {
                    "pending "
                } else {
                    "ok      "
                };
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

#[cfg(target_os = "linux")]
fn unit_status(unit: &str) -> (bool, bool) {
    let enabled = Command::new("systemctl")
        .args(["--user", "is-enabled", unit])
        .output()
        .is_ok_and(|o| o.status.success());
    let active = Command::new("systemctl")
        .args(["--user", "is-active", unit])
        .output()
        .is_ok_and(|o| o.status.success());
    (enabled, active)
}

#[cfg(not(target_os = "linux"))]
fn unit_status(_unit: &str) -> (bool, bool) {
    (false, false)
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

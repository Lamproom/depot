//! Idempotent systemd drop-in setup (`lamproom-session setup`).
//!
//! Leaves `switchyard.service` on `graphical-session.target` until Switchyard
//! reads the systemd user environment per task.

use crate::util;
use anyhow::{Context, Result, bail};
use depot_core::session::{self, SessionConfig};
use serde::Serialize;
use std::path::{Path, PathBuf};

/// Units outside `session::shell_units()` that still participate in profile filtering.
const EXTRA_PROFILE_UNITS: &[&str] = &[];

#[derive(Debug, Serialize)]
struct SetupItem {
    target: String,
    status: String,
    detail: String,
}

/// All units for which `lamproom-session` manages `profile-skip` conditions.
pub fn managed_profile_units() -> Vec<&'static str> {
    let mut units = session::shell_units();
    for &u in EXTRA_PROFILE_UNITS {
        if !units.contains(&u) {
            units.push(u);
        }
    }
    units
}

pub fn render_dropin(unit: &str) -> String {
    let in_shell_slice = session::shell_units().contains(&unit);
    let mut unit_lines = vec![format!(
        "ConditionPathExists=!%t/lamproom/profile-skip/{unit}"
    )];
    let mut svc_lines = Vec::new();
    if in_shell_slice {
        svc_lines.push("Slice=session-lamproom.slice");
    }
    if unit == "gantry.service" {
        unit_lines.push("Wants=lamproom-stage2-ready.service".into());
        unit_lines.push("After=lamproom-stage2-ready.service".into());
    } else if unit == "points.service" {
        unit_lines.push("After=coupler.service wireplumber.service".into());
        svc_lines.push(
            "ExecStartPre=-/usr/bin/lamproom-session _wait-dep coupler.service coupler/coupler.sock",
        );
    }

    let mut out = String::from("[Unit]\n");
    for line in unit_lines {
        out.push_str(&line);
        out.push('\n');
    }
    if !svc_lines.is_empty() {
        out.push_str("\n[Service]\n");
        for line in svc_lines {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

pub fn setup_cli(args: &[String]) -> Result<i32> {
    let mut apply = false;
    let mut as_json = false;
    for arg in args {
        match arg.as_str() {
            "--apply" => apply = true,
            "--json" => as_json = true,
            "-h" | "--help" => {
                println!("usage: lamproom-session setup [--apply] [--json]");
                return Ok(0);
            }
            other => bail!("unknown flag '{other}' for setup"),
        }
    }

    let cfg_dir = user_config_dir().context("cannot determine ~/.config")?;
    let unit_root = cfg_dir.join("systemd/user");
    let mut items = Vec::new();
    let mut changed = false;

    for unit in managed_profile_units() {
        let dropin = unit_root
            .join(format!("{unit}.d"))
            .join("10-lamproom-session.conf");
        let want = render_dropin(unit);
        let current = std::fs::read_to_string(&dropin).ok();
        if current.as_deref() == Some(want.as_str()) {
            items.push(SetupItem {
                target: format!("{unit}.d/10-lamproom-session.conf"),
                status: "ok".into(),
                detail: "slice/profile/order drop-in up to date".into(),
            });
        } else if apply {
            session::write_atomic(&dropin, want.as_bytes())?;
            changed = true;
            items.push(SetupItem {
                target: format!("{unit}.d/10-lamproom-session.conf"),
                status: "applied".into(),
                detail: "wrote slice/profile/order drop-in".into(),
            });
        } else {
            items.push(SetupItem {
                target: format!("{unit}.d/10-lamproom-session.conf"),
                status: "pending".into(),
                detail: "would write slice/profile/order drop-in".into(),
            });
        }
    }

    if let Some(cfg_path) = SessionConfig::config_path() {
        if cfg_path.exists() {
            items.push(SetupItem {
                target: cfg_path.display().to_string(),
                status: "ok".into(),
                detail: "exists".into(),
            });
        } else if apply {
            let sample = default_session_toml();
            session::write_atomic(&cfg_path, sample.as_bytes())?;
            items.push(SetupItem {
                target: cfg_path.display().to_string(),
                status: "applied".into(),
                detail: "wrote default session.toml".into(),
            });
        } else {
            items.push(SetupItem {
                target: cfg_path.display().to_string(),
                status: "pending".into(),
                detail: "would write default session.toml".into(),
            });
        }
    }

    if apply && changed {
        let _ = util::systemctl_user_quiet(&["daemon-reload"]);
    }

    if as_json {
        println!("{}", serde_json::to_string_pretty(&items)?);
    } else {
        for it in &items {
            println!("  {:<8} {:<44} {}", it.status, it.target, it.detail);
        }
        if !apply && items.iter().any(|i| i.status == "pending") {
            println!("\nrun `lamproom-session setup --apply` to apply these changes.");
        }
    }
    Ok(0)
}

fn user_config_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| Path::new(&h).join(".config")))
}

fn default_session_toml() -> &'static str {
    r#"compositor = "niri"
default_profile = "desk"
gpu = "auto"

[outputs]
expected_min = 1
settle_ms = 250
timeout_ms = 8000

[security]
revoke_grants_on_logout = true
grace_close_secs = 4
logbook_flush_secs = 20

[profiles.desk]
wallpaper = true
bar = true
bar_hidden = false

[profiles.game]
wallpaper = false
bar = true
bar_hidden = true
layover_hold = "4h"
include_services = ["points.service", "lineside.service", "layover.service", "coupler.service"]

[profiles.safe]
wallpaper = false
bar = false
bar_hidden = true
"#
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_expected_dropins_for_gantry_points_and_daypress() {
        let managed = managed_profile_units();
        assert!(managed.contains(&"daypress.service"));
        assert!(!managed.contains(&"voxtype.service"));

        let g = render_dropin("gantry.service");
        assert!(g.contains("ConditionPathExists=!%t/lamproom/profile-skip/gantry.service"));
        assert!(g.contains("Slice=session-lamproom.slice"));
        assert!(g.contains("Wants=lamproom-stage2-ready.service"));
        assert!(g.contains("After=lamproom-stage2-ready.service"));

        let p = render_dropin("points.service");
        assert!(p.contains("Slice=session-lamproom.slice"));
        assert!(p.contains(
            "ExecStartPre=-/usr/bin/lamproom-session _wait-dep coupler.service coupler/coupler.sock"
        ));

        let d = render_dropin("daypress.service");
        assert!(d.contains("ConditionPathExists=!%t/lamproom/profile-skip/daypress.service"));
        assert!(d.contains("Slice=session-lamproom.slice"));
    }
}

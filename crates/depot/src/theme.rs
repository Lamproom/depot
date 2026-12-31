//! `lamproom theme [<nord|gruvbox|catppuccin|tokyo-night|rose-pine|kanagawa|paper|latte|next|flip|daypress>] [--no-wallpaper] [--json]`

use crate::prefs::ThemePrefs;
use crate::proc;
use anyhow::{Context, Result, bail};
use bar_anchor::palette::{self, ThemeId};
use serde::Serialize;
use std::process::Command;

#[derive(Debug, Serialize)]
struct ThemeOutput {
    theme: String,
    light: bool,
    bar_anchor_file: Option<String>,
    gantry: String,
    daypress: String,
    /// Qt, KDE and GTK settings; only when a theme was set.
    #[serde(skip_serializing_if = "Option::is_none")]
    toolkits: Option<String>,
}

pub fn run(args: &[String]) -> Result<i32> {
    let mut no_wallpaper = false;
    let mut as_json = false;
    let mut name: Option<String> = None;

    for arg in args {
        match arg.as_str() {
            "--no-wallpaper" => no_wallpaper = true,
            "--json" => as_json = true,
            "-h" | "--help" => {
                println!(
                    "usage: lamproom theme [<nord|gruvbox|catppuccin|tokyo-night|rose-pine|kanagawa|paper|latte|next|flip|daypress>] [--no-wallpaper] [--json]"
                );
                return Ok(0);
            }
            s if s.starts_with('-') => bail!("unknown flag '{s}' for lamproom theme"),
            s if name.is_none() => name = Some(s.to_owned()),
            other => bail!("unexpected argument '{other}'"),
        }
    }

    let Some(requested) = name else {
        let active = palette::active_theme();
        let dp = proc::detect_daypress_theme();
        let out = ThemeOutput {
            theme: active.as_str().into(),
            light: active.is_light(),
            bar_anchor_file: palette::theme_json_path().map(|p| p.display().to_string()),
            gantry: gantry_current_theme().unwrap_or_else(|| "not running".into()),
            daypress: dp
                .map(|t| t.as_str().to_owned())
                .unwrap_or_else(|| "unknown".into()),
            toolkits: None,
        };
        if as_json {
            println!("{}", serde_json::to_string_pretty(&out)?);
        } else {
            println!("suite    : {}", out.theme);
            println!("gantry   : {}", out.gantry);
            println!("daypress : {}", out.daypress);
            if let Some(f) = &out.bar_anchor_file {
                println!("file     : {f}");
            }
        }
        return Ok(0);
    };

    let key = requested.trim().to_ascii_lowercase();
    let from_daypress = key == "daypress";
    let mut prefs = ThemePrefs::load();
    let current = palette::active_theme();
    let target = if from_daypress {
        proc::detect_daypress_theme().unwrap_or(ThemeId::Nord)
    } else if key == "next" {
        current.next()
    } else if key == "flip" {
        prefs.flip_target(current)
    } else {
        ThemeId::parse(&requested).with_context(|| {
            format!(
                "unknown theme '{requested}' (expected nord, gruvbox, catppuccin, tokyo-night, rose-pine, kanagawa, paper, latte, next, flip, or daypress)"
            )
        })?
    };

    prefs.record(target);
    let _ = prefs.save();
    let json_path = palette::write_active(target)?;
    if cfg!(target_os = "linux")
        && std::env::var_os("BAR_ANCHOR_STATE_DIR").is_none()
        && palette::compositor_owns_scrim()
    {
        let cfg = bar_anchor::config::Config::load();
        if cfg.scrim_enabled() {
            if let Err(e) = depot_hw::niri::write_scrim_dropin(&cfg) {
                eprintln!("lamproom: warning: failed to write {e:#}");
            }
            if let Err(e) = depot_hw::niri::reload_scrim_compositor() {
                eprintln!("lamproom: warning: failed to reload compositor: {e:#}");
            }
        }
    }
    let toolkits_status = depot_core::toolkits::sync_active(None);

    let gantry_status = if proc::gantry_socket_path().is_some_and(|p| proc::socket_alive(&p))
        && proc::find_in_path("gantry").is_some()
    {
        if query_gantry_theme().as_deref() == Some("lamproom") {
            "following (lamproom)".into()
        } else {
            match Command::new("gantry")
                .args(["theme", target.as_str()])
                .output()
            {
                Ok(o) if o.status.success() => format!("updated ({})", target.as_str()),
                Ok(o) => format!("error ({})", String::from_utf8_lossy(&o.stderr).trim()),
                Err(e) => format!("error ({e})"),
            }
        }
    } else {
        "skipped (not running)".into()
    };

    let daypress_status = if from_daypress {
        format!("source ({})", target.as_str())
    } else if no_wallpaper {
        "skipped (--no-wallpaper)".into()
    } else if proc::find_in_path("daypress").is_some() {
        match Command::new("daypress")
            .args(["theme", target.daypress_name()])
            .output()
        {
            Ok(o) if o.status.success() => format!("updated ({})", target.daypress_name()),
            Ok(o) => format!("error ({})", String::from_utf8_lossy(&o.stderr).trim()),
            Err(e) => format!("error ({e})"),
        }
    } else {
        "skipped (not installed)".into()
    };

    let out = ThemeOutput {
        theme: target.as_str().into(),
        light: target.is_light(),
        bar_anchor_file: Some(json_path.display().to_string()),
        gantry: gantry_status,
        daypress: daypress_status,
        toolkits: Some(toolkits_status),
    };
    if as_json {
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else {
        println!("theme    : {}", out.theme);
        println!("drawers  : wrote {} (+ palette.css)", json_path.display());
        println!("gantry   : {}", out.gantry);
        println!("daypress : {}", out.daypress);
        println!("toolkits : {}", out.toolkits.as_deref().unwrap_or_default());
    }
    Ok(0)
}

fn gantry_current_theme() -> Option<String> {
    if !proc::gantry_socket_path().is_some_and(|p| proc::socket_alive(&p)) {
        return None;
    }
    query_gantry_theme()
}

fn query_gantry_theme() -> Option<String> {
    let out = Command::new("gantry")
        .args(["status", "--json"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let val: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    val.get("theme")?.as_str().map(str::to_owned)
}

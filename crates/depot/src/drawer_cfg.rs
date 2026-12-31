//! `lamproom scale` and `lamproom scrim`: manage suite-wide `bar-anchor` drawer settings.

use anyhow::{Context, Result, bail};
use bar_anchor::config::{self, Config, Scale, ScrimMode};
use serde::Serialize;

#[derive(Debug, Serialize)]
struct DrawerConfigOutput {
    scale: String,
    scale_factor: f64,
    auto_width: bool,
    scrim: String,
    panel_alpha: f64,
    config_file: Option<String>,
}

impl DrawerConfigOutput {
    fn from_config(cfg: &Config, path: Option<String>) -> Self {
        Self {
            scale: cfg.scale.as_str(),
            scale_factor: cfg.scale.factor(),
            auto_width: cfg.auto_width,
            scrim: cfg.scrim.as_str().to_owned(),
            panel_alpha: cfg.clamped_panel_alpha(),
            config_file: path,
        }
    }
}

#[derive(Debug, PartialEq)]
struct ScaleArgs {
    value: Option<String>,
    auto_width: Option<bool>,
    as_json: bool,
    help: bool,
}

#[derive(Debug, PartialEq)]
struct ScrimArgs {
    value: Option<String>,
    as_json: bool,
    help: bool,
}

fn parse_scale_args(args: &[String]) -> Result<ScaleArgs> {
    let mut parsed = ScaleArgs {
        value: None,
        auto_width: None,
        as_json: false,
        help: false,
    };
    for arg in args {
        match arg.as_str() {
            "--auto-width" => parsed.auto_width = Some(true),
            "--no-auto-width" => parsed.auto_width = Some(false),
            "--json" => parsed.as_json = true,
            "-h" | "--help" => parsed.help = true,
            s if s.starts_with('-') => bail!("unknown flag '{s}' for lamproom scale"),
            s if parsed.value.is_none() => parsed.value = Some(s.to_owned()),
            other => bail!("unexpected argument '{other}'"),
        }
    }
    Ok(parsed)
}

fn parse_scrim_args(args: &[String]) -> Result<ScrimArgs> {
    let mut parsed = ScrimArgs {
        value: None,
        as_json: false,
        help: false,
    };
    for arg in args {
        match arg.as_str() {
            "--json" => parsed.as_json = true,
            "-h" | "--help" => parsed.help = true,
            s if s.starts_with('-') => bail!("unknown flag '{s}' for lamproom scrim"),
            s if parsed.value.is_none() => parsed.value = Some(s.to_owned()),
            other => bail!("unexpected argument '{other}'"),
        }
    }
    Ok(parsed)
}

fn resolve_scale(current: Scale, raw: &str) -> Result<Scale> {
    let key = raw.trim().to_ascii_lowercase();
    if key == "next" {
        return Ok(current.next());
    }
    Scale::parse(raw).with_context(|| {
        format!("unknown scale '{raw}' (expected default, comfort, large, next, or 0.8..=1.6)")
    })
}

fn resolve_scrim(current: ScrimMode, raw: &str) -> Result<ScrimMode> {
    let key = raw.trim().to_ascii_lowercase();
    if key == "next" {
        return Ok(current.next());
    }
    ScrimMode::parse(raw)
        .with_context(|| format!("unknown scrim '{raw}' (expected off, subtle, strong, or next)"))
}

fn print_output(out: &DrawerConfigOutput, as_json: bool) -> Result<()> {
    if as_json {
        println!("{}", serde_json::to_string_pretty(out)?);
    } else {
        println!("scale      : {} ({}x)", out.scale, out.scale_factor);
        println!("auto_width : {}", out.auto_width);
        println!("scrim      : {}", out.scrim);
        println!("alpha      : {}", out.panel_alpha);
        if let Some(f) = &out.config_file {
            println!("file       : {f}");
        }
    }
    Ok(())
}

pub fn run_scale(args: &[String]) -> Result<i32> {
    let parsed = parse_scale_args(args)?;
    if parsed.help {
        println!(
            "usage: lamproom scale [<default|comfort|large|next|0.8..1.6>] [--auto-width|--no-auto-width] [--json]"
        );
        return Ok(0);
    }

    let mut cfg = Config::load();
    let changed = parsed.value.is_some() || parsed.auto_width.is_some();
    if let Some(raw) = &parsed.value {
        cfg.scale = resolve_scale(cfg.scale, raw)?;
    }
    if let Some(auto) = parsed.auto_width {
        cfg.auto_width = auto;
    }

    let path = if changed {
        Some(cfg.apply()?.display().to_string())
    } else {
        config::config_path().map(|p| p.display().to_string())
    };
    let out = DrawerConfigOutput::from_config(&cfg, path);
    print_output(&out, parsed.as_json)?;
    Ok(0)
}

pub fn run_scrim(args: &[String]) -> Result<i32> {
    let parsed = parse_scrim_args(args)?;
    if parsed.help {
        println!("usage: lamproom scrim [<off|subtle|strong|next>] [--json]");
        return Ok(0);
    }

    let mut cfg = Config::load();
    let path = if let Some(raw) = &parsed.value {
        cfg.scrim = resolve_scrim(cfg.scrim, raw)?;
        let saved = cfg.apply()?;
        if cfg!(target_os = "linux") {
            let isolated_cfg = std::env::var_os("BAR_ANCHOR_CONFIG").is_some_and(|v| !v.is_empty());
            let has_state_ov =
                std::env::var_os("LAMPROOM_COMPOSITOR_STATE_DIR").is_some_and(|v| !v.is_empty());
            if (!isolated_cfg || has_state_ov)
                && let Err(e) = depot_hw::niri::write_scrim_dropin(cfg.scrim)
            {
                eprintln!("lamproom: warning: failed to write {e:#}");
            }
            if !isolated_cfg && let Err(e) = depot_hw::niri::reload_scrim_compositor() {
                eprintln!("lamproom: warning: failed to reload compositor: {e:#}");
            }
        }
        Some(saved.display().to_string())
    } else {
        config::config_path().map(|p| p.display().to_string())
    };
    let out = DrawerConfigOutput::from_config(&cfg, path);
    print_output(&out, parsed.as_json)?;
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(raw: &[&str]) -> Vec<String> {
        raw.iter().map(|v| (*v).to_owned()).collect()
    }

    #[test]
    fn parses_scale_and_scrim_args() {
        assert_eq!(
            parse_scale_args(&s(&["comfort", "--no-auto-width", "--json"])).unwrap(),
            ScaleArgs {
                value: Some("comfort".into()),
                auto_width: Some(false),
                as_json: true,
                help: false,
            }
        );
        assert!(parse_scale_args(&s(&["--bogus"])).is_err());
        assert!(parse_scale_args(&s(&["comfort", "extra"])).is_err());

        assert_eq!(
            parse_scrim_args(&s(&["subtle", "--json"])).unwrap(),
            ScrimArgs {
                value: Some("subtle".into()),
                as_json: true,
                help: false,
            }
        );
        assert!(parse_scrim_args(&s(&["--bogus"])).is_err());
    }

    #[test]
    fn resolves_scale_and_scrim_values() {
        assert_eq!(
            resolve_scale(Scale::Default, "next").unwrap(),
            Scale::Comfort
        );
        assert_eq!(resolve_scale(Scale::Comfort, "next").unwrap(), Scale::Large);
        assert_eq!(resolve_scale(Scale::Large, "next").unwrap(), Scale::Default);
        assert_eq!(
            resolve_scale(Scale::Default, "1.2").unwrap(),
            Scale::Custom(1.2)
        );
        assert!(resolve_scale(Scale::Default, "3.0").is_err());

        assert_eq!(
            resolve_scrim(ScrimMode::Off, "next").unwrap(),
            ScrimMode::Subtle
        );
        assert_eq!(
            resolve_scrim(ScrimMode::Subtle, "strong").unwrap(),
            ScrimMode::Strong
        );
        assert!(resolve_scrim(ScrimMode::Strong, "heavy").is_err());
    }
}

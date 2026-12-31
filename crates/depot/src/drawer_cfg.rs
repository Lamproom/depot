//! `lamproom scale` and `lamproom scrim`: manage suite-wide `bar-anchor` drawer settings.

use anyhow::{Context, Result, bail};
use bar_anchor::config::{self, Config, MAX_SCRIM_DARKNESS, Scale, ScrimMode};
use serde::Serialize;

#[derive(Debug, Serialize)]
struct DrawerConfigOutput {
    scale: String,
    scale_factor: f64,
    auto_width: bool,
    scrim: String,
    scrim_enabled: bool,
    scrim_darkness: f64,
    scrim_blur: f64,
    panel_alpha: f64,
    config_file: Option<String>,
}

impl DrawerConfigOutput {
    fn from_config(cfg: &Config, path: Option<String>) -> Self {
        let light = bar_anchor::palette::active_theme().is_light();
        Self {
            scale: cfg.scale.as_str(),
            scale_factor: cfg.scale.factor(),
            auto_width: cfg.auto_width,
            scrim: cfg.scrim.as_str().to_owned(),
            scrim_enabled: cfg.scrim_enabled(),
            scrim_darkness: cfg.effective_scrim_darkness(light),
            scrim_blur: cfg.effective_scrim_blur(),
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
    darkness: Option<f64>,
    blur: Option<f64>,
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

fn parse_ratio_or_percent(raw: &str, max: f64, label: &str) -> Result<f64> {
    let trimmed = raw.trim();
    let max_pct = (max * 100.0).round();
    let fraction = if let Some(num) = trimmed.strip_suffix('%') {
        let pct: f64 = num
            .trim()
            .parse()
            .with_context(|| format!("invalid {label} '{raw}'"))?;
        if !pct.is_finite() || !(0.0..=max_pct).contains(&pct) {
            bail!("{label} '{raw}' out of range (expected 0%..={max_pct:.0}%)");
        }
        pct / 100.0
    } else {
        let val: f64 = trimmed
            .parse()
            .with_context(|| format!("invalid {label} '{raw}'"))?;
        if !val.is_finite() || val < 0.0 {
            bail!("{label} '{raw}' out of range (expected 0..={max} or 0%..={max_pct:.0}%)");
        }
        if val <= max {
            val
        } else if val <= max_pct && trimmed.parse::<u32>().is_ok() {
            val / 100.0
        } else {
            bail!("{label} '{raw}' out of range (expected 0..={max} or 0%..={max_pct:.0}%)");
        }
    };
    Ok((fraction * 100.0).round() / 100.0)
}

fn parse_scrim_args(args: &[String]) -> Result<ScrimArgs> {
    let mut parsed = ScrimArgs {
        value: None,
        darkness: None,
        blur: None,
        as_json: false,
        help: false,
    };
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => parsed.as_json = true,
            "-h" | "--help" => parsed.help = true,
            "--darkness" => {
                i += 1;
                let Some(raw) = args.get(i) else {
                    bail!("missing value for --darkness");
                };
                parsed.darkness =
                    Some(parse_ratio_or_percent(raw, MAX_SCRIM_DARKNESS, "darkness")?);
            }
            "--blur" => {
                i += 1;
                let Some(raw) = args.get(i) else {
                    bail!("missing value for --blur");
                };
                parsed.blur = Some(parse_ratio_or_percent(raw, 1.0, "blur")?);
            }
            s if s.starts_with('-') => bail!("unknown flag '{s}' for lamproom scrim"),
            s if parsed.value.is_none() => parsed.value = Some(s.to_owned()),
            other => bail!("unexpected argument '{other}'"),
        }
        i += 1;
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

fn apply_scrim_action(cfg: &mut Config, raw: &str) -> Result<()> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "on" | "true" | "enabled" => cfg.scrim = ScrimMode::Strong,
        "off" | "none" | "false" | "disabled" => cfg.scrim = ScrimMode::Off,
        "toggle" => {
            cfg.scrim = if cfg.scrim_enabled() {
                ScrimMode::Off
            } else {
                ScrimMode::Strong
            };
        }
        "subtle" | "light" | "soft" => {
            cfg.scrim = ScrimMode::Subtle;
            cfg.scrim_darkness = None;
        }
        "strong" | "full" => {
            cfg.scrim = ScrimMode::Strong;
            cfg.scrim_darkness = None;
        }
        "next" => {
            cfg.scrim = cfg.scrim.next();
            if cfg.scrim != ScrimMode::Off {
                cfg.scrim_darkness = None;
            }
        }
        _ => bail!("unknown scrim '{raw}' (expected on, off, toggle, subtle, strong, or next)"),
    }
    Ok(())
}

fn print_output(out: &DrawerConfigOutput, as_json: bool) -> Result<()> {
    if as_json {
        println!("{}", serde_json::to_string_pretty(out)?);
    } else {
        println!("scale      : {} ({}x)", out.scale, out.scale_factor);
        println!("auto_width : {}", out.auto_width);
        println!(
            "scrim      : {} ({})",
            if out.scrim_enabled { "on" } else { "off" },
            out.scrim
        );
        println!("darkness   : {:.0}%", out.scrim_darkness * 100.0);
        println!("blur       : {:.0}%", out.scrim_blur * 100.0);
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
        println!(
            "usage: lamproom scrim [on|off|toggle|subtle|strong|next] [--darkness <0..80%|0..0.8>] [--blur <0..100%|0..1>] [--json]"
        );
        return Ok(0);
    }

    let mut cfg = Config::load();
    let changed = parsed.value.is_some() || parsed.darkness.is_some() || parsed.blur.is_some();
    let blur_changed = parsed.value.is_some() || parsed.blur.is_some();
    let scrim_dropin_dirty =
        blur_changed || (parsed.darkness.is_some() && bar_anchor::palette::compositor_owns_scrim());
    if let Some(raw) = &parsed.value {
        apply_scrim_action(&mut cfg, raw)?;
    }
    if let Some(d) = parsed.darkness {
        cfg.scrim_darkness = Some(d);
    }
    if let Some(b) = parsed.blur {
        cfg.scrim_blur = Some(b);
    }
    let path = if changed {
        let saved = cfg.apply()?;
        if cfg!(target_os = "linux") && scrim_dropin_dirty {
            let isolated_cfg = std::env::var_os("BAR_ANCHOR_CONFIG").is_some_and(|v| !v.is_empty());
            let has_state_ov =
                std::env::var_os("LAMPROOM_COMPOSITOR_STATE_DIR").is_some_and(|v| !v.is_empty());
            if (!isolated_cfg || has_state_ov)
                && let Err(e) = depot_hw::niri::write_scrim_dropin(&cfg)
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
            parse_scrim_args(&s(&["on", "--darkness", "35%", "--blur", "60", "--json"])).unwrap(),
            ScrimArgs {
                value: Some("on".into()),
                darkness: Some(0.35),
                blur: Some(0.6),
                as_json: true,
                help: false,
            }
        );
        assert_eq!(
            parse_scrim_args(&s(&["toggle", "--darkness", "0.4", "--blur", "0.5"])).unwrap(),
            ScrimArgs {
                value: Some("toggle".into()),
                darkness: Some(0.4),
                blur: Some(0.5),
                as_json: false,
                help: false,
            }
        );
        assert!(parse_scrim_args(&s(&["--darkness", "90%"])).is_err());
        assert!(parse_scrim_args(&s(&["--blur", "120"])).is_err());
        assert!(parse_scrim_args(&s(&["--darkness"])).is_err());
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

        let mut cfg = Config {
            scrim: ScrimMode::Off,
            scrim_darkness: Some(0.35),
            scrim_blur: Some(0.65),
            ..Config::default()
        };
        apply_scrim_action(&mut cfg, "on").unwrap();
        assert_eq!(cfg.scrim, ScrimMode::Strong);
        assert_eq!(cfg.scrim_darkness, Some(0.35));
        assert_eq!(cfg.scrim_blur, Some(0.65));

        apply_scrim_action(&mut cfg, "toggle").unwrap();
        assert_eq!(cfg.scrim, ScrimMode::Off);
        assert_eq!(cfg.scrim_darkness, Some(0.35));

        apply_scrim_action(&mut cfg, "subtle").unwrap();
        assert_eq!(cfg.scrim, ScrimMode::Subtle);
        assert_eq!(cfg.scrim_darkness, None);

        assert!(apply_scrim_action(&mut cfg, "heavy").is_err());
    }
}

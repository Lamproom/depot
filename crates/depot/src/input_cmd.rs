//! `lamproom input`: manage keyboard, pointer, touchpad, and focus policy.

use anyhow::{Context, Result, bail};
use depot_hw::input_probe::probe_inputs;
use depot_hw::model::{AccelProfile, HardwareConfig, TrackLayout};
use depot_hw::status::HwBarStatus;
use depot_hw::{BackendKind, detect_backend, niri};

pub fn run(args: &[String]) -> Result<i32> {
    let Some(sub) = args.first().map(String::as_str) else {
        return run_show(&[]);
    };
    let rest = &args[1..];
    match sub {
        "show" | "status" => run_show(rest),
        "init" => run_init(rest),
        "set" => run_set(rest),
        "apply" => run_apply(rest),
        "conflicts" => run_conflicts(rest),
        "-h" | "--help" | "help" => {
            print_help();
            Ok(0)
        }
        other => bail!("unknown input subcommand '{other}'; run 'lamproom input --help'"),
    }
}

fn print_help() {
    println!(
        "usage: lamproom input <command>\n\n\
         Commands:\n  \
           show [--json]         Print current input config and detected hardware\n  \
           init [--write]        Import existing compositor input block into hardware.toml\n  \
           set [flags...]        Update input settings and apply immediately\n  \
           apply                 Validate and write drop-in, then reload compositor\n  \
           conflicts [--json]    Check compositor config for inline conflicts\n"
    );
}

fn run_show(args: &[String]) -> Result<i32> {
    let as_json = args.iter().any(|a| a == "--json");
    let cfg = HardwareConfig::load();
    let backend = detect_backend().ok();
    let inp = cfg.resolve_input(backend.as_deref());
    let probed = probe_inputs();
    if as_json {
        let doc = serde_json::json!({
            "input": inp,
            "devices": probed,
        });
        println!("{}", serde_json::to_string_pretty(&doc)?);
        return Ok(0);
    }
    let k = &inp.keyboard;
    let m = &inp.mouse;
    let f = &inp.focus;
    println!("keyboard:");
    if !probed.keyboards.is_empty() {
        let names: Vec<&str> = probed.keyboards.iter().map(|d| d.name.as_str()).collect();
        println!("  devices      : {}", names.join(", "));
    }
    println!("  layout       : {}", k.layout);
    if let Some(opt) = &k.options {
        println!("  options      : {opt}");
    }
    println!(
        "  repeat       : {} ms delay, {} /s",
        k.repeat_delay, k.repeat_rate
    );
    println!("  numlock      : {}", k.numlock);
    println!("  track_layout : {}", k.track_layout.as_str());
    println!("mouse:");
    if !probed.mice.is_empty() {
        let names: Vec<&str> = probed.mice.iter().map(|d| d.name.as_str()).collect();
        println!("  devices      : {}", names.join(", "));
    }
    println!(
        "  accel        : {} ({:.2})",
        m.accel_profile.as_str(),
        m.accel_speed
    );
    println!("  natural      : {}", m.natural_scroll);
    println!("touchpads      : {}", probed.touchpads.len());
    println!("focus:");
    println!("  ffm          : {}", f.focus_follows_mouse);
    println!(
        "  max_scroll   : {}",
        f.max_scroll_amount_pct
            .map(|p| format!("{p}%"))
            .unwrap_or_else(|| "any".into())
    );
    println!("  warp_mouse   : {}", f.warp_mouse_to_focus);
    Ok(0)
}

fn run_init(args: &[String]) -> Result<i32> {
    let write = args.iter().any(|a| a == "--write");
    let backend = detect_backend()?;
    let imported = match (backend.kind(), backend.main_config_path()) {
        (BackendKind::Niri | BackendKind::Lamproom, Some(path)) => {
            niri::import_input_from_config(&path)
        }
        _ => HardwareConfig::load().input_or_default(),
    };
    let rendered = backend.compile_input(&imported);
    if !write {
        print!("{rendered}");
        eprintln!("# dry-run: pass --write to save hardware.toml and compile drop-in");
        return Ok(0);
    }

    let mut cfg = HardwareConfig::load_strict_default()?;
    cfg.input = Some(imported);
    cfg.sanitize();
    let dropin = backend.validate_and_write_input(cfg.input.as_ref().expect("input set"))?;
    let cfg_path = cfg.save()?;
    let conflicts = depot_hw::backend::active_conflicts(backend.as_ref(), &cfg);
    let _ = HwBarStatus::update(|st| {
        st.validation_error = None;
        st.conflict_summary = conflicts
            .first()
            .map(|c| format!("{}: {}", c.key, c.detail));
    });
    println!("saved config : {}", cfg_path.display());
    println!("wrote dropin : {}", dropin.display());
    Ok(0)
}

fn run_set(args: &[String]) -> Result<i32> {
    let backend = detect_backend()?;
    let mut cfg = HardwareConfig::load_strict_default()?;
    let mut inp = cfg.resolve_input(Some(backend.as_ref()));
    let mut i = 0;
    while i < args.len() {
        let flag = args[i].as_str();
        let next = |idx: &mut usize| -> Result<String> {
            *idx += 1;
            args.get(*idx)
                .cloned()
                .with_context(|| format!("{flag} requires a value"))
        };
        match flag {
            "--layout" => inp.keyboard.layout = next(&mut i)?,
            "--variant" => {
                let v = next(&mut i)?;
                inp.keyboard.variant = (!v.is_empty()).then_some(v);
            }
            "--options" => {
                let v = next(&mut i)?;
                inp.keyboard.options = (!v.is_empty()).then_some(v);
            }
            "--repeat-delay" => {
                inp.keyboard.repeat_delay = next(&mut i)?.parse().context("invalid ms")?;
            }
            "--repeat-rate" => {
                inp.keyboard.repeat_rate = next(&mut i)?.parse().context("invalid rate")?;
            }
            "--numlock" => inp.keyboard.numlock = parse_bool(&next(&mut i)?)?,
            "--track-layout" => {
                let v = next(&mut i)?;
                inp.keyboard.track_layout = match v.to_ascii_lowercase().as_str() {
                    "global" => TrackLayout::Global,
                    "window" => TrackLayout::Window,
                    _ => bail!("expected global or window"),
                };
            }
            "--accel-profile" => {
                let v = next(&mut i)?;
                inp.mouse.accel_profile =
                    AccelProfile::parse(&v).context("expected adaptive or flat")?;
            }
            "--accel-speed" => {
                inp.mouse.accel_speed = next(&mut i)?.parse().context("invalid speed")?;
            }
            "--natural-scroll" => {
                inp.mouse.natural_scroll = parse_bool(&next(&mut i)?)?;
            }
            "--left-handed" => inp.mouse.left_handed = parse_bool(&next(&mut i)?)?,
            "--middle-emulation" => {
                inp.mouse.middle_emulation = parse_bool(&next(&mut i)?)?;
            }
            "--focus-follows-mouse" => {
                inp.focus.focus_follows_mouse = parse_bool(&next(&mut i)?)?;
            }
            "--max-scroll-amount" => {
                let v = next(&mut i)?;
                if v.eq_ignore_ascii_case("any") || v.eq_ignore_ascii_case("none") {
                    inp.focus.max_scroll_amount_pct = None;
                } else {
                    let pct: u8 = v
                        .trim_end_matches('%')
                        .parse()
                        .context("expected 0..100 or any")?;
                    inp.focus.max_scroll_amount_pct = Some(pct.min(100));
                }
            }
            "--warp-mouse-to-focus" => {
                inp.focus.warp_mouse_to_focus = parse_bool(&next(&mut i)?)?;
            }
            "-h" | "--help" => {
                print_help();
                return Ok(0);
            }
            other => bail!("unknown flag '{other}'"),
        }
        i += 1;
    }

    cfg.input = Some(inp);
    cfg.sanitize();
    if let Err(e) = backend.apply_input_live(cfg.input.as_ref().expect("input set")) {
        let _ = HwBarStatus::update(|st| st.validation_error = Some(e.to_string()));
        return Err(e);
    }
    cfg.save()?;
    let conflicts = depot_hw::backend::active_conflicts(backend.as_ref(), &cfg);
    let _ = HwBarStatus::update(|st| {
        st.validation_error = None;
        st.conflict_summary = conflicts
            .first()
            .map(|c| format!("{}: {}", c.key, c.detail));
    });
    println!("applied input settings");
    Ok(0)
}

fn run_apply(_args: &[String]) -> Result<i32> {
    let mut cfg = HardwareConfig::load_strict_default()?;
    let backend = detect_backend()?;
    let inp = cfg.resolve_input(Some(backend.as_ref()));
    let was_unset = cfg.input.is_none();
    if was_unset {
        cfg.input = Some(inp);
        cfg.sanitize();
    }
    let active_inp = cfg.input.as_ref().expect("input resolved");
    if let Err(e) = backend.apply_input_live(active_inp) {
        let _ = HwBarStatus::update(|st| st.validation_error = Some(e.to_string()));
        return Err(e);
    }
    if was_unset {
        cfg.save()?;
    }
    let conflicts = depot_hw::backend::active_conflicts(backend.as_ref(), &cfg);
    let _ = HwBarStatus::update(|st| {
        st.validation_error = None;
        st.conflict_summary = conflicts
            .first()
            .map(|c| format!("{}: {}", c.key, c.detail));
    });
    println!("applied input settings");
    Ok(0)
}

fn run_conflicts(args: &[String]) -> Result<i32> {
    let as_json = args.iter().any(|a| a == "--json");
    let backend = detect_backend()?;
    let conflicts = backend.detect_conflicts();
    if as_json {
        println!("{}", serde_json::to_string_pretty(&conflicts)?);
        return Ok(if conflicts.is_empty() { 0 } else { 1 });
    }
    if conflicts.is_empty() {
        println!("no conflicts found");
        return Ok(0);
    }
    for c in &conflicts {
        let loc = if c.line > 0 {
            format!("{}:{}", c.file.display(), c.line)
        } else {
            c.file.display().to_string()
        };
        println!("{loc}: {} - {}", c.key, c.detail);
    }
    Ok(1)
}

fn parse_bool(raw: &str) -> Result<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "on" | "true" | "1" | "yes" => Ok(true),
        "off" | "false" | "0" | "no" => Ok(false),
        _ => bail!("expected on/off or true/false, got '{raw}'"),
    }
}

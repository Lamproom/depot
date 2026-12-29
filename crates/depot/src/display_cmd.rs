//! `lamproom display`: manage monitors, hotplug profiles, rollback guard, and watcher.

use anyhow::{Context, Result, bail};
use depot_hw::model::{DEFAULT_REVERT_SECS, HardwareConfig, OutputRule};
use depot_hw::profile::{
    find_matching_profile_preferring, profile_from_live, resolve_profile_for_live,
};
use depot_hw::status::HwBarStatus;
use depot_hw::{detect_backend, guard, watch};
use serde::Serialize;

#[derive(Debug, Serialize)]
struct DisplayListOutput {
    compositor: String,
    active_profile: Option<String>,
    matched_profile: Option<String>,
    auto_switch: bool,
    pending_revert_secs: Option<u64>,
    outputs: Vec<bar_anchor::OutputInfo>,
    workspace_pins: std::collections::BTreeMap<String, Vec<String>>,
    conflicts: Vec<depot_hw::ConfigConflict>,
}

pub fn run(args: &[String]) -> Result<i32> {
    let Some(sub) = args.first().map(String::as_str) else {
        print_help();
        return Ok(0);
    };
    let rest = &args[1..];
    match sub {
        "list" | "ls" | "status" => run_list(rest),
        "init" => run_init(rest),
        "apply" => run_apply(rest),
        "confirm" | "keep" => run_confirm(rest),
        "revert" => run_revert(rest),
        "profile" | "profiles" => run_profile(rest),
        "commit-guard" => run_commit_guard(rest),
        "watch" => run_watch(rest),
        "-h" | "--help" | "help" => {
            print_help();
            Ok(0)
        }
        other => bail!("unknown display subcommand '{other}'; run 'lamproom display --help'"),
    }
}

fn print_help() {
    println!(
        "usage: lamproom display <command>\n\n\
         Commands:\n  \
           list [--json]          List connected outputs, modes, pins, and conflicts\n  \
           init [--write]         Capture live outputs into hardware.toml and compile drop-in\n  \
           apply [--profile NAME] [--timeout SECS] [--no-confirm]\n                         \
                                  Apply profile with 15s rollback guard (default)\n  \
           confirm [--token TOK]  Keep pending display changes and persist to disk\n  \
           revert [--token TOK]   Revert pending display changes immediately\n  \
           profile list|save <name>|delete <name>|auto <on|off>\n  \
           watch                  Run foreground hotplug watcher (lamproom-display.service)\n"
    );
}

fn run_list(args: &[String]) -> Result<i32> {
    let as_json = args.iter().any(|a| a == "--json");
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("usage: lamproom display list [--json]");
        return Ok(0);
    }
    let backend = detect_backend()?;
    let outputs = backend.query_outputs()?;
    let cfg = HardwareConfig::load();
    let matched = find_matching_profile_preferring(
        &cfg.displays.profiles,
        &outputs,
        cfg.displays.active_profile.as_deref(),
    )
    .map(|p| p.name.clone());
    let pending = guard::PendingDisplayTx::load()
        .map(|tx| tx.secs_left())
        .filter(|&s| s > 0);
    let out = DisplayListOutput {
        compositor: backend.version_label(),
        active_profile: cfg.displays.active_profile.clone(),
        matched_profile: matched,
        auto_switch: cfg.displays.auto_switch,
        pending_revert_secs: pending,
        outputs,
        workspace_pins: backend.workspace_pins(),
        conflicts: backend.detect_conflicts(),
    };
    if as_json {
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else {
        println!("compositor  : {}", out.compositor);
        println!(
            "profile     : {} (auto-switch: {})",
            out.matched_profile
                .as_deref()
                .or(out.active_profile.as_deref())
                .unwrap_or("unmatched"),
            if out.auto_switch { "on" } else { "off" }
        );
        if let Some(secs) = out.pending_revert_secs {
            println!("pending     : awaiting confirmation ({secs}s left)");
        }
        println!("\noutputs ({}):", out.outputs.len());
        for o in &out.outputs {
            let state = if o.enabled { "on" } else { "off" };
            let cur = o
                .modes
                .iter()
                .find(|m| m.current)
                .map(|m| m.format_kdl())
                .unwrap_or_else(|| "-".into());
            let edid = match (o.make.as_str(), o.model.as_str()) {
                (mk, md)
                    if mk.is_empty()
                        || mk.eq_ignore_ascii_case("unknown")
                        || md.is_empty()
                        || md.eq_ignore_ascii_case("unknown") =>
                {
                    "EDID: Unknown"
                }
                _ => o.model.as_str(),
            };
            let pins = out
                .workspace_pins
                .get(&o.name)
                .map(|v| format!("  ws=[{}]", v.join(",")))
                .unwrap_or_default();
            println!(
                "  {:<10} {:<3}  {:<20}  scale={:<4}  pos=({},{})  vrr={}  {}{}",
                o.name,
                state,
                cur,
                o.scale,
                o.x,
                o.y,
                if !o.vrr_supported {
                    "n/a"
                } else if o.vrr_enabled {
                    "on"
                } else {
                    "off"
                },
                edid,
                pins
            );
        }
        if !out.conflicts.is_empty() {
            println!("\nconfig conflicts ({}):", out.conflicts.len());
            for c in &out.conflicts {
                let loc = if c.line > 0 {
                    format!("{}:{}", c.file.display(), c.line)
                } else {
                    c.file.display().to_string()
                };
                println!("  {loc}: {} ({})", c.key, c.detail);
            }
        }
    }
    Ok(0)
}

fn run_init(args: &[String]) -> Result<i32> {
    let write = args.iter().any(|a| a == "--write");
    let mut name = "default".to_owned();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--write" => {}
            "--profile" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    bail!("--profile requires a name");
                };
                name = v.clone();
            }
            "-h" | "--help" => {
                println!("usage: lamproom display init [--profile <name>] [--write]");
                return Ok(0);
            }
            other => bail!("unknown flag '{other}'"),
        }
        i += 1;
    }

    let backend = detect_backend()?;
    let outputs = backend.query_outputs()?;
    let profile = profile_from_live(&name, &outputs);
    let kdl = backend.compile_displays(&profile.outputs);

    if !write {
        print!("{kdl}");
        eprintln!(
            "# dry-run: pass --write to save hardware.toml and {}",
            backend
                .displays_dropin_path()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "drop-in".into())
        );
        return Ok(0);
    }

    let mut cfg = HardwareConfig::load_strict_default()?;
    cfg.upsert_profile(profile.clone());
    cfg.displays.active_profile = Some(name.clone());
    cfg.sanitize();
    let dropin = backend.validate_and_write_displays(&profile.outputs)?;
    let cfg_path = cfg.save()?;
    let conflicts = depot_hw::backend::active_conflicts(backend.as_ref(), &cfg);
    let _ = HwBarStatus::update(|st| {
        st.active_profile = Some(name.clone());
        st.validation_error = None;
        st.conflict_summary = conflicts
            .first()
            .map(|c| format!("{}: {}", c.key, c.detail));
    });
    println!("saved config : {}", cfg_path.display());
    println!("wrote dropin : {}", dropin.display());
    if !conflicts.is_empty() {
        println!("\ninclude snippet for your compositor config:");
        print!("{}", backend.include_snippet());
    }
    Ok(0)
}

fn run_apply(args: &[String]) -> Result<i32> {
    let mut profile_name: Option<String> = None;
    let mut timeout_secs = DEFAULT_REVERT_SECS;
    let mut no_confirm = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--profile" => {
                i += 1;
                profile_name = Some(args.get(i).context("--profile requires a name")?.clone());
            }
            "--timeout" => {
                i += 1;
                let raw = args.get(i).context("--timeout requires seconds")?;
                timeout_secs = raw.parse().context("invalid --timeout value")?;
            }
            "--no-confirm" => no_confirm = true,
            "-h" | "--help" => {
                println!(
                    "usage: lamproom display apply [--profile <name>] [--timeout <secs>] [--no-confirm]"
                );
                return Ok(0);
            }
            other => bail!("unknown flag '{other}'"),
        }
        i += 1;
    }

    let backend = detect_backend()?;
    let cfg = HardwareConfig::load_strict_default()?;
    let live = backend.query_outputs()?;
    let profile = match profile_name {
        Some(n) => cfg
            .find_profile(&n)
            .with_context(|| format!("profile '{n}' not found in hardware.toml"))?,
        None => find_matching_profile_preferring(
            &cfg.displays.profiles,
            &live,
            cfg.displays.active_profile.as_deref(),
        )
        .context("no configured profile matches currently connected outputs")?,
    };
    let rules: Vec<OutputRule> = resolve_profile_for_live(profile, &live).with_context(|| {
        format!(
            "profile '{}' does not match connected outputs",
            profile.name
        )
    })?;

    if no_confirm {
        let dropin = backend.validate_and_write_displays(&rules)?;
        backend.apply_outputs_transient(&rules)?;
        let _ = HwBarStatus::update(|st| {
            st.active_profile = Some(profile.name.clone());
            st.validation_error = None;
        });
        println!("applied '{}' ({})", profile.name, dropin.display());
        return Ok(0);
    }

    let summary = format!("Apply profile '{}'", profile.name);
    let tx = guard::begin_transaction(
        backend.as_ref(),
        rules,
        Some(profile.name.clone()),
        summary,
        timeout_secs,
    )?;
    println!(
        "applied '{}' transiently; reverting in {}s unless you run:\n  lamproom display confirm --token {}",
        profile.name, tx.timeout_secs, tx.token
    );
    Ok(0)
}

fn run_confirm(args: &[String]) -> Result<i32> {
    let mut token: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--token" => {
                i += 1;
                token = Some(args.get(i).context("--token requires a value")?.clone());
            }
            "-h" | "--help" => {
                println!("usage: lamproom display confirm [--token <tok>]");
                return Ok(0);
            }
            other => bail!("unknown flag '{other}'"),
        }
        i += 1;
    }
    let backend = detect_backend()?;
    let tx = guard::confirm_transaction(backend.as_ref(), token.as_deref())?;
    println!("kept display changes ({})", tx.summary);
    Ok(0)
}

fn run_revert(args: &[String]) -> Result<i32> {
    let mut token: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--token" => {
                i += 1;
                token = Some(args.get(i).context("--token requires a value")?.clone());
            }
            "-h" | "--help" => {
                println!("usage: lamproom display revert [--token <tok>]");
                return Ok(0);
            }
            other => bail!("unknown flag '{other}'"),
        }
        i += 1;
    }
    let backend = detect_backend()?;
    let tx = guard::revert_transaction(backend.as_ref(), token.as_deref())?;
    println!("reverted display changes ({})", tx.summary);
    Ok(0)
}

fn run_profile(args: &[String]) -> Result<i32> {
    let Some(sub) = args.first().map(String::as_str) else {
        let cfg = HardwareConfig::load();
        for p in &cfg.displays.profiles {
            let mark = if cfg.displays.active_profile.as_deref() == Some(p.name.as_str()) {
                "*"
            } else {
                " "
            };
            println!("{mark} {} ({} outputs)", p.name, p.outputs.len());
        }
        return Ok(0);
    };
    let rest = &args[1..];
    match sub {
        "list" | "ls" => run_profile(&[]),
        "save" => {
            let name = rest
                .first()
                .context("usage: lamproom display profile save <name>")?;
            let backend = detect_backend()?;
            let outputs = backend.query_outputs()?;
            let mut cfg = HardwareConfig::load_strict_default()?;
            cfg.upsert_profile(profile_from_live(name, &outputs));
            cfg.displays.active_profile = Some(name.clone());
            let path = cfg.save()?;
            println!("saved profile '{name}' to {}", path.display());
            Ok(0)
        }
        "delete" | "rm" => {
            let name = rest
                .first()
                .context("usage: lamproom display profile delete <name>")?;
            let mut cfg = HardwareConfig::load_strict_default()?;
            if !cfg.remove_profile(name) {
                bail!("profile '{name}' not found");
            }
            cfg.save()?;
            println!("deleted profile '{name}'");
            Ok(0)
        }
        "auto" => {
            let val = rest
                .first()
                .context("usage: lamproom display profile auto <on|off>")?;
            let enabled = match val.to_ascii_lowercase().as_str() {
                "on" | "true" | "1" => true,
                "off" | "false" | "0" => false,
                _ => bail!("expected 'on' or 'off'"),
            };
            let mut cfg = HardwareConfig::load_strict_default()?;
            cfg.displays.auto_switch = enabled;
            cfg.save()?;
            println!("auto-switch: {}", if enabled { "on" } else { "off" });
            Ok(0)
        }
        other => bail!("unknown profile subcommand '{other}'"),
    }
}

fn run_commit_guard(args: &[String]) -> Result<i32> {
    let mut token: Option<String> = None;
    let mut timeout_secs = DEFAULT_REVERT_SECS;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--token" => {
                i += 1;
                token = Some(args.get(i).context("--token requires a value")?.clone());
            }
            "--timeout" => {
                i += 1;
                let raw = args.get(i).context("--timeout requires seconds")?;
                timeout_secs = raw.parse().context("invalid --timeout value")?;
            }
            other => bail!("unknown flag '{other}'"),
        }
        i += 1;
    }
    let token = token.context("--token is required")?;
    let backend = detect_backend()?;
    guard::run_commit_guard(backend.as_ref(), &token, timeout_secs)?;
    Ok(0)
}

fn run_watch(args: &[String]) -> Result<i32> {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("usage: lamproom display watch");
        return Ok(0);
    }
    let backend = detect_backend()?;
    watch::run_watch(backend.as_ref())?;
    Ok(0)
}

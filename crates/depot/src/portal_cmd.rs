//! `lamproom portal <status|grants|revoke|release|trigger|doctor>`

use anyhow::{Result, bail};
use depot_core::portal::ipc::PortalCtlRequest;
use depot_core::portal::{PortalGrants, PortalStatus, PortalsConf, ipc};

pub fn run(args: &[String]) -> Result<i32> {
    let Some(sub) = args.first().map(String::as_str) else {
        print_help();
        return Ok(0);
    };
    let rest = &args[1..];
    match sub {
        "status" => cmd_status(rest),
        "grants" => cmd_grants(rest),
        "revoke" => cmd_revoke(rest),
        "release" => cmd_release(rest),
        "trigger" => cmd_trigger(rest),
        "doctor" => cmd_doctor(),
        "-h" | "--help" | "help" => {
            print_help();
            Ok(0)
        }
        other => bail!("unknown portal subcommand '{other}'; run 'lamproom portal --help'"),
    }
}

fn print_help() {
    println!(
        "usage: lamproom portal <subcommand>\n\n\
         Subcommands:\n  \
           status [--json]                   Show live portal daemon state, theme sync, and holds\n  \
           grants [--json]                   List persisted GlobalShortcuts grants\n  \
           revoke <app_id> [<shortcut_id>]   Revoke shortcut grant(s) and reload Niri\n  \
           release <handle>                  Release an active inhibit hold\n  \
           trigger <app_id> <shortcut_id> [--release]\n                                             \
                                             Fire a GlobalShortcuts activation (used by niri-shortcuts.kdl)\n  \
           doctor                            Check portal routing, daemon health, and shortcuts include\n"
    );
}

fn cmd_status(args: &[String]) -> Result<i32> {
    let as_json = args.iter().any(|a| a == "--json");
    let (live, status) = match ipc::ctl_request(&PortalCtlRequest::Status) {
        Ok(r) if r.ok => (true, r.status.unwrap_or_default()),
        _ => (false, PortalStatus::load()),
    };
    if as_json {
        let doc = serde_json::json!({
            "running": live,
            "status": status,
        });
        println!("{}", serde_json::to_string_pretty(&doc)?);
        return Ok(if live { 0 } else { 1 });
    }
    println!(
        "portal daemon:  {} (pid={}, version={})",
        if live { "active" } else { "offline" },
        status.pid,
        if status.version.is_empty() {
            "n/a"
        } else {
            &status.version
        }
    );
    println!(
        "settings sync:  theme={}, color-scheme={}, accent=({:.2}, {:.2}, {:.2}), scale={:.2}x (mirror={})",
        status.active_theme,
        status.color_scheme,
        status.accent_rgb[0],
        status.accent_rgb[1],
        status.accent_rgb[2],
        status.text_scaling_factor,
        status.sync_drawer_scale
    );
    println!(
        "shortcuts:      {} bound, include={}, kdl_valid={}, suppressed_locked={}",
        status.shortcuts_count,
        status.shortcuts_include_present,
        status.shortcuts_kdl_valid,
        status.suppressed_while_locked
    );
    if let Some(err) = status.shortcuts_error.as_deref() {
        println!("shortcut error: {err}");
    }
    println!("active inhibits: {}", status.active_inhibits.len());
    for inh in &status.active_inhibits {
        println!(
            "  {} flags={} reason={} ({})",
            inh.app_id, inh.flags, inh.reason, inh.handle
        );
    }
    Ok(if live { 0 } else { 1 })
}

fn cmd_grants(args: &[String]) -> Result<i32> {
    let as_json = args.iter().any(|a| a == "--json");
    let grants = PortalGrants::load();
    if as_json {
        println!("{}", serde_json::to_string_pretty(&grants)?);
        return Ok(0);
    }
    if grants.shortcuts.is_empty() {
        println!("no persisted global shortcut grants.");
        return Ok(0);
    }
    for (app, list) in &grants.shortcuts {
        for g in list {
            println!("{app:<28} {:<20} {:<16} {}", g.id, g.chord, g.description);
        }
    }
    Ok(0)
}

fn cmd_revoke(args: &[String]) -> Result<i32> {
    let Some(app_id) = args.first() else {
        bail!("usage: lamproom portal revoke <app_id> [<shortcut_id>]");
    };
    let shortcut_id = args.get(1).cloned();
    let reply = ipc::ctl_request(&PortalCtlRequest::RevokeShortcut {
        app_id: app_id.clone(),
        shortcut_id,
    })?;
    if !reply.ok {
        bail!("{}", reply.error.unwrap_or_else(|| "revoke failed".into()));
    }
    println!("{}", reply.message.unwrap_or_else(|| "revoked".into()));
    Ok(0)
}

fn cmd_release(args: &[String]) -> Result<i32> {
    let Some(handle) = args.first() else {
        bail!("usage: lamproom portal release <handle>");
    };
    let reply = ipc::ctl_request(&PortalCtlRequest::ReleaseInhibit {
        handle: handle.clone(),
    })?;
    if !reply.ok {
        bail!("{}", reply.error.unwrap_or_else(|| "release failed".into()));
    }
    println!("released {handle}");
    Ok(0)
}

fn cmd_trigger(args: &[String]) -> Result<i32> {
    let Some(app_id) = args.first() else {
        bail!("usage: lamproom portal trigger <app_id> <shortcut_id> [--release]");
    };
    let Some(shortcut_id) = args.get(1) else {
        bail!("usage: lamproom portal trigger <app_id> <shortcut_id> [--release]");
    };
    let release = args.iter().any(|a| a == "--release");
    let reply = ipc::ctl_request(&PortalCtlRequest::Trigger {
        app_id: app_id.clone(),
        shortcut_id: shortcut_id.clone(),
        release,
    })?;
    if !reply.ok {
        bail!("{}", reply.error.unwrap_or_else(|| "trigger failed".into()));
    }
    if let Some(msg) = reply.message {
        println!("{msg}");
    }
    Ok(0)
}

fn cmd_doctor() -> Result<i32> {
    let mut ok = true;
    match ipc::ctl_request(&PortalCtlRequest::Status) {
        Ok(r) if r.ok => println!("ok    daemon   lamproom-portal active"),
        _ => {
            ok = false;
            println!("fail  daemon   lamproom-portal not responding on portal.sock");
        }
    }
    match PortalsConf::load() {
        Some(conf) => {
            let s = conf.effective_backend("Settings");
            if s.first().map(String::as_str) == Some("lamproom") {
                println!("ok    routing  Settings={}", s.join(";"));
            } else {
                ok = false;
                println!(
                    "warn  routing  Settings={} (expected lamproom)",
                    s.join(";")
                );
            }
        }
        None => {
            ok = false;
            println!("warn  routing  no niri-portals.conf found");
        }
    }
    let grants = PortalGrants::load();
    if !grants.shortcuts.is_empty() {
        let has_inc = depot_hw::niri::main_config_path()
            .filter(|p| p.exists())
            .is_some_and(|p| depot_hw::niri::has_shortcuts_include(&p));
        if has_inc {
            println!("ok    shortcuts niri-shortcuts.kdl included in config.kdl");
        } else {
            ok = false;
            println!(
                "warn  shortcuts add `{}` to config.kdl",
                depot_hw::niri::shortcuts_include_line()
            );
        }
    }
    Ok(if ok { 0 } else { 1 })
}

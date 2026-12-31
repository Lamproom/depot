//! `lamproom`: meta-CLI and bar lamp for the Lamproom suite.

mod bar;
mod defaults_cmd;
mod display_cmd;
mod doctor;
mod drawer_cfg;
mod input_cmd;
mod portal_cmd;
mod session_cmd;
mod setup;
mod status;
mod theme;
mod toggle;

pub(crate) use depot_core::{prefs, proc};

use anyhow::{Result, bail};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            eprintln!("error: {e:#}");
            std::process::exit(1);
        }
    }
}

fn run(args: &[String]) -> Result<i32> {
    let Some(sub) = args.first().map(String::as_str) else {
        print_help();
        return Ok(0);
    };
    let rest = &args[1..];
    match sub {
        "bar" => bar::run(rest),
        "toggle" | "show" | "hide" => toggle::run(sub, rest),
        "doctor" => doctor::run(rest),
        "status" => status::run(rest),
        "theme" => theme::run(rest),
        "scale" => drawer_cfg::run_scale(rest),
        "scrim" => drawer_cfg::run_scrim(rest),
        "display" | "displays" => display_cmd::run(rest),
        "input" => input_cmd::run(rest),
        "portal" | "portals" => portal_cmd::run(rest),
        "defaults" | "mime" => defaults_cmd::run(rest),
        "setup" => setup::run(rest),
        "session" => session_cmd::run(rest),
        "-V" | "--version" | "version" => {
            println!("lamproom {}", env!("CARGO_PKG_VERSION"));
            Ok(0)
        }
        "-h" | "--help" | "help" => {
            print_help();
            Ok(0)
        }
        other => bail!("unknown command '{other}'; run 'lamproom --help'"),
    }
}

fn print_help() {
    println!(
        "lamproom {} - meta-CLI and theme lamp for the Lamproom suite\n\n\
         Usage:\n  \
           lamproom bar        Waybar/Gantry JSON stream for the theme lamp\n  \
           lamproom toggle [--tab theme|displays|input|portals|defaults|suite] [--center]\n                      \
                               Open or close the lamproom-board workbench drawer\n  \
           lamproom display <list|init|apply|confirm|revert|profile|watch>\n                      \
                               Manage monitor layouts, hotplug profiles, and 15s rollback\n  \
           lamproom input <show|init|set|apply|conflicts>\n                      \
                               Manage keyboard, pointer, touchpad, and focus policy\n  \
           lamproom portal <status|grants|revoke|release|trigger|doctor>\n                      \
                               Manage the Lamproom XDG Desktop Portal backend and shortcuts\n  \
           lamproom defaults <list|get|set|apps|apply|prune|doctor|export|route|open>\n                      \
                               Manage XDG default apps and browser profile routing (alias: mime)\n  \
           lamproom doctor [--json] [--fast] [--mime] [--app <id>]\n                      \
                               Run shared suite checks and parallel per-app doctors\n  \
           lamproom status [--json]\n                      \
                               Show active theme, bar host, drawers, daemons, and RSS\n  \
           lamproom theme [<name|next|flip|daypress>] [--no-wallpaper] [--json]\n                      \
                               Print or sync suite palette (nord, gruvbox, catppuccin,\n                      \
                               tokyo-night, rose-pine, kanagawa, paper, latte)\n  \
           lamproom scale [<default|comfort|large|next|0.8..1.6>] [--auto-width|--no-auto-width] [--json]\n                      \
                               Print or set suite drawer font/layout scale and auto-width\n  \
           lamproom scrim [on|off|toggle|subtle|strong|next] [--darkness <0..80%|0..0.8>] [--blur <0..100%|0..1>] [--json]\n                      \
                               Print or set suite drawer scrim toggle, darkness, and blur\n  \
           lamproom setup [--apply] [--app <id>]\n                      \
                               Inspect or enable suite user services and print manual steps\n  \
           lamproom session <start|stop|preflight|status|timeline|reload|mode|run|setup>\n                      \
                               Manage the Lamproom Wayland session lifecycle\n  \
           lamproom --version  Print version\n",
        env!("CARGO_PKG_VERSION")
    );
}

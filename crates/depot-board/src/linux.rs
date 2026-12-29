//! Linux startup for `lamproom-board`: single instance socket, drawer group,
//! file watches on theme, drawer, and hardware state files, and clean SIGTERM exit.

use crate::drawer::{Board, Msg, Tab};
use crate::portals_tab::PortalsSubView;
use crate::prefs::ThemePrefs;
use bar_anchor::config;
use bar_anchor::control::{self, Claim};
use bar_anchor::palette;
use bar_anchor::{Anchor, boot};
use depot_core::defaults::DefaultsEnv;
use depot_core::portal::{
    portal_config_path, portal_grants_path, portal_status_path, portals_conf_path,
};
use depot_hw::model::{hardware_config_path, hw_status_path, pending_display_path};
use gtk::prelude::*;
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, SystemTime};

const IDLE_EXIT_TIMEOUT: Duration = Duration::from_secs(600);

#[derive(Deserialize)]
struct ControlMsg {
    cmd: String,
    #[serde(default)]
    anchor: Option<Anchor>,
    #[serde(default)]
    tab: Option<String>,
}

struct CliOpts {
    anchor: Option<Anchor>,
    shot: Option<String>,
    tab: Option<Tab>,
    sub: Option<PortalsSubView>,
    portal_dialog: Option<String>,
    fixture: Option<String>,
}

fn parse_args(args: &[String]) -> Result<CliOpts, i32> {
    let usage = |msg: &str| {
        eprintln!("lamproom-board: {msg}");
        Err(2)
    };
    let mut opts = CliOpts {
        anchor: None,
        shot: None,
        tab: None,
        sub: None,
        portal_dialog: None,
        fixture: None,
    };
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                println!(
                    "lamproom-board [--tab theme|displays|input|portals|defaults|suite] [--anchor <json>] [--portal-dialog <kind>] [--fixture <path.json>] [--shot <out.png>]"
                );
                return Err(0);
            }
            "--portal-dialog" => {
                i += 1;
                let Some(kind) = args.get(i).filter(|a| !a.starts_with('-')) else {
                    return usage("--portal-dialog needs a dialog kind");
                };
                opts.portal_dialog = Some(kind.clone());
            }
            "--fixture" => {
                i += 1;
                let Some(path) = args.get(i).filter(|a| !a.starts_with('-')) else {
                    return usage("--fixture needs a JSON file path");
                };
                opts.fixture = Some(path.clone());
            }
            "--tab" => {
                i += 1;
                let Some(raw) = args.get(i) else {
                    return usage("--tab needs a name");
                };
                match Tab::parse_target(raw) {
                    Some((t, sub)) => {
                        opts.tab = Some(t);
                        opts.sub = sub;
                    }
                    None => return usage(&format!("unknown tab `{raw}`")),
                }
            }
            "--anchor" => {
                i += 1;
                let Some(raw) = args.get(i) else {
                    return usage("--anchor needs JSON");
                };
                match serde_json::from_str(raw) {
                    Ok(a) => opts.anchor = a,
                    Err(e) => return usage(&format!("--anchor: {e}")),
                }
            }
            "--shot" => {
                i += 1;
                let Some(out) = args.get(i).filter(|a| !a.starts_with('-')) else {
                    return usage("--shot needs an output file");
                };
                opts.shot = Some(out.clone());
            }
            other => return usage(&format!("unknown flag `{other}`")),
        }
        i += 1;
    }
    Ok(opts)
}

fn is_isolated() -> bool {
    std::env::var_os("BAR_ANCHOR_RUNTIME_DIR").is_some_and(|v| !v.is_empty())
}

fn runtime_dir() -> PathBuf {
    depot_hw::model::runtime_dir()
}

fn watched_files() -> Vec<PathBuf> {
    let denv = DefaultsEnv::from_process();
    [
        palette::theme_json_path(),
        config::config_path(),
        ThemePrefs::prefs_path(),
        hardware_config_path(),
        Some(pending_display_path()),
        Some(hw_status_path()),
        portal_config_path(),
        portal_grants_path(),
        Some(portal_status_path()),
        portals_conf_path(),
        Some(denv.mimeapps_path()),
        Some(denv.xdg_terminals_path()),
        Some(denv.defaults_toml_path()),
    ]
    .into_iter()
    .flatten()
    .collect()
}

fn saved_since(out: &Path, t: SystemTime) -> bool {
    std::fs::metadata(out)
        .and_then(|m| m.modified())
        .is_ok_and(|m| m >= t)
}

pub fn run() -> i32 {
    if boot::version_flag("lamproom-board", env!("CARGO_PKG_VERSION")) {
        return 0;
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let CliOpts {
        anchor,
        shot,
        tab,
        sub,
        portal_dialog,
        fixture,
    } = match parse_args(&args) {
        Ok(o) => o,
        Err(code) => return code,
    };

    if let Some(kind) = portal_dialog {
        return crate::portal_dialogs::run(&kind, fixture, shot);
    }

    let rt = runtime_dir();
    let server = if shot.is_some() {
        None
    } else {
        let sock = rt.join("board.sock");
        let lock = rt.join("board.lock");
        match control::claim(&sock, &lock) {
            Ok(Claim::Ours(server)) => Some(server),
            Ok(Claim::Taken) => {
                let tab_str = match (tab, sub) {
                    (_, Some(PortalsSubView::Defaults)) => Some("defaults"),
                    (t, _) => t.map(Tab::as_str),
                };
                let show = serde_json::json!({
                    "cmd": "show",
                    "anchor": anchor,
                    "tab": tab_str,
                });
                return control::hand_over(&sock, &show);
            }
            Err(e) => {
                eprintln!("lamproom-board: control socket: {e}");
                return 1;
            }
        }
    };

    let started = SystemTime::now();
    let shot_out = shot.as_ref().map(PathBuf::from);
    let app = boot::application("io.github.nathanielinman.LamproomTheme");
    let (tx, rx) = async_channel::unbounded::<Msg>();

    boot::on_activate_once(&app, move |app| {
        let board = Board::new(app, shot.is_some(), tab.unwrap_or(Tab::Theme), sub);
        boot::on_terminate({
            let (board, app) = (board.clone(), app.clone());
            move || board.quit(&app)
        });
        if let Some(out) = shot {
            board.shoot(out.into(), app.clone());
            return;
        }

        board.enable_idle_exit(app, IDLE_EXIT_TIMEOUT);
        let drawers = (!is_isolated())
            .then(|| {
                boot::join_drawers_when("lamproom", board.open_flag(), &tx, || {
                    Msg::OtherDrawerOpened
                })
            })
            .flatten();
        if let Some(server) = server {
            let tx = tx.clone();
            server.serve(move |c: ControlMsg| {
                let msg = match c.cmd.as_str() {
                    "refresh" => Msg::Refresh,
                    _ => {
                        let (tab, sub) = match c.tab.as_deref().and_then(Tab::parse_target) {
                            Some((t, s)) => (Some(t), s),
                            None => (None, None),
                        };
                        Msg::Control {
                            cmd: c.cmd,
                            anchor: c.anchor,
                            tab,
                            sub,
                        }
                    }
                };
                tx.send_blocking(msg).is_ok()
            });
        }
        let watches = boot::watch_files(watched_files(), {
            let board = Rc::downgrade(&board);
            move || {
                if let Some(b) = board.upgrade() {
                    b.handle(Msg::Refresh);
                }
            }
        });

        board.handle(Msg::Control {
            cmd: "show".into(),
            anchor,
            tab,
            sub,
        });
        let b = board.clone();
        boot::run_loop(rx, (drawers, watches), move |msg| b.handle(msg));
    });

    let code: i32 = app.run_with_args::<&str>(&[]).into();
    match shot_out {
        Some(out) if !saved_since(&out, started) => code.max(1),
        _ => code,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(raw: &[&str]) -> Result<CliOpts, i32> {
        parse_args(&raw.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn parses_shot_tab_and_refuses_bad_args() {
        let parsed = parse(&["--tab", "displays", "--shot", "out.png"]).unwrap();
        assert_eq!(parsed.tab, Some(Tab::Displays));
        assert_eq!(parsed.shot.as_deref(), Some("out.png"));
        assert!(parse(&[]).is_ok());
        assert_eq!(parse(&["--tab", "nope"]).err(), Some(2));
        assert_eq!(parse(&["--shot"]).err(), Some(2));
        assert_eq!(parse(&["--unknown"]).err(), Some(2));
    }
}

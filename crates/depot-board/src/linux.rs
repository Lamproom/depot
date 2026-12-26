//! Linux startup for `lamproom-board`: single instance socket, drawer group,
//! file watches on `theme.json`, `config.toml`, and `prefs.json`, and clean SIGTERM exit.

use crate::drawer::{Board, Msg};
use crate::prefs::ThemePrefs;
use bar_anchor::config;
use bar_anchor::control::{self, Claim};
use bar_anchor::palette;
use bar_anchor::{Anchor, boot};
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
}

struct CliOpts {
    anchor: Option<Anchor>,
    shot: Option<String>,
}

fn parse_args(args: &[String]) -> Result<CliOpts, i32> {
    let usage = |msg: &str| {
        eprintln!("lamproom-board: {msg}");
        Err(2)
    };
    let mut opts = CliOpts {
        anchor: None,
        shot: None,
    };
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                println!("lamproom-board [--anchor <json>] [--shot <out.png>]");
                return Err(0);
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
    if let Some(ov) = std::env::var_os("BAR_ANCHOR_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(ov).join("lamproom");
    }
    std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(|d| PathBuf::from(d).join("lamproom"))
        .unwrap_or_else(|| std::env::temp_dir().join("lamproom"))
}

fn watched_files() -> Vec<PathBuf> {
    [
        palette::theme_json_path(),
        config::config_path(),
        ThemePrefs::prefs_path(),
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
    let CliOpts { anchor, shot } = match parse_args(&args) {
        Ok(o) => o,
        Err(code) => return code,
    };

    let rt = runtime_dir();
    let server = if shot.is_some() {
        None
    } else {
        let sock = rt.join("board.sock");
        let lock = rt.join("board.lock");
        match control::claim(&sock, &lock) {
            Ok(Claim::Ours(server)) => Some(server),
            Ok(Claim::Taken) => {
                let show = serde_json::json!({ "cmd": "show", "anchor": anchor });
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
        let board = Board::new(app, shot.is_some());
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
                    _ => Msg::Control {
                        cmd: c.cmd,
                        anchor: c.anchor,
                    },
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
    fn parses_shot_and_refuses_bad_args() {
        assert_eq!(
            parse(&["--shot", "out.png"]).unwrap().shot.as_deref(),
            Some("out.png")
        );
        assert!(parse(&[]).is_ok());
        assert_eq!(parse(&["--shot"]).err(), Some(2));
        assert_eq!(parse(&["--unknown"]).err(), Some(2));
    }
}

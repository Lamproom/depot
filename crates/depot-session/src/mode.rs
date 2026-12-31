//! Live session mode switching (`lamproom-session mode [desk|game|safe]`).

use crate::util;
use anyhow::{Result, bail};
use depot_core::session::SessionConfig;
use serde::Serialize;
use std::process::{Command, Stdio};

#[derive(Debug, Serialize)]
struct ModeOutput {
    mode: String,
    layover: String,
    gantry: String,
}

pub fn run_cli(args: &[String]) -> Result<i32> {
    let mut as_json = false;
    let mut requested: Option<String> = None;

    for arg in args {
        match arg.as_str() {
            "--json" => as_json = true,
            "-h" | "--help" => {
                println!("usage: lamproom-session mode [<desk|game|safe|name>] [--json]");
                return Ok(0);
            }
            s if s.starts_with('-') => bail!("unknown flag '{s}' for mode"),
            s if requested.is_none() => requested = Some(s.to_owned()),
            other => bail!("unexpected argument '{other}'"),
        }
    }

    let cfg = SessionConfig::load();
    let Some(target) = requested else {
        let user_env = depot_core::proc::query_user_environment();
        let current = user_env
            .get("LAMPROOM_SESSION_PROFILE")
            .cloned()
            .or_else(|| std::env::var("LAMPROOM_SESSION_PROFILE").ok())
            .or_else(|| {
                depot_core::session::timeline_path()
                    .and_then(|p| depot_core::session::read_timeline(&p))
                    .map(|t| t.profile)
            })
            .unwrap_or_else(|| cfg.default_profile.clone());
        let out = ModeOutput {
            mode: current,
            layover: "unchanged".into(),
            gantry: "unchanged".into(),
        };
        if as_json {
            println!("{}", serde_json::to_string_pretty(&out)?);
        } else {
            println!("{}", out.mode);
        }
        return Ok(0);
    };

    let profile = cfg.profile(&target);
    let layover_status = apply_layover_profile(profile.layover_hold.as_deref());
    let gantry_status = if profile.bar {
        let _ = util::set_gantry_visible(!profile.bar_hidden);
        if profile.bar_hidden {
            "hidden".into()
        } else {
            "visible".into()
        }
    } else {
        "off".into()
    };

    // Update LAMPROOM_SESSION_PROFILE for subsequent queries/tools.
    let _ = util::systemctl_user(&[
        "set-environment",
        &format!("LAMPROOM_SESSION_PROFILE={target}"),
    ]);
    notify_roadbed_profile(&target);

    let out = ModeOutput {
        mode: target,
        layover: layover_status,
        gantry: gantry_status,
    };
    if as_json {
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else {
        println!(
            "mode={} layover={} gantry={}",
            out.mode, out.layover, out.gantry
        );
    }
    Ok(0)
}

fn notify_roadbed_profile_with(
    kind: Option<bar_anchor::Compositor>,
    profile: &str,
    send: impl FnOnce(&str) -> Result<String>,
) {
    if kind == Some(bar_anchor::Compositor::Roadbed) {
        let _ = send(profile);
    }
}

/// Best-effort notifies a running Roadbed compositor of the active session profile.
pub fn notify_roadbed_profile(profile: &str) {
    notify_roadbed_profile_with(
        bar_anchor::compositor_kind(),
        profile,
        bar_anchor::roadbed::set_profile,
    );
}

pub fn apply_layover_profile(hold: Option<&str>) -> String {
    if depot_core::proc::find_in_path("layover").is_none() {
        return "not installed".into();
    }
    let res = match hold {
        Some(dur) => Command::new("layover")
            .args(["hold", dur])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status(),
        None => Command::new("layover")
            .arg("release")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status(),
    };
    match (hold, res) {
        (Some(d), Ok(s)) if s.success() => format!("held ({d})"),
        (None, Ok(s)) if s.success() => "released".into(),
        _ => "skipped".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notifies_roadbed_profile_only_under_roadbed_and_ignores_errors() {
        let mut called = None;
        notify_roadbed_profile_with(Some(bar_anchor::Compositor::Roadbed), "game", |p| {
            called = Some(p.to_owned());
            Ok(p.to_owned())
        });
        assert_eq!(called.as_deref(), Some("game"));

        notify_roadbed_profile_with(Some(bar_anchor::Compositor::Roadbed), "desk", |_| {
            bail!("roadbed busy")
        });

        let mut other_called = false;
        notify_roadbed_profile_with(Some(bar_anchor::Compositor::Niri), "desk", |_| {
            other_called = true;
            Ok(String::new())
        });
        notify_roadbed_profile_with(None, "desk", |_| {
            other_called = true;
            Ok(String::new())
        });
        assert!(!other_called);
    }

    #[test]
    fn set_profile_at_sends_roadbed_profile_request() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;

        let dir =
            std::env::temp_dir().join(format!("depot-roadbed-profile-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("roadbed.wayland-1.1.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        let srv = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(&stream).read_line(&mut line).unwrap();
            stream
                .write_all(br#"{"Ok":{"RoadbedProfile":"game"}}"#)
                .unwrap();
            stream.write_all(b"\n").unwrap();
            line
        });

        let got = bar_anchor::roadbed::set_profile_at(&sock, "game").unwrap();
        assert_eq!(got, "game");
        let req: serde_json::Value = serde_json::from_str(&srv.join().unwrap()).unwrap();
        assert_eq!(
            req,
            serde_json::json!({"RoadbedProfile":{"profile":"game"}})
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}

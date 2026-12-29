//! `lamproom toggle|show|hide [--center]`: talks to `lamproom-board`.

use anyhow::{Result, bail};

#[cfg(unix)]
pub fn run(cmd: &str, args: &[String]) -> Result<i32> {
    use anyhow::Context;
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixStream;
    use std::os::unix::process::CommandExt;
    use std::path::PathBuf;
    use std::process::{Command, Stdio};
    use std::time::Duration;

    let mut center = false;
    let mut tab: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--center" => center = true,
            "--tab" => {
                i += 1;
                let Some(name) = args.get(i) else {
                    bail!("--tab requires a name (theme|displays|input|portals|defaults|suite)");
                };
                match name.as_str() {
                    "theme" | "displays" | "input" | "portals" | "portal" | "defaults" | "mime"
                    | "suite" => tab = Some(name.clone()),
                    other => {
                        bail!(
                            "unknown tab '{other}' (expected theme|displays|input|portals|defaults|suite)"
                        )
                    }
                }
            }
            "-h" | "--help" => {
                println!(
                    "usage: lamproom {cmd} [--tab theme|displays|input|portals|defaults|suite] [--center]"
                );
                return Ok(0);
            }
            other => bail!("unknown flag '{other}' for lamproom {cmd}"),
        }
        i += 1;
    }

    let sock_path = board_socket_path();
    let anchor = if cmd == "hide" {
        None
    } else {
        bar_anchor::anchor("waybar", bar_anchor::BarHint::default(), center)
    };
    let msg = serde_json::json!({ "cmd": cmd, "anchor": anchor, "tab": tab });

    if let Ok(mut sock) = UnixStream::connect(&sock_path) {
        writeln!(sock, "{msg}")?;
        let _ = sock.set_read_timeout(Some(Duration::from_secs(2)));
        let mut resp = String::new();
        let _ = BufReader::new(sock).read_line(&mut resp);
        return Ok(0);
    }

    if cmd == "hide" {
        return Ok(0);
    }

    let exe = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("lamproom-board")))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from("lamproom-board"));

    let mut command = Command::new(&exe);
    if let Some(a) = &anchor {
        command.arg("--anchor").arg(serde_json::to_string(a)?);
    }
    if let Some(t) = &tab {
        command.arg("--tab").arg(t);
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    command
        .spawn()
        .with_context(|| format!("spawning `{}`", exe.display()))?;
    Ok(0)
}

#[cfg(not(unix))]
pub fn run(_cmd: &str, _args: &[String]) -> Result<i32> {
    bail!("lamproom-board requires Linux Wayland")
}

#[cfg(unix)]
fn board_socket_path() -> std::path::PathBuf {
    if let Some(ov) = std::env::var_os("BAR_ANCHOR_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        return std::path::PathBuf::from(ov)
            .join("lamproom")
            .join("board.sock");
    }
    std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(|d| {
            std::path::PathBuf::from(d)
                .join("lamproom")
                .join("board.sock")
        })
        .unwrap_or_else(|| std::env::temp_dir().join("lamproom").join("board.sock"))
}

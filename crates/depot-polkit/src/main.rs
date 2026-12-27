//! `lamproom-polkit`: the Polkit authentication agent for Lamproom. It
//! registers with polkitd for the user's session, shows a password dialog when
//! an action needs one, and hands the password to polkit's own root helper.

#[cfg(target_os = "linux")]
mod agent;
#[cfg(target_os = "linux")]
mod dialog;
#[cfg(target_os = "linux")]
mod helper;
#[cfg(target_os = "linux")]
mod identity;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
mod queue;

use std::process::ExitCode;

const USAGE: &str = "usage: lamproom-polkit [--version] [--help]

Runs the Polkit authentication agent for this graphical session. Start it with
`systemctl --user enable --now lamproom-polkit.service`.";

fn main() -> ExitCode {
    // Answered before anything touches D-Bus, Wayland or GTK.
    match std::env::args().nth(1).as_deref() {
        None => {}
        Some("-V" | "--version") => {
            println!("lamproom-polkit {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        Some("-h" | "--help") => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Some(other) => {
            eprintln!("lamproom-polkit: unknown argument `{other}`\n{USAGE}");
            return ExitCode::from(2);
        }
    }
    #[cfg(target_os = "linux")]
    {
        linux::run()
    }
    #[cfg(not(target_os = "linux"))]
    {
        eprintln!("lamproom-polkit requires Linux Wayland with gtk4-layer-shell");
        ExitCode::from(1)
    }
}

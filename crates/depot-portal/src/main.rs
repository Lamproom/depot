//! `lamproom-portal`: resident pure-Rust XDG Desktop Portal backend for the
//! Lamproom suite (`Settings`, `AppChooser`, `Access`, `Inhibit`, and
//! `GlobalShortcuts`). Zero GTK is linked into this process; modals spawn
//! `lamproom-board --portal-dialog` on demand and exit immediately.

#[cfg(target_os = "linux")]
mod access;
#[cfg(target_os = "linux")]
mod appchooser;
#[cfg(target_os = "linux")]
mod dialog_runner;
#[cfg(target_os = "linux")]
mod inhibit;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
mod settings;
#[cfg(target_os = "linux")]
mod shortcuts;

use std::process::ExitCode;

const USAGE: &str = "usage: lamproom-portal [--version] [--help]

Serves org.freedesktop.impl.portal.desktop.lamproom (Settings, AppChooser,
Access, Inhibit, GlobalShortcuts) on the session bus.";

fn main() -> ExitCode {
    match std::env::args().nth(1).as_deref() {
        None => {}
        Some("-V" | "--version") => {
            println!("lamproom-portal {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        Some("-h" | "--help") => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Some(other) => {
            eprintln!("lamproom-portal: unknown argument `{other}`\n{USAGE}");
            return ExitCode::from(2);
        }
    }
    #[cfg(target_os = "linux")]
    {
        linux::run()
    }
    #[cfg(not(target_os = "linux"))]
    {
        eprintln!("lamproom-portal requires Linux D-Bus");
        ExitCode::from(1)
    }
}

//! `lamproom-board`: GTK4 layer-shell workbench drawer for Lamproom.

#[cfg(target_os = "linux")]
mod canvas;
#[cfg(target_os = "linux")]
mod defaults_view;
#[cfg(target_os = "linux")]
mod displays_tab;
#[cfg(target_os = "linux")]
mod drawer;
#[cfg(target_os = "linux")]
mod input_tab;
#[cfg(target_os = "linux")]
mod kit;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
mod portal_dialogs;
#[cfg(target_os = "linux")]
mod portals_tab;
#[cfg(target_os = "linux")]
use depot_core::prefs;
#[cfg(target_os = "linux")]
mod suite_tab;
#[cfg(target_os = "linux")]
mod theme_tab;

fn main() -> std::process::ExitCode {
    #[cfg(target_os = "linux")]
    {
        let code = linux::run();
        std::process::ExitCode::from(code.clamp(0, 255) as u8)
    }
    #[cfg(not(target_os = "linux"))]
    {
        eprintln!("lamproom-board requires Linux Wayland with gtk4-layer-shell");
        std::process::ExitCode::from(1)
    }
}

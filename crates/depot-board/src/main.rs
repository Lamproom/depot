//! `lamproom-board`: GTK4 layer-shell theme switcher drawer for Lamproom.

#[cfg(target_os = "linux")]
mod drawer;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
#[path = "../../depot/src/prefs.rs"]
mod prefs;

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

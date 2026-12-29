//! `lamproom session ...`: delegates to `lamproom-session` on Linux.

use anyhow::Result;

pub fn run(args: &[String]) -> Result<i32> {
    #[cfg(target_os = "linux")]
    {
        let sibling = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join("lamproom-session")))
            .filter(|p| depot_core::proc::is_executable(p));
        let sys = std::path::PathBuf::from("/usr/bin/lamproom-session");
        let bin = sibling
            .or_else(|| depot_core::proc::is_executable(&sys).then_some(sys))
            .or_else(|| depot_core::proc::find_in_path("lamproom-session"))
            .ok_or_else(|| anyhow::anyhow!("lamproom-session is not installed"))?;
        let status = std::process::Command::new(bin).args(args).status()?;
        Ok(status.code().unwrap_or(1))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = args;
        anyhow::bail!("lamproom session is only supported on Linux")
    }
}

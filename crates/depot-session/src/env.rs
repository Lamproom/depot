//! Stage 0: session lock, curated environment synthesis and export,
//! theme/GTK pre-sync, and stale socket cleanup.

use crate::util;
use anyhow::{Context, Result, bail};
use bar_anchor::palette;
use depot_core::prefs::ThemePrefs;
use depot_core::session::{self, NVIDIA_ENV_KEYS, SESSION_UNSET_KEYS, SessionConfig};
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::os::fd::AsRawFd;
use std::path::Path;
use std::process::{Command, Stdio};

/// Holds an exclusive `flock` on `$XDG_RUNTIME_DIR/lamproom/session.lock` for
/// the lifetime of `lamproom-session start`.
pub struct SessionLock {
    _file: File,
}

pub fn acquire_session_lock() -> Result<SessionLock> {
    let path = session::session_lock_path().context("XDG_RUNTIME_DIR is not set")?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&path)
        .with_context(|| format!("failed to open {}", path.display()))?;
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc != 0 {
        bail!(
            "another lamproom-session is already running (lock held: {})",
            path.display()
        );
    }
    Ok(SessionLock { _file: file })
}

pub fn current_env_map() -> BTreeMap<String, String> {
    std::env::vars().collect()
}

/// Returns NVIDIA environment keys that are not present in `env` and must be
/// explicitly unset from `systemd --user` to avoid stale values across sessions.
pub fn unused_nvidia_keys(env: &BTreeMap<String, String>) -> Vec<&'static str> {
    NVIDIA_ENV_KEYS
        .iter()
        .map(|(k, _)| *k)
        .filter(|k| !env.contains_key(*k))
        .collect()
}

/// Exports only the provided key-value pairs into `systemd --user` and D-Bus.
/// Never unsets variables, so partial exports (e.g., Wayland/IPC sockets after
/// compositor startup) preserve keys exported in Stage 0.
pub fn export_env(env: &BTreeMap<String, String>) -> Result<()> {
    let dbus = depot_core::proc::find_in_path("dbus-update-activation-environment");
    export_env_with(env, Path::new("systemctl"), dbus.as_deref())
}

fn export_env_with(
    env: &BTreeMap<String, String>,
    systemctl_bin: &Path,
    dbus_bin: Option<&Path>,
) -> Result<()> {
    if env.is_empty() {
        return Ok(());
    }
    let pairs: Vec<String> = env.iter().map(|(k, v)| format!("{k}={v}")).collect();
    let status = Command::new(systemctl_bin)
        .args(["--user", "set-environment"])
        .args(&pairs)
        .stdin(Stdio::null())
        .status()
        .context("failed to run systemctl --user set-environment")?;
    if !status.success() {
        bail!("systemctl --user set-environment exited with {status}");
    }
    if let Some(dbus) = dbus_bin {
        let _ = Command::new(dbus)
            .arg("--systemd")
            .args(&pairs)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    Ok(())
}

fn unset_env_keys(keys: &[&str]) {
    if keys.is_empty() {
        return;
    }
    let mut args = Vec::with_capacity(keys.len() + 1);
    args.push("unset-environment");
    args.extend_from_slice(keys);
    let _ = util::systemctl_user(&args);
}

/// Unsets all session-scoped and NVIDIA variables from `systemd --user`.
pub fn unset_session_env() {
    let mut keys = Vec::with_capacity(SESSION_UNSET_KEYS.len() + NVIDIA_ENV_KEYS.len());
    keys.extend_from_slice(SESSION_UNSET_KEYS);
    keys.extend(NVIDIA_ENV_KEYS.iter().map(|(k, _)| *k));
    unset_env_keys(&keys);
}

/// Ensures `theme.json` and `palette.css` exist and applies matching GTK
/// `color-scheme` and `gtk-theme` via `gsettings` before any GUI starts.
pub fn presync_theme() -> String {
    let active = palette::active_theme();
    let json_ok = palette::theme_json_path().is_some_and(|p| p.exists());
    let css_ok = palette::theme_css_path().is_some_and(|p| p.exists());
    if !json_ok || !css_ok {
        let _ = palette::write_active(active);
    }

    let _prefs = ThemePrefs::load();
    let color_scheme = if active.is_light() {
        "prefer-light"
    } else {
        "prefer-dark"
    };
    let gtk_theme = if active.is_light() {
        "Adwaita"
    } else {
        "Nordic"
    };

    if depot_core::proc::find_in_path("gsettings").is_some() {
        for (key, val) in [("color-scheme", color_scheme), ("gtk-theme", gtk_theme)] {
            let _ = Command::new("gsettings")
                .args(["set", "org.gnome.desktop.interface", key, val])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
    format!("{} ({color_scheme}, {gtk_theme})", active.as_str())
}

pub fn build_and_export(
    cfg: &SessionConfig,
    compositor: &str,
    profile: &str,
    session_id: &str,
) -> Result<(BTreeMap<String, String>, String)> {
    let gpu = session::detect_gpu();
    let host_env = current_env_map();
    let env_map = session::build_session_env(cfg, compositor, profile, session_id, gpu, &host_env);
    let unset = unused_nvidia_keys(&env_map);
    unset_env_keys(&unset);
    export_env(&env_map)?;
    let gpu_desc = format!(
        "vendor={:?}, nvidia_proprietary={}",
        gpu.vendor, gpu.nvidia_proprietary
    );
    Ok((env_map, gpu_desc))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unused_nvidia_keys_flags_omitted_keys_for_unset() {
        let empty = BTreeMap::new();
        assert_eq!(unused_nvidia_keys(&empty).len(), NVIDIA_ENV_KEYS.len());

        let mut nv = BTreeMap::new();
        for (k, v) in NVIDIA_ENV_KEYS {
            nv.insert((*k).to_owned(), (*v).to_owned());
        }
        assert!(unused_nvidia_keys(&nv).is_empty());

        nv.remove("GBM_BACKEND");
        assert_eq!(unused_nvidia_keys(&nv), vec!["GBM_BACKEND"]);
    }

    #[test]
    fn partial_export_never_unsets_nvidia_keys() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("depot-env-stub-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("calls.log");
        let stub = dir.join("systemctl");
        let script = format!("#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\n", log.display());
        std::fs::write(&stub, script).unwrap();
        let mut perms = std::fs::metadata(&stub).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&stub, perms).unwrap();

        let mut partial = BTreeMap::new();
        partial.insert("WAYLAND_DISPLAY".into(), "wayland-1".into());
        partial.insert("SWAYSOCK".into(), "/run/user/1000/sway.sock".into());
        export_env_with(&partial, &stub, None).unwrap();

        let recorded = std::fs::read_to_string(&log).unwrap();
        assert!(recorded.contains("--user set-environment"));
        assert!(recorded.contains("WAYLAND_DISPLAY=wayland-1"));
        assert!(!recorded.contains("unset-environment"));
        assert!(!recorded.contains("GBM_BACKEND"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}

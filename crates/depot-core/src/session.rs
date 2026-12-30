//! Shared session configuration, hardware GPU detection, curated environment
//! synthesis, boot timeline telemetry, crash records, and session audits.

use crate::proc::{self, UnitState};
use bar_anchor::catalog::{self, ServiceTier};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

/// Environment variables passed through from the login shell into the session.
/// Intentionally excludes shell ephemera (`_`, `PWD`, `SHLVL`, `TERM`, `MAIL`,
/// `MOTD_SHOWN`, `XDG_VTNR`).
pub const CURATED_PASSTHROUGH_KEYS: &[&str] = &[
    "PATH",
    "LANG",
    "EDITOR",
    "VISUAL",
    "PNPM_HOME",
    "ANDROID_HOME",
    "ANDROID_SDK_ROOT",
    "GRADLE_USER_HOME",
    "ANDROID_AVD_HOME",
    "XCURSOR_THEME",
    "XCURSOR_SIZE",
];

/// One cursor for Wayland, XWayland, GTK and Qt apps, unless the user set another.
pub const DEFAULT_CURSOR_THEME: &str = "Adwaita";
pub const DEFAULT_CURSOR_SIZE: &str = "24";

/// Session variables unset during clean shutdown / teardown.
pub const SESSION_UNSET_KEYS: &[&str] = &[
    "WAYLAND_DISPLAY",
    "DISPLAY",
    "ROADBED_SOCKET",
    "ROADBED_SHELL_SOCKET",
    "NIRI_SOCKET",
    "SWAYSOCK",
    "HYPRLAND_INSTANCE_SIGNATURE",
    "XDG_CURRENT_DESKTOP",
    "XDG_SESSION_TYPE",
    "XDG_SESSION_DESKTOP",
    "LAMPROOM_SESSION",
    "LAMPROOM_SESSION_PROFILE",
    "LAMPROOM_SESSION_ID",
];

/// NVIDIA-specific environment variables gated on an active proprietary driver.
pub const NVIDIA_ENV_KEYS: &[(&str, &str)] = &[
    ("LIBVA_DRIVER_NAME", "nvidia"),
    ("GBM_BACKEND", "nvidia-drm"),
    ("__GLX_VENDOR_LIBRARY_NAME", "nvidia"),
    ("NVD_BACKEND", "direct"),
];

/// Extra shell units outside `bar_anchor::catalog::APPS` that belong in
/// `session-lamproom.slice` (or `session.slice`).
pub const EXTRA_SHELL_UNITS: &[&str] = &[
    "lamproom-polkit.service",
    "lamproom-portal.service",
    "switchyard-board.service",
    "daypress.service",
];

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum GpuMode {
    #[default]
    Auto,
    Nvidia,
    Mesa,
    None,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum GpuVendor {
    Nvidia,
    Amd,
    Intel,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GpuInfo {
    pub vendor: GpuVendor,
    pub nvidia_proprietary: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct OutputSettleConfig {
    pub expected_min: usize,
    pub settle_ms: u64,
    pub timeout_ms: u64,
}

impl Default for OutputSettleConfig {
    fn default() -> Self {
        Self {
            expected_min: 1,
            settle_ms: 250,
            timeout_ms: 8000,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct SecurityConfig {
    pub revoke_grants_on_logout: bool,
    pub grace_close_secs: u64,
    pub logbook_flush_secs: u64,
}

impl Default for SecurityConfig {
    fn default() -> Self {
        Self {
            revoke_grants_on_logout: true,
            grace_close_secs: 4,
            logbook_flush_secs: 20,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WindowWait {
    pub app_id: String,
    #[serde(default = "default_retries")]
    pub retries: u32,
    #[serde(default = "default_wait_timeout")]
    pub timeout_secs: u64,
}

fn default_retries() -> u32 {
    3
}

fn default_wait_timeout() -> u64 {
    15
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AppEntry {
    pub id: String,
    pub cmd: Vec<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub delay_ms: Option<u64>,
    #[serde(default)]
    pub wait_window: Option<WindowWait>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct ProfileConfig {
    pub wallpaper: bool,
    pub bar: bool,
    pub bar_hidden: bool,
    pub layover_hold: Option<String>,
    pub pause_switchyard: bool,
    pub compositor_config: Option<String>,
    pub include_services: Vec<String>,
    pub exclude_services: Vec<String>,
    pub apps: Vec<AppEntry>,
}

impl Default for ProfileConfig {
    fn default() -> Self {
        Self {
            wallpaper: true,
            bar: true,
            bar_hidden: false,
            layover_hold: None,
            pause_switchyard: false,
            compositor_config: None,
            include_services: Vec::new(),
            exclude_services: Vec::new(),
            apps: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct SessionConfig {
    pub compositor: String,
    pub default_profile: String,
    pub gpu: GpuMode,
    pub env: BTreeMap<String, String>,
    pub outputs: OutputSettleConfig,
    pub security: SecurityConfig,
    pub profiles: BTreeMap<String, ProfileConfig>,
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            compositor: "niri".into(),
            default_profile: "desk".into(),
            gpu: GpuMode::Auto,
            env: BTreeMap::new(),
            outputs: OutputSettleConfig::default(),
            security: SecurityConfig::default(),
            profiles: default_profiles(),
        }
    }
}

pub fn default_profiles() -> BTreeMap<String, ProfileConfig> {
    let mut map = BTreeMap::new();
    map.insert("desk".into(), ProfileConfig::default());
    map.insert(
        "game".into(),
        ProfileConfig {
            wallpaper: false,
            bar: true,
            bar_hidden: true,
            layover_hold: Some("4h".into()),
            pause_switchyard: false,
            compositor_config: None,
            include_services: vec![
                "points.service".into(),
                "lineside.service".into(),
                "layover.service".into(),
                "coupler.service".into(),
            ],
            exclude_services: Vec::new(),
            apps: Vec::new(),
        },
    );
    map.insert(
        "safe".into(),
        ProfileConfig {
            wallpaper: false,
            bar: false,
            bar_hidden: true,
            layover_hold: None,
            pause_switchyard: false,
            compositor_config: None,
            include_services: Vec::new(),
            exclude_services: Vec::new(),
            apps: Vec::new(),
        },
    );
    map
}

impl SessionConfig {
    pub fn config_path() -> Option<PathBuf> {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
        Some(base.join("lamproom").join("session.toml"))
    }

    pub fn load() -> Self {
        Self::load_checked().0
    }

    pub fn load_checked() -> (Self, Option<String>) {
        let Some(path) = Self::config_path() else {
            return (Self::default(), None);
        };
        Self::load_checked_from(&path)
    }

    pub fn load_from(path: &Path) -> Self {
        Self::load_checked_from(path).0
    }

    pub fn load_checked_from(path: &Path) -> (Self, Option<String>) {
        let Ok(raw) = std::fs::read_to_string(path) else {
            return (Self::default(), None);
        };
        match Self::parse(&raw) {
            Ok(cfg) => (cfg, None),
            Err(e) => (
                Self::default(),
                Some(format!("failed to parse {}: {e}", path.display())),
            ),
        }
    }

    pub fn parse(raw: &str) -> anyhow::Result<Self> {
        let mut cfg: SessionConfig = toml::from_str(raw)?;
        let defaults = default_profiles();
        for (name, def) in defaults {
            cfg.profiles.entry(name).or_insert(def);
        }
        Ok(cfg)
    }

    pub fn profile(&self, name: &str) -> ProfileConfig {
        self.profiles
            .get(name)
            .cloned()
            .or_else(|| default_profiles().remove(name))
            .unwrap_or_default()
    }
}

pub fn runtime_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(|d| PathBuf::from(d).join("lamproom"))
}

pub fn state_dir() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))?;
    Some(base.join("lamproom"))
}

pub fn timeline_path() -> Option<PathBuf> {
    runtime_dir().map(|d| d.join("boot-timeline.json"))
}

pub fn history_path() -> Option<PathBuf> {
    state_dir().map(|d| d.join("boot-history.jsonl"))
}

pub fn crashes_path() -> Option<PathBuf> {
    runtime_dir().map(|d| d.join("crashes.json"))
}

pub fn last_crash_log_path() -> Option<PathBuf> {
    state_dir().map(|d| d.join("last-crash.log"))
}

pub fn session_lock_path() -> Option<PathBuf> {
    runtime_dir().map(|d| d.join("session.lock"))
}

pub fn profile_skip_dir() -> Option<PathBuf> {
    runtime_dir().map(|d| d.join("profile-skip"))
}

/// Detects the primary GPU vendor and whether the proprietary NVIDIA driver is active.
pub fn detect_gpu() -> GpuInfo {
    detect_gpu_from(
        Path::new("/sys/class/drm"),
        Path::new("/proc/driver/nvidia"),
    )
}

pub fn detect_gpu_from(sys_drm: &Path, proc_nvidia: &Path) -> GpuInfo {
    let nvidia_proprietary = proc_nvidia.join("version").is_file();
    if nvidia_proprietary {
        return GpuInfo {
            vendor: GpuVendor::Nvidia,
            nvidia_proprietary: true,
        };
    }
    let mut vendor = GpuVendor::Unknown;
    if let Ok(rd) = std::fs::read_dir(sys_drm) {
        let mut cards: Vec<PathBuf> = rd
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().into_string().ok()?;
                if name.starts_with("card") && !name.contains('-') {
                    Some(e.path())
                } else {
                    None
                }
            })
            .collect();
        cards.sort();
        for card in cards {
            let Ok(raw) = std::fs::read_to_string(card.join("device/vendor")) else {
                continue;
            };
            match raw.trim().to_ascii_lowercase().as_str() {
                "0x1002" => {
                    vendor = GpuVendor::Amd;
                    break;
                }
                "0x8086" => {
                    vendor = GpuVendor::Intel;
                    break;
                }
                "0x10de" => {
                    vendor = GpuVendor::Nvidia;
                    // Keep scanning in case an AMD/Intel iGPU is present without proprietary NVIDIA.
                }
                _ => {}
            }
        }
    }
    GpuInfo {
        vendor,
        nvidia_proprietary: false,
    }
}

/// Builds the curated, unified session environment shared by systemd user units
/// and compositor children.
pub fn build_session_env(
    cfg: &SessionConfig,
    compositor: &str,
    profile: &str,
    session_id: &str,
    gpu: GpuInfo,
    host_env: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    for &key in CURATED_PASSTHROUGH_KEYS {
        if let Some(val) = host_env.get(key)
            && !val.is_empty()
        {
            env.insert(key.to_owned(), val.clone());
        }
    }

    for (key, default) in [
        ("XCURSOR_THEME", DEFAULT_CURSOR_THEME),
        ("XCURSOR_SIZE", DEFAULT_CURSOR_SIZE),
    ] {
        env.entry(key.to_owned())
            .or_insert_with(|| default.to_owned());
    }
    env.insert("XDG_SESSION_TYPE".into(), "wayland".into());
    env.insert("XDG_CURRENT_DESKTOP".into(), compositor.into());
    env.insert("XDG_SESSION_DESKTOP".into(), compositor.into());
    env.insert("QT_QPA_PLATFORM".into(), "wayland;xcb".into());
    env.insert("QT_AUTO_SCREEN_SCALE_FACTOR".into(), "1".into());
    env.insert("QT_WAYLAND_DISABLE_WINDOWDECORATION".into(), "1".into());
    env.insert("GDK_BACKEND".into(), "wayland,x11".into());
    env.insert("CLUTTER_BACKEND".into(), "wayland".into());
    env.insert("MOZ_ENABLE_WAYLAND".into(), "1".into());
    env.insert("ELECTRON_OZONE_PLATFORM_HINT".into(), "auto".into());
    env.insert("LAMPROOM_SESSION".into(), "1".into());
    env.insert("LAMPROOM_SESSION_PROFILE".into(), profile.into());
    env.insert("LAMPROOM_SESSION_ID".into(), session_id.into());

    let use_nvidia = match cfg.gpu {
        GpuMode::Auto => gpu.nvidia_proprietary,
        GpuMode::Nvidia => true,
        GpuMode::Mesa | GpuMode::None => false,
    };
    if use_nvidia {
        for &(k, v) in NVIDIA_ENV_KEYS {
            env.insert(k.to_owned(), v.to_owned());
        }
    }

    for (k, v) in &cfg.env {
        env.insert(k.clone(), v.clone());
    }
    env
}

/// Expands `${VAR}` and leading `~/` in config paths and command arguments.
pub fn expand_value(raw: &str, env: &BTreeMap<String, String>) -> String {
    let mut s = raw.to_owned();
    if let Some(rest) = s.strip_prefix("~/")
        && let Some(home) = env.get("HOME")
    {
        s = format!("{home}/{rest}");
    }
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '$' && chars.peek() == Some(&'{') {
            chars.next();
            let mut name = String::new();
            let mut closed = false;
            for ch in chars.by_ref() {
                if ch == '}' {
                    closed = true;
                    break;
                }
                name.push(ch);
            }
            if closed {
                if let Some(val) = env.get(&name) {
                    out.push_str(val);
                } else if let Ok(val) = std::env::var(&name) {
                    out.push_str(&val);
                }
            } else {
                out.push_str("${");
                out.push_str(&name);
            }
        } else {
            out.push(c);
        }
    }
    out
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ReadinessKind {
    None,
    Notify,
    Socket,
    Dbus,
    Window,
    Oneshot,
    Output,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum SpanStatus {
    Ok,
    Warn,
    Fail,
    Skipped,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StageSpan {
    pub stage: u8,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slice: Option<String>,
    pub readiness: ReadinessKind,
    pub start_ms: u64,
    pub duration_ms: u64,
    pub status: SpanStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BootTimeline {
    pub version: u32,
    pub session_id: String,
    pub profile: String,
    pub compositor: String,
    pub started_epoch_ms: u64,
    pub total_ms: u64,
    pub spans: Vec<StageSpan>,
}

impl BootTimeline {
    pub fn to_history_entry(&self) -> BootHistoryEntry {
        let mut stage_totals_ms = [0u64; 4];
        let mut warnings = 0usize;
        let mut failures = 0usize;
        for s in &self.spans {
            let idx = (s.stage as usize).min(3);
            let end = s.start_ms.saturating_add(s.duration_ms);
            if end > stage_totals_ms[idx] {
                stage_totals_ms[idx] = end;
            }
            match s.status {
                SpanStatus::Warn => warnings += 1,
                SpanStatus::Fail => failures += 1,
                _ => {}
            }
        }
        BootHistoryEntry {
            session_id: self.session_id.clone(),
            profile: self.profile.clone(),
            compositor: self.compositor.clone(),
            started_epoch_ms: self.started_epoch_ms,
            total_ms: self.total_ms,
            stage_totals_ms,
            warnings,
            failures,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BootHistoryEntry {
    pub session_id: String,
    pub profile: String,
    pub compositor: String,
    pub started_epoch_ms: u64,
    pub total_ms: u64,
    pub stage_totals_ms: [u64; 4],
    pub warnings: usize,
    pub failures: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CrashRecord {
    pub timestamp_epoch_s: u64,
    pub compositor: String,
    pub profile: String,
    pub exit_code: Option<i32>,
    pub result: String,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GuardBlocker {
    pub source: String,
    pub message: String,
    pub resolvable_with_flush: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PreflightReport {
    pub action: String,
    pub ok: bool,
    pub blockers: Vec<GuardBlocker>,
    pub warnings: Vec<GuardBlocker>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReloadAction {
    pub id: String,
    pub unit: Option<String>,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wave: Option<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReloadReport {
    pub restarted: Vec<ReloadAction>,
    pub deferred: Vec<ReloadAction>,
    pub failed: Vec<ReloadAction>,
    /// Drawer sockets removed because nothing answered on them.
    #[serde(default)]
    pub swept_sockets: usize,
    pub dry_run: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionStatusSummary {
    pub active: bool,
    pub profile: Option<String>,
    pub compositor: Option<String>,
    pub session_id: Option<String>,
    pub boot_total_ms: Option<u64>,
    pub slice_drift_count: usize,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct SliceDrift {
    pub unit: String,
    pub slice: String,
}

/// Returns `true` if `now_s` sees at least 2 crashes within the preceding 60 seconds.
pub fn is_crash_loop(now_s: u64, records: &[CrashRecord]) -> bool {
    let recent = records
        .iter()
        .filter(|r| now_s.saturating_sub(r.timestamp_epoch_s) <= 60)
        .count();
    recent >= 2
}

/// Keeps only crash records from the last hour.
pub fn prune_crashes(now_s: u64, records: Vec<CrashRecord>) -> Vec<CrashRecord> {
    records
        .into_iter()
        .filter(|r| now_s.saturating_sub(r.timestamp_epoch_s) <= 3600)
        .collect()
}

/// Resolves up to 16 symlink hops so atomic writes preserve symlinks (including
/// dangling symlinks pointing at a not-yet-created dotfile target).
pub fn resolve_symlink_target(path: &Path) -> anyhow::Result<PathBuf> {
    let mut cur = path.to_path_buf();
    for _ in 0..16 {
        let meta = match std::fs::symlink_metadata(&cur) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(cur),
            Err(e) => return Err(e.into()),
        };
        if !meta.file_type().is_symlink() {
            return Ok(cur);
        }
        let link = std::fs::read_link(&cur)?;
        cur = if link.is_absolute() {
            link
        } else {
            cur.parent().map(|p| p.join(&link)).unwrap_or(link)
        };
    }
    anyhow::bail!("symlink loop resolving {}", path.display())
}

/// Writes bytes atomically via a temp file in the target's parent directory +
/// rename, resolving symlinks first so symlinked dotfiles stay symlinks.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    let target = resolve_symlink_target(path)?;
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| anyhow::anyhow!("path has no parent: {}", target.display()))?;
    std::fs::create_dir_all(parent)?;
    let name = target.file_name().and_then(|n| n.to_str()).unwrap_or("tmp");
    let tmp = parent.join(format!(".{name}.tmp.{}", std::process::id()));
    std::fs::write(&tmp, bytes)?;
    #[cfg(windows)]
    if target.exists() {
        let _ = std::fs::remove_file(&target);
    }
    if let Err(e) = std::fs::rename(&tmp, &target) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(())
}

pub fn read_timeline(path: &Path) -> Option<BootTimeline> {
    let raw = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

pub fn read_history(path: &Path) -> Vec<BootHistoryEntry> {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    raw.lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

pub fn append_history(path: &Path, entry: &BootHistoryEntry, keep: usize) -> anyhow::Result<()> {
    let mut entries = read_history(path);
    entries.push(entry.clone());
    if entries.len() > keep {
        let start = entries.len() - keep;
        entries.drain(0..start);
    }
    let mut buf = String::new();
    for e in &entries {
        buf.push_str(&serde_json::to_string(e)?);
        buf.push('\n');
    }
    write_atomic(path, buf.as_bytes())
}

pub fn read_crashes(path: &Path) -> Vec<CrashRecord> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

pub fn write_crashes(path: &Path, records: &[CrashRecord]) -> anyhow::Result<()> {
    let bytes = serde_json::to_vec_pretty(records)?;
    write_atomic(path, &bytes)
}

/// Lists all systemd units that belong in `session.slice` / `session-lamproom.slice`.
pub fn shell_units() -> Vec<&'static str> {
    let mut units: Vec<&'static str> = catalog::APPS
        .iter()
        .filter(|s| {
            matches!(
                s.service_tier,
                ServiceTier::ShellCore | ServiceTier::ShellDependent | ServiceTier::BarHost
            )
        })
        .filter_map(|s| s.service)
        .collect();
    for &extra in EXTRA_SHELL_UNITS {
        if !units.contains(&extra) {
            units.push(extra);
        }
    }
    units
}

pub fn is_session_slice(slice: &str) -> bool {
    slice == "session.slice" || (slice.starts_with("session-") && slice.ends_with(".slice"))
}

/// Checks active shell units and returns any running outside a session slice.
pub fn audit_session_slices() -> Vec<SliceDrift> {
    let units = shell_units();
    let states = proc::query_user_units(&units);
    find_slice_drift(&units, &states)
}

pub fn find_slice_drift(units: &[&str], states: &HashMap<String, UnitState>) -> Vec<SliceDrift> {
    let mut drift = Vec::new();
    for &unit in units {
        let Some(st) = states.get(unit) else {
            continue;
        };
        if !st.is_active() {
            continue;
        }
        if let Some(slice) = st.slice.as_deref()
            && !is_session_slice(slice)
        {
            drift.push(SliceDrift {
                unit: unit.to_owned(),
                slice: slice.to_owned(),
            });
        }
    }
    drift.sort_by(|a, b| a.unit.cmp(&b.unit));
    drift
}

/// Audits `systemd --user` environment variables against detected GPU hardware
/// and Wayland toolkit requirements. Returns human-readable warning strings.
pub fn audit_env_parity(env_map: &BTreeMap<String, String>, gpu: GpuInfo) -> Vec<String> {
    let mut issues = Vec::new();
    if !gpu.nvidia_proprietary {
        let stray: Vec<&str> = NVIDIA_ENV_KEYS
            .iter()
            .filter_map(|&(k, expected)| {
                env_map.get(k).filter(|v| v.as_str() == expected).map(|_| k)
            })
            .collect();
        if !stray.is_empty() {
            issues.push(format!(
                "NVIDIA env vars set without active proprietary driver: {}",
                stray.join(", ")
            ));
        }
    }
    if env_map.contains_key("WAYLAND_DISPLAY") {
        let mut missing = Vec::new();
        for key in ["QT_QPA_PLATFORM", "GDK_BACKEND"] {
            if !env_map.get(key).is_some_and(|v| !v.is_empty()) {
                missing.push(key);
            }
        }
        if !missing.is_empty() {
            issues.push(format!(
                "systemd user env missing toolkit var(s): {}",
                missing.join(", ")
            ));
        }
        if env_map.get("LAMPROOM_SESSION").map(String::as_str) == Some("1")
            && env_map
                .get("QT_QPA_PLATFORM")
                .is_some_and(|v| !v.contains("wayland"))
        {
            issues.push("QT_QPA_PLATFORM does not include 'wayland'".into());
        }
    }
    issues
}

/// Formats an ASCII waterfall for `timeline`, flagging total boot regressions
/// greater than 2x the rolling median of the previous 10 boots for the same profile.
pub fn format_timeline_waterfall(tl: &BootTimeline, history: &[BootHistoryEntry]) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "session {} | profile={} | compositor={} | total={} ms",
        tl.session_id, tl.profile, tl.compositor, tl.total_ms
    ));
    let mut recent: Vec<u64> = history
        .iter()
        .rev()
        .filter(|h| h.session_id != tl.session_id && h.profile == tl.profile)
        .take(10)
        .map(|h| h.total_ms)
        .collect();
    if !recent.is_empty() {
        recent.sort_unstable();
        let median = recent[recent.len() / 2];
        if median > 0 && tl.total_ms > median.saturating_mul(2) {
            out.push_str(&format!("  [REGRESSION: >2x median {} ms]", median));
        } else {
            out.push_str(&format!("  (median {} ms)", median));
        }
    }
    out.push('\n');

    let max_end = tl
        .spans
        .iter()
        .map(|s| s.start_ms.saturating_add(s.duration_ms))
        .max()
        .unwrap_or(tl.total_ms)
        .max(1);
    const WIDTH: usize = 32;
    for stage in 0..=3u8 {
        let stage_spans: Vec<&StageSpan> = tl.spans.iter().filter(|s| s.stage == stage).collect();
        if stage_spans.is_empty() {
            continue;
        }
        out.push_str(&format!("\nStage {stage}:\n"));
        for s in stage_spans {
            let start_col = ((s.start_ms as usize) * WIDTH) / (max_end as usize);
            let end_ms = s.start_ms.saturating_add(s.duration_ms);
            let end_col = (((end_ms as usize) * WIDTH) / (max_end as usize)).max(start_col + 1);
            let mut bar = String::with_capacity(WIDTH);
            for col in 0..WIDTH {
                if col >= start_col && col < end_col.min(WIDTH) {
                    bar.push('#');
                } else {
                    bar.push('.');
                }
            }
            let tag = match s.status {
                SpanStatus::Ok => "ok  ",
                SpanStatus::Warn => "warn",
                SpanStatus::Fail => "fail",
                SpanStatus::Skipped => "skip",
            };
            out.push_str(&format!(
                "  {tag} {:<24} [{bar}] {:>5} ms",
                truncate(&s.name, 24),
                s.duration_ms
            ));
            if let Some(d) = &s.detail {
                out.push_str(&format!("  ({d})"));
            }
            out.push('\n');
        }
    }
    out
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_owned()
    } else {
        let mut t: String = s.chars().take(max.saturating_sub(1)).collect();
        t.push('~');
        t
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("depot-session-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn gpu_detection_gates_nvidia_on_active_driver() {
        let d = scratch("gpu");
        let drm = d.join("drm");
        let nv = d.join("nvidia");
        std::fs::create_dir_all(drm.join("card0/device")).unwrap();
        std::fs::create_dir_all(drm.join("card0-DP-1/device")).unwrap();
        std::fs::write(drm.join("card0/device/vendor"), "0x10de\n").unwrap();
        // No proprietary /proc/driver/nvidia/version (e.g. nouveau or unbound).
        let g = detect_gpu_from(&drm, &nv);
        assert_eq!(g.vendor, GpuVendor::Nvidia);
        assert!(!g.nvidia_proprietary);

        // AMD card.
        std::fs::write(drm.join("card0/device/vendor"), "0x1002\n").unwrap();
        let g = detect_gpu_from(&drm, &nv);
        assert_eq!(g.vendor, GpuVendor::Amd);
        assert!(!g.nvidia_proprietary);

        // Proprietary NVIDIA active.
        std::fs::create_dir_all(&nv).unwrap();
        std::fs::write(nv.join("version"), "NVRM version: 580\n").unwrap();
        let g = detect_gpu_from(&drm, &nv);
        assert_eq!(g.vendor, GpuVendor::Nvidia);
        assert!(g.nvidia_proprietary);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn build_session_env_filters_ephemera_and_gates_nvidia_vars() {
        let cfg = SessionConfig::default();
        let mut host = BTreeMap::new();
        host.insert("PATH".into(), "/usr/bin".into());
        host.insert("LANG".into(), "en_US.UTF-8".into());
        host.insert("TERM".into(), "linux".into());
        host.insert("SHLVL".into(), "2".into());
        host.insert("PWD".into(), "/home/nate".into());
        host.insert("_".into(), "/usr/bin/lamproom-session".into());

        let amd = GpuInfo {
            vendor: GpuVendor::Amd,
            nvidia_proprietary: false,
        };
        let env_amd = build_session_env(&cfg, "niri", "desk", "s1", amd, &host);
        assert_eq!(env_amd.get("PATH").map(String::as_str), Some("/usr/bin"));
        assert!(!env_amd.contains_key("TERM"));
        assert!(!env_amd.contains_key("SHLVL"));
        assert!(!env_amd.contains_key("PWD"));
        assert!(!env_amd.contains_key("_"));
        assert!(!env_amd.contains_key("LIBVA_DRIVER_NAME"));
        assert_eq!(
            env_amd.get("XCURSOR_THEME").map(String::as_str),
            Some("Adwaita")
        );
        assert_eq!(
            env_amd.get("QT_QPA_PLATFORM").map(String::as_str),
            Some("wayland;xcb")
        );
        assert_eq!(
            env_amd.get("XDG_CURRENT_DESKTOP").map(String::as_str),
            Some("niri")
        );

        let nv = GpuInfo {
            vendor: GpuVendor::Nvidia,
            nvidia_proprietary: true,
        };
        host.insert("XCURSOR_THEME".into(), "mine".into());
        let env_nv = build_session_env(&cfg, "niri", "desk", "s2", nv, &host);
        assert_eq!(
            env_nv.get("XCURSOR_THEME").map(String::as_str),
            Some("mine")
        );
        assert_eq!(
            env_nv.get("GBM_BACKEND").map(String::as_str),
            Some("nvidia-drm")
        );
        assert_eq!(
            env_nv.get("NVD_BACKEND").map(String::as_str),
            Some("direct")
        );
    }

    #[test]
    fn crash_loop_detection_and_pruning() {
        let records = vec![
            CrashRecord {
                timestamp_epoch_s: 1000,
                compositor: "niri".into(),
                profile: "desk".into(),
                exit_code: Some(1),
                result: "exit-code".into(),
                summary: "bad config".into(),
            },
            CrashRecord {
                timestamp_epoch_s: 1045,
                compositor: "niri".into(),
                profile: "desk".into(),
                exit_code: Some(1),
                result: "exit-code".into(),
                summary: "bad config".into(),
            },
        ];
        assert!(is_crash_loop(1055, &records));
        assert!(!is_crash_loop(1120, &records));
        assert_eq!(prune_crashes(5000, records).len(), 0);
    }

    #[test]
    fn slice_drift_and_env_parity_audits_flag_real_issues() {
        let units = ["gantry.service", "layover.service", "points.service"];
        let mut states = HashMap::new();
        states.insert(
            "gantry.service".into(),
            UnitState {
                id: "gantry.service".into(),
                active_state: Some("active".into()),
                slice: Some("app.slice".into()),
                ..Default::default()
            },
        );
        states.insert(
            "layover.service".into(),
            UnitState {
                id: "layover.service".into(),
                active_state: Some("active".into()),
                slice: Some("session-lamproom.slice".into()),
                ..Default::default()
            },
        );
        states.insert(
            "points.service".into(),
            UnitState {
                id: "points.service".into(),
                active_state: Some("inactive".into()),
                slice: Some("app.slice".into()),
                ..Default::default()
            },
        );
        let drift = find_slice_drift(&units, &states);
        assert_eq!(drift.len(), 1);
        assert_eq!(drift[0].unit, "gantry.service");

        let mut env = BTreeMap::new();
        env.insert("WAYLAND_DISPLAY".into(), "wayland-1".into());
        env.insert("LIBVA_DRIVER_NAME".into(), "nvidia".into());
        let amd = GpuInfo {
            vendor: GpuVendor::Amd,
            nvidia_proprietary: false,
        };
        let issues = audit_env_parity(&env, amd);
        assert_eq!(issues.len(), 2);
    }

    #[test]
    fn timeline_waterfall_flags_regressions() {
        let tl = BootTimeline {
            version: 1,
            session_id: "s-now".into(),
            profile: "desk".into(),
            compositor: "niri".into(),
            started_epoch_ms: 1000,
            total_ms: 5000,
            spans: vec![StageSpan {
                stage: 2,
                name: "gantry.service".into(),
                unit: Some("gantry.service".into()),
                slice: Some("session-lamproom.slice".into()),
                readiness: ReadinessKind::Socket,
                start_ms: 1000,
                duration_ms: 4000,
                status: SpanStatus::Ok,
                detail: None,
            }],
        };
        let hist = vec![BootHistoryEntry {
            session_id: "s-old".into(),
            profile: "desk".into(),
            compositor: "niri".into(),
            started_epoch_ms: 500,
            total_ms: 1500,
            stage_totals_ms: [100, 400, 1200, 1500],
            warnings: 0,
            failures: 0,
        }];
        let rendered = format_timeline_waterfall(&tl, &hist);
        assert!(rendered.contains("REGRESSION"));
        assert!(rendered.contains("gantry.service"));
    }

    #[test]
    fn load_checked_reports_toml_parse_errors() {
        let d = scratch("toml-err");
        let path = d.join("session.toml");
        std::fs::write(&path, "compositor = [unterminated").unwrap();
        let (cfg, err) = SessionConfig::load_checked_from(&path);
        assert_eq!(cfg.compositor, "niri");
        assert!(err.is_some());
        assert!(err.unwrap().contains("session.toml"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[cfg(unix)]
    #[test]
    fn write_atomic_preserves_existing_and_dangling_symlinks() {
        let d = scratch("sym-atomic");
        let real_target = d.join("dotfiles/mimeapps.list");
        std::fs::create_dir_all(real_target.parent().unwrap()).unwrap();
        std::fs::write(&real_target, "old\n").unwrap();
        let link = d.join("config/mimeapps.list");
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&real_target, &link).unwrap();

        write_atomic(&link, b"new\n").unwrap();
        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(std::fs::read_to_string(&real_target).unwrap(), "new\n");

        // Dangling relative symlink.
        let dangling = d.join("config/xdg-terminals.list");
        std::os::unix::fs::symlink("../dotfiles/xdg-terminals.list", &dangling).unwrap();
        write_atomic(&dangling, b"kitty.desktop\n").unwrap();
        assert!(
            std::fs::symlink_metadata(&dangling)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            std::fs::read_to_string(d.join("dotfiles/xdg-terminals.list")).unwrap(),
            "kitty.desktop\n"
        );
        let _ = std::fs::remove_dir_all(&d);
    }
}

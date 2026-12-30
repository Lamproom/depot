//! Canonical hardware configuration types, XDG paths, and symlink-safe atomic writes.

use anyhow::{Context, Result, anyhow};
use bar_anchor::{OutputInfo, OutputTransform};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const CONFIG_VERSION: u32 = 1;
pub const DEFAULT_DEBOUNCE_MS: u64 = 1500;
pub const DEFAULT_REVERT_SECS: u64 = 15;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum VrrMode {
    #[default]
    Off,
    On,
    OnDemand,
}

impl VrrMode {
    pub const ALL: [Self; 3] = [Self::Off, Self::On, Self::OnDemand];

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" | "false" | "0" => Some(Self::Off),
            "on" | "true" | "1" => Some(Self::On),
            "on-demand" | "ondemand" | "demand" => Some(Self::OnDemand),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::On => "on",
            Self::OnDemand => "on-demand",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::On => "On",
            Self::OnDemand => "On-Demand",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum AccelProfile {
    #[default]
    Adaptive,
    Flat,
}

impl AccelProfile {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "adaptive" | "default" => Some(Self::Adaptive),
            "flat" | "raw" | "none" => Some(Self::Flat),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Adaptive => "adaptive",
            Self::Flat => "flat",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum TrackLayout {
    #[default]
    Global,
    Window,
}

impl TrackLayout {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Window => "window",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum ClickMethod {
    #[default]
    ButtonAreas,
    Clickfinger,
    None,
}

impl ClickMethod {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ButtonAreas => "button-areas",
            Self::Clickfinger => "clickfinger",
            Self::None => "none",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HardwareConfig {
    pub version: u32,
    pub displays: DisplaysConfig,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<InputConfig>,
}

impl Default for HardwareConfig {
    fn default() -> Self {
        Self {
            version: CONFIG_VERSION,
            displays: DisplaysConfig::default(),
            input: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DisplaysConfig {
    pub auto_switch: bool,
    pub debounce_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_profile: Option<String>,
    pub profiles: Vec<DisplayProfile>,
}

impl Default for DisplaysConfig {
    fn default() -> Self {
        Self {
            auto_switch: false,
            debounce_ms: DEFAULT_DEBOUNCE_MS,
            active_profile: None,
            profiles: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DisplayProfile {
    pub name: String,
    #[serde(default)]
    pub outputs: Vec<OutputRule>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OutputRule {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connector: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub make: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub serial: Option<String>,
    pub enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scale: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub position: Option<[i32; 2]>,
    pub transform: OutputTransform,
    pub vrr: VrrMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bit_depth: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color_profile: Option<String>,
}

impl Default for OutputRule {
    fn default() -> Self {
        Self {
            connector: None,
            make: None,
            model: None,
            serial: None,
            enabled: true,
            mode: None,
            scale: Some(1.0),
            position: None,
            transform: OutputTransform::Normal,
            vrr: VrrMode::Off,
            bit_depth: None,
            color_profile: None,
        }
    }
}

impl OutputRule {
    /// Captures the exact live state of an output as a rule.
    pub fn from_live(info: &OutputInfo) -> Self {
        let mode = info
            .modes
            .iter()
            .find(|m| m.current)
            .or_else(|| info.modes.iter().find(|m| m.preferred))
            .map(|m| m.format_kdl());
        let make = clean_edid(Some(info.make.as_str()));
        let model = clean_edid(Some(info.model.as_str()));
        let serial = clean_edid(info.serial.as_deref());
        Self {
            connector: Some(info.name.clone()),
            make,
            model,
            serial,
            enabled: info.enabled,
            mode,
            scale: Some(if info.scale > 0.0 { info.scale } else { 1.0 }),
            position: Some([info.x, info.y]),
            transform: info.transform,
            vrr: if info.vrr_enabled {
                VrrMode::On
            } else {
                VrrMode::Off
            },
            bit_depth: None,
            color_profile: None,
        }
    }

    /// Best-effort display identifier for UI labels and KDL comments.
    pub fn display_id(&self) -> String {
        if let Some(c) = &self.connector {
            return c.clone();
        }
        match (&self.make, &self.model) {
            (Some(mk), Some(md)) => format!("{mk} {md}"),
            (_, Some(md)) => md.clone(),
            (Some(mk), None) => mk.clone(),
            (None, None) => "unknown".into(),
        }
    }
}

/// Normalizes missing or KVM-placeholder EDID strings (`""`, `"Unknown"`) to `None`.
pub fn clean_edid(raw: Option<&str>) -> Option<String> {
    let s = raw?.trim();
    if s.is_empty() || s.eq_ignore_ascii_case("unknown") {
        None
    } else {
        Some(s.to_owned())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct InputConfig {
    pub keyboard: KeyboardConfig,
    pub mouse: PointerConfig,
    pub touchpad: TouchpadConfig,
    pub trackpoint: PointerConfig,
    pub focus: FocusConfig,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct KeyboardConfig {
    pub layout: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub options: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub repeat_delay: u32,
    pub repeat_rate: u32,
    pub numlock: bool,
    pub track_layout: TrackLayout,
}

impl Default for KeyboardConfig {
    fn default() -> Self {
        Self {
            layout: "us".into(),
            variant: None,
            options: None,
            model: None,
            repeat_delay: 300,
            repeat_rate: 50,
            numlock: true,
            track_layout: TrackLayout::Global,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PointerConfig {
    pub accel_profile: AccelProfile,
    pub accel_speed: f64,
    pub natural_scroll: bool,
    pub left_handed: bool,
    pub middle_emulation: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scroll_factor: Option<f64>,
}

impl Default for PointerConfig {
    fn default() -> Self {
        Self {
            accel_profile: AccelProfile::Adaptive,
            accel_speed: 0.0,
            natural_scroll: false,
            left_handed: false,
            middle_emulation: false,
            scroll_factor: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TouchpadConfig {
    pub tap: bool,
    pub dwt: bool,
    pub natural_scroll: bool,
    pub accel_profile: AccelProfile,
    pub accel_speed: f64,
    pub left_handed: bool,
    pub middle_emulation: bool,
    pub click_method: ClickMethod,
}

impl Default for TouchpadConfig {
    fn default() -> Self {
        Self {
            tap: true,
            dwt: true,
            natural_scroll: true,
            accel_profile: AccelProfile::Adaptive,
            accel_speed: 0.0,
            left_handed: false,
            middle_emulation: false,
            click_method: ClickMethod::Clickfinger,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FocusConfig {
    pub focus_follows_mouse: bool,
    /// Percentage cap (`0`..=`100`) when focus-follows-mouse is on; `None` means uncapped.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_scroll_amount_pct: Option<u8>,
    pub warp_mouse_to_focus: bool,
}

impl Default for FocusConfig {
    fn default() -> Self {
        Self {
            focus_follows_mouse: true,
            max_scroll_amount_pct: Some(0),
            warp_mouse_to_focus: false,
        }
    }
}

impl HardwareConfig {
    pub fn load() -> Self {
        let Some(path) = hardware_config_path() else {
            return Self::default();
        };
        Self::load_from(&path)
    }

    pub fn load_from(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|raw| toml::from_str(&raw).ok())
            .unwrap_or_default()
    }

    pub fn load_strict_default() -> Result<Self> {
        let Some(path) = hardware_config_path() else {
            return Ok(Self::default());
        };
        Self::load_strict(&path)
    }

    pub fn load_strict(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        toml::from_str(&raw).with_context(|| format!("parsing {}", path.display()))
    }

    pub fn save(&self) -> Result<PathBuf> {
        let path =
            hardware_config_path().ok_or_else(|| anyhow!("cannot determine hardware.toml path"))?;
        self.save_to(&path)?;
        Ok(path)
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        let text = toml::to_string_pretty(self).context("serializing hardware.toml")?;
        write_atomic_preserving_symlink(path, text.as_bytes())
    }

    pub fn upsert_profile(&mut self, profile: DisplayProfile) {
        if let Some(existing) = self
            .displays
            .profiles
            .iter_mut()
            .find(|p| p.name == profile.name)
        {
            *existing = profile;
        } else {
            self.displays.profiles.push(profile);
        }
    }

    pub fn remove_profile(&mut self, name: &str) -> bool {
        let before = self.displays.profiles.len();
        self.displays.profiles.retain(|p| p.name != name);
        if self.displays.active_profile.as_deref() == Some(name) {
            self.displays.active_profile = None;
        }
        self.displays.profiles.len() != before
    }

    pub fn find_profile(&self, name: &str) -> Option<&DisplayProfile> {
        self.displays.profiles.iter().find(|p| p.name == name)
    }

    /// Returns the persisted input config, or built-in defaults if uninitialized.
    pub fn input_or_default(&self) -> InputConfig {
        self.input.clone().unwrap_or_default()
    }

    /// Returns the persisted input config when initialized; otherwise imports the
    /// live compositor config on Niri (or built-in defaults on other backends).
    pub fn resolve_input(
        &self,
        backend: Option<&dyn crate::backend::CompositorBackend>,
    ) -> InputConfig {
        if let Some(inp) = &self.input {
            return inp.clone();
        }
        if let Some(b) = backend
            && matches!(
                b.kind(),
                crate::backend::BackendKind::Niri | crate::backend::BackendKind::Lamproom
            )
            && let Some(main_cfg) = b.main_config_path().filter(|p| p.exists())
        {
            return crate::niri::import_input_from_config(&main_cfg);
        }
        InputConfig::default()
    }

    /// Clamps numeric fields to safe libinput/XKB ranges before compiling config files.
    pub fn sanitize(&mut self) {
        if let Some(inp) = &mut self.input {
            inp.keyboard.repeat_delay = inp.keyboard.repeat_delay.clamp(100, 2000);
            inp.keyboard.repeat_rate = inp.keyboard.repeat_rate.clamp(5, 120);
            inp.mouse.accel_speed = clamp_speed(inp.mouse.accel_speed);
            inp.touchpad.accel_speed = clamp_speed(inp.touchpad.accel_speed);
            inp.trackpoint.accel_speed = clamp_speed(inp.trackpoint.accel_speed);
            if let Some(pct) = inp.focus.max_scroll_amount_pct {
                inp.focus.max_scroll_amount_pct = Some(pct.min(100));
            }
        }
        self.displays.debounce_ms = self.displays.debounce_ms.clamp(250, 10_000);
    }
}

fn clamp_speed(v: f64) -> f64 {
    if v.is_finite() {
        v.clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

pub fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("USERPROFILE")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        })
}

pub fn xdg_config_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| home_dir().map(|h| h.join(".config")))
        .or_else(|| {
            std::env::var_os("APPDATA")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        })
}

pub fn xdg_state_dir() -> Option<PathBuf> {
    if let Some(ov) = std::env::var_os("BAR_ANCHOR_STATE_DIR").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(ov));
    }
    std::env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| home_dir().map(|h| h.join(".local").join("state")))
        .or_else(|| {
            std::env::var_os("LOCALAPPDATA")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        })
}

/// Path to `~/.config/lamproom/hardware.toml` (`LAMPROOM_HARDWARE_CONFIG` overrides).
pub fn hardware_config_path() -> Option<PathBuf> {
    if let Some(ov) = std::env::var_os("LAMPROOM_HARDWARE_CONFIG").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(ov));
    }
    xdg_config_dir().map(|d| d.join("lamproom").join("hardware.toml"))
}

/// Path to `$XDG_STATE_HOME/lamproom/compositor` (`LAMPROOM_COMPOSITOR_STATE_DIR` overrides).
pub fn compositor_state_dir() -> Option<PathBuf> {
    if let Some(ov) = std::env::var_os("LAMPROOM_COMPOSITOR_STATE_DIR").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(ov));
    }
    xdg_state_dir().map(|d| d.join("lamproom").join("compositor"))
}

/// Runtime directory for Depot IPC, rollback snapshot, and bar status files.
pub fn runtime_dir() -> PathBuf {
    if let Some(ov) = std::env::var_os("BAR_ANCHOR_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(ov).join("lamproom");
    }
    std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(|d| PathBuf::from(d).join("lamproom"))
        .unwrap_or_else(|| std::env::temp_dir().join("lamproom"))
}

pub fn pending_display_path() -> PathBuf {
    runtime_dir().join("pending-display.json")
}

pub fn hw_status_path() -> PathBuf {
    runtime_dir().join("hw-status.json")
}

pub fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// Shortens paths under `$HOME` to `~/...` for portable compositor includes.
pub fn shorten_home(path: &Path) -> String {
    if let Some(home) = home_dir()
        && let Ok(rel) = path.strip_prefix(&home)
    {
        return format!("~/{}", rel.display());
    }
    path.display().to_string()
}

/// Resolves symlink chains (including dangling symlinks) up to 16 hops so
/// stowed dot-files links stay intact even when their target does not yet exist.
fn resolve_symlink_chain(path: &Path) -> PathBuf {
    let mut cur = path.to_path_buf();
    for _ in 0..16 {
        let Ok(meta) = std::fs::symlink_metadata(&cur) else {
            break;
        };
        if !meta.file_type().is_symlink() {
            break;
        }
        let Ok(link) = std::fs::read_link(&cur) else {
            break;
        };
        cur = if link.is_absolute() {
            link
        } else {
            cur.parent().unwrap_or_else(|| Path::new(".")).join(link)
        };
    }
    cur
}

/// Atomically writes `bytes` to `path`, writing through a symlink target (even
/// if dangling) and preserving existing file permissions.
pub fn write_atomic_preserving_symlink(path: &Path, bytes: &[u8]) -> Result<()> {
    let target = resolve_symlink_chain(path);
    let existing_perms = std::fs::metadata(&target).ok().map(|m| m.permissions());
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| anyhow!("path has no parent: {}", target.display()))?;
    std::fs::create_dir_all(parent)?;
    let name = target.file_name().and_then(|n| n.to_str()).unwrap_or("tmp");
    let tmp = parent.join(format!(
        ".{name}.tmp.{}.{}",
        std::process::id(),
        now_epoch_ms()
    ));
    std::fs::write(&tmp, bytes)?;
    if let Some(perms) = existing_perms {
        let _ = std::fs::set_permissions(&tmp, perms);
    }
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

/// Formats a floating-point number cleanly without trailing zeros or `-0`.
pub fn fmt_num(v: f64) -> String {
    let s = format!("{v:.3}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s.is_empty() || s == "-0" {
        "0".into()
    } else {
        s.into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_edid_strips_unknown_and_blanks() {
        assert_eq!(clean_edid(None), None);
        assert_eq!(clean_edid(Some("")), None);
        assert_eq!(clean_edid(Some("  Unknown  ")), None);
        assert_eq!(clean_edid(Some("unknown")), None);
        assert_eq!(
            clean_edid(Some("H4ZT301461")),
            Some("H4ZT301461".to_owned())
        );
    }

    #[test]
    fn hardware_config_round_trips_and_sanitizes() {
        let dir = std::env::temp_dir().join(format!("depot-hw-cfg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("hardware.toml");

        let mut cfg = HardwareConfig::default();
        cfg.displays.debounce_ms = 5;
        cfg.sanitize();
        assert_eq!(cfg.displays.debounce_ms, 250);
        assert!(cfg.input.is_none());

        // Displays-only config omits [input] on disk and reloads as None.
        cfg.save_to(&path).unwrap();
        let raw_text = std::fs::read_to_string(&path).unwrap();
        assert!(!raw_text.contains("[input]"));
        let reloaded = HardwareConfig::load_strict(&path).unwrap();
        assert!(reloaded.input.is_none());

        let mut inp = InputConfig::default();
        inp.keyboard.repeat_delay = 10;
        inp.mouse.accel_speed = 9.0;
        inp.focus.max_scroll_amount_pct = Some(250);
        cfg.input = Some(inp);
        cfg.sanitize();
        let saved_inp = cfg.input.as_ref().unwrap();
        assert_eq!(saved_inp.keyboard.repeat_delay, 100);
        assert_eq!(saved_inp.mouse.accel_speed, 1.0);
        assert_eq!(saved_inp.focus.max_scroll_amount_pct, Some(100));

        cfg.save_to(&path).unwrap();
        let loaded = HardwareConfig::load_strict(&path).unwrap();
        assert_eq!(loaded, cfg);

        let _ = std::fs::remove_dir_all(&dir);
    }
}

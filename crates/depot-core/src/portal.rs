//! Shared configuration, persistent grants, runtime status, `.portal` /
//! `portals.conf` routing parser, chord normalization, `.desktop` / MIME
//! helpers, dialog IPC, and control-socket IPC for `lamproom-portal`.

use crate::session;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const DEFAULT_MIN_SCALE: f64 = 0.8;
pub const DEFAULT_MAX_SCALE: f64 = 1.6;
pub const GRANTS_VERSION: u32 = 1;

pub fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub fn xdg_config_home() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
}

pub fn xdg_data_home() -> Option<PathBuf> {
    std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
}

pub fn runtime_dir() -> PathBuf {
    if let Some(ov) = std::env::var_os("BAR_ANCHOR_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(ov).join("lamproom");
    }
    session::runtime_dir().unwrap_or_else(|| std::env::temp_dir().join("lamproom"))
}

pub fn portal_config_path() -> Option<PathBuf> {
    xdg_config_home().map(|d| d.join("lamproom").join("portal.toml"))
}

pub fn portal_grants_path() -> Option<PathBuf> {
    session::state_dir().map(|d| d.join("portal-grants.json"))
}

pub fn portal_status_path() -> PathBuf {
    runtime_dir().join("portal-status.json")
}

pub fn portal_socket_path() -> PathBuf {
    runtime_dir().join("portal.sock")
}

pub fn portals_conf_path() -> Option<PathBuf> {
    let dir = xdg_config_home()?.join("xdg-desktop-portal");
    let niri = dir.join("niri-portals.conf");
    if niri.exists() {
        return Some(niri);
    }
    let generic = dir.join("portals.conf");
    if generic.exists() {
        return Some(generic);
    }
    Some(niri)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PortalConfig {
    /// Mirror `bar-anchor` drawer scale into `text-scaling-factor`.
    /// Default false so Chrome/Electron stay at 1.0 unless opted in.
    pub sync_drawer_scale: bool,
    /// Explicit `org.gnome.desktop.interface` `text-scaling-factor` when not mirroring drawer scale.
    pub desktop_text_scale: f64,
    pub high_contrast: bool,
    pub reduced_motion: bool,
    pub gtk_theme_dark: Option<String>,
    pub gtk_theme_light: Option<String>,
    pub font_name: Option<String>,
    pub monospace_font_name: Option<String>,
    pub suppress_shortcuts_when_locked: bool,
}

impl Default for PortalConfig {
    fn default() -> Self {
        Self {
            sync_drawer_scale: false,
            desktop_text_scale: 1.0,
            high_contrast: false,
            reduced_motion: false,
            gtk_theme_dark: Some("Nordic".into()),
            gtk_theme_light: Some("Adwaita".into()),
            font_name: None,
            monospace_font_name: None,
            suppress_shortcuts_when_locked: true,
        }
    }
}

impl PortalConfig {
    pub fn clamped_desktop_scale(&self) -> f64 {
        if self.desktop_text_scale.is_finite() {
            self.desktop_text_scale
                .clamp(DEFAULT_MIN_SCALE, DEFAULT_MAX_SCALE)
        } else {
            1.0
        }
    }

    pub fn load() -> Self {
        let Some(path) = portal_config_path() else {
            return Self::default();
        };
        Self::load_from(&path)
    }

    pub fn load_from(path: &Path) -> Self {
        let Ok(raw) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        toml::from_str(&raw).unwrap_or_default()
    }

    pub fn save(&self) -> Result<()> {
        let path = portal_config_path()
            .ok_or_else(|| anyhow::anyhow!("cannot determine portal.toml path"))?;
        self.save_to(&path)
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        let text = toml::to_string_pretty(self)?;
        session::write_atomic(path, text.as_bytes())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShortcutGrant {
    pub id: String,
    pub description: String,
    /// Canonical Niri chord, e.g. `Ctrl+Shift+M`.
    pub chord: String,
    #[serde(default)]
    pub preferred_trigger: String,
    #[serde(default = "default_true")]
    pub persist: bool,
    #[serde(default)]
    pub granted_at_epoch_ms: u64,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PortalGrants {
    pub version: u32,
    pub shortcuts: BTreeMap<String, Vec<ShortcutGrant>>,
}

impl Default for PortalGrants {
    fn default() -> Self {
        Self {
            version: GRANTS_VERSION,
            shortcuts: BTreeMap::new(),
        }
    }
}

impl PortalGrants {
    pub fn load() -> Self {
        let Some(path) = portal_grants_path() else {
            return Self::default();
        };
        Self::load_from(&path)
    }

    pub fn load_from(path: &Path) -> Self {
        let Ok(raw) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        serde_json::from_str(&raw).unwrap_or_default()
    }

    pub fn save(&self) -> Result<()> {
        let path = portal_grants_path()
            .ok_or_else(|| anyhow::anyhow!("cannot determine portal-grants.json path"))?;
        self.save_to(&path)
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        let bytes = serde_json::to_vec_pretty(self)?;
        session::write_atomic(path, &bytes)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveInhibit {
    pub handle: String,
    pub app_id: String,
    pub flags: u32,
    pub reason: String,
    pub started_epoch_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveShortcutEntry {
    pub id: String,
    pub description: String,
    pub chord: String,
    pub persist: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveShortcutSession {
    pub session_handle: String,
    pub app_id: String,
    pub shortcuts: Vec<ActiveShortcutEntry>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct PortalStatus {
    pub pid: u32,
    pub version: String,
    pub active_theme: String,
    pub color_scheme: u32,
    pub accent_rgb: [f64; 3],
    pub text_scaling_factor: f64,
    pub sync_drawer_scale: bool,
    pub high_contrast: bool,
    pub reduced_motion: bool,
    pub shortcuts_kdl_valid: bool,
    pub shortcuts_include_present: bool,
    pub shortcuts_error: Option<String>,
    pub shortcuts_count: usize,
    pub suppressed_while_locked: u64,
    pub locked: bool,
    pub active_inhibits: Vec<ActiveInhibit>,
    pub active_shortcut_sessions: Vec<ActiveShortcutSession>,
    pub updated_epoch_ms: u64,
}

impl PortalStatus {
    pub fn load() -> Self {
        Self::load_from(&portal_status_path())
    }

    pub fn load_from(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> Result<()> {
        self.save_to(&portal_status_path())
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        let bytes = serde_json::to_vec_pretty(self)?;
        session::write_atomic(path, &bytes)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PortalsConf {
    pub default: Vec<String>,
    pub overrides: BTreeMap<String, Vec<String>>,
}

impl PortalsConf {
    pub fn load() -> Option<Self> {
        let path = portals_conf_path()?;
        let raw = std::fs::read_to_string(path).ok()?;
        Some(parse_portals_conf(&raw))
    }

    pub fn effective_backend(&self, interface: &str) -> Vec<String> {
        if let Some(list) = self.overrides.get(interface)
            && !list.is_empty()
        {
            return list.clone();
        }
        let full = if interface.starts_with("org.freedesktop.impl.portal.") {
            interface.to_owned()
        } else {
            format!("org.freedesktop.impl.portal.{interface}")
        };
        if let Some(list) = self.overrides.get(&full)
            && !list.is_empty()
        {
            return list.clone();
        }
        if let Some(short) = interface.strip_prefix("org.freedesktop.impl.portal.")
            && let Some(list) = self.overrides.get(short)
            && !list.is_empty()
        {
            return list.clone();
        }
        self.default.clone()
    }
}

pub fn parse_portals_conf(raw: &str) -> PortalsConf {
    let mut conf = PortalsConf::default();
    let mut in_preferred = false;
    for line in raw.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_preferred = &line[1..line.len() - 1] == "preferred";
            continue;
        }
        if !in_preferred {
            continue;
        }
        let Some((key, val)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let backends: Vec<String> = val
            .split(';')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        if key == "default" {
            conf.default = backends;
        } else {
            conf.overrides.insert(key.to_owned(), backends);
        }
    }
    conf
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortalFileInfo {
    pub name: String,
    pub dbus_name: String,
    pub interfaces: Vec<String>,
    pub use_in: Vec<String>,
    pub path: PathBuf,
}

pub fn discover_installed_portals(dirs: &[&Path]) -> BTreeMap<String, PortalFileInfo> {
    let mut out = BTreeMap::new();
    for dir in dirs {
        let Ok(rd) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in rd.flatten() {
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) != Some("portal") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let Ok(raw) = std::fs::read_to_string(&path) else {
                continue;
            };
            if let Some(info) = parse_portal_file(stem, &raw, &path) {
                out.entry(stem.to_owned()).or_insert(info);
            }
        }
    }
    out
}

pub fn parse_portal_file(name: &str, raw: &str, path: &Path) -> Option<PortalFileInfo> {
    let mut in_portal = false;
    let mut dbus_name = String::new();
    let mut interfaces = Vec::new();
    let mut use_in = Vec::new();
    for line in raw.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_portal = &line[1..line.len() - 1] == "portal";
            continue;
        }
        if !in_portal {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        match k.trim() {
            "DBusName" => dbus_name = v.trim().to_owned(),
            "Interfaces" => {
                interfaces = v
                    .split(';')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect();
            }
            "UseIn" => {
                use_in = v
                    .split(';')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect();
            }
            _ => {}
        }
    }
    if dbus_name.is_empty() {
        return None;
    }
    Some(PortalFileInfo {
        name: name.to_owned(),
        dbus_name,
        interfaces,
        use_in,
        path: path.to_path_buf(),
    })
}

/// Safe identifier check for D-Bus/KDL tokens (`app_id`, `shortcut_id`).
pub fn is_safe_id(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= 160
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b':' | b'/'))
}

pub mod chord {
    //! Normalization and validation between XDG GlobalShortcuts triggers and Niri chords.

    fn is_safe_key_token(raw: &str) -> bool {
        !raw.is_empty()
            && raw.len() <= 48
            && raw
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    }

    fn normalize_key_name(raw: &str) -> Option<String> {
        let trimmed = raw.trim();
        if !is_safe_key_token(trimmed) {
            return None;
        }
        if trimmed.len() == 1 {
            return Some(trimmed.to_ascii_uppercase());
        }
        let lower = trimmed.to_ascii_lowercase();
        let canonical = match lower.as_str() {
            "return" | "enter" => "Return",
            "escape" | "esc" => "Escape",
            "space" => "Space",
            "tab" => "Tab",
            "backspace" => "BackSpace",
            "delete" => "Delete",
            "insert" => "Insert",
            "home" => "Home",
            "end" => "End",
            "page_up" | "pageup" | "prior" => "Page_Up",
            "page_down" | "pagedown" | "next" => "Page_Down",
            "left" => "Left",
            "right" => "Right",
            "up" => "Up",
            "down" => "Down",
            "plus" => "Plus",
            "minus" => "Minus",
            "equal" => "Equal",
            "comma" => "Comma",
            "period" => "Period",
            "slash" => "Slash",
            "backslash" => "BackSlash",
            "bracketleft" => "BracketLeft",
            "bracketright" => "BracketRight",
            "semicolon" => "Semicolon",
            "apostrophe" => "Apostrophe",
            "grave" => "Grave",
            _ if lower.starts_with('f') && lower[1..].chars().all(|c| c.is_ascii_digit()) => {
                return Some(trimmed.to_ascii_uppercase());
            }
            _ => return Some(trimmed.to_owned()),
        };
        Some(canonical.to_owned())
    }

    /// Parses either an XDG Shortcuts spec (`CTRL+SHIFT+m`, `LOGO+Alt+F9`) or a
    /// Niri chord (`Mod+q`, `Control+Shift+M`, `XF86AudioMicMute`) into canonical
    /// Niri chord form (`Super+Ctrl+Alt+Shift+<Key>`).
    ///
    /// Rejects empty tokens, whitespace inside tokens, quotes, braces, and
    /// duplicate/modifier-only chords to prevent KDL injection.
    pub fn canonicalize_niri_chord(raw: &str) -> Option<String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.len() > 128 {
            return None;
        }
        if trimmed
            .bytes()
            .any(|b| b.is_ascii_control() || matches!(b, b'"' | b'\'' | b'{' | b'}' | b';' | b' '))
        {
            return None;
        }
        let mut has_super = false;
        let mut has_ctrl = false;
        let mut has_alt = false;
        let mut has_shift = false;
        let mut key: Option<String> = None;

        for part in trimmed.split('+') {
            if part.is_empty() {
                return None;
            }
            match part.to_ascii_lowercase().as_str() {
                "super" | "logo" | "meta" | "mod" | "mod4" | "win" => has_super = true,
                "ctrl" | "control" | "primary" => has_ctrl = true,
                "alt" | "mod1" => has_alt = true,
                "shift" => has_shift = true,
                _ => {
                    if key.is_some() {
                        // Multiple non-modifier keys in one chord are invalid.
                        return None;
                    }
                    key = Some(normalize_key_name(part)?);
                }
            }
        }

        let key = key?;
        let mut parts = Vec::with_capacity(5);
        if has_super {
            parts.push("Super");
        }
        if has_ctrl {
            parts.push("Ctrl");
        }
        if has_alt {
            parts.push("Alt");
        }
        if has_shift {
            parts.push("Shift");
        }
        parts.push(&key);
        Some(parts.join("+"))
    }

    /// Converts an XDG GlobalShortcuts `preferred_trigger` string to canonical Niri form.
    pub fn xdg_trigger_to_niri(trigger: &str) -> Option<String> {
        canonicalize_niri_chord(trigger)
    }

    /// Human-readable trigger description returned in `BindShortcuts` / `ListShortcuts`.
    pub fn niri_to_xdg_description(chord: &str) -> String {
        canonicalize_niri_chord(chord).unwrap_or_else(|| crate::text::clean(chord, 64))
    }

    /// Case-insensitive comparison for two already-canonicalized chords.
    pub fn chords_eq(a: &str, b: &str) -> bool {
        a.eq_ignore_ascii_case(b)
    }

    /// Matches two chords accounting for `Mod` == `Super` equivalence and
    /// ASCII case-insensitivity on keysyms.
    pub fn chords_collide(a: &str, b: &str) -> bool {
        match (canonicalize_niri_chord(a), canonicalize_niri_chord(b)) {
            (Some(ca), Some(cb)) => chords_eq(&ca, &cb),
            _ => false,
        }
    }
}

pub mod desktop {
    //! Lightweight `.desktop` entry and `mimeapps.list` helpers for `AppChooser`.

    use super::{xdg_config_home, xdg_data_home};
    use anyhow::Result;
    use std::path::PathBuf;

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct DesktopEntry {
        pub id: String,
        pub name: String,
        pub generic_name: String,
        pub comment: String,
        pub icon: String,
        pub exec: String,
        pub mime_types: Vec<String>,
        pub no_display: bool,
        pub hidden: bool,
        pub terminal: bool,
    }

    pub fn app_dirs() -> Vec<PathBuf> {
        let mut dirs = Vec::new();
        if let Some(data) = xdg_data_home() {
            dirs.push(data.join("applications"));
        }
        dirs.push(PathBuf::from("/usr/local/share/applications"));
        dirs.push(PathBuf::from("/usr/share/applications"));
        dirs
    }

    pub fn parse_desktop_file(id: &str, raw: &str) -> Option<DesktopEntry> {
        let mut in_main = false;
        let mut is_app = false;
        let mut name = String::new();
        let mut generic_name = String::new();
        let mut comment = String::new();
        let mut icon = String::new();
        let mut exec = String::new();
        let mut mime_types = Vec::new();
        let mut no_display = false;
        let mut hidden = false;
        let mut terminal = false;

        for line in raw.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') {
                in_main = &line[1..line.len() - 1] == "Desktop Entry";
                continue;
            }
            if !in_main {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let v = v.trim();
            match k.trim() {
                "Type" => is_app = v == "Application",
                "Name" => name = v.to_owned(),
                "GenericName" => generic_name = v.to_owned(),
                "Comment" => comment = v.to_owned(),
                "Icon" => icon = v.to_owned(),
                "Exec" => exec = v.to_owned(),
                "MimeType" => {
                    mime_types = v
                        .split(';')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .collect();
                }
                "NoDisplay" => no_display = v.eq_ignore_ascii_case("true"),
                "Hidden" => hidden = v.eq_ignore_ascii_case("true"),
                "Terminal" => terminal = v.eq_ignore_ascii_case("true"),
                _ => {}
            }
        }
        if !is_app || name.is_empty() {
            return None;
        }
        Some(DesktopEntry {
            id: id.to_owned(),
            name,
            generic_name,
            comment,
            icon,
            exec,
            mime_types,
            no_display,
            hidden,
            terminal,
        })
    }

    pub fn normalize_desktop_id(raw: &str) -> String {
        let trimmed = raw.trim();
        if let Some(stem) = trimmed.strip_suffix(".desktop") {
            stem.to_owned()
        } else {
            trimmed.to_owned()
        }
    }

    fn from_defaults_entry(de: &crate::defaults::DesktopEntry) -> DesktopEntry {
        DesktopEntry {
            id: de.id.clone(),
            name: de.name.clone(),
            generic_name: de.generic_name.clone(),
            comment: de.comment.clone(),
            icon: de.icon.clone(),
            exec: de.exec.clone(),
            mime_types: de.mime_types.clone(),
            no_display: de.no_display,
            hidden: de.hidden,
            terminal: de.terminal,
        }
    }

    pub fn lookup_app_in(env: &crate::defaults::DefaultsEnv, id: &str) -> Option<DesktopEntry> {
        let catalog = crate::defaults::DesktopCatalog::load(env);
        catalog
            .is_installed(id, &env.desktops)
            .then(|| catalog.get(id))
            .flatten()
            .map(from_defaults_entry)
    }

    pub fn lookup_app(id: &str) -> Option<DesktopEntry> {
        let env = crate::defaults::DefaultsEnv::from_process();
        lookup_app_in(&env, id)
    }

    pub fn list_apps_for_mime_in(
        env: &crate::defaults::DefaultsEnv,
        mime: Option<&str>,
    ) -> Vec<DesktopEntry> {
        let catalog = crate::defaults::DesktopCatalog::load(env);
        let entries = match mime {
            // Include NoDisplay=true handlers when explicitly matching a MIME type
            // (for example okularApplication_pdf.desktop).
            Some(m) if !m.is_empty() => catalog.candidates_for_mime(m, &env.desktops),
            _ => catalog.all_visible_apps(&env.desktops),
        };
        entries.into_iter().map(from_defaults_entry).collect()
    }

    pub fn list_apps_for_mime(mime: Option<&str>) -> Vec<DesktopEntry> {
        let env = crate::defaults::DefaultsEnv::from_process();
        list_apps_for_mime_in(&env, mime)
    }

    pub fn mimeapps_path() -> Option<PathBuf> {
        xdg_config_home().map(|d| d.join("mimeapps.list"))
    }

    pub fn read_mime_default(mime: &str) -> Option<String> {
        let env = crate::defaults::DefaultsEnv::from_process();
        let catalog = crate::defaults::DesktopCatalog::load(&env);
        crate::defaults::resolve_mime(&env, &catalog, mime)
            .effective
            .map(|id| normalize_desktop_id(&id))
    }

    pub fn read_mime_default_from_str(raw: &str, mime: &str) -> Option<String> {
        let mut in_defaults = false;
        for line in raw.lines() {
            let t = line.trim();
            if t.starts_with('[') && t.ends_with(']') {
                in_defaults = &t[1..t.len() - 1] == "Default Applications";
                continue;
            }
            if !in_defaults || t.is_empty() || t.starts_with('#') {
                continue;
            }
            let Some((k, v)) = t.split_once('=') else {
                continue;
            };
            if k.trim() == mime {
                let first = v
                    .split(';')
                    .map(str::trim)
                    .find(|s| !s.is_empty())
                    .map(normalize_desktop_id)?;
                return Some(first);
            }
        }
        None
    }

    pub fn set_mime_default(desktop_id: &str, mime: &str) -> Result<()> {
        let env = crate::defaults::DefaultsEnv::from_process();
        crate::defaults::write_mime_default_direct(&env, mime, desktop_id)
    }

    pub fn update_mimeapps_str(raw: &str, mime: &str, desktop_file: &str) -> String {
        let mut out = String::new();
        let mut saw_defaults = false;
        let mut in_defaults = false;
        let mut wrote_key = false;

        for line in raw.lines() {
            let t = line.trim();
            if t.starts_with('[') && t.ends_with(']') {
                if in_defaults && !wrote_key {
                    out.push_str(&format!("{mime}={desktop_file}\n"));
                    wrote_key = true;
                }
                in_defaults = &t[1..t.len() - 1] == "Default Applications";
                saw_defaults |= in_defaults;
                out.push_str(line);
                out.push('\n');
                continue;
            }
            if in_defaults
                && let Some((k, _)) = t.split_once('=')
                && k.trim() == mime
            {
                if !wrote_key {
                    out.push_str(&format!("{mime}={desktop_file}\n"));
                    wrote_key = true;
                }
                continue;
            }
            out.push_str(line);
            out.push('\n');
        }
        if !saw_defaults {
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str("[Default Applications]\n");
            out.push_str(&format!("{mime}={desktop_file}\n"));
        } else if in_defaults && !wrote_key {
            out.push_str(&format!("{mime}={desktop_file}\n"));
        }
        out
    }
}

pub mod dialog_ipc {
    //! JSON messages exchanged between `lamproom-portal` and `lamproom-board --portal-dialog`.

    use serde::{Deserialize, Serialize};

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct AppChoiceItem {
        pub id: String,
        pub name: String,
        #[serde(default)]
        pub comment: String,
        #[serde(default)]
        pub icon: String,
        #[serde(default)]
        pub is_last_choice: bool,
        #[serde(default)]
        pub is_default: bool,
        #[serde(default)]
        pub from_portal_choices: bool,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct AppChooserSpec {
        pub app_id: String,
        #[serde(default)]
        pub content_type: String,
        #[serde(default)]
        pub filename: String,
        #[serde(default)]
        pub uri: String,
        #[serde(default)]
        pub last_choice: String,
        #[serde(default)]
        pub activation_token: String,
        pub choices: Vec<AppChoiceItem>,
        #[serde(default)]
        pub all_apps: Vec<AppChoiceItem>,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct AccessChoiceOption {
        pub id: String,
        pub label: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct AccessChoice {
        pub id: String,
        pub label: String,
        pub options: Vec<AccessChoiceOption>,
        pub selected: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct AccessSpec {
        pub app_id: String,
        pub title: String,
        pub subtitle: String,
        pub body: String,
        #[serde(default)]
        pub deny_label: String,
        #[serde(default)]
        pub grant_label: String,
        #[serde(default)]
        pub icon: String,
        #[serde(default)]
        pub choices: Vec<AccessChoice>,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(tag = "kind", rename_all = "snake_case")]
    pub enum ShortcutConflict {
        Clear,
        Protected {
            file: String,
            line: usize,
            title: String,
            action: String,
        },
        CrossApp {
            app_id: String,
            shortcut_id: String,
        },
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct ShortcutRequestItem {
        pub id: String,
        pub description: String,
        pub preferred_trigger: String,
        pub proposed_chord: String,
        pub conflict: ShortcutConflict,
        #[serde(default)]
        pub already_granted: bool,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct ProtectedBindEntry {
        pub canonical: String,
        pub file: String,
        pub line: usize,
        pub title: String,
        pub action: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct GlobalShortcutsSpec {
        pub app_id: String,
        #[serde(default)]
        pub app_name: String,
        pub configure_mode: bool,
        pub suppress_when_locked: bool,
        pub shortcuts: Vec<ShortcutRequestItem>,
        #[serde(default)]
        pub protected_binds: Vec<ProtectedBindEntry>,
        #[serde(default)]
        pub other_app_binds: Vec<(String, String, String)>,
        #[serde(default)]
        pub same_app_binds: Vec<(String, String)>,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(tag = "dialog", rename_all = "snake_case")]
    pub enum PortalDialogRequest {
        AppChooser(AppChooserSpec),
        Access(AccessSpec),
        GlobalShortcuts(GlobalShortcutsSpec),
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(tag = "event", rename_all = "snake_case")]
    pub enum PortalDialogEvent {
        UpdateChoices { choices: Vec<AppChoiceItem> },
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct ApprovedShortcut {
        pub id: String,
        pub description: String,
        pub chord: String,
        pub skipped: bool,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(tag = "dialog", rename_all = "snake_case")]
    pub enum PortalDialogResponse {
        AppChooser {
            accepted: bool,
            #[serde(default)]
            choice: String,
            #[serde(default)]
            set_default: bool,
            #[serde(default)]
            activation_token: String,
        },
        Access {
            granted: bool,
            #[serde(default)]
            choices: Vec<(String, String)>,
        },
        GlobalShortcuts {
            approved: bool,
            #[serde(default)]
            persist: bool,
            #[serde(default)]
            bindings: Vec<ApprovedShortcut>,
        },
    }
}

pub mod ipc {
    //! Control socket IPC (`$XDG_RUNTIME_DIR/lamproom/portal.sock`).

    use super::PortalStatus;
    #[cfg(unix)]
    use super::portal_socket_path;
    use serde::{Deserialize, Serialize};

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct PermissionEntry {
        pub table: String,
        pub id: String,
        pub app_id: String,
        pub permissions: Vec<String>,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(tag = "cmd", rename_all = "snake_case")]
    pub enum PortalCtlRequest {
        Status,
        Trigger {
            app_id: String,
            shortcut_id: String,
            #[serde(default)]
            release: bool,
        },
        RevokeShortcut {
            app_id: String,
            #[serde(default)]
            shortcut_id: Option<String>,
        },
        ReleaseInhibit {
            handle: String,
        },
        ReloadSettings,
        ListPermissions,
        RevokePermission {
            table: String,
            id: String,
            app_id: String,
        },
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
    #[serde(default)]
    pub struct PortalCtlReply {
        pub ok: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub error: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub message: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub status: Option<PortalStatus>,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        pub permissions: Vec<PermissionEntry>,
    }

    impl PortalCtlReply {
        pub fn ok() -> Self {
            Self {
                ok: true,
                ..Default::default()
            }
        }

        pub fn err(msg: impl Into<String>) -> Self {
            Self {
                ok: false,
                error: Some(msg.into()),
                ..Default::default()
            }
        }
    }

    #[cfg(unix)]
    pub fn ctl_request(req: &PortalCtlRequest) -> anyhow::Result<PortalCtlReply> {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixStream;
        use std::time::Duration;

        let path = portal_socket_path();
        let mut sock = UnixStream::connect(&path)?;
        sock.set_read_timeout(Some(Duration::from_secs(3)))?;
        sock.set_write_timeout(Some(Duration::from_secs(3)))?;
        let mut line = serde_json::to_string(req)?;
        line.push('\n');
        sock.write_all(line.as_bytes())?;
        let mut resp = String::new();
        BufReader::new(sock).read_line(&mut resp)?;
        Ok(serde_json::from_str(&resp)?)
    }

    #[cfg(not(unix))]
    pub fn ctl_request(_req: &PortalCtlRequest) -> anyhow::Result<PortalCtlReply> {
        anyhow::bail!("lamproom-portal requires Linux")
    }
}

pub fn wait_for_portal_socket(timeout: Duration) -> bool {
    let start = std::time::Instant::now();
    let path = portal_socket_path();
    while start.elapsed() < timeout {
        if path.exists() && crate::proc::socket_alive(&path) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_portals_conf_and_resolves_overrides() {
        let raw = r#"
# comment
[preferred]
default=gtk
org.freedesktop.impl.portal.Settings=lamproom
AppChooser=lamproom;gtk
FileChooser=freight;gtk
"#;
        let conf = parse_portals_conf(raw);
        assert_eq!(conf.default, vec!["gtk"]);
        assert_eq!(
            conf.effective_backend("org.freedesktop.impl.portal.Settings"),
            vec!["lamproom"]
        );
        assert_eq!(conf.effective_backend("Settings"), vec!["lamproom"]);
        assert_eq!(
            conf.effective_backend("org.freedesktop.impl.portal.AppChooser"),
            vec!["lamproom", "gtk"]
        );
        assert_eq!(
            conf.effective_backend("org.freedesktop.impl.portal.Print"),
            vec!["gtk"]
        );
    }

    #[test]
    fn parses_portal_ini_file() {
        let raw = r#"[portal]
DBusName=org.freedesktop.impl.portal.desktop.lamproom
Interfaces=org.freedesktop.impl.portal.Settings;org.freedesktop.impl.portal.Inhibit;
UseIn=niri;sway
"#;
        let info = parse_portal_file("lamproom", raw, Path::new("/tmp/lamproom.portal")).unwrap();
        assert_eq!(
            info.dbus_name,
            "org.freedesktop.impl.portal.desktop.lamproom"
        );
        assert_eq!(info.interfaces.len(), 2);
        assert_eq!(info.use_in, vec!["niri", "sway"]);
    }

    #[test]
    fn chord_normalizer_handles_aliases_and_rejects_injection() {
        assert_eq!(
            chord::xdg_trigger_to_niri("CTRL+SHIFT+m").as_deref(),
            Some("Ctrl+Shift+M")
        );
        assert_eq!(
            chord::xdg_trigger_to_niri("LOGO+Alt+f9").as_deref(),
            Some("Super+Alt+F9")
        );
        assert_eq!(
            chord::canonicalize_niri_chord("Mod+m").as_deref(),
            Some("Super+M")
        );
        assert!(chord::chords_collide("Mod+Q", "LOGO+q"));
        assert_eq!(
            chord::canonicalize_niri_chord("XF86AudioMicMute").as_deref(),
            Some("XF86AudioMicMute")
        );
        assert!(chord::canonicalize_niri_chord("Ctrl+Shift+M { spawn \"sh\"; }").is_none());
        assert!(chord::canonicalize_niri_chord("Ctrl+\"M\"").is_none());
        assert!(chord::canonicalize_niri_chord("Ctrl+Shift").is_none());
        assert!(chord::canonicalize_niri_chord("Ctrl+A+B").is_none());
        assert!(chord::canonicalize_niri_chord("Ctrl+\nM").is_none());
    }

    #[test]
    fn desktop_parser_and_mimeapps_round_trip() {
        let raw = r#"[Desktop Entry]
Type=Application
Name=Chromium
Comment=Web browser
Icon=chromium
Exec=chromium %U
MimeType=text/html;x-scheme-handler/https;
"#;
        let de = desktop::parse_desktop_file("chromium", raw).unwrap();
        assert_eq!(de.name, "Chromium");
        assert_eq!(de.mime_types, vec!["text/html", "x-scheme-handler/https"]);

        let updated = desktop::update_mimeapps_str(
            "[Added Associations]\ntext/plain=nvim.desktop;\n",
            "application/pdf",
            "org.pwmt.zathura.desktop",
        );
        assert_eq!(
            desktop::read_mime_default_from_str(&updated, "application/pdf").as_deref(),
            Some("org.pwmt.zathura")
        );
        let replaced = desktop::update_mimeapps_str(&updated, "application/pdf", "firefox.desktop");
        assert_eq!(
            desktop::read_mime_default_from_str(&replaced, "application/pdf").as_deref(),
            Some("firefox")
        );
    }

    #[test]
    fn portal_catalog_respects_hidden_masking_extra_data_dirs_and_nodisplay_mime() {
        let dir = std::env::temp_dir().join(format!("depot-portal-apps-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let user_data = dir.join("user");
        let flatpak_data = dir.join("flatpak");
        let user_apps = user_data.join("applications");
        let flatpak_apps = flatpak_data.join("applications");
        std::fs::create_dir_all(&user_apps).unwrap();
        std::fs::create_dir_all(&flatpak_apps).unwrap();
        std::fs::write(
            flatpak_apps.join("thunar.desktop"),
            "[Desktop Entry]\nType=Application\nName=Thunar\nExec=thunar\n",
        )
        .unwrap();
        std::fs::write(
            flatpak_apps.join("org.example.App.desktop"),
            "[Desktop Entry]\nType=Application\nName=Flatpak App\nExec=app\n",
        )
        .unwrap();
        std::fs::write(
            flatpak_apps.join("okularApplication_pdf.desktop"),
            "[Desktop Entry]\nType=Application\nName=Okular PDF\nExec=okular %U\nNoDisplay=true\nMimeType=application/pdf;\n",
        )
        .unwrap();
        std::fs::write(
            user_apps.join("thunar.desktop"),
            "[Desktop Entry]\nHidden=true\n",
        )
        .unwrap();

        let env = crate::defaults::DefaultsEnv {
            config_home: dir.join("cfg"),
            state_home: dir.join("state"),
            data_dirs: vec![user_data, flatpak_data],
            config_dirs: vec![],
            desktops: vec!["niri".to_owned()],
            defaults_config_override: None,
            chrome_config_dir: dir.join("cfg/google-chrome"),
        };
        assert!(desktop::lookup_app_in(&env, "thunar").is_none());
        assert!(desktop::lookup_app_in(&env, "org.example.App").is_some());
        let all = desktop::list_apps_for_mime_in(&env, None);
        assert!(all.iter().any(|e| e.id == "org.example.App"));
        assert!(!all.iter().any(|e| e.id == "thunar"));
        let pdf = desktop::list_apps_for_mime_in(&env, Some("application/pdf"));
        assert!(pdf.iter().any(|e| e.id == "okularApplication_pdf"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn portal_config_and_grants_round_trip() {
        let dir = std::env::temp_dir().join(format!("depot-portal-core-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let cfg = PortalConfig {
            sync_drawer_scale: true,
            desktop_text_scale: 1.25,
            high_contrast: true,
            ..Default::default()
        };
        let cfg_path = dir.join("portal.toml");
        cfg.save_to(&cfg_path).unwrap();
        assert_eq!(PortalConfig::load_from(&cfg_path), cfg);

        let mut grants = PortalGrants::default();
        grants.shortcuts.insert(
            "com.obsproject.Studio".into(),
            vec![ShortcutGrant {
                id: "toggle_mute".into(),
                description: "Toggle mute".into(),
                chord: "Ctrl+Shift+M".into(),
                preferred_trigger: "CTRL+SHIFT+m".into(),
                persist: true,
                granted_at_epoch_ms: 42,
            }],
        );
        let gpath = dir.join("portal-grants.json");
        grants.save_to(&gpath).unwrap();
        assert_eq!(PortalGrants::load_from(&gpath), grants);

        let _ = std::fs::remove_dir_all(&dir);
    }
}

//! `org.freedesktop.impl.portal.Settings` backed live by Depot's active theme,
//! `bar-anchor` config, and `~/.config/lamproom/portal.toml`.

use crate::linux::PortalError;
use bar_anchor::config::Config;
use bar_anchor::palette::{self, Palette, Rgb, ThemeId};
use depot_core::portal::PortalConfig;
use depot_core::watch::{WaitOutcome, Watcher};
use std::collections::{BTreeMap, HashMap};
use std::os::fd::RawFd;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use zbus::{Connection, OwnedVariant, Variant, interface};

pub const NS_APPEARANCE: &str = "org.freedesktop.appearance";
pub const NS_GNOME_IFACE: &str = "org.gnome.desktop.interface";

#[derive(Debug, Clone, PartialEq)]
pub enum SettingVal {
    I32(i32),
    U32(u32),
    F64(f64),
    Rgb([f64; 3]),
    Str(String),
}

impl SettingVal {
    fn to_owned_variant(&self) -> OwnedVariant {
        let v = match self {
            SettingVal::I32(n) => Variant::from(*n),
            SettingVal::U32(n) => Variant::from(*n),
            SettingVal::F64(f) => Variant::from(*f),
            SettingVal::Rgb([r, g, b]) => Variant::from((*r, *g, *b)),
            SettingVal::Str(s) => Variant::from(s.clone()),
        };
        OwnedVariant::try_from(v).expect("setting variant converts")
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SettingsSnapshot {
    pub theme: ThemeId,
    pub color_scheme: u32,
    pub accent_rgb: [f64; 3],
    pub text_scaling_factor: f64,
    pub sync_drawer_scale: bool,
    pub high_contrast: bool,
    pub reduced_motion: bool,
    pub values: BTreeMap<String, BTreeMap<String, SettingVal>>,
}

#[derive(Debug, Clone, Default)]
pub struct PassthroughCache {
    pub cursor_theme: Option<String>,
    pub cursor_size: Option<String>,
    pub icon_theme: Option<String>,
    pub clock_format: Option<String>,
    pub font_name: Option<String>,
    pub monospace_font_name: Option<String>,
}

impl PassthroughCache {
    pub fn probe_host() -> Self {
        if std::env::var_os("DEPOT_PORTAL_SKIP_GSETTINGS").is_some()
            || depot_core::proc::find_in_path("gsettings").is_none()
        {
            return Self::default();
        }
        Self {
            cursor_theme: gsettings_get(NS_GNOME_IFACE, "cursor-theme"),
            cursor_size: gsettings_get(NS_GNOME_IFACE, "cursor-size"),
            icon_theme: gsettings_get(NS_GNOME_IFACE, "icon-theme"),
            clock_format: gsettings_get(NS_GNOME_IFACE, "clock-format"),
            font_name: gsettings_get(NS_GNOME_IFACE, "font-name"),
            monospace_font_name: gsettings_get(NS_GNOME_IFACE, "monospace-font-name"),
        }
    }
}

fn gsettings_get(schema: &str, key: &str) -> Option<String> {
    let out = Command::new("gsettings")
        .args(["get", schema, key])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let raw = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    let trimmed = raw.trim_matches('\'');
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn rgb_tuple(c: Rgb) -> [f64; 3] {
    [
        (c.0 as f64 / 255.0 * 10_000.0).round() / 10_000.0,
        (c.1 as f64 / 255.0 * 10_000.0).round() / 10_000.0,
        (c.2 as f64 / 255.0 * 10_000.0).round() / 10_000.0,
    ]
}

fn gnome_accent_name(id: ThemeId) -> &'static str {
    match id {
        ThemeId::Nord => "blue",
        ThemeId::Gruvbox => "orange",
        ThemeId::Catppuccin => "purple",
        ThemeId::TokyoNight => "slate",
        ThemeId::RosePine => "pink",
        ThemeId::Kanagawa => "yellow",
        ThemeId::Paper => "teal",
        ThemeId::Latte => "purple",
    }
}

pub fn build_snapshot(cache: &PassthroughCache) -> SettingsSnapshot {
    let theme = palette::active_theme();
    let pal = Palette::for_theme(theme);
    let drawer_cfg = Config::load();
    let portal_cfg = PortalConfig::load();

    let is_light = theme.is_light();
    let color_scheme = if is_light { 2 } else { 1 };
    let accent_rgb = rgb_tuple(pal.accent);
    let contrast = if portal_cfg.high_contrast { 1 } else { 0 };
    let reduced_motion = if portal_cfg.reduced_motion { 1 } else { 0 };
    let text_scaling_factor = if portal_cfg.sync_drawer_scale {
        let factor = drawer_cfg.scale.factor();
        (factor * 100.0).round() / 100.0
    } else {
        portal_cfg.clamped_desktop_scale()
    };

    let mut appearance = BTreeMap::new();
    appearance.insert("color-scheme".into(), SettingVal::U32(color_scheme));
    appearance.insert("accent-color".into(), SettingVal::Rgb(accent_rgb));
    appearance.insert("contrast".into(), SettingVal::U32(contrast));
    appearance.insert("reduced-motion".into(), SettingVal::U32(reduced_motion));

    let mut gnome = BTreeMap::new();
    gnome.insert(
        "color-scheme".into(),
        SettingVal::Str(if is_light {
            "prefer-light".into()
        } else {
            "prefer-dark".into()
        }),
    );
    gnome.insert(
        "accent-color".into(),
        SettingVal::Str(gnome_accent_name(theme).into()),
    );
    let gtk_theme = if is_light {
        portal_cfg
            .gtk_theme_light
            .clone()
            .unwrap_or_else(|| "Adwaita".into())
    } else {
        portal_cfg
            .gtk_theme_dark
            .clone()
            .unwrap_or_else(|| "Nordic".into())
    };
    gnome.insert("gtk-theme".into(), SettingVal::Str(gtk_theme));
    gnome.insert(
        "text-scaling-factor".into(),
        SettingVal::F64(text_scaling_factor),
    );
    if let Some(font) = portal_cfg
        .font_name
        .as_deref()
        .or(cache.font_name.as_deref())
        .filter(|s| !s.is_empty())
    {
        gnome.insert("font-name".into(), SettingVal::Str(font.to_owned()));
    }
    if let Some(mono) = portal_cfg
        .monospace_font_name
        .as_deref()
        .or(cache.monospace_font_name.as_deref())
        .filter(|s| !s.is_empty())
    {
        gnome.insert(
            "monospace-font-name".into(),
            SettingVal::Str(mono.to_owned()),
        );
    }
    if let Some(v) = cache.cursor_theme.as_deref() {
        gnome.insert("cursor-theme".into(), SettingVal::Str(v.to_owned()));
    }
    if let Some(v) = cache.cursor_size.as_deref()
        && let Ok(n) = v.parse::<i32>()
    {
        gnome.insert("cursor-size".into(), SettingVal::I32(n));
    }
    if let Some(v) = cache.icon_theme.as_deref() {
        gnome.insert("icon-theme".into(), SettingVal::Str(v.to_owned()));
    }
    if let Some(v) = cache.clock_format.as_deref() {
        gnome.insert("clock-format".into(), SettingVal::Str(v.to_owned()));
    }

    let mut values = BTreeMap::new();
    values.insert(NS_APPEARANCE.into(), appearance);
    values.insert(NS_GNOME_IFACE.into(), gnome);

    SettingsSnapshot {
        theme,
        color_scheme,
        accent_rgb,
        text_scaling_factor,
        sync_drawer_scale: portal_cfg.sync_drawer_scale,
        high_contrast: portal_cfg.high_contrast,
        reduced_motion: portal_cfg.reduced_motion,
        values,
    }
}

pub fn namespace_matches(ns: &str, patterns: &[String]) -> bool {
    if patterns.is_empty() {
        return true;
    }
    for pat in patterns {
        if pat.is_empty() || pat == ns {
            return true;
        }
        if let Some(prefix) = pat.strip_suffix(".*")
            && (ns == prefix || ns.starts_with(&format!("{prefix}.")))
        {
            return true;
        }
        if let Some(prefix) = pat.strip_suffix('*')
            && ns.starts_with(prefix)
        {
            return true;
        }
    }
    false
}

pub fn diff_snapshots(
    old: &SettingsSnapshot,
    new: &SettingsSnapshot,
) -> Vec<(String, String, SettingVal)> {
    let mut changed = Vec::new();
    for (ns, keys) in &new.values {
        let old_ns = old.values.get(ns);
        for (k, v) in keys {
            if old_ns.and_then(|m| m.get(k)) != Some(v) {
                changed.push((ns.clone(), k.clone(), v.clone()));
            }
        }
    }
    changed
}

pub fn watched_settings_paths() -> Vec<PathBuf> {
    [
        palette::theme_json_path(),
        bar_anchor::config::config_path(),
        depot_core::portal::portal_config_path(),
    ]
    .into_iter()
    .flatten()
    .collect()
}

#[derive(Clone)]
pub struct SettingsBackend {
    state: Arc<Mutex<(PassthroughCache, SettingsSnapshot)>>,
}

impl SettingsBackend {
    pub fn new() -> Self {
        let cache = PassthroughCache::probe_host();
        let snap = build_snapshot(&cache);
        Self {
            state: Arc::new(Mutex::new((cache, snap))),
        }
    }

    pub fn snapshot(&self) -> SettingsSnapshot {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .1
            .clone()
    }

    pub async fn reload_and_emit(&self, conn: &Connection) -> Option<SettingsSnapshot> {
        let (changes, new_snap) = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let new_snap = build_snapshot(&guard.0);
            if guard.1 == new_snap {
                return None;
            }
            let changes = diff_snapshots(&guard.1, &new_snap);
            guard.1 = new_snap.clone();
            (changes, new_snap)
        };
        if !changes.is_empty() {
            match conn
                .object_server()
                .interface::<_, Self>(crate::linux::PORTAL_PATH)
                .await
            {
                Ok(iface) => {
                    let emitter = iface.signal_emitter();
                    for (ns, key, val) in changes {
                        if let Err(e) =
                            Self::setting_changed(emitter, &ns, &key, val.to_owned_variant()).await
                        {
                            eprintln!("lamproom-portal: SettingChanged emit failed: {e}");
                        }
                    }
                }
                Err(e) => {
                    eprintln!("lamproom-portal: settings interface lookup failed: {e}");
                }
            }
        }
        Some(new_snap)
    }

    pub fn spawn_watcher(
        &self,
        conn: Connection,
        cancel_fd: RawFd,
        on_change: Arc<dyn Fn() + Send + Sync>,
    ) -> Option<std::thread::JoinHandle<()>> {
        let backend = self.clone();
        let mut watch = Watcher::new_many(watched_settings_paths()).ok()?;
        std::thread::Builder::new()
            .name("portal-settings-watch".into())
            .spawn(move || {
                loop {
                    match watch.wait_with_cancel(cancel_fd, -1) {
                        WaitOutcome::Cancelled | WaitOutcome::StdoutClosed => return,
                        WaitOutcome::Changed { rebuild } => {
                            if rebuild {
                                watch.rebuild();
                            }
                            if zbus::block_on(backend.reload_and_emit(&conn)).is_some() {
                                on_change();
                            }
                        }
                        WaitOutcome::Timeout => {
                            watch.rebuild();
                        }
                    }
                }
            })
            .ok()
    }
}

#[interface(name = "org.freedesktop.impl.portal.Settings")]
impl SettingsBackend {
    async fn read_all(
        &self,
        namespaces: Vec<String>,
    ) -> HashMap<String, HashMap<String, OwnedVariant>> {
        let snap = self.snapshot();
        let mut out = HashMap::new();
        for (ns, keys) in snap.values {
            if !namespace_matches(&ns, &namespaces) {
                continue;
            }
            let map: HashMap<String, OwnedVariant> = keys
                .into_iter()
                .map(|(k, v)| (k, v.to_owned_variant()))
                .collect();
            out.insert(ns, map);
        }
        out
    }

    async fn read(&self, namespace: String, key: String) -> Result<OwnedVariant, PortalError> {
        let snap = self.snapshot();
        snap.values
            .get(&namespace)
            .and_then(|m| m.get(&key))
            .map(SettingVal::to_owned_variant)
            .ok_or_else(|| PortalError::NotFound(format!("unknown setting {namespace}.{key}")))
    }

    #[zbus(signal)]
    async fn setting_changed(
        emitter: &zbus::object_server::SignalEmitter<'_>,
        namespace: &str,
        key: &str,
        value: OwnedVariant,
    ) -> zbus::Result<()>;

    #[zbus(property, name = "version")]
    async fn version(&self) -> u32 {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn namespace_globbing_matches_xdg_rules() {
        assert!(namespace_matches(NS_APPEARANCE, &[]));
        assert!(namespace_matches(NS_APPEARANCE, &["".into()]));
        assert!(namespace_matches(NS_APPEARANCE, &[NS_APPEARANCE.into()]));
        assert!(namespace_matches(
            NS_APPEARANCE,
            &["org.freedesktop.*".into()]
        ));
        assert!(!namespace_matches(NS_APPEARANCE, &["org.gnome.*".into()]));
        assert!(namespace_matches(
            NS_GNOME_IFACE,
            &["org.gnome.desktop.*".into()]
        ));
    }
}

//! Shared preferences for the Lamproom theme switcher (`$XDG_STATE_HOME/lamproom/prefs.json`).

use bar_anchor::palette::{self, ThemeId};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct ThemePrefs {
    pub wallpaper_sync: bool,
    pub last_dark: ThemeId,
    pub last_light: ThemeId,
}

impl Default for ThemePrefs {
    fn default() -> Self {
        Self {
            wallpaper_sync: true,
            last_dark: ThemeId::Nord,
            last_light: ThemeId::Paper,
        }
    }
}

impl ThemePrefs {
    pub fn prefs_path() -> Option<PathBuf> {
        palette::state_dir().map(|d| d.join("prefs.json"))
    }

    pub fn load() -> Self {
        let Some(path) = Self::prefs_path() else {
            return Self::default();
        };
        Self::load_from(&path)
    }

    pub fn load_from(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> anyhow::Result<PathBuf> {
        let path = Self::prefs_path()
            .ok_or_else(|| anyhow::anyhow!("cannot determine Lamproom state dir"))?;
        self.save_to(&path)?;
        Ok(path)
    }

    pub fn save_to(&self, path: &Path) -> anyhow::Result<()> {
        let parent = path
            .parent()
            .ok_or_else(|| anyhow::anyhow!("path has no parent: {}", path.display()))?;
        std::fs::create_dir_all(parent)?;
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("prefs");
        let tmp = parent.join(format!(".{name}.tmp.{}", std::process::id()));
        let bytes = serde_json::to_vec_pretty(self)?;
        std::fs::write(&tmp, bytes)?;
        #[cfg(windows)]
        if path.exists() {
            let _ = std::fs::remove_file(path);
        }
        if let Err(e) = std::fs::rename(&tmp, path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e.into());
        }
        Ok(())
    }

    /// Remembers `id` as the latest dark or light theme so `flip` restores it.
    pub fn record(&mut self, id: ThemeId) {
        if id.is_light() {
            self.last_light = id;
        } else {
            self.last_dark = id;
        }
    }

    /// Target theme when flipping between dark and light.
    pub fn flip_target(&self, current: ThemeId) -> ThemeId {
        if current.is_light() {
            if self.last_dark.is_light() {
                ThemeId::Nord
            } else {
                self.last_dark
            }
        } else if self.last_light.is_light() {
            self.last_light
        } else {
            ThemeId::Paper
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefs_round_trip_and_flip() {
        let dir = std::env::temp_dir().join(format!("depot-prefs-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("prefs.json");

        let mut prefs = ThemePrefs::load_from(&path);
        assert!(prefs.wallpaper_sync);
        assert_eq!(prefs.last_dark, ThemeId::Nord);
        assert_eq!(prefs.last_light, ThemeId::Paper);

        prefs.record(ThemeId::TokyoNight);
        prefs.record(ThemeId::Latte);
        prefs.wallpaper_sync = false;
        prefs.save_to(&path).unwrap();

        let loaded = ThemePrefs::load_from(&path);
        assert!(!loaded.wallpaper_sync);
        assert_eq!(loaded.flip_target(ThemeId::Nord), ThemeId::Latte);
        assert_eq!(loaded.flip_target(ThemeId::Paper), ThemeId::TokyoNight);

        let _ = std::fs::remove_dir_all(&dir);
    }
}

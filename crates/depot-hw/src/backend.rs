//! Compositor backend trait, capabilities, and conflict model.

use crate::model::{InputConfig, OutputRule};
use anyhow::{Result, bail};
use bar_anchor::{Compositor, OutputInfo};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BackendKind {
    Niri,
    Sway,
    Hyprland,
    Lamproom,
}

impl BackendKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Niri => "niri",
            Self::Sway => "sway",
            Self::Hyprland => "hyprland",
            Self::Lamproom => "lamproom",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Niri => "Niri",
            Self::Sway => "Sway",
            Self::Hyprland => "Hyprland",
            Self::Lamproom => "Lamproom",
        }
    }
}

/// Feature gates reported honestly by each compositor backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capabilities {
    pub live_output_ipc: bool,
    pub live_input_ipc: bool,
    pub vrr_on_demand: bool,
    pub atomic_output_tx: bool,
    pub color_management_hdr: bool,
    pub bit_depth_control: bool,
    pub per_device_input: bool,
    pub hotplug_ipc_events: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigConflict {
    pub file: PathBuf,
    pub line: usize,
    pub key: String,
    pub detail: String,
}

pub trait CompositorBackend: Send + Sync {
    fn kind(&self) -> BackendKind;
    fn capabilities(&self) -> Capabilities;
    fn version_label(&self) -> String;

    fn query_outputs(&self) -> Result<Vec<OutputInfo>>;
    fn apply_outputs_transient(&self, rules: &[OutputRule]) -> Result<()>;

    fn compile_displays(&self, rules: &[OutputRule]) -> String;
    fn compile_input(&self, cfg: &InputConfig) -> String;

    fn displays_dropin_path(&self) -> Option<PathBuf>;
    fn input_dropin_path(&self) -> Option<PathBuf>;
    fn main_config_path(&self) -> Option<PathBuf>;

    fn validate_displays(&self, rules: &[OutputRule]) -> Result<()>;
    fn validate_and_write_displays(&self, rules: &[OutputRule]) -> Result<PathBuf>;
    fn validate_and_write_input(&self, cfg: &InputConfig) -> Result<PathBuf>;
    fn validate_current(&self) -> Result<()>;

    fn apply_input_live(&self, cfg: &InputConfig) -> Result<()>;
    fn reload_config(&self) -> Result<()>;

    fn detect_conflicts(&self) -> Vec<ConfigConflict>;
    fn workspace_pins(&self) -> BTreeMap<String, Vec<String>>;
    fn include_snippet(&self) -> String;
}

/// Returns conflicts relevant to domains the user has opted into (displays
/// and/or input). Returns an empty list before either domain is initialized.
pub fn active_conflicts(
    backend: &dyn CompositorBackend,
    cfg: &crate::model::HardwareConfig,
) -> Vec<ConfigConflict> {
    let has_displays = !cfg.displays.profiles.is_empty()
        || backend.displays_dropin_path().is_some_and(|p| p.exists());
    let has_input = cfg.input.is_some() || backend.input_dropin_path().is_some_and(|p| p.exists());
    if !has_displays && !has_input {
        return Vec::new();
    }
    backend
        .detect_conflicts()
        .into_iter()
        .filter(|c| {
            let is_disp = c.key == "output" || c.key.contains("displays");
            let is_input = c.key == "input" || c.key.contains("input");
            if is_disp {
                has_displays
            } else if is_input {
                has_input
            } else {
                true
            }
        })
        .collect()
}

/// Selects the backend for the currently running Wayland compositor.
pub fn detect_backend() -> Result<Box<dyn CompositorBackend>> {
    match Compositor::current() {
        Some(Compositor::Roadbed) => Ok(Box::new(crate::roadbed::RoadbedBackend)),
        Some(Compositor::Niri) => Ok(Box::new(crate::niri::NiriBackend)),
        Some(Compositor::Sway) => Ok(Box::new(crate::sway::SwayBackend)),
        Some(Compositor::Hyprland) => bail!(
            "Hyprland display/input editing is not yet implemented in depot-hw; only read-only queries exist"
        ),
        None => bail!(
            "no supported Wayland compositor IPC found (checked ROADBED_SOCKET, NIRI_SOCKET, SWAYSOCK)"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{DisplayProfile, HardwareConfig, InputConfig, OutputRule};
    use anyhow::anyhow;
    use bar_anchor::OutputInfo;

    struct ConflictBackend(Vec<ConfigConflict>);

    impl CompositorBackend for ConflictBackend {
        fn kind(&self) -> BackendKind {
            BackendKind::Niri
        }
        fn capabilities(&self) -> Capabilities {
            Capabilities {
                live_output_ipc: true,
                live_input_ipc: false,
                vrr_on_demand: true,
                atomic_output_tx: false,
                color_management_hdr: false,
                bit_depth_control: false,
                per_device_input: false,
                hotplug_ipc_events: false,
            }
        }
        fn version_label(&self) -> String {
            "Niri".into()
        }
        fn query_outputs(&self) -> Result<Vec<OutputInfo>> {
            Ok(Vec::new())
        }
        fn apply_outputs_transient(&self, _: &[OutputRule]) -> Result<()> {
            Ok(())
        }
        fn compile_displays(&self, _: &[OutputRule]) -> String {
            String::new()
        }
        fn compile_input(&self, _: &InputConfig) -> String {
            String::new()
        }
        fn displays_dropin_path(&self) -> Option<PathBuf> {
            None
        }
        fn input_dropin_path(&self) -> Option<PathBuf> {
            None
        }
        fn main_config_path(&self) -> Option<PathBuf> {
            None
        }
        fn validate_displays(&self, _: &[OutputRule]) -> Result<()> {
            Ok(())
        }
        fn validate_and_write_displays(&self, _: &[OutputRule]) -> Result<PathBuf> {
            Err(anyhow!("unused"))
        }
        fn validate_and_write_input(&self, _: &InputConfig) -> Result<PathBuf> {
            Err(anyhow!("unused"))
        }
        fn validate_current(&self) -> Result<()> {
            Ok(())
        }
        fn apply_input_live(&self, _: &InputConfig) -> Result<()> {
            Ok(())
        }
        fn reload_config(&self) -> Result<()> {
            Ok(())
        }
        fn detect_conflicts(&self) -> Vec<ConfigConflict> {
            self.0.clone()
        }
        fn workspace_pins(&self) -> BTreeMap<String, Vec<String>> {
            BTreeMap::new()
        }
        fn include_snippet(&self) -> String {
            String::new()
        }
    }

    #[test]
    fn active_conflicts_filters_by_initialized_domain() {
        let b = ConflictBackend(vec![
            ConfigConflict {
                file: PathBuf::from("config.kdl"),
                line: 10,
                key: "output".into(),
                detail: "inline output".into(),
            },
            ConfigConflict {
                file: PathBuf::from("config.kdl"),
                line: 20,
                key: "input".into(),
                detail: "inline input".into(),
            },
            ConfigConflict {
                file: PathBuf::from("config.kdl"),
                line: 0,
                key: "niri-displays.kdl".into(),
                detail: "missing".into(),
            },
            ConfigConflict {
                file: PathBuf::from("config.kdl"),
                line: 0,
                key: "niri-input.kdl".into(),
                detail: "missing".into(),
            },
        ]);

        let empty = HardwareConfig::default();
        assert!(active_conflicts(&b, &empty).is_empty());

        let mut disp_only = HardwareConfig::default();
        disp_only.displays.profiles.push(DisplayProfile {
            name: "desk".into(),
            outputs: Vec::new(),
        });
        let got = active_conflicts(&b, &disp_only);
        assert_eq!(got.len(), 2);
        assert!(
            got.iter()
                .all(|c| c.key == "output" || c.key == "niri-displays.kdl")
        );
    }
}

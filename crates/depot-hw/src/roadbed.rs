//! Roadbed (`LR-23`) backend for `depot-hw`.
//!
//! Reports capabilities honestly for the current Niri-compatible IPC surface
//! under `BackendKind::Lamproom` and validates `~/.config/roadbed/config.kdl`
//! with `roadbed validate` when present.

use crate::backend::{BackendKind, Capabilities, CompositorBackend, ConfigConflict};
use crate::model::{InputConfig, OutputRule};
use crate::niri::NiriBackend;
use anyhow::{Context, Result, bail};
use bar_anchor::OutputInfo;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

pub struct RoadbedBackend;

impl CompositorBackend for RoadbedBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::Lamproom
    }

    fn capabilities(&self) -> Capabilities {
        // Only advertise features wired end-to-end through this backend today.
        // Upgrade individual flags once native Roadbed IPC actions replace the
        // Niri-compatible delegation below.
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
        Command::new("roadbed")
            .arg("--version")
            .output()
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .map(|s| s.lines().next().unwrap_or("Roadbed").trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| String::from("Roadbed"))
    }

    fn query_outputs(&self) -> Result<Vec<OutputInfo>> {
        crate::niri::query_outputs_with("roadbed", bar_anchor::roadbed::query)
    }

    fn apply_outputs_transient(&self, rules: &[OutputRule]) -> Result<()> {
        crate::niri::apply_outputs_transient_with(
            rules,
            "roadbed",
            || self.query_outputs(),
            bar_anchor::roadbed::request,
        )
    }

    fn compile_displays(&self, rules: &[OutputRule]) -> String {
        NiriBackend.compile_displays(rules)
    }

    fn compile_input(&self, cfg: &InputConfig) -> String {
        NiriBackend.compile_input(cfg)
    }

    fn displays_dropin_path(&self) -> Option<PathBuf> {
        NiriBackend.displays_dropin_path()
    }

    fn input_dropin_path(&self) -> Option<PathBuf> {
        NiriBackend.input_dropin_path()
    }

    fn main_config_path(&self) -> Option<PathBuf> {
        crate::model::xdg_config_dir()
            .map(|d| d.join("roadbed").join("config.kdl"))
            .filter(|p| p.exists())
            .or_else(|| NiriBackend.main_config_path())
    }

    fn validate_displays(&self, rules: &[OutputRule]) -> Result<()> {
        if !crate::profile::has_enabled_output(rules) {
            bail!("refusing to persist a display config with zero enabled outputs");
        }
        let kdl = crate::niri::compile_displays_kdl(rules);
        crate::niri::validate_candidate_dropin_with(
            &kdl,
            crate::niri::DISPLAYS_FILE,
            self.main_config_path().as_deref(),
            "roadbed",
        )
    }

    fn validate_and_write_displays(&self, rules: &[OutputRule]) -> Result<PathBuf> {
        if !crate::profile::has_enabled_output(rules) {
            bail!("refusing to persist a display config with zero enabled outputs");
        }
        let path = self
            .displays_dropin_path()
            .ok_or_else(|| anyhow::anyhow!("cannot determine roadbed displays drop-in path"))?;
        let kdl = crate::niri::compile_displays_kdl(rules);
        crate::niri::validate_candidate_dropin_with(
            &kdl,
            crate::niri::DISPLAYS_FILE,
            self.main_config_path().as_deref(),
            "roadbed",
        )?;
        crate::model::write_atomic_preserving_symlink(&path, kdl.as_bytes())?;
        Ok(path)
    }

    fn validate_and_write_input(&self, cfg: &InputConfig) -> Result<PathBuf> {
        let path = self
            .input_dropin_path()
            .ok_or_else(|| anyhow::anyhow!("cannot determine roadbed input drop-in path"))?;
        let kdl = crate::niri::compile_input_kdl(cfg);
        crate::niri::validate_candidate_dropin_with(
            &kdl,
            crate::niri::INPUT_FILE,
            self.main_config_path().as_deref(),
            "roadbed",
        )?;
        crate::model::write_atomic_preserving_symlink(&path, kdl.as_bytes())?;
        Ok(path)
    }

    fn validate_current(&self) -> Result<()> {
        let Some(cfg) = self.main_config_path().filter(|p| p.exists()) else {
            return Ok(());
        };
        run_roadbed_validate(&cfg)
    }

    fn apply_input_live(&self, cfg: &InputConfig) -> Result<()> {
        let _ = self.validate_and_write_input(cfg)?;
        self.reload_config()
    }

    fn reload_config(&self) -> Result<()> {
        crate::niri::reload_config_with("roadbed", bar_anchor::roadbed::request)
    }

    fn detect_conflicts(&self) -> Vec<ConfigConflict> {
        let Some(path) = self.main_config_path() else {
            return Vec::new();
        };
        crate::niri::detect_conflicts_in(&path)
    }

    fn workspace_pins(&self) -> BTreeMap<String, Vec<String>> {
        let Some(path) = self.main_config_path() else {
            return BTreeMap::new();
        };
        crate::niri::parse_workspace_pins_file(&path)
    }

    fn include_snippet(&self) -> String {
        NiriBackend.include_snippet()
    }
}

fn run_roadbed_validate(path: &Path) -> Result<()> {
    let output = Command::new("roadbed")
        .args(["validate", "-c"])
        .arg(path)
        .output()
        .context("running `roadbed validate`")?;
    if output.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let msg = if !stderr.trim().is_empty() {
            stderr.trim()
        } else {
            stdout.trim()
        };
        bail!("roadbed validate failed: {msg}");
    }
}

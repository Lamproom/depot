//! Sway 1.12 backend: live IPC for outputs and inputs plus `include` drop-ins.

use crate::backend::{BackendKind, Capabilities, CompositorBackend, ConfigConflict};
use crate::model::{
    AccelProfile, ClickMethod, InputConfig, OutputRule, VrrMode, compositor_state_dir, fmt_num,
    write_atomic_preserving_symlink, xdg_config_dir,
};
use crate::profile::has_enabled_output;
use anyhow::{Context, Result, anyhow, bail};
use bar_anchor::OutputInfo;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const DISPLAYS_FILE: &str = "sway-displays.conf";
pub const INPUT_FILE: &str = "sway-input.conf";

pub const INCLUDE_DISPLAYS_LINE: &str =
    "include ~/.local/state/lamproom/compositor/sway-displays.conf";
pub const INCLUDE_INPUT_LINE: &str = "include ~/.local/state/lamproom/compositor/sway-input.conf";

pub struct SwayBackend;

impl SwayBackend {
    fn displays_path() -> Option<PathBuf> {
        compositor_state_dir().map(|d| d.join(DISPLAYS_FILE))
    }

    fn input_path() -> Option<PathBuf> {
        compositor_state_dir().map(|d| d.join(INPUT_FILE))
    }

    fn config_path() -> Option<PathBuf> {
        xdg_config_dir().map(|d| d.join("sway").join("config"))
    }
}

impl CompositorBackend for SwayBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::Sway
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            live_output_ipc: true,
            live_input_ipc: true,
            vrr_on_demand: false,
            atomic_output_tx: false,
            color_management_hdr: false,
            bit_depth_control: true,
            per_device_input: true,
            hotplug_ipc_events: true,
        }
    }

    fn version_label(&self) -> String {
        "Sway".into()
    }

    fn query_outputs(&self) -> Result<Vec<OutputInfo>> {
        bar_anchor::outputs().map_err(|e| anyhow!("{e}"))
    }

    fn apply_outputs_transient(&self, rules: &[OutputRule]) -> Result<()> {
        if !has_enabled_output(rules) {
            bail!("refusing to disable every output; at least one monitor must stay enabled");
        }
        let cmds = compile_display_commands(rules);
        let mut errors = Vec::new();
        for cmd in cmds {
            if let Err(e) = send_sway_cmd(&cmd) {
                errors.push(e.to_string());
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            bail!("sway output IPC failed: {}", errors.join("; "))
        }
    }

    fn compile_displays(&self, rules: &[OutputRule]) -> String {
        let mut out = String::from(
            "# Managed by Depot (lamproom display). Edit via `lamproom` or ~/.config/lamproom/hardware.toml.\n",
        );
        for cmd in compile_display_commands(rules) {
            out.push_str(&cmd);
            out.push('\n');
        }
        out
    }

    fn compile_input(&self, cfg: &InputConfig) -> String {
        let mut out = String::from(
            "# Managed by Depot (lamproom input). Edit via `lamproom` or ~/.config/lamproom/hardware.toml.\n",
        );
        for cmd in compile_input_commands(cfg) {
            out.push_str(&cmd);
            out.push('\n');
        }
        out
    }

    fn displays_dropin_path(&self) -> Option<PathBuf> {
        Self::displays_path()
    }

    fn input_dropin_path(&self) -> Option<PathBuf> {
        Self::input_path()
    }

    fn main_config_path(&self) -> Option<PathBuf> {
        Self::config_path()
    }

    fn validate_displays(&self, rules: &[OutputRule]) -> Result<()> {
        if !has_enabled_output(rules) {
            bail!("refusing to persist a display config with zero enabled outputs");
        }
        Ok(())
    }

    fn validate_and_write_displays(&self, rules: &[OutputRule]) -> Result<PathBuf> {
        if !has_enabled_output(rules) {
            bail!("refusing to persist a display config with zero enabled outputs");
        }
        let path = Self::displays_path()
            .ok_or_else(|| anyhow!("cannot determine sway displays drop-in path"))?;
        write_atomic_preserving_symlink(&path, self.compile_displays(rules).as_bytes())?;
        Ok(path)
    }

    fn validate_and_write_input(&self, cfg: &InputConfig) -> Result<PathBuf> {
        let path = Self::input_path()
            .ok_or_else(|| anyhow!("cannot determine sway input drop-in path"))?;
        write_atomic_preserving_symlink(&path, self.compile_input(cfg).as_bytes())?;
        Ok(path)
    }

    fn validate_current(&self) -> Result<()> {
        Ok(())
    }

    fn apply_input_live(&self, cfg: &InputConfig) -> Result<()> {
        for cmd in compile_input_commands(cfg) {
            send_sway_cmd(&cmd)?;
        }
        let _ = self.validate_and_write_input(cfg)?;
        Ok(())
    }

    fn reload_config(&self) -> Result<()> {
        send_sway_cmd("reload")
    }

    fn detect_conflicts(&self) -> Vec<ConfigConflict> {
        let Some(path) = Self::config_path() else {
            return Vec::new();
        };
        detect_conflicts_in(&path)
    }

    fn workspace_pins(&self) -> BTreeMap<String, Vec<String>> {
        BTreeMap::new()
    }

    fn include_snippet(&self) -> String {
        let disp = Self::displays_path()
            .map(|p| crate::model::shorten_home(&p))
            .unwrap_or_else(|| "~/.local/state/lamproom/compositor/sway-displays.conf".into());
        let inp = Self::input_path()
            .map(|p| crate::model::shorten_home(&p))
            .unwrap_or_else(|| "~/.local/state/lamproom/compositor/sway-input.conf".into());
        format!("include \"{disp}\"\ninclude \"{inp}\"\n")
    }
}

fn send_sway_cmd(cmd: &str) -> Result<()> {
    let reply = bar_anchor::sway::command(cmd).with_context(|| format!("sway cmd: {cmd}"))?;
    let vals: Vec<serde_json::Value> =
        serde_json::from_str(&reply).with_context(|| format!("parsing sway reply for {cmd}"))?;
    for v in vals {
        if v.get("success").and_then(|b| b.as_bool()) != Some(true) {
            let err = v
                .get("error")
                .and_then(|s| s.as_str())
                .unwrap_or("command failed");
            bail!("sway command '{cmd}' failed: {err}");
        }
    }
    Ok(())
}

pub fn compile_display_commands(rules: &[OutputRule]) -> Vec<String> {
    let mut cmds = Vec::new();
    for rule in rules {
        let name = rule
            .connector
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| rule.display_id());
        let qname = sway_quote(&name);
        if !rule.enabled {
            cmds.push(format!("output {qname} disable"));
            continue;
        }
        let mut parts = vec![format!("output {qname} enable")];
        if let Some(mode) = rule.mode.as_deref().filter(|s| !s.trim().is_empty()) {
            let spec = mode.trim();
            let mode_tok = if spec.contains('@') && !spec.ends_with("Hz") {
                format!("{spec}Hz")
            } else {
                spec.to_owned()
            };
            parts.push(format!("mode {mode_tok}"));
        }
        if let Some(scale) = rule.scale
            && scale.is_finite()
            && scale > 0.0
        {
            parts.push(format!("scale {}", fmt_num(scale)));
        }
        parts.push(format!("transform {}", rule.transform.sway_name()));
        if let Some([x, y]) = rule.position {
            parts.push(format!("pos {x} {y}"));
        }
        let vrr = match rule.vrr {
            VrrMode::Off => "off",
            VrrMode::On | VrrMode::OnDemand => "on",
        };
        parts.push(format!("adaptive_sync {vrr}"));
        if let Some(bd) = rule.bit_depth
            && matches!(bd, 6 | 8 | 10)
        {
            parts.push(format!("render_bit_depth {bd}"));
        }
        if let Some(cp) = rule.color_profile.as_deref().filter(|s| !s.is_empty()) {
            parts.push(format!("color_profile {cp}"));
        }
        cmds.push(parts.join(" "));
    }
    cmds
}

pub fn compile_input_commands(cfg: &InputConfig) -> Vec<String> {
    let mut cmds = Vec::new();
    let k = &cfg.keyboard;
    if !k.layout.trim().is_empty() {
        cmds.push(format!(
            "input type:keyboard xkb_layout {}",
            sway_quote(k.layout.trim())
        ));
    }
    let variant = k.variant.as_deref().map(str::trim).unwrap_or("");
    cmds.push(format!(
        "input type:keyboard xkb_variant {}",
        sway_quote(variant)
    ));
    let options = k.options.as_deref().map(str::trim).unwrap_or("");
    cmds.push(format!(
        "input type:keyboard xkb_options {}",
        sway_quote(options)
    ));
    let model = k.model.as_deref().map(str::trim).unwrap_or("");
    cmds.push(format!(
        "input type:keyboard xkb_model {}",
        sway_quote(model)
    ));
    cmds.push(format!(
        "input type:keyboard repeat_delay {}",
        k.repeat_delay.clamp(100, 2000)
    ));
    cmds.push(format!(
        "input type:keyboard repeat_rate {}",
        k.repeat_rate.clamp(5, 120)
    ));
    cmds.push(format!(
        "input type:keyboard xkb_numlock {}",
        en_dis(k.numlock)
    ));

    let m = &cfg.mouse;
    cmds.push(format!(
        "input type:pointer accel_profile {}",
        match m.accel_profile {
            AccelProfile::Adaptive => "adaptive",
            AccelProfile::Flat => "flat",
        }
    ));
    cmds.push(format!(
        "input type:pointer pointer_accel {}",
        fmt_num(m.accel_speed.clamp(-1.0, 1.0))
    ));
    cmds.push(format!(
        "input type:pointer natural_scroll {}",
        en_dis(m.natural_scroll)
    ));
    cmds.push(format!(
        "input type:pointer left_handed {}",
        en_dis(m.left_handed)
    ));
    cmds.push(format!(
        "input type:pointer middle_emulation {}",
        en_dis(m.middle_emulation)
    ));
    if let Some(sf) = m.scroll_factor
        && sf.is_finite()
        && sf > 0.0
    {
        cmds.push(format!("input type:pointer scroll_factor {}", fmt_num(sf)));
    }

    let t = &cfg.touchpad;
    cmds.push(format!("input type:touchpad tap {}", en_dis(t.tap)));
    cmds.push(format!("input type:touchpad dwt {}", en_dis(t.dwt)));
    cmds.push(format!(
        "input type:touchpad natural_scroll {}",
        en_dis(t.natural_scroll)
    ));
    cmds.push(format!(
        "input type:touchpad left_handed {}",
        en_dis(t.left_handed)
    ));
    cmds.push(format!(
        "input type:touchpad middle_emulation {}",
        en_dis(t.middle_emulation)
    ));
    cmds.push(format!(
        "input type:touchpad accel_profile {}",
        match t.accel_profile {
            AccelProfile::Adaptive => "adaptive",
            AccelProfile::Flat => "flat",
        }
    ));
    cmds.push(format!(
        "input type:touchpad pointer_accel {}",
        fmt_num(t.accel_speed.clamp(-1.0, 1.0))
    ));
    cmds.push(format!(
        "input type:touchpad click_method {}",
        match t.click_method {
            ClickMethod::ButtonAreas => "button_areas",
            ClickMethod::Clickfinger => "clickfinger",
            ClickMethod::None => "none",
        }
    ));

    cmds.push(format!(
        "focus_follows_mouse {}",
        if cfg.focus.focus_follows_mouse {
            "yes"
        } else {
            "no"
        }
    ));
    cmds.push(format!(
        "mouse_warping {}",
        if cfg.focus.warp_mouse_to_focus {
            "container"
        } else {
            "none"
        }
    ));
    cmds
}

fn en_dis(on: bool) -> &'static str {
    if on { "enabled" } else { "disabled" }
}

fn sway_quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

fn detect_conflicts_in(path: &Path) -> Vec<ConfigConflict> {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut has_disp = false;
    let mut has_inp = false;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with("include") && trimmed.contains(DISPLAYS_FILE) {
            has_disp = true;
        }
        if trimmed.starts_with("include") && trimmed.contains(INPUT_FILE) {
            has_inp = true;
        }
    }
    let mut out = Vec::new();
    if !has_disp {
        out.push(ConfigConflict {
            file: path.to_path_buf(),
            line: 0,
            key: DISPLAYS_FILE.into(),
            detail: format!("missing: {INCLUDE_DISPLAYS_LINE}"),
        });
    }
    if !has_inp {
        out.push(ConfigConflict {
            file: path.to_path_buf(),
            line: 0,
            key: INPUT_FILE.into(),
            detail: format!("missing: {INCLUDE_INPUT_LINE}"),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use bar_anchor::OutputTransform;

    #[test]
    fn compiles_sway_display_and_input_commands() {
        let rules = vec![OutputRule {
            connector: Some("DP-1".into()),
            enabled: true,
            mode: Some("2560x1440@59.951".into()),
            scale: Some(1.25),
            position: Some([0, 0]),
            transform: OutputTransform::Normal,
            vrr: VrrMode::On,
            bit_depth: Some(10),
            color_profile: Some("srgb".into()),
            ..Default::default()
        }];
        let dcmds = compile_display_commands(&rules);
        assert_eq!(dcmds.len(), 1);
        assert!(dcmds[0].contains("mode 2560x1440@59.951Hz"));
        assert!(dcmds[0].contains("transform normal"));
        assert!(dcmds[0].contains("adaptive_sync on"));
        assert!(dcmds[0].contains("render_bit_depth 10"));

        let icmds = compile_input_commands(&InputConfig::default());
        assert!(
            icmds
                .iter()
                .any(|c| c == "input type:keyboard repeat_delay 300")
        );
        assert!(
            icmds
                .iter()
                .any(|c| c == "input type:keyboard xkb_options \"\"")
        );
        assert!(icmds.iter().any(|c| c == "focus_follows_mouse yes"));
        assert!(icmds.iter().any(|c| c == "mouse_warping none"));
    }
}

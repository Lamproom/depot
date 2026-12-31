//! Niri 26.04 backend: transient Output IPC, validated KDL drop-ins,
//! conflict detection, and workspace-pin parsing.

use crate::backend::{BackendKind, Capabilities, CompositorBackend, ConfigConflict};
use crate::model::{
    AccelProfile, ClickMethod, InputConfig, OutputRule, TrackLayout, VrrMode, compositor_state_dir,
    fmt_num, write_atomic_preserving_symlink, xdg_config_dir,
};
use crate::profile::has_enabled_output;
use anyhow::{Context, Result, anyhow, bail};
use bar_anchor::{OutputInfo, OutputMode, OutputTransform};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const DISPLAYS_FILE: &str = "niri-displays.kdl";
pub const INPUT_FILE: &str = "niri-input.kdl";
pub const SHORTCUTS_FILE: &str = "niri-shortcuts.kdl";
pub const SCRIM_FILE: &str = "niri-scrim.kdl";
pub const SCRIM_FADE_IN_MS: u32 = 160;
pub const SCRIM_FADE_OUT_MS: u32 = 150;

pub const INCLUDE_DISPLAYS_LINE: &str =
    r#"include optional=true "~/.local/state/lamproom/compositor/niri-displays.kdl""#;
pub const INCLUDE_INPUT_LINE: &str =
    r#"include optional=true "~/.local/state/lamproom/compositor/niri-input.kdl""#;
pub const INCLUDE_SHORTCUTS_LINE: &str =
    r#"include optional=true "~/.local/state/lamproom/compositor/niri-shortcuts.kdl""#;
pub const INCLUDE_SCRIM_LINE: &str =
    r#"include optional=true "~/.local/state/lamproom/compositor/niri-scrim.kdl""#;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExistingBind {
    pub chord: String,
    pub canonical: String,
    pub file: PathBuf,
    pub line: usize,
    pub title: Option<String>,
    pub action: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedShortcutBind {
    pub app_id: String,
    pub shortcut_id: String,
    pub description: String,
    pub chord: String,
}

pub struct NiriBackend;

impl NiriBackend {
    fn displays_path() -> Option<PathBuf> {
        compositor_state_dir().map(|d| d.join(DISPLAYS_FILE))
    }

    fn input_path() -> Option<PathBuf> {
        compositor_state_dir().map(|d| d.join(INPUT_FILE))
    }

    fn config_path() -> Option<PathBuf> {
        xdg_config_dir().map(|d| d.join("niri").join("config.kdl"))
    }
}

impl CompositorBackend for NiriBackend {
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
        niri_version().unwrap_or_else(|| "Niri".into())
    }

    fn query_outputs(&self) -> Result<Vec<OutputInfo>> {
        query_outputs_with("niri", bar_anchor::niri::query)
    }

    fn apply_outputs_transient(&self, rules: &[OutputRule]) -> Result<()> {
        apply_outputs_transient_with(
            rules,
            "niri",
            || self.query_outputs(),
            bar_anchor::niri::request,
        )
    }

    fn compile_displays(&self, rules: &[OutputRule]) -> String {
        compile_displays_kdl(rules)
    }

    fn compile_input(&self, cfg: &InputConfig) -> String {
        compile_input_kdl(cfg)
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
        let kdl = compile_displays_kdl(rules);
        validate_candidate_dropin(&kdl, true, Self::config_path().as_deref())
    }

    fn validate_and_write_displays(&self, rules: &[OutputRule]) -> Result<PathBuf> {
        if !has_enabled_output(rules) {
            bail!("refusing to persist a display config with zero enabled outputs");
        }
        let path = Self::displays_path()
            .ok_or_else(|| anyhow!("cannot determine niri displays drop-in path"))?;
        let kdl = compile_displays_kdl(rules);
        validate_candidate_dropin(&kdl, true, Self::config_path().as_deref())?;
        write_atomic_preserving_symlink(&path, kdl.as_bytes())?;
        Ok(path)
    }

    fn validate_and_write_input(&self, cfg: &InputConfig) -> Result<PathBuf> {
        let path = Self::input_path()
            .ok_or_else(|| anyhow!("cannot determine niri input drop-in path"))?;
        let kdl = compile_input_kdl(cfg);
        validate_candidate_dropin(&kdl, false, Self::config_path().as_deref())?;
        write_atomic_preserving_symlink(&path, kdl.as_bytes())?;
        Ok(path)
    }

    fn validate_current(&self) -> Result<()> {
        let Some(cfg) = Self::config_path().filter(|p| p.exists()) else {
            return Ok(());
        };
        run_niri_validate(&cfg)
    }

    fn apply_input_live(&self, cfg: &InputConfig) -> Result<()> {
        let _ = self.validate_and_write_input(cfg)?;
        self.reload_config()
    }

    fn reload_config(&self) -> Result<()> {
        reload_config_with("niri", bar_anchor::niri::request)
    }

    fn detect_conflicts(&self) -> Vec<ConfigConflict> {
        let Some(path) = Self::config_path() else {
            return Vec::new();
        };
        detect_conflicts_in(&path)
    }

    fn workspace_pins(&self) -> BTreeMap<String, Vec<String>> {
        let Some(path) = Self::config_path() else {
            return BTreeMap::new();
        };
        parse_workspace_pins_file(&path)
    }

    fn include_snippet(&self) -> String {
        let disp = Self::displays_path()
            .map(|p| {
                format!(
                    r#"include optional=true "{}""#,
                    escape_kdl(&crate::model::shorten_home(&p))
                )
            })
            .unwrap_or_else(|| INCLUDE_DISPLAYS_LINE.into());
        let inp = Self::input_path()
            .map(|p| {
                format!(
                    r#"include optional=true "{}""#,
                    escape_kdl(&crate::model::shorten_home(&p))
                )
            })
            .unwrap_or_else(|| INCLUDE_INPUT_LINE.into());
        let sc = shortcuts_dropin_path()
            .map(|p| {
                format!(
                    r#"include optional=true "{}""#,
                    escape_kdl(&crate::model::shorten_home(&p))
                )
            })
            .unwrap_or_else(|| INCLUDE_SHORTCUTS_LINE.into());
        let scrim = scrim_dropin_path()
            .map(|p| {
                format!(
                    r#"include optional=true "{}""#,
                    escape_kdl(&crate::model::shorten_home(&p))
                )
            })
            .unwrap_or_else(|| INCLUDE_SCRIM_LINE.into());
        format!("{disp}\n{inp}\n{sc}\n{scrim}\n")
    }
}

fn niri_version() -> Option<String> {
    let reply = bar_anchor::niri::query("Version").ok()?;
    let v: serde_json::Value = serde_json::from_str(&reply).ok()?;
    let ver = v.get("Ok")?.get("Version")?.as_str()?;
    let short = ver.split_whitespace().next().unwrap_or(ver);
    Some(format!("Niri {short}"))
}

fn one() -> f64 {
    1.0
}

#[derive(Debug, serde::Deserialize)]
struct NiriModeRaw {
    width: u32,
    height: u32,
    refresh_rate: u32,
    #[serde(default)]
    is_preferred: bool,
}

#[derive(Debug, serde::Deserialize)]
struct NiriLogicalFull {
    #[serde(default)]
    x: i32,
    #[serde(default)]
    y: i32,
    #[serde(default = "one")]
    scale: f64,
    #[serde(default)]
    transform: Option<String>,
}

#[derive(Debug, serde::Deserialize)]
struct NiriOutputFull {
    name: String,
    #[serde(default)]
    make: String,
    #[serde(default)]
    model: String,
    #[serde(default)]
    serial: Option<String>,
    #[serde(default)]
    physical_size: Option<[u32; 2]>,
    #[serde(default)]
    modes: Vec<NiriModeRaw>,
    #[serde(default)]
    current_mode: Option<usize>,
    #[serde(default)]
    vrr_supported: bool,
    #[serde(default)]
    vrr_enabled: bool,
    #[serde(default)]
    logical: Option<NiriLogicalFull>,
}

#[derive(Debug, serde::Deserialize)]
struct NiriWorkspaceFocus {
    #[serde(default)]
    output: Option<String>,
    #[serde(default)]
    is_focused: bool,
}

fn parse_ok_field<T: serde::de::DeserializeOwned>(raw: &str, key: &str, label: &str) -> Result<T> {
    let v: serde_json::Value =
        serde_json::from_str(raw).with_context(|| format!("parsing {label} {key} reply"))?;
    if let Some(err) = v.get("Err") {
        let msg = err
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| err.to_string());
        bail!("{label} {key}: {msg}");
    }
    let field = v
        .get("Ok")
        .and_then(|ok| ok.get(key))
        .ok_or_else(|| anyhow!("unexpected {label} {key} reply: {}", raw.trim()))?;
    Ok(serde_json::from_value(field.clone())?)
}

pub(crate) fn query_outputs_with(
    label: &str,
    mut query: impl FnMut(&str) -> Result<String>,
) -> Result<Vec<OutputInfo>> {
    let outputs_json = query("Outputs")?;
    let workspaces_json = query("Workspaces").unwrap_or_default();
    let outs: BTreeMap<String, NiriOutputFull> = parse_ok_field(&outputs_json, "Outputs", label)?;
    let ws: Vec<NiriWorkspaceFocus> =
        parse_ok_field(&workspaces_json, "Workspaces", label).unwrap_or_default();
    let mut out: Vec<OutputInfo> = outs
        .into_values()
        .map(|o| {
            let modes: Vec<OutputMode> = o
                .modes
                .iter()
                .enumerate()
                .map(|(i, m)| OutputMode {
                    width: m.width,
                    height: m.height,
                    refresh_mhz: m.refresh_rate,
                    preferred: m.is_preferred,
                    current: o.current_mode == Some(i),
                })
                .collect();
            let cur_mode = o.current_mode.and_then(|i| o.modes.get(i));
            let enabled = o.logical.is_some() && cur_mode.is_some();
            let (x, y, scale, transform) = match o.logical {
                Some(l) => (
                    l.x,
                    l.y,
                    if l.scale > 0.0 { l.scale } else { 1.0 },
                    l.transform
                        .as_deref()
                        .map_or(OutputTransform::Normal, OutputTransform::parse),
                ),
                None => (0, 0, 1.0, OutputTransform::Normal),
            };
            let (width, height) = cur_mode.map_or((0, 0), |m| (m.width, m.height));
            let focused = ws
                .iter()
                .any(|w| w.output.as_deref() == Some(o.name.as_str()) && w.is_focused);
            let physical_mm = o.physical_size.filter(|&[w, h]| w > 0 && h > 0);
            OutputInfo {
                name: o.name,
                make: o.make,
                model: o.model,
                serial: o.serial.filter(|s| !s.trim().is_empty()),
                physical_mm,
                enabled,
                focused,
                x,
                y,
                width,
                height,
                scale,
                transform,
                vrr_supported: o.vrr_supported,
                vrr_enabled: o.vrr_enabled,
                modes,
            }
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

pub(crate) fn apply_outputs_transient_with(
    rules: &[OutputRule],
    label: &str,
    query_live: impl FnOnce() -> Result<Vec<OutputInfo>>,
    mut send: impl FnMut(&serde_json::Value) -> Result<String>,
) -> Result<()> {
    if !has_enabled_output(rules) {
        bail!("refusing to disable every output; at least one monitor must stay enabled");
    }
    let live = query_live()?;
    let mut errors = Vec::new();
    for rule in rules {
        let Some(name) = rule.connector.as_deref() else {
            errors.push(format!(
                "rule '{}' has no resolved connector name",
                rule.display_id()
            ));
            continue;
        };
        let live_out = live.iter().find(|o| o.name == name);
        let vrr_supported = live_out.is_some_and(|o| o.vrr_supported);
        if rule.vrr != VrrMode::Off && !vrr_supported {
            errors.push(format!("{name}: VRR is not supported by this output"));
        }
        // Always send VRR on capable outputs so reverting from idle
        // OnDemand (which reports vrr_enabled=false) back to Off takes effect.
        let send_vrr = vrr_supported;
        for action in output_ipc_actions_for(rule, send_vrr) {
            let req = serde_json::json!({
                "Output": {
                    "output": name,
                    "action": action,
                }
            });
            match send(&req) {
                Ok(reply) => {
                    if let Err(e) = parse_output_reply(&reply, name, label) {
                        errors.push(e.to_string());
                    }
                }
                Err(e) => errors.push(format!("{name}: {e:#}")),
            }
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        bail!("{label} output IPC failed: {}", errors.join("; "))
    }
}

pub(crate) fn reload_config_with(
    label: &str,
    send: impl FnOnce(&serde_json::Value) -> Result<String>,
) -> Result<()> {
    let req = serde_json::json!({ "Action": { "LoadConfigFile": {} } });
    let reply = send(&req).with_context(|| format!("{label} LoadConfigFile"))?;
    bar_anchor::niri::parse_action_reply(&reply).map_err(|e| anyhow!("{e}"))
}

fn parse_output_reply(reply: &str, name: &str, label: &str) -> Result<()> {
    let v: serde_json::Value =
        serde_json::from_str(reply).with_context(|| format!("parsing {label} reply for {name}"))?;
    if let Some(err) = v.get("Err") {
        bail!("{name}: {err}");
    }
    if v.get("Ok")
        .and_then(|ok| ok.get("OutputConfigChanged"))
        .and_then(|c| c.as_str())
        == Some("OutputWasMissing")
    {
        bail!("{name}: output is not connected");
    }
    Ok(())
}

fn output_ipc_actions_for(rule: &OutputRule, send_vrr: bool) -> Vec<serde_json::Value> {
    if !rule.enabled {
        return vec![serde_json::json!("Off")];
    }
    let mut actions = vec![serde_json::json!("On")];
    if let Some(spec) = rule.mode.as_deref()
        && let Some((w, h, mhz)) = OutputMode::parse_spec(spec)
    {
        let refresh = mhz.map(|m| m as f64 / 1000.0);
        actions.push(serde_json::json!({
            "Mode": {
                "mode": {
                    "Specific": {
                        "width": w,
                        "height": h,
                        "refresh": refresh,
                    }
                }
            }
        }));
    }
    if let Some(scale) = rule.scale
        && scale.is_finite()
        && scale > 0.0
    {
        actions.push(serde_json::json!({
            "Scale": {
                "scale": { "Specific": scale }
            }
        }));
    }
    actions.push(serde_json::json!({
        "Transform": {
            "transform": rule.transform.niri_ipc_name()
        }
    }));
    if let Some([x, y]) = rule.position {
        actions.push(serde_json::json!({
            "Position": {
                "position": {
                    "Specific": { "x": x, "y": y }
                }
            }
        }));
    }
    if send_vrr {
        let (vrr, on_demand) = match rule.vrr {
            VrrMode::Off => (false, false),
            VrrMode::On => (true, false),
            VrrMode::OnDemand => (true, true),
        };
        actions.push(serde_json::json!({
            "Vrr": {
                "vrr": { "vrr": vrr, "on_demand": on_demand }
            }
        }));
    }
    actions
}

/// Compiles display rules into a valid Niri KDL drop-in file.
///
/// Omits `on` (invalid in Niri KDL) and omits `variable-refresh-rate` when `Off`
/// (Niri rejects `variable-refresh-rate false`).
pub fn compile_displays_kdl(rules: &[OutputRule]) -> String {
    let mut out = String::from(
        "// Managed by Depot (lamproom display). Edit via `lamproom` or ~/.config/lamproom/hardware.toml.\n\n",
    );
    for rule in rules {
        let name = rule
            .connector
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| rule.display_id());
        if rule.make.is_some() || rule.model.is_some() || rule.serial.is_some() {
            let desc = [
                rule.make.as_deref().unwrap_or(""),
                rule.model.as_deref().unwrap_or(""),
                rule.serial.as_deref().unwrap_or(""),
            ]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
            if !desc.is_empty() {
                out.push_str(&format!("// {desc}\n"));
            }
        }
        out.push_str(&format!("output \"{}\" {{\n", escape_kdl(&name)));
        if !rule.enabled {
            out.push_str("    off\n");
        } else {
            if let Some(mode) = rule.mode.as_deref().filter(|s| !s.trim().is_empty()) {
                out.push_str(&format!("    mode \"{}\"\n", escape_kdl(mode.trim())));
            }
            if let Some(scale) = rule.scale
                && scale.is_finite()
                && scale > 0.0
            {
                out.push_str(&format!("    scale {}\n", fmt_num(scale)));
            }
            if rule.transform != OutputTransform::Normal {
                out.push_str(&format!(
                    "    transform \"{}\"\n",
                    rule.transform.kdl_name()
                ));
            }
            if let Some([x, y]) = rule.position {
                out.push_str(&format!("    position x={x} y={y}\n"));
            }
            match rule.vrr {
                VrrMode::Off => {}
                VrrMode::On => out.push_str("    variable-refresh-rate\n"),
                VrrMode::OnDemand => out.push_str("    variable-refresh-rate on-demand=true\n"),
            }
        }
        out.push_str("}\n\n");
    }
    out
}

/// Compiles `InputConfig` into a valid Niri KDL drop-in file.
///
/// Flag-style nodes (`focus-follows-mouse`, `natural-scroll`, `tap`, `dwt`,
/// `left-handed`, `middle-emulation`, `warp-mouse-to-focus`) are omitted when
/// disabled because Niri rejects explicit `false` arguments on those nodes.
pub fn compile_input_kdl(cfg: &InputConfig) -> String {
    let mut cfg = cfg.clone();
    let delay = cfg.keyboard.repeat_delay.clamp(100, 2000);
    let rate = cfg.keyboard.repeat_rate.clamp(5, 120);
    cfg.mouse.accel_speed = clamp_speed(cfg.mouse.accel_speed);
    cfg.touchpad.accel_speed = clamp_speed(cfg.touchpad.accel_speed);
    cfg.trackpoint.accel_speed = clamp_speed(cfg.trackpoint.accel_speed);

    let mut out = String::from(
        "// Managed by Depot (lamproom input). Edit via `lamproom` or ~/.config/lamproom/hardware.toml.\n\ninput {\n",
    );

    // Keyboard
    out.push_str("    keyboard {\n");
    let has_xkb = !cfg.keyboard.layout.trim().is_empty()
        || cfg
            .keyboard
            .variant
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
        || cfg
            .keyboard
            .options
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
        || cfg
            .keyboard
            .model
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
    if has_xkb {
        out.push_str("        xkb {\n");
        if !cfg.keyboard.layout.trim().is_empty() {
            out.push_str(&format!(
                "            layout \"{}\"\n",
                escape_kdl(cfg.keyboard.layout.trim())
            ));
        }
        if let Some(v) = cfg
            .keyboard
            .variant
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            out.push_str(&format!(
                "            variant \"{}\"\n",
                escape_kdl(v.trim())
            ));
        }
        if let Some(o) = cfg
            .keyboard
            .options
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            out.push_str(&format!(
                "            options \"{}\"\n",
                escape_kdl(o.trim())
            ));
        }
        if let Some(m) = cfg
            .keyboard
            .model
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            out.push_str(&format!("            model \"{}\"\n", escape_kdl(m.trim())));
        }
        out.push_str("        }\n");
    }
    if cfg.keyboard.numlock {
        out.push_str("        numlock\n");
    }
    out.push_str(&format!("        repeat-delay {delay}\n"));
    out.push_str(&format!("        repeat-rate {rate}\n"));
    if cfg.keyboard.track_layout == TrackLayout::Window {
        out.push_str("        track-layout \"window\"\n");
    }
    out.push_str("    }\n");

    // Mouse
    if has_non_default_pointer(&cfg.mouse) {
        out.push_str("\n    mouse {\n");
        write_pointer_body(&mut out, &cfg.mouse);
        out.push_str("    }\n");
    }

    // Touchpad
    if has_non_default_touchpad(&cfg.touchpad) {
        out.push_str("\n    touchpad {\n");
        if cfg.touchpad.tap {
            out.push_str("        tap\n");
        }
        if cfg.touchpad.dwt {
            out.push_str("        dwt\n");
        }
        if cfg.touchpad.natural_scroll {
            out.push_str("        natural-scroll\n");
        }
        if cfg.touchpad.left_handed {
            out.push_str("        left-handed\n");
        }
        if cfg.touchpad.middle_emulation {
            out.push_str("        middle-emulation\n");
        }
        if cfg.touchpad.accel_speed.abs() > 0.001 {
            out.push_str(&format!(
                "        accel-speed {}\n",
                fmt_num(cfg.touchpad.accel_speed)
            ));
        }
        if cfg.touchpad.accel_profile == AccelProfile::Flat {
            out.push_str("        accel-profile \"flat\"\n");
        }
        if cfg.touchpad.click_method != ClickMethod::None {
            out.push_str(&format!(
                "        click-method \"{}\"\n",
                cfg.touchpad.click_method.as_str()
            ));
        }
        out.push_str("    }\n");
    }

    // Trackpoint
    if has_non_default_pointer(&cfg.trackpoint) {
        out.push_str("\n    trackpoint {\n");
        write_pointer_body(&mut out, &cfg.trackpoint);
        out.push_str("    }\n");
    }

    // Focus policy
    if cfg.focus.focus_follows_mouse {
        if let Some(pct) = cfg.focus.max_scroll_amount_pct {
            out.push_str(&format!(
                "\n    focus-follows-mouse max-scroll-amount=\"{}%\"\n",
                pct.min(100)
            ));
        } else {
            out.push_str("\n    focus-follows-mouse\n");
        }
    }
    if cfg.focus.warp_mouse_to_focus {
        out.push_str("    warp-mouse-to-focus\n");
    }

    out.push_str("}\n");
    out
}

fn clamp_speed(v: f64) -> f64 {
    if v.is_finite() {
        v.clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

fn has_non_default_pointer(p: &crate::model::PointerConfig) -> bool {
    p.natural_scroll
        || p.left_handed
        || p.middle_emulation
        || p.accel_profile == AccelProfile::Flat
        || p.accel_speed.abs() > 0.001
        || p.scroll_factor.is_some_and(|s| (s - 1.0).abs() > 0.001)
}

fn has_non_default_touchpad(t: &crate::model::TouchpadConfig) -> bool {
    t.tap
        || t.dwt
        || t.natural_scroll
        || t.left_handed
        || t.middle_emulation
        || t.accel_profile == AccelProfile::Flat
        || t.accel_speed.abs() > 0.001
        || t.click_method != ClickMethod::None
}

fn write_pointer_body(out: &mut String, p: &crate::model::PointerConfig) {
    if p.natural_scroll {
        out.push_str("        natural-scroll\n");
    }
    if p.left_handed {
        out.push_str("        left-handed\n");
    }
    if p.middle_emulation {
        out.push_str("        middle-emulation\n");
    }
    if p.accel_speed.abs() > 0.001 {
        out.push_str(&format!("        accel-speed {}\n", fmt_num(p.accel_speed)));
    }
    if p.accel_profile == AccelProfile::Flat {
        out.push_str("        accel-profile \"flat\"\n");
    }
    if let Some(sf) = p.scroll_factor
        && sf.is_finite()
        && sf > 0.0
        && (sf - 1.0).abs() > 0.001
    {
        out.push_str(&format!("        scroll-factor {}\n", fmt_num(sf)));
    }
}

fn escape_kdl(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

pub fn shortcuts_dropin_path() -> Option<PathBuf> {
    compositor_state_dir().map(|d| d.join(SHORTCUTS_FILE))
}

pub fn scrim_dropin_path() -> Option<PathBuf> {
    compositor_state_dir().map(|d| d.join(SCRIM_FILE))
}

pub fn drawer_namespace_regex() -> String {
    let mut names: Vec<&'static str> = bar_anchor::catalog::APPS
        .iter()
        .filter_map(|a| a.drawer_socket)
        .collect();
    names.sort_unstable();
    names.dedup();
    format!("^({})$", names.join("|"))
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScrimBlurSpec {
    pub passes: u8,
    pub offset: f64,
}

/// Maps normalized blur strength (`0.0..=1.0`) to Dual Kawase `(passes, offset)`.
/// Returns `None` at or near zero so blur disables cleanly.
pub fn scrim_blur_spec(strength: f64) -> Option<ScrimBlurSpec> {
    let b = if strength.is_finite() {
        strength.clamp(0.0, 1.0)
    } else {
        0.0
    };
    if b <= 0.005 {
        return None;
    }
    let (passes, raw_offset) = if b <= 0.25 {
        (1u8, 0.5 + (b / 0.25) * 2.5)
    } else if b <= 0.55 {
        (2u8, 1.5 + ((b - 0.25) / 0.30) * 1.8)
    } else {
        (3u8, 1.65 + ((b - 0.55) / 0.45) * 3.35)
    };
    let offset = (raw_offset * 100.0).round() / 100.0;
    Some(ScrimBlurSpec { passes, offset })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScrimCompositorCaps {
    pub per_rule_blur: bool,
    pub compositor_scrim: bool,
}

impl ScrimCompositorCaps {
    pub fn live() -> Self {
        Self {
            per_rule_blur: bar_anchor::roadbed::supports_per_rule_blur(),
            compositor_scrim: bar_anchor::roadbed::supports_scrim_fade(),
        }
    }

    pub fn for_session_compositor(compositor: &str) -> Self {
        if compositor != "roadbed" {
            return Self {
                per_rule_blur: false,
                compositor_scrim: false,
            };
        }
        let ver = bar_anchor::roadbed::disk_version_triple();
        Self {
            per_rule_blur: ver.is_some_and(|v| v >= (0, 2, 2)),
            compositor_scrim: ver.is_some_and(|v| v >= (0, 2, 3)),
        }
    }
}

/// Returns true when the active (or on-disk during boot) Roadbed binary supports
/// per-rule `passes` and `offset` inside `layer-rule { background-effect { ... } }`.
pub fn roadbed_supports_per_rule_blur() -> bool {
    bar_anchor::roadbed::supports_per_rule_blur()
}

pub fn compile_scrim_kdl_for(
    cfg: &bar_anchor::config::Config,
    theme: bar_anchor::palette::ThemeId,
    caps: ScrimCompositorCaps,
) -> String {
    let regex = drawer_namespace_regex();
    let blur_pct = (cfg.active_scrim_blur() * 100.0).round() as i32;
    if caps.compositor_scrim {
        let pal = bar_anchor::palette::Palette::for_theme(theme);
        let (dark_pct, tint) = if cfg.scrim_enabled() {
            let d = cfg.effective_scrim_darkness(theme.is_light());
            ((d * 100.0).round() as i32, pal.scrim_rgba(d))
        } else {
            (0, pal.scrim_transparent_rgba().to_owned())
        };
        let header = format!(
            "// Generated by Depot from ~/.config/bar-anchor/config.toml (scrim: {}, darkness: {}%, blur: {}%). Do not edit.\n",
            cfg.scrim.as_str(),
            dark_pct,
            blur_pct,
        );
        return match scrim_blur_spec(cfg.active_scrim_blur()) {
            None => format!(
                "{header}\
                 layer-rule {{\n\
                 \x20   match namespace=\"{regex}\"\n\
                 \x20   background-effect {{\n\
                 \x20       blur false\n\
                 \x20       xray false\n\
                 \x20       tint \"{tint}\"\n\
                 \x20       fade-in-ms {SCRIM_FADE_IN_MS}\n\
                 \x20       fade-out-ms {SCRIM_FADE_OUT_MS}\n\
                 \x20   }}\n\
                 }}\n"
            ),
            Some(spec) => format!(
                "{header}\
                 layer-rule {{\n\
                 \x20   match namespace=\"{regex}\"\n\
                 \x20   background-effect {{\n\
                 \x20       blur true\n\
                 \x20       xray false\n\
                 \x20       passes {}\n\
                 \x20       offset {:.2}\n\
                 \x20       tint \"{tint}\"\n\
                 \x20       fade-in-ms {SCRIM_FADE_IN_MS}\n\
                 \x20       fade-out-ms {SCRIM_FADE_OUT_MS}\n\
                 \x20   }}\n\
                 }}\n",
                spec.passes, spec.offset,
            ),
        };
    }

    let header = format!(
        "// Generated by Depot from ~/.config/bar-anchor/config.toml (scrim: {}, blur: {}%). Do not edit.\n",
        cfg.scrim.as_str(),
        blur_pct,
    );
    match scrim_blur_spec(cfg.active_scrim_blur()) {
        None => format!(
            "{header}\
             layer-rule {{\n\
             \x20   match namespace=\"{regex}\"\n\
             \x20   background-effect {{\n\
             \x20       blur false\n\
             \x20       xray false\n\
             \x20   }}\n\
             }}\n"
        ),
        Some(spec) if caps.per_rule_blur => format!(
            "{header}\
             layer-rule {{\n\
             \x20   match namespace=\"{regex}\"\n\
             \x20   background-effect {{\n\
             \x20       blur true\n\
             \x20       xray false\n\
             \x20       passes {}\n\
             \x20       offset {:.2}\n\
             \x20   }}\n\
             }}\n",
            spec.passes, spec.offset,
        ),
        Some(spec) => format!(
            "{header}\
             blur {{\n\
             \x20   passes {}\n\
             \x20   offset {:.2}\n\
             }}\n\
             layer-rule {{\n\
             \x20   match namespace=\"{regex}\"\n\
             \x20   background-effect {{\n\
             \x20       blur true\n\
             \x20       xray false\n\
             \x20   }}\n\
             }}\n",
            spec.passes, spec.offset,
        ),
    }
}

pub fn compile_scrim_kdl_with(cfg: &bar_anchor::config::Config, per_rule_blur: bool) -> String {
    compile_scrim_kdl_for(
        cfg,
        bar_anchor::palette::active_theme(),
        ScrimCompositorCaps {
            per_rule_blur,
            compositor_scrim: false,
        },
    )
}

pub fn compile_scrim_kdl(cfg: &bar_anchor::config::Config) -> String {
    compile_scrim_kdl_for(
        cfg,
        bar_anchor::palette::active_theme(),
        ScrimCompositorCaps::live(),
    )
}

pub fn write_scrim_dropin_for(
    cfg: &bar_anchor::config::Config,
    theme: bar_anchor::palette::ThemeId,
    caps: ScrimCompositorCaps,
) -> Result<PathBuf> {
    let path = scrim_dropin_path()
        .ok_or_else(|| anyhow!("cannot determine compositor scrim drop-in path"))?;
    let kdl = compile_scrim_kdl_for(cfg, theme, caps);
    write_atomic_preserving_symlink(&path, kdl.as_bytes())?;
    Ok(path)
}

pub fn write_scrim_dropin(cfg: &bar_anchor::config::Config) -> Result<PathBuf> {
    write_scrim_dropin_for(
        cfg,
        bar_anchor::palette::active_theme(),
        ScrimCompositorCaps::live(),
    )
}

pub fn reload_scrim_compositor() -> Result<()> {
    match bar_anchor::Compositor::current() {
        Some(bar_anchor::Compositor::Roadbed) => crate::roadbed::RoadbedBackend.reload_config(),
        Some(bar_anchor::Compositor::Niri) => NiriBackend.reload_config(),
        _ => Ok(()),
    }
}

pub fn shortcuts_include_line() -> String {
    shortcuts_dropin_path()
        .map(|p| {
            format!(
                r#"include optional=true "{}""#,
                escape_kdl(&crate::model::shorten_home(&p))
            )
        })
        .unwrap_or_else(|| INCLUDE_SHORTCUTS_LINE.into())
}

pub fn main_config_path() -> Option<PathBuf> {
    NiriBackend::config_path()
}

pub fn has_shortcuts_include(path: &Path) -> bool {
    let mut visited = std::collections::BTreeSet::new();
    has_shortcuts_include_recursive(path, &mut visited)
}

fn has_shortcuts_include_recursive(
    path: &Path,
    visited: &mut std::collections::BTreeSet<PathBuf>,
) -> bool {
    let key = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if !visited.insert(key) {
        return false;
    }
    let Ok(raw) = std::fs::read_to_string(path) else {
        return false;
    };
    let base_dir = path.parent().unwrap_or_else(|| Path::new("."));
    let mut depth: i32 = 0;
    for line in raw.lines() {
        let code = strip_line_comment(line).trim();
        if code.is_empty() {
            continue;
        }
        if depth == 0
            && (code.starts_with("include ") || code.starts_with("include\""))
            && let Some(inc) = first_quoted(code)
        {
            if inc == SHORTCUTS_FILE || inc.ends_with(&format!("/{SHORTCUTS_FILE}")) {
                return true;
            }
            let target = expand_include_path(&inc, base_dir);
            if target.is_file() && has_shortcuts_include_recursive(&target, visited) {
                return true;
            }
        }
        depth += brace_delta(code);
        if depth < 0 {
            depth = 0;
        }
    }
    false
}

/// Scans `config.kdl` (and included files, explicitly skipping `niri-shortcuts.kdl`)
/// for existing user keybinds so `GlobalShortcuts` protects them from hijacking.
pub fn parse_binds_file(path: &Path) -> Vec<ExistingBind> {
    let mut out = Vec::new();
    let mut visited = std::collections::BTreeSet::new();
    scan_binds_recursive(path, &mut visited, &mut out);
    out
}

fn scan_binds_recursive(
    path: &Path,
    visited: &mut std::collections::BTreeSet<PathBuf>,
    out: &mut Vec<ExistingBind>,
) {
    let key = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if !visited.insert(key) {
        return;
    }
    let Ok(raw) = std::fs::read_to_string(path) else {
        return;
    };
    let cleaned = strip_block_comments(&raw);
    let base_dir = path.parent().unwrap_or_else(|| Path::new("."));
    let mut depth: i32 = 0;
    let mut binds_depth: Option<i32> = None;

    for (idx, line) in cleaned.lines().enumerate() {
        let lineno = idx + 1;
        let code = strip_line_comment(line).trim();
        if code.is_empty() {
            continue;
        }
        if depth == 0
            && (code.starts_with("include ") || code.starts_with("include\""))
            && let Some(inc) = first_quoted(code)
            && inc != SHORTCUTS_FILE
            && !inc.ends_with(&format!("/{SHORTCUTS_FILE}"))
            && inc != DISPLAYS_FILE
            && !inc.ends_with(&format!("/{DISPLAYS_FILE}"))
            && inc != INPUT_FILE
            && !inc.ends_with(&format!("/{INPUT_FILE}"))
        {
            let target = expand_include_path(&inc, base_dir);
            if target.is_file() {
                scan_binds_recursive(&target, visited, out);
            }
        } else if depth == 0
            && (code == "binds" || code.starts_with("binds ") || code.starts_with("binds{"))
            && code.contains('{')
        {
            binds_depth = Some(1);
        } else if binds_depth == Some(depth)
            && !code.starts_with('}')
            && let Some(bind) = parse_single_bind_line(code, path, lineno)
        {
            out.push(bind);
        }

        let delta = brace_delta(code);
        depth = (depth + delta).max(0);
        if let Some(bd) = binds_depth
            && depth < bd
        {
            binds_depth = None;
        }
    }
}

fn parse_single_bind_line(code: &str, file: &Path, line: usize) -> Option<ExistingBind> {
    let token = code.split_whitespace().next()?;
    let chord = token.trim_end_matches('{');
    let canonical = depot_core::portal::chord::canonicalize_niri_chord(chord)?;
    let title = code.find("hotkey-overlay-title=").and_then(|pos| {
        let rest = &code[pos..];
        first_quoted(rest)
    });
    let action = code
        .find('{')
        .map(|pos| {
            let body = &code[pos + 1..];
            let end = body.rfind('}').unwrap_or(body.len());
            body[..end].trim().trim_end_matches(';').trim().to_owned()
        })
        .unwrap_or_default();
    Some(ExistingBind {
        chord: chord.to_owned(),
        canonical,
        file: file.to_path_buf(),
        line,
        title,
        action,
    })
}

/// Compiles approved GlobalShortcuts into a validated Niri KDL drop-in.
pub fn compile_shortcuts_kdl(binds: &[ManagedShortcutBind]) -> Result<String> {
    let mut out = String::from(
        "// Managed by Depot (lamproom-portal GlobalShortcuts). Do not edit by hand.\n",
    );
    if binds.is_empty() {
        return Ok(out);
    }
    out.push_str("\nbinds {\n");
    let mut seen_chords = std::collections::HashSet::new();
    for b in binds {
        if !depot_core::portal::is_safe_id(&b.app_id) {
            bail!("unsafe app_id for shortcut KDL: {:?}", b.app_id);
        }
        if !depot_core::portal::is_safe_id(&b.shortcut_id) {
            bail!("unsafe shortcut_id for shortcut KDL: {:?}", b.shortcut_id);
        }
        let chord = depot_core::portal::chord::canonicalize_niri_chord(&b.chord)
            .ok_or_else(|| anyhow!("invalid shortcut chord: {:?}", b.chord))?;
        if !seen_chords.insert(chord.to_ascii_lowercase()) {
            bail!("duplicate shortcut chord in KDL drop-in: {chord}");
        }
        let desc = depot_core::text::clean(&b.description, 80);
        let title = if desc.is_empty() {
            depot_core::text::clean(&format!("{}: {}", b.app_id, b.shortcut_id), 100)
        } else {
            depot_core::text::clean(&format!("{}: {desc}", b.app_id), 100)
        };
        out.push_str(&format!(
            "    {chord} repeat=false hotkey-overlay-title=\"{}\" {{ spawn \"lamproom\" \"portal\" \"trigger\" \"{}\" \"{}\"; }}\n",
            escape_kdl(&title),
            escape_kdl(&b.app_id),
            escape_kdl(&b.shortcut_id),
        ));
    }
    out.push_str("}\n");
    Ok(out)
}

pub fn validate_candidate_shortcuts(kdl: &str, main_config: Option<&Path>) -> Result<()> {
    validate_candidate_dropin_named(kdl, SHORTCUTS_FILE, main_config)
}

pub fn validate_and_write_shortcuts_with(
    binds: &[ManagedShortcutBind],
    main_config: Option<&Path>,
    validator_bin: &str,
) -> Result<PathBuf> {
    let path = shortcuts_dropin_path()
        .ok_or_else(|| anyhow!("cannot determine {validator_bin} shortcuts drop-in path"))?;
    let kdl = compile_shortcuts_kdl(binds)?;
    validate_candidate_dropin_with(&kdl, SHORTCUTS_FILE, main_config, validator_bin)?;
    write_atomic_preserving_symlink(&path, kdl.as_bytes())?;
    Ok(path)
}

pub fn validate_and_write_shortcuts(binds: &[ManagedShortcutBind]) -> Result<PathBuf> {
    validate_and_write_shortcuts_with(binds, NiriBackend::config_path().as_deref(), "niri")
}

/// Validates a candidate drop-in KDL file standalone and (when `config.kdl`
/// exists) inside a staged copy of `config.kdl` so cross-file conflicts fail
/// before anything touches disk.
pub fn validate_candidate_dropin(
    kdl: &str,
    is_displays: bool,
    main_config: Option<&Path>,
) -> Result<()> {
    let dropin_name = if is_displays {
        DISPLAYS_FILE
    } else {
        INPUT_FILE
    };
    validate_candidate_dropin_named(kdl, dropin_name, main_config)
}

fn validate_candidate_dropin_named(
    kdl: &str,
    dropin_name: &str,
    main_config: Option<&Path>,
) -> Result<()> {
    validate_candidate_dropin_with(kdl, dropin_name, main_config, "niri")
}

pub(crate) fn validate_candidate_dropin_with(
    kdl: &str,
    dropin_name: &str,
    main_config: Option<&Path>,
    validator_bin: &str,
) -> Result<()> {
    if !cli_available(validator_bin) {
        return Ok(());
    }
    static VALIDATE_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = VALIDATE_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "depot-{validator_bin}-validate-{}-{}-{seq}",
        std::process::id(),
        crate::model::now_epoch_ms()
    ));
    std::fs::create_dir_all(&dir)?;
    let dropin_path = dir.join(dropin_name);
    std::fs::write(&dropin_path, kdl.as_bytes())?;

    let standalone_res = run_validator(validator_bin, &dropin_path);
    if let Err(e) = standalone_res {
        let _ = std::fs::remove_dir_all(&dir);
        return Err(e);
    }

    let full_res = if let Some(main) = main_config.filter(|p| p.exists()) {
        match std::fs::read_to_string(main) {
            Ok(raw) => {
                let staged_text =
                    rewrite_managed_include(&raw, dropin_name, &dropin_path, main.parent());
                let staged_main = dir.join("config.kdl");
                if let Err(e) = std::fs::write(&staged_main, staged_text.as_bytes()) {
                    Err(e.into())
                } else {
                    run_validator(validator_bin, &staged_main)
                }
            }
            Err(_) => Ok(()),
        }
    } else {
        Ok(())
    };

    let _ = std::fs::remove_dir_all(&dir);
    full_res
}

fn rewrite_managed_include(
    raw: &str,
    file_name: &str,
    staged_path: &Path,
    main_dir: Option<&Path>,
) -> String {
    let staged = escape_kdl(&staged_path.display().to_string());
    let mut out = String::with_capacity(raw.len() + 64);
    let mut replaced = false;
    for line in raw.lines() {
        let code = strip_line_comment(line);
        let trimmed = code.trim();
        if (trimmed.starts_with("include ") || trimmed.starts_with("include\""))
            && let Some(inc) = first_quoted(trimmed)
        {
            if inc == file_name || inc.ends_with(&format!("/{file_name}")) {
                out.push_str(&format!("include \"{staged}\"\n"));
                replaced = true;
                continue;
            }
            if !inc.starts_with('/')
                && !inc.starts_with('~')
                && let Some(dir) = main_dir
            {
                let abs = dir.join(&inc);
                let old_q = format!("\"{inc}\"");
                let new_q = format!("\"{}\"", escape_kdl(&abs.display().to_string()));
                out.push_str(&line.replacen(&old_q, &new_q, 1));
                out.push('\n');
                continue;
            }
        }
        out.push_str(line);
        out.push('\n');
    }
    if !replaced {
        out.push_str(&format!("\ninclude \"{staged}\"\n"));
    }
    out
}

fn cli_available(bin: &str) -> bool {
    Command::new(bin)
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

pub fn run_niri_validate(path: &Path) -> Result<()> {
    run_validator("niri", path)
}

fn run_validator(bin: &str, path: &Path) -> Result<()> {
    let output = Command::new(bin)
        .args(["validate", "-c"])
        .arg(path)
        .output()
        .with_context(|| format!("running `{bin} validate`"))?;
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
        bail!("{bin} validate failed: {msg}");
    }
}

/// Checks `config.kdl` (and included files) for missing optional includes and
/// inline `output` or `input` blocks that prevent drop-in overrides from unsetting flags.
pub fn detect_conflicts_in(path: &Path) -> Vec<ConfigConflict> {
    let mut conflicts = Vec::new();
    let mut has_disp_include = false;
    let mut has_input_include = false;
    let mut visited = std::collections::BTreeSet::new();
    scan_config_recursive(
        path,
        &mut visited,
        &mut conflicts,
        &mut has_disp_include,
        &mut has_input_include,
    );

    if !has_disp_include {
        let line = NiriBackend::displays_path()
            .map(|p| {
                format!(
                    r#"include optional=true "{}""#,
                    escape_kdl(&crate::model::shorten_home(&p))
                )
            })
            .unwrap_or_else(|| INCLUDE_DISPLAYS_LINE.into());
        conflicts.push(ConfigConflict {
            file: path.to_path_buf(),
            line: 0,
            key: DISPLAYS_FILE.into(),
            detail: format!("missing: {line}"),
        });
    }
    if !has_input_include {
        let line = NiriBackend::input_path()
            .map(|p| {
                format!(
                    r#"include optional=true "{}""#,
                    escape_kdl(&crate::model::shorten_home(&p))
                )
            })
            .unwrap_or_else(|| INCLUDE_INPUT_LINE.into());
        conflicts.push(ConfigConflict {
            file: path.to_path_buf(),
            line: 0,
            key: INPUT_FILE.into(),
            detail: format!("missing: {line}"),
        });
    }

    conflicts
}

fn expand_include_path(raw: &str, base_dir: &Path) -> PathBuf {
    if let Some(rest) = raw.strip_prefix("~/")
        && let Some(home) = crate::model::home_dir()
    {
        return home.join(rest);
    }
    let p = PathBuf::from(raw);
    if p.is_absolute() { p } else { base_dir.join(p) }
}

fn scan_config_recursive(
    path: &Path,
    visited: &mut std::collections::BTreeSet<PathBuf>,
    conflicts: &mut Vec<ConfigConflict>,
    has_disp_include: &mut bool,
    has_input_include: &mut bool,
) {
    let key = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if !visited.insert(key) {
        return;
    }
    let Ok(raw) = std::fs::read_to_string(path) else {
        return;
    };
    let base_dir = path.parent().unwrap_or_else(|| Path::new("."));
    let mut depth: i32 = 0;

    for (idx, line) in raw.lines().enumerate() {
        let lineno = idx + 1;
        let code = strip_line_comment(line).trim();
        if code.is_empty() {
            continue;
        }
        if depth == 0 {
            if code.starts_with("include ") || code.starts_with("include\"") {
                if let Some(inc) = first_quoted(code) {
                    if inc == DISPLAYS_FILE || inc.ends_with(&format!("/{DISPLAYS_FILE}")) {
                        *has_disp_include = true;
                    } else if inc == INPUT_FILE || inc.ends_with(&format!("/{INPUT_FILE}")) {
                        *has_input_include = true;
                    } else {
                        let target = expand_include_path(&inc, base_dir);
                        if target.is_file() {
                            scan_config_recursive(
                                &target,
                                visited,
                                conflicts,
                                has_disp_include,
                                has_input_include,
                            );
                        }
                    }
                }
            } else if code.starts_with("output ") || code.starts_with("output\"") {
                conflicts.push(ConfigConflict {
                    file: path.to_path_buf(),
                    line: lineno,
                    key: "output".into(),
                    detail: "inline output block overrides or clashes with niri-displays.kdl"
                        .into(),
                });
            } else if code == "input" || code.starts_with("input ") || code.starts_with("input{") {
                conflicts.push(ConfigConflict {
                    file: path.to_path_buf(),
                    line: lineno,
                    key: "input".into(),
                    detail: "inline input block prevents niri-input.kdl from unsetting flag nodes"
                        .into(),
                });
            }
        }
        depth += brace_delta(code);
        if depth < 0 {
            depth = 0;
        }
    }
}

/// Extracts `workspace "<name>" { open-on-output "<conn>" }` pins from `config.kdl`
/// and any included KDL files (recursively, with cycle protection).
pub fn parse_workspace_pins_file(path: &Path) -> BTreeMap<String, Vec<String>> {
    let mut pins: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut visited = std::collections::BTreeSet::new();
    scan_workspace_pins_recursive(path, &mut visited, &mut pins);
    pins
}

fn scan_workspace_pins_recursive(
    path: &Path,
    visited: &mut std::collections::BTreeSet<PathBuf>,
    pins: &mut BTreeMap<String, Vec<String>>,
) {
    let key = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if !visited.insert(key) {
        return;
    }
    let Ok(raw) = std::fs::read_to_string(path) else {
        return;
    };
    let cleaned = strip_block_comments(&raw);
    let base_dir = path.parent().unwrap_or_else(|| Path::new("."));
    let mut depth: i32 = 0;
    let mut cur_ws: Option<String> = None;

    for line in cleaned.lines() {
        let code = strip_line_comment(line).trim();
        if code.is_empty() {
            continue;
        }
        if depth == 0
            && (code.starts_with("include ") || code.starts_with("include\""))
            && let Some(inc) = first_quoted(code)
        {
            let target = expand_include_path(&inc, base_dir);
            if target.is_file() {
                scan_workspace_pins_recursive(&target, visited, pins);
            }
        } else if depth == 0
            && code.starts_with("workspace ")
            && let Some(name) = first_quoted(code)
        {
            cur_ws = Some(name);
        }
        if depth == 1
            && let Some(ws) = cur_ws.as_ref()
            && code.starts_with("open-on-output ")
            && let Some(out) = first_quoted(code)
        {
            let list = pins.entry(out).or_default();
            if !list.iter().any(|existing| existing == ws) {
                list.push(ws.clone());
            }
        }
        depth += brace_delta(code);
        if depth <= 0 {
            depth = 0;
            cur_ws = None;
        }
    }
}

pub fn parse_workspace_pins(raw: &str) -> BTreeMap<String, Vec<String>> {
    let mut pins: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut depth: i32 = 0;
    let mut cur_ws: Option<String> = None;

    for line in raw.lines() {
        let code = strip_line_comment(line).trim();
        if code.is_empty() {
            continue;
        }
        if depth == 0
            && code.starts_with("workspace ")
            && let Some(name) = first_quoted(code)
        {
            cur_ws = Some(name);
        }
        if depth == 1
            && let Some(ws) = cur_ws.as_ref()
            && code.starts_with("open-on-output ")
            && let Some(out) = first_quoted(code)
        {
            pins.entry(out).or_default().push(ws.clone());
        }
        depth += brace_delta(code);
        if depth <= 0 {
            depth = 0;
            cur_ws = None;
        }
    }
    pins
}

/// Best-effort import of the current `input { ... }` block from `config.kdl`
/// (recursively following user `include` directives, skipping Lamproom drop-ins).
pub fn import_input_from_config(path: &Path) -> InputConfig {
    let mut cfg = niri_default_input();
    let mut visited = std::collections::BTreeSet::new();
    import_input_recursive(path, &mut visited, &mut cfg);
    cfg
}

fn niri_default_input() -> InputConfig {
    InputConfig {
        keyboard: crate::model::KeyboardConfig {
            layout: String::new(),
            repeat_delay: 600,
            repeat_rate: 25,
            numlock: false,
            ..Default::default()
        },
        touchpad: crate::model::TouchpadConfig {
            tap: false,
            dwt: false,
            natural_scroll: false,
            click_method: ClickMethod::None,
            ..Default::default()
        },
        focus: crate::model::FocusConfig {
            focus_follows_mouse: false,
            max_scroll_amount_pct: None,
            warp_mouse_to_focus: false,
        },
        ..Default::default()
    }
}

fn import_input_recursive(
    path: &Path,
    visited: &mut std::collections::BTreeSet<PathBuf>,
    cfg: &mut InputConfig,
) {
    let key = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if !visited.insert(key) {
        return;
    }
    let Ok(raw) = std::fs::read_to_string(path) else {
        return;
    };
    let base_dir = path.parent().unwrap_or_else(|| Path::new("."));
    let mut stack: Vec<String> = Vec::new();
    for ev in scan_kdl_events(&raw) {
        match ev {
            KdlEv::Open(head) => {
                stack.push(head);
            }
            KdlEv::Close => {
                stack.pop();
            }
            KdlEv::Stmt(stmt) => {
                if stack.is_empty()
                    && (stmt.starts_with("include ") || stmt.starts_with("include\""))
                    && let Some(inc) = first_quoted(&stmt)
                    && inc != DISPLAYS_FILE
                    && inc != INPUT_FILE
                    && !inc.ends_with(&format!("/{DISPLAYS_FILE}"))
                    && !inc.ends_with(&format!("/{INPUT_FILE}"))
                {
                    let child = expand_include_path(&inc, base_dir);
                    import_input_recursive(&child, visited, cfg);
                } else {
                    apply_input_stmt(&stack, &stmt, cfg);
                }
            }
        }
    }
}

pub fn parse_input_from_kdl(raw: &str) -> InputConfig {
    let mut cfg = niri_default_input();
    let mut stack: Vec<String> = Vec::new();
    for ev in scan_kdl_events(raw) {
        match ev {
            KdlEv::Open(head) => stack.push(head),
            KdlEv::Close => {
                stack.pop();
            }
            KdlEv::Stmt(stmt) => apply_input_stmt(&stack, &stmt, &mut cfg),
        }
    }
    cfg
}

enum KdlEv {
    Open(String),
    Close,
    Stmt(String),
}

fn strip_block_comments(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0;
    let mut depth = 0usize;
    let mut in_str = false;
    let mut esc = false;
    while i < bytes.len() {
        let ch = raw[i..].chars().next().expect("valid utf8 boundary");
        let step = ch.len_utf8();
        if depth > 0 {
            if ch == '/' && bytes.get(i + 1) == Some(&b'*') {
                depth += 1;
                out.push_str("  ");
                i += 2;
            } else if ch == '*' && bytes.get(i + 1) == Some(&b'/') {
                depth -= 1;
                out.push_str("  ");
                i += 2;
            } else if ch == '\n' {
                out.push('\n');
                i += 1;
            } else {
                out.push(' ');
                i += step;
            }
            continue;
        }
        if in_str {
            out.push(ch);
            if esc {
                esc = false;
            } else if ch == '\\' {
                esc = true;
            } else if ch == '"' {
                in_str = false;
            }
            i += step;
            continue;
        }
        if ch == '/' && bytes.get(i + 1) == Some(&b'/') {
            let end = raw[i..].find('\n').map_or(raw.len(), |n| i + n);
            out.push_str(&raw[i..end]);
            i = end;
        } else if ch == '/' && bytes.get(i + 1) == Some(&b'*') {
            depth = 1;
            out.push_str("  ");
            i += 2;
        } else {
            if ch == '"' {
                in_str = true;
            }
            out.push(ch);
            i += step;
        }
    }
    out
}

fn scan_kdl_events(raw: &str) -> Vec<KdlEv> {
    let cleaned = strip_block_comments(raw);
    let mut events = Vec::new();
    for line in cleaned.lines() {
        let code = strip_line_comment(line);
        let mut buf = String::new();
        let mut in_str = false;
        let mut esc = false;
        for ch in code.chars() {
            if in_str {
                buf.push(ch);
                if esc {
                    esc = false;
                } else if ch == '\\' {
                    esc = true;
                } else if ch == '"' {
                    in_str = false;
                }
                continue;
            }
            match ch {
                '"' => {
                    in_str = true;
                    buf.push(ch);
                }
                '{' => {
                    let head = buf.split_whitespace().next().unwrap_or("").to_owned();
                    buf.clear();
                    events.push(KdlEv::Open(head));
                }
                '}' => {
                    let stmt = buf.trim().trim_end_matches(';').trim();
                    if !stmt.is_empty() {
                        events.push(KdlEv::Stmt(stmt.to_owned()));
                    }
                    buf.clear();
                    events.push(KdlEv::Close);
                }
                ';' => {
                    let stmt = buf.trim();
                    if !stmt.is_empty() {
                        events.push(KdlEv::Stmt(stmt.to_owned()));
                    }
                    buf.clear();
                }
                _ => buf.push(ch),
            }
        }
        let stmt = buf.trim().trim_end_matches(';').trim();
        if !stmt.is_empty() {
            events.push(KdlEv::Stmt(stmt.to_owned()));
        }
    }
    events
}

fn apply_input_stmt(stack: &[String], code: &str, cfg: &mut InputConfig) {
    if stack.first().map(String::as_str) != Some("input") {
        return;
    }
    let section = stack.get(1).map(String::as_str);
    if section == Some("keyboard") {
        let sub = stack.get(2).map(String::as_str);
        if sub == Some("xkb") {
            if code.starts_with("layout ")
                && let Some(v) = first_quoted(code)
            {
                cfg.keyboard.layout = v;
            } else if code.starts_with("variant ")
                && let Some(v) = first_quoted(code)
            {
                cfg.keyboard.variant = Some(v);
            } else if code.starts_with("options ")
                && let Some(v) = first_quoted(code)
            {
                cfg.keyboard.options = Some(v);
            } else if code.starts_with("model ")
                && let Some(v) = first_quoted(code)
            {
                cfg.keyboard.model = Some(v);
            }
        } else if code == "numlock" || code.starts_with("numlock ") {
            cfg.keyboard.numlock = !code.contains("false");
        } else if let Some(rest) = code.strip_prefix("repeat-delay ")
            && let Ok(n) = rest.trim().parse::<u32>()
        {
            cfg.keyboard.repeat_delay = n;
        } else if let Some(rest) = code.strip_prefix("repeat-rate ")
            && let Ok(n) = rest.trim().parse::<u32>()
        {
            cfg.keyboard.repeat_rate = n;
        } else if code.starts_with("track-layout ")
            && let Some(v) = first_quoted(code)
            && v == "window"
        {
            cfg.keyboard.track_layout = TrackLayout::Window;
        }
    } else if section == Some("mouse") {
        parse_pointer_line(code, &mut cfg.mouse);
    } else if section == Some("trackpoint") {
        parse_pointer_line(code, &mut cfg.trackpoint);
    } else if section == Some("touchpad") {
        if code == "tap" {
            cfg.touchpad.tap = true;
        } else if code == "dwt" {
            cfg.touchpad.dwt = true;
        } else if code == "natural-scroll" {
            cfg.touchpad.natural_scroll = true;
        } else if code == "left-handed" {
            cfg.touchpad.left_handed = true;
        } else if code == "middle-emulation" {
            cfg.touchpad.middle_emulation = true;
        } else if let Some(rest) = code.strip_prefix("accel-speed ")
            && let Ok(v) = rest.trim().parse::<f64>()
        {
            cfg.touchpad.accel_speed = v;
        } else if code.starts_with("accel-profile ")
            && let Some(v) = first_quoted(code)
            && let Some(ap) = AccelProfile::parse(&v)
        {
            cfg.touchpad.accel_profile = ap;
        } else if code.starts_with("click-method ")
            && let Some(v) = first_quoted(code)
        {
            cfg.touchpad.click_method = match v.as_str() {
                "button-areas" => ClickMethod::ButtonAreas,
                "clickfinger" => ClickMethod::Clickfinger,
                _ => ClickMethod::None,
            };
        }
    } else if section.is_none() {
        if code == "focus-follows-mouse" || code.starts_with("focus-follows-mouse ") {
            cfg.focus.focus_follows_mouse = true;
            if let Some(idx) = code.find("max-scroll-amount=")
                && let Some(q) = first_quoted(&code[idx..])
                && let Ok(pct) = q.trim_end_matches('%').parse::<u8>()
            {
                cfg.focus.max_scroll_amount_pct = Some(pct.min(100));
            }
        } else if code == "warp-mouse-to-focus" {
            cfg.focus.warp_mouse_to_focus = true;
        }
    }
}

fn parse_pointer_line(code: &str, p: &mut crate::model::PointerConfig) {
    if code == "natural-scroll" {
        p.natural_scroll = true;
    } else if code == "left-handed" {
        p.left_handed = true;
    } else if code == "middle-emulation" {
        p.middle_emulation = true;
    } else if let Some(rest) = code.strip_prefix("accel-speed ")
        && let Ok(v) = rest.trim_end_matches(';').trim().parse::<f64>()
    {
        p.accel_speed = v;
    } else if code.starts_with("accel-profile ")
        && let Some(v) = first_quoted(code)
        && let Some(ap) = AccelProfile::parse(&v)
    {
        p.accel_profile = ap;
    } else if let Some(rest) = code.strip_prefix("scroll-factor ")
        && let Ok(v) = rest.trim_end_matches(';').trim().parse::<f64>()
    {
        p.scroll_factor = Some(v);
    }
}

fn strip_line_comment(line: &str) -> &str {
    let mut in_str = false;
    let mut esc = false;
    let bytes = line.as_bytes();
    for i in 0..bytes.len() {
        let b = bytes[i];
        if in_str {
            if esc {
                esc = false;
            } else if b == b'\\' {
                esc = true;
            } else if b == b'"' {
                in_str = false;
            }
        } else if b == b'"' {
            in_str = true;
        } else if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            return &line[..i];
        }
    }
    line
}

fn brace_delta(code: &str) -> i32 {
    let mut in_str = false;
    let mut esc = false;
    let mut delta = 0i32;
    for b in code.bytes() {
        if in_str {
            if esc {
                esc = false;
            } else if b == b'\\' {
                esc = true;
            } else if b == b'"' {
                in_str = false;
            }
        } else if b == b'"' {
            in_str = true;
        } else if b == b'{' {
            delta += 1;
        } else if b == b'}' {
            delta -= 1;
        }
    }
    delta
}

fn first_quoted(s: &str) -> Option<String> {
    let start = s.find('"')? + 1;
    let rest = &s[start..];
    let mut out = String::new();
    let mut esc = false;
    for c in rest.chars() {
        if esc {
            out.push(c);
            esc = false;
        } else if c == '\\' {
            esc = true;
        } else if c == '"' {
            return Some(out);
        } else {
            out.push(c);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compiles_and_validates_niri_displays_and_input_kdl() {
        let rules = vec![
            OutputRule {
                connector: Some("DP-3".into()),
                make: None,
                model: None,
                serial: None,
                enabled: true,
                mode: Some("2560x1440@59.951".into()),
                scale: Some(1.0),
                position: Some([0, 0]),
                transform: OutputTransform::Normal,
                vrr: VrrMode::Off,
                ..Default::default()
            },
            OutputRule {
                connector: Some("DP-2".into()),
                make: Some("Samsung Electric Company".into()),
                model: Some("LC49G95T".into()),
                serial: Some("H4ZT301461".into()),
                enabled: true,
                mode: Some("2560x1440@119.998".into()),
                scale: Some(1.0),
                position: Some([2560, 0]),
                transform: OutputTransform::Rotate90,
                vrr: VrrMode::OnDemand,
                ..Default::default()
            },
            OutputRule {
                connector: Some("HDMI-A-1".into()),
                enabled: false,
                ..Default::default()
            },
        ];
        let dkdl = compile_displays_kdl(&rules);
        assert!(!dkdl.contains("\n    on\n"));
        assert!(dkdl.contains("off\n"));
        assert!(dkdl.contains("variable-refresh-rate on-demand=true"));
        assert!(dkdl.contains("transform \"90\""));
        validate_candidate_dropin(&dkdl, true, None).unwrap();

        let mut icfg = InputConfig::default();
        icfg.focus.focus_follows_mouse = false;
        icfg.mouse.natural_scroll = false;
        icfg.touchpad.tap = false;
        icfg.touchpad.dwt = false;
        icfg.touchpad.natural_scroll = false;
        icfg.touchpad.click_method = ClickMethod::None;
        let ikdl = compile_input_kdl(&icfg);
        assert!(!ikdl.contains("focus-follows-mouse"));
        assert!(!ikdl.contains("natural-scroll"));
        assert!(!ikdl.contains("false"));
        validate_candidate_dropin(&ikdl, false, None).unwrap();
    }

    #[test]
    fn detects_conflicts_and_workspace_pins_in_config_kdl() {
        let dir = std::env::temp_dir().join(format!("depot-niri-conf-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.kdl");
        let sample = r#"
output "DP-3" {
    mode "2560x1440@59.951"
}
workspace "1" {
    open-on-output "DP-3"
}
workspace "2" {
    open-on-output "DP-2"
}
input {
    keyboard {
        numlock
        repeat-delay 300
        repeat-rate 50
    }
    focus-follows-mouse max-scroll-amount="0%"
}
"#;
        std::fs::write(&path, sample).unwrap();
        let conflicts = detect_conflicts_in(&path);
        assert!(conflicts.iter().any(|c| c.key == "output" && c.line == 2));
        assert!(conflicts.iter().any(|c| c.key == "input" && c.line == 11));
        assert!(conflicts.iter().any(|c| c.key == DISPLAYS_FILE));
        assert!(conflicts.iter().any(|c| c.key == INPUT_FILE));

        let pins = parse_workspace_pins(sample);
        assert_eq!(pins.get("DP-3"), Some(&vec!["1".to_owned()]));
        assert_eq!(pins.get("DP-2"), Some(&vec!["2".to_owned()]));

        let imported = parse_input_from_kdl(sample);
        assert!(imported.keyboard.numlock);
        assert_eq!(imported.keyboard.repeat_delay, 300);
        assert_eq!(imported.keyboard.repeat_rate, 50);
        assert!(imported.focus.focus_follows_mouse);
        assert_eq!(imported.focus.max_scroll_amount_pct, Some(0));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn validates_staged_config_with_relative_include() {
        let dir = std::env::temp_dir().join(format!("depot-niri-relinc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("extra.kdl"), "prefer-no-csd\n").unwrap();
        let main = dir.join("config.kdl");
        std::fs::write(
            &main,
            format!(
                "include \"extra.kdl\"\ninclude optional=true \"{}\"\n",
                DISPLAYS_FILE
            ),
        )
        .unwrap();
        let dkdl = compile_displays_kdl(&[OutputRule {
            connector: Some("DP-1".into()),
            enabled: true,
            mode: Some("1920x1080@60.000".into()),
            scale: Some(1.0),
            position: Some([0, 0]),
            ..Default::default()
        }]);
        validate_candidate_dropin(&dkdl, true, Some(&main)).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn imports_niri_defaults_semicolons_oneline_and_includes() {
        let empty = parse_input_from_kdl("");
        assert_eq!(empty.keyboard.layout, "");
        assert_eq!(empty.keyboard.repeat_delay, 600);
        assert_eq!(empty.keyboard.repeat_rate, 25);

        let oneline = parse_input_from_kdl(
            r#"input { keyboard { xkb { layout "de"; options "ctrl:nocaps"; }; numlock; }; touchpad { tap; }; }"#,
        );
        assert_eq!(oneline.keyboard.layout, "de");
        assert_eq!(oneline.keyboard.options.as_deref(), Some("ctrl:nocaps"));
        assert!(oneline.keyboard.numlock);
        assert!(oneline.touchpad.tap);

        let dir = std::env::temp_dir().join(format!("depot-niri-incinp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("extra-input.kdl"),
            "input { keyboard { repeat-delay 220; }; }\n",
        )
        .unwrap();
        let main = dir.join("config.kdl");
        std::fs::write(&main, "include \"extra-input.kdl\"\n").unwrap();
        let imported = import_input_from_config(&main);
        assert_eq!(imported.keyboard.repeat_delay, 220);
        assert_eq!(imported.keyboard.repeat_rate, 25);
        assert_eq!(imported.keyboard.layout, "");
        let _ = std::fs::remove_dir_all(&dir);

        // Block comments (inline and multi-line) and nested comments (R4-4).
        let commented = parse_input_from_kdl(
            "input {\n  keyboard {\n    repeat-delay 220 /* inline /* nested */ */\n    /*\n    numlock\n    */\n  }\n}\n",
        );
        assert_eq!(commented.keyboard.repeat_delay, 220);
        assert!(!commented.keyboard.numlock);

        // `VrrMode::Off` still emits VRR Off on capable outputs (R4-1).
        let off_rule = OutputRule {
            connector: Some("DP-1".into()),
            enabled: true,
            vrr: VrrMode::Off,
            ..Default::default()
        };
        let actions_on = output_ipc_actions_for(&off_rule, true);
        assert!(actions_on.contains(&serde_json::json!({
            "Vrr": { "vrr": { "vrr": false, "on_demand": false } }
        })));
        let actions_off = output_ipc_actions_for(&off_rule, false);
        assert!(!actions_off.iter().any(|a| a.get("Vrr").is_some()));
    }

    #[test]
    fn parses_binds_skips_managed_shortcuts_and_compiles_valid_kdl() {
        let dir = std::env::temp_dir().join(format!("depot-niri-binds-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let managed = dir.join(SHORTCUTS_FILE);
        std::fs::write(
            &managed,
            "binds {\n    Ctrl+Shift+M { spawn \"lamproom\" \"portal\" \"trigger\" \"obs\" \"mute\"; }\n}\n",
        )
        .unwrap();

        let extra = dir.join("extra-binds.kdl");
        std::fs::write(
            &extra,
            "binds {\n    XF86Tools repeat=false hotkey-overlay-title=\"Dictate\" { spawn \"logbook\" \"dictate\" \"start\"; }\n}\n",
        )
        .unwrap();

        let main = dir.join("config.kdl");
        std::fs::write(
            &main,
            format!(
                r#"include "extra-binds.kdl"
include optional=true "{SHORTCUTS_FILE}"
binds {{
    Mod+Q hotkey-overlay-title="Close window" {{ close-window; }}
    /* Mod+W {{ close-window; }} */
    // Mod+E {{ close-window; }}
}}
"#
            ),
        )
        .unwrap();

        assert!(has_shortcuts_include(&main));
        let binds = parse_binds_file(&main);
        assert_eq!(binds.len(), 2);
        assert!(
            binds
                .iter()
                .any(|b| b.canonical == "Super+Q" && b.title.as_deref() == Some("Close window"))
        );
        assert!(binds.iter().any(|b| b.canonical == "XF86Tools"));
        assert!(!binds.iter().any(|b| b.canonical == "Ctrl+Shift+M"));

        let kdl = compile_shortcuts_kdl(&[ManagedShortcutBind {
            app_id: "com.obsproject.Studio".into(),
            shortcut_id: "toggle_mute".into(),
            description: "Toggle\u{202e} \"Mute\"".into(),
            chord: "ctrl+shift+m".into(),
        }])
        .unwrap();
        assert!(kdl.contains("Ctrl+Shift+M repeat=false"));
        assert!(kdl.contains(
            "spawn \"lamproom\" \"portal\" \"trigger\" \"com.obsproject.Studio\" \"toggle_mute\";"
        ));
        validate_candidate_shortcuts(&kdl, Some(&main)).unwrap();

        let bad = compile_shortcuts_kdl(&[ManagedShortcutBind {
            app_id: "bad app\"id".into(),
            shortcut_id: "ok".into(),
            description: "x".into(),
            chord: "Ctrl+M".into(),
        }]);
        assert!(bad.is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_workspace_pins_recursively_with_cycle_guard() {
        let dir = std::env::temp_dir().join(format!("depot-niri-pins-rec-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let roadbed_dir = dir.join("roadbed");
        let niri_dir = dir.join("niri");
        std::fs::create_dir_all(&roadbed_dir).unwrap();
        std::fs::create_dir_all(&niri_dir).unwrap();

        let roadbed_cfg = roadbed_dir.join("config.kdl");
        let niri_cfg = niri_dir.join("config.kdl");
        let extra_cfg = niri_dir.join("workspaces.kdl");

        std::fs::write(
            &extra_cfg,
            r#"
workspace "3" {
    open-on-output "DP-2"
}
include "../roadbed/config.kdl"
"#,
        )
        .unwrap();
        std::fs::write(
            &niri_cfg,
            r#"
workspace "1" {
    open-on-output "DP-3"
}
/* workspace "ignored" { open-on-output "DP-9" } */
include "workspaces.kdl"
"#,
        )
        .unwrap();
        std::fs::write(
            &roadbed_cfg,
            r#"
include "../niri/config.kdl"
workspace "2" {
    open-on-output "DP-2"
}
workspace "1" {
    open-on-output "DP-3"
}
"#,
        )
        .unwrap();

        let pins = parse_workspace_pins_file(&roadbed_cfg);
        assert_eq!(pins.get("DP-3"), Some(&vec!["1".to_owned()]));
        assert_eq!(
            pins.get("DP-2"),
            Some(&vec!["3".to_owned(), "2".to_owned()])
        );
        assert!(!pins.contains_key("DP-9"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parameterized_ipc_helpers_route_requests_and_label_errors() {
        let mut queried = Vec::new();
        let outs = query_outputs_with("roadbed", |req| {
            queried.push(req.to_owned());
            match req {
                "Outputs" => Ok(r#"{"Ok":{"Outputs":{"DP-3":{"name":"DP-3","make":"Samsung","model":"G9","serial":" ","physical_size":[600,340],"modes":[{"width":2560,"height":1440,"refresh_rate":119998,"is_preferred":true}],"current_mode":0,"vrr_supported":true,"vrr_enabled":false,"logical":{"x":0,"y":0,"scale":1.0,"transform":"Normal"}},"HDMI-A-1":{"name":"HDMI-A-1","modes":[],"current_mode":null,"logical":null}}}}"#.into()),
                "Workspaces" => Ok(r#"{"Ok":{"Workspaces":[{"output":"DP-3","is_focused":true}]}}"#.into()),
                _ => Err(anyhow!("unexpected query {req}")),
            }
        })
        .unwrap();
        assert_eq!(queried, vec!["Outputs", "Workspaces"]);
        assert_eq!(outs.len(), 2);
        assert_eq!(outs[0].name, "DP-3");
        assert!(outs[0].enabled);
        assert!(outs[0].focused);
        assert_eq!(outs[0].serial, None);
        assert_eq!(outs[0].physical_mm, Some([600, 340]));
        assert_eq!(outs[0].modes.len(), 1);
        assert!(outs[0].modes[0].current);
        assert_eq!(outs[1].name, "HDMI-A-1");
        assert!(!outs[1].enabled);

        let rules = vec![OutputRule {
            connector: Some("DP-3".into()),
            enabled: true,
            mode: Some("2560x1440@119.998".into()),
            vrr: VrrMode::OnDemand,
            ..Default::default()
        }];
        let mut sent = Vec::new();
        apply_outputs_transient_with(
            &rules,
            "roadbed",
            || Ok(outs.clone()),
            |req| {
                sent.push(req.clone());
                Ok(r#"{"Ok":{"OutputConfigChanged":"Applied"}}"#.into())
            },
        )
        .unwrap();
        assert!(sent.iter().any(|r| {
            r.get("Output")
                .and_then(|o| o.get("action"))
                .and_then(|a| a.get("Vrr"))
                .is_some()
        }));

        let err = apply_outputs_transient_with(
            &rules,
            "roadbed",
            || Ok(outs.clone()),
            |_| Err(anyhow!("socket down")),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("roadbed output IPC failed"), "{err}");

        let mut reload_reqs = Vec::new();
        reload_config_with("roadbed", |req| {
            reload_reqs.push(req.clone());
            Ok(r#"{"Ok":"Handled"}"#.into())
        })
        .unwrap();
        assert_eq!(
            reload_reqs,
            vec![serde_json::json!({ "Action": { "LoadConfigFile": {} } })]
        );

        let reload_err = reload_config_with("roadbed", |_| Err(anyhow!("gone")))
            .unwrap_err()
            .to_string();
        assert!(
            reload_err.contains("roadbed LoadConfigFile"),
            "{reload_err}"
        );
    }

    #[test]
    fn scrim_kdl_tracks_scrim_mode_and_validates_cleanly() {
        use bar_anchor::config::{Config, ScrimMode};

        assert_eq!(scrim_blur_spec(0.0), None);
        assert_eq!(scrim_blur_spec(0.005), None);
        assert_eq!(
            scrim_blur_spec(0.25),
            Some(ScrimBlurSpec {
                passes: 1,
                offset: 3.0,
            })
        );
        assert_eq!(
            scrim_blur_spec(0.50),
            Some(ScrimBlurSpec {
                passes: 2,
                offset: 3.0,
            })
        );
        assert_eq!(
            scrim_blur_spec(1.0),
            Some(ScrimBlurSpec {
                passes: 3,
                offset: 5.0,
            })
        );
        assert_eq!(
            bar_anchor::roadbed::parse_version_triple("roadbed 0.2.2 (abc, niri 26.12)"),
            Some((0, 2, 2))
        );
        assert_eq!(
            bar_anchor::roadbed::parse_version_triple("0.2.1"),
            Some((0, 2, 1))
        );
        assert_eq!(bar_anchor::roadbed::parse_version_triple("unknown"), None);

        let off_cfg = Config {
            scrim: ScrimMode::Off,
            scrim_blur: Some(0.8),
            ..Config::default()
        };
        let off_kdl = compile_scrim_kdl_with(&off_cfg, true);
        assert!(off_kdl.contains("blur false"), "{off_kdl}");
        assert!(!off_kdl.contains("blur {"), "{off_kdl}");
        assert!(off_kdl.contains("xray false"), "{off_kdl}");
        assert!(off_kdl.contains("lamproom"), "{off_kdl}");
        assert!(off_kdl.contains("broker-board"), "{off_kdl}");

        let zero_blur_cfg = Config {
            scrim: ScrimMode::Strong,
            scrim_blur: Some(0.0),
            ..Config::default()
        };
        let zero_blur_kdl = compile_scrim_kdl_with(&zero_blur_cfg, true);
        assert!(zero_blur_kdl.contains("blur false"), "{zero_blur_kdl}");

        let on_cfg = Config {
            scrim: ScrimMode::Strong,
            scrim_blur: Some(0.50),
            ..Config::default()
        };
        let per_rule_kdl = compile_scrim_kdl_with(&on_cfg, true);
        assert!(per_rule_kdl.contains("blur true"), "{per_rule_kdl}");
        assert!(per_rule_kdl.contains("passes 2"), "{per_rule_kdl}");
        assert!(per_rule_kdl.contains("offset 3.00"), "{per_rule_kdl}");
        assert!(!per_rule_kdl.contains("blur {"), "{per_rule_kdl}");

        let fallback_kdl = compile_scrim_kdl_with(&on_cfg, false);
        assert!(fallback_kdl.contains("blur {"), "{fallback_kdl}");
        assert!(fallback_kdl.contains("passes 2"), "{fallback_kdl}");
        assert!(fallback_kdl.contains("offset 3.00"), "{fallback_kdl}");
        assert!(fallback_kdl.contains("blur true"), "{fallback_kdl}");
        assert!(!fallback_kdl.contains("tint "), "{fallback_kdl}");
        assert!(!fallback_kdl.contains("fade-in-ms"), "{fallback_kdl}");
        assert!(!fallback_kdl.contains("fade-out-ms"), "{fallback_kdl}");
        assert!(!per_rule_kdl.contains("tint "), "{per_rule_kdl}");
        assert!(!per_rule_kdl.contains("fade-in-ms"), "{per_rule_kdl}");
        assert!(!per_rule_kdl.contains("fade-out-ms"), "{per_rule_kdl}");

        let fade_caps = ScrimCompositorCaps {
            per_rule_blur: true,
            compositor_scrim: true,
        };
        let fade_off =
            compile_scrim_kdl_for(&off_cfg, bar_anchor::palette::ThemeId::Nord, fade_caps);
        assert!(fade_off.contains("blur false"), "{fade_off}");
        assert!(
            fade_off.contains(r#"tint "rgba(10, 12, 16, 0)""#),
            "{fade_off}"
        );
        assert!(fade_off.contains("fade-in-ms 160"), "{fade_off}");
        assert!(fade_off.contains("fade-out-ms 150"), "{fade_off}");

        let fade_dark_cfg = Config {
            scrim: ScrimMode::Strong,
            scrim_darkness: Some(0.35),
            scrim_blur: Some(0.50),
            ..Config::default()
        };
        let fade_dark = compile_scrim_kdl_for(
            &fade_dark_cfg,
            bar_anchor::palette::ThemeId::Nord,
            fade_caps,
        );
        assert!(fade_dark.contains("blur true"), "{fade_dark}");
        assert!(fade_dark.contains("passes 2"), "{fade_dark}");
        assert!(fade_dark.contains("offset 3.00"), "{fade_dark}");
        assert!(
            fade_dark.contains(r#"tint "rgba(10, 12, 16, 0.35)""#),
            "{fade_dark}"
        );
        assert!(fade_dark.contains("fade-in-ms 160"), "{fade_dark}");
        assert!(fade_dark.contains("fade-out-ms 150"), "{fade_dark}");

        let fade_light = compile_scrim_kdl_for(
            &fade_dark_cfg,
            bar_anchor::palette::ThemeId::Paper,
            fade_caps,
        );
        assert!(
            fade_light.contains(r#"tint "rgba(27, 24, 20, 0.35)""#),
            "{fade_light}"
        );

        let fade_tint_only_cfg = Config {
            scrim: ScrimMode::Strong,
            scrim_darkness: Some(0.35),
            scrim_blur: Some(0.0),
            ..Config::default()
        };
        let fade_tint_only = compile_scrim_kdl_for(
            &fade_tint_only_cfg,
            bar_anchor::palette::ThemeId::Nord,
            fade_caps,
        );
        assert!(fade_tint_only.contains("blur false"), "{fade_tint_only}");
        assert!(
            fade_tint_only.contains(r#"tint "rgba(10, 12, 16, 0.35)""#),
            "{fade_tint_only}"
        );

        let fade_blur_only_cfg = Config {
            scrim: ScrimMode::Strong,
            scrim_darkness: Some(0.0),
            scrim_blur: Some(0.50),
            ..Config::default()
        };
        let fade_blur_only = compile_scrim_kdl_for(
            &fade_blur_only_cfg,
            bar_anchor::palette::ThemeId::Nord,
            fade_caps,
        );
        assert!(fade_blur_only.contains("blur true"), "{fade_blur_only}");
        assert!(
            fade_blur_only.contains(r#"tint "rgba(10, 12, 16, 0)""#),
            "{fade_blur_only}"
        );

        let dir = std::env::temp_dir().join(format!("depot-scrim-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let main = dir.join("config.kdl");
        let regex = drawer_namespace_regex();
        std::fs::write(
            &main,
            format!(
                "{INCLUDE_DISPLAYS_LINE}\n\
                 {INCLUDE_INPUT_LINE}\n\
                 layer-rule {{\n\
                 \x20   match namespace=\"{regex}\"\n\
                 \x20   background-effect {{\n\
                 \x20       blur true\n\
                 \x20       xray false\n\
                 \x20   }}\n\
                 }}\n\
                 {INCLUDE_SCRIM_LINE}\n"
            ),
        )
        .unwrap();

        let conflicts = detect_conflicts_in(&main);
        assert!(conflicts.is_empty(), "{conflicts:?}");

        let validator = if cli_available("roadbed") {
            "roadbed"
        } else {
            "niri"
        };
        validate_candidate_dropin_with(&off_kdl, SCRIM_FILE, Some(&main), validator).unwrap();
        validate_candidate_dropin_with(&fallback_kdl, SCRIM_FILE, Some(&main), validator).unwrap();
        if validator == "roadbed" && roadbed_supports_per_rule_blur_on_disk() {
            validate_candidate_dropin_with(&per_rule_kdl, SCRIM_FILE, Some(&main), validator)
                .unwrap();
        }
        if validator == "roadbed"
            && ScrimCompositorCaps::for_session_compositor("roadbed").compositor_scrim
        {
            validate_candidate_dropin_with(&fade_off, SCRIM_FILE, Some(&main), validator).unwrap();
            validate_candidate_dropin_with(&fade_dark, SCRIM_FILE, Some(&main), validator).unwrap();
            validate_candidate_dropin_with(&fade_tint_only, SCRIM_FILE, Some(&main), validator)
                .unwrap();
            validate_candidate_dropin_with(&fade_blur_only, SCRIM_FILE, Some(&main), validator)
                .unwrap();
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn roadbed_supports_per_rule_blur_on_disk() -> bool {
        bar_anchor::roadbed::disk_version_triple().is_some_and(|v| v >= (0, 2, 2))
    }
}

//! EDID + connector display profile matching and 2D magnetic snap-grid math.

use crate::model::{DisplayProfile, OutputRule, VrrMode, clean_edid};
use bar_anchor::{OutputInfo, OutputMode};
use std::collections::{BTreeMap, BTreeSet};

pub const DEFAULT_GRID_PX: i32 = 16;
pub const DEFAULT_MAGNET_PX: i32 = 24;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct EdidKey {
    make: String,
    model: String,
    serial: String,
}

fn edid_key_from_info(info: &OutputInfo) -> Option<EdidKey> {
    let make = clean_edid(Some(info.make.as_str()))?;
    let model = clean_edid(Some(info.model.as_str()))?;
    let serial = clean_edid(info.serial.as_deref())?;
    Some(EdidKey {
        make: make.to_ascii_lowercase(),
        model: model.to_ascii_lowercase(),
        serial: serial.to_ascii_lowercase(),
    })
}

fn edid_key_from_rule(rule: &OutputRule) -> Option<EdidKey> {
    let make = clean_edid(rule.make.as_deref())?;
    let model = clean_edid(rule.model.as_deref())?;
    let serial = clean_edid(rule.serial.as_deref())?;
    Some(EdidKey {
        make: make.to_ascii_lowercase(),
        model: model.to_ascii_lowercase(),
        serial: serial.to_ascii_lowercase(),
    })
}

/// Captures all connected outputs into a named `DisplayProfile`.
pub fn profile_from_live(name: &str, outputs: &[OutputInfo]) -> DisplayProfile {
    DisplayProfile {
        name: name.to_owned(),
        outputs: outputs.iter().map(OutputRule::from_live).collect(),
    }
}

fn edid_contradicts(rule: &OutputRule, info: &OutputInfo) -> bool {
    let differs = |a: Option<&str>, b: Option<&str>| -> bool {
        matches!(
            (clean_edid(a), clean_edid(b)),
            (Some(x), Some(y)) if !x.eq_ignore_ascii_case(&y)
        )
    };
    differs(rule.make.as_deref(), Some(info.make.as_str()))
        || differs(rule.model.as_deref(), Some(info.model.as_str()))
        || differs(rule.serial.as_deref(), info.serial.as_deref())
}

/// Matches a profile's rules one-to-one against currently connected outputs.
///
/// Handles FROSTYARCH's G9 PBP KVM quirks:
/// 1. `Unknown` EDID strings (either saved or live) fall back to exact connector matching.
/// 2. Duplicate `(make, model, serial)` across two live outputs requires
///    connector disambiguation so left and right halves never swap.
/// 3. Any field known on both sides that contradicts rejects the pair.
///
/// Returns `None` if any rule cannot match or if the connected output set
/// differs in length from the rule set.
pub fn match_profile_to_live<'a>(
    profile: &'a DisplayProfile,
    live: &'a [OutputInfo],
) -> Option<Vec<(&'a OutputRule, &'a OutputInfo)>> {
    if profile.outputs.len() != live.len() || live.is_empty() {
        return None;
    }

    let mut edid_counts: BTreeMap<EdidKey, usize> = BTreeMap::new();
    for o in live {
        if let Some(k) = edid_key_from_info(o) {
            *edid_counts.entry(k).or_default() += 1;
        }
    }

    // Score every candidate (rule_idx, live_idx) pair; higher is more specific.
    let mut candidates: Vec<(u8, usize, usize)> = Vec::new();
    for (ri, rule) in profile.outputs.iter().enumerate() {
        let r_edid = edid_key_from_rule(rule);
        for (li, info) in live.iter().enumerate() {
            if edid_contradicts(rule, info) {
                continue;
            }
            let l_edid = edid_key_from_info(info);
            let conn_eq = rule.connector.as_deref() == Some(info.name.as_str());
            let edid_eq = r_edid.is_some() && r_edid == l_edid;
            let duplicated = l_edid
                .as_ref()
                .is_some_and(|k| edid_counts.get(k).copied().unwrap_or(0) > 1);

            let score = if edid_eq && !duplicated && conn_eq {
                4
            } else if edid_eq && !duplicated {
                3
            } else if edid_eq && duplicated && conn_eq {
                2
            } else if (r_edid.is_none() || l_edid.is_none()) && conn_eq {
                1
            } else {
                0
            };
            if score > 0 {
                candidates.push((score, ri, li));
            }
        }
    }

    candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

    let mut used_rules = BTreeSet::new();
    let mut used_live = BTreeSet::new();
    let mut pairs: Vec<(usize, usize)> = Vec::with_capacity(live.len());
    for (_, ri, li) in candidates {
        if used_rules.contains(&ri) || used_live.contains(&li) {
            continue;
        }
        used_rules.insert(ri);
        used_live.insert(li);
        pairs.push((ri, li));
    }

    if pairs.len() != live.len() {
        return None;
    }
    pairs.sort_by_key(|(ri, _)| *ri);
    Some(
        pairs
            .into_iter()
            .map(|(ri, li)| (&profile.outputs[ri], &live[li]))
            .collect(),
    )
}

/// Resolves a profile's rules into concrete connector-addressed `OutputRule`s
/// suitable for transient IPC or compositor config generation.
pub fn resolve_profile_for_live(
    profile: &DisplayProfile,
    live: &[OutputInfo],
) -> Option<Vec<OutputRule>> {
    let pairs = match_profile_to_live(profile, live)?;
    Some(
        pairs
            .into_iter()
            .map(|(rule, info)| {
                let mut resolved = rule.clone();
                resolved.connector = Some(info.name.clone());
                resolved
            })
            .collect(),
    )
}

/// Finds a configured profile matching `live`, preferring `preferred` when it matches.
pub fn find_matching_profile_preferring<'a>(
    profiles: &'a [DisplayProfile],
    live: &'a [OutputInfo],
    preferred: Option<&str>,
) -> Option<&'a DisplayProfile> {
    if let Some(name) = preferred
        && let Some(p) = profiles
            .iter()
            .find(|p| p.name == name && match_profile_to_live(p, live).is_some())
    {
        return Some(p);
    }
    profiles
        .iter()
        .find(|p| match_profile_to_live(p, live).is_some())
}

/// Finds the first configured profile matching the exact set of connected outputs.
pub fn find_matching_profile<'a>(
    profiles: &'a [DisplayProfile],
    live: &'a [OutputInfo],
) -> Option<&'a DisplayProfile> {
    find_matching_profile_preferring(profiles, live, None)
}

/// Returns true when every live output already matches its resolved rule
/// (preventing redundant modesets on hotplug settle).
pub fn outputs_match_rules(live: &[OutputInfo], rules: &[OutputRule]) -> bool {
    if live.len() != rules.len() {
        return false;
    }
    for rule in rules {
        let Some(conn) = rule.connector.as_deref() else {
            return false;
        };
        let Some(info) = live.iter().find(|o| o.name == conn) else {
            return false;
        };
        if info.enabled != rule.enabled {
            return false;
        }
        if !rule.enabled {
            continue;
        }
        if let Some(spec) = rule.mode.as_deref() {
            let Some((w, h, mhz)) = OutputMode::parse_spec(spec) else {
                return false;
            };
            let cur = info.modes.iter().find(|m| m.current);
            let Some(cur) = cur else {
                return false;
            };
            if cur.width != w || cur.height != h {
                return false;
            }
            if let Some(want_mhz) = mhz
                && cur.refresh_mhz.abs_diff(want_mhz) > 10
            {
                return false;
            }
        }
        if let Some(scale) = rule.scale
            && (info.scale - scale).abs() > 0.01
        {
            return false;
        }
        if let Some([x, y]) = rule.position
            && (info.x != x || info.y != y)
        {
            return false;
        }
        if info.transform != rule.transform {
            return false;
        }
        if info.vrr_supported {
            match rule.vrr {
                VrrMode::Off if info.vrr_enabled => return false,
                VrrMode::On if !info.vrr_enabled => return false,
                // Idle on-demand VRR reports `vrr_enabled = false`.
                VrrMode::OnDemand | VrrMode::Off | VrrMode::On => {}
            }
        }
    }
    true
}

/// Overlays profile-only fields that live IPC cannot report accurately
/// (`VrrMode::OnDemand` when idle, `bit_depth`, and `color_profile`).
pub fn overlay_profile_fields(
    rules: &mut [OutputRule],
    live: &[OutputInfo],
    profile: &DisplayProfile,
) {
    let Some(resolved) = resolve_profile_for_live(profile, live) else {
        return;
    };
    for rule in rules {
        if let Some(res) = resolved.iter().find(|r| r.connector == rule.connector) {
            let vrr_supported = live
                .iter()
                .find(|o| rule.connector.as_deref() == Some(o.name.as_str()))
                .is_some_and(|o| o.vrr_supported);
            if res.vrr == VrrMode::OnDemand && vrr_supported {
                rule.vrr = VrrMode::OnDemand;
            }
            if res.bit_depth.is_some() {
                rule.bit_depth = res.bit_depth;
            }
            if res.color_profile.is_some() {
                rule.color_profile = res.color_profile.clone();
            }
        }
    }
}

/// Returns true when at least one rule leaves an output enabled.
pub fn has_enabled_output(rules: &[OutputRule]) -> bool {
    rules.iter().any(|r| r.enabled)
}

/// Logical `(width, height)` for an output rule after scale and rotation.
pub fn logical_size(rule: &OutputRule) -> (i32, i32) {
    let (pw, ph) = rule
        .mode
        .as_deref()
        .and_then(OutputMode::parse_spec)
        .map_or((1920, 1080), |(w, h, _)| (w, h));
    let scale = rule
        .scale
        .filter(|s| s.is_finite() && *s > 0.0)
        .unwrap_or(1.0);
    let (sw, sh) = if rule.transform.swaps_axes() {
        (ph as f64 / scale, pw as f64 / scale)
    } else {
        (pw as f64 / scale, ph as f64 / scale)
    };
    (sw.round().max(1.0) as i32, sh.round().max(1.0) as i32)
}

/// Logical rectangle used by the 2D arrangement snap canvas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogicalRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapGuide {
    Vertical(i32),
    Horizontal(i32),
}

/// Snaps a dragged rectangle to neighbor edges (magnetically within `magnet` px)
/// or otherwise to `grid` px intervals.
pub fn snap_rect_to_neighbors(
    target: LogicalRect,
    others: &[LogicalRect],
    grid: i32,
    magnet: i32,
) -> (i32, i32, Vec<SnapGuide>) {
    let mut best_dx: Option<(i32, i32, i32)> = None; // (abs, signed_dx, guide_x)
    let mut best_dy: Option<(i32, i32, i32)> = None;

    for o in others {
        for (edge_t, edge_o) in [
            (target.x, o.x + o.w),
            (target.x + target.w, o.x),
            (target.x, o.x),
            (target.x + target.w, o.x + o.w),
        ] {
            let d = edge_o - edge_t;
            let ad = d.abs();
            if ad <= magnet && best_dx.is_none_or(|b| ad < b.0) {
                best_dx = Some((ad, d, edge_o));
            }
        }
        for (edge_t, edge_o) in [
            (target.y, o.y + o.h),
            (target.y + target.h, o.y),
            (target.y, o.y),
            (target.y + target.h, o.y + o.h),
        ] {
            let d = edge_o - edge_t;
            let ad = d.abs();
            if ad <= magnet && best_dy.is_none_or(|b| ad < b.0) {
                best_dy = Some((ad, d, edge_o));
            }
        }
    }

    let mut guides = Vec::new();
    let g = grid.max(1);
    let nx = if let Some((_, dx, gx)) = best_dx {
        guides.push(SnapGuide::Vertical(gx));
        target.x + dx
    } else {
        ((target.x as f64 / g as f64).round() as i32) * g
    };
    let ny = if let Some((_, dy, gy)) = best_dy {
        guides.push(SnapGuide::Horizontal(gy));
        target.y + dy
    } else {
        ((target.y as f64 / g as f64).round() as i32) * g
    };
    (nx, ny, guides)
}

#[cfg(test)]
mod tests {
    use super::*;
    use bar_anchor::OutputTransform;

    fn mk_info(name: &str, make: &str, model: &str, serial: Option<&str>, x: i32) -> OutputInfo {
        OutputInfo {
            name: name.into(),
            make: make.into(),
            model: model.into(),
            serial: serial.map(str::to_owned),
            physical_mm: Some([1190, 340]),
            enabled: true,
            focused: x == 0,
            x,
            y: 0,
            width: 2560,
            height: 1440,
            scale: 1.0,
            transform: OutputTransform::Normal,
            vrr_supported: false,
            vrr_enabled: false,
            modes: vec![OutputMode {
                width: 2560,
                height: 1440,
                refresh_mhz: 59951,
                preferred: true,
                current: true,
            }],
        }
    }

    #[test]
    fn matches_g9_pbp_with_unknown_edid_and_duplicate_serials() {
        // Real FROSTYARCH layout: DP-2 has EDID, DP-3 reports Unknown.
        let live_mixed = vec![
            mk_info(
                "DP-2",
                "Samsung Electric Company",
                "LC49G95T",
                Some("H4ZT301461"),
                2560,
            ),
            mk_info("DP-3", "Unknown", "Unknown", None, 0),
        ];
        let profile = profile_from_live("g9-pbp-desk", &live_mixed);
        let pairs = match_profile_to_live(&profile, &live_mixed).unwrap();
        assert_eq!(pairs[0].1.name, "DP-2");
        assert_eq!(pairs[1].1.name, "DP-3");

        // Historical duplicate-serial case: both connectors report identical EDID.
        let live_dup = vec![
            mk_info(
                "DP-3",
                "Samsung Electric Company",
                "LC49G95T",
                Some("H4ZT301461"),
                0,
            ),
            mk_info(
                "DP-2",
                "Samsung Electric Company",
                "LC49G95T",
                Some("H4ZT301461"),
                2560,
            ),
        ];
        let dup_profile = profile_from_live("g9-dup", &live_dup);
        let dup_pairs = match_profile_to_live(&dup_profile, &live_dup).unwrap();
        assert_eq!(dup_pairs[0].1.name, "DP-3");
        assert_eq!(dup_pairs[1].1.name, "DP-2");

        // Single-output laptop must not match dual-output G9 profile.
        let single = vec![mk_info("eDP-1", "AUO", "Panel", Some("999"), 0)];
        assert!(match_profile_to_live(&profile, &single).is_none());

        // Saved with EDID, later seen as Unknown on the same connector (KVM bounce).
        let live_now_unknown = vec![
            mk_info("DP-2", "Unknown", "Unknown", None, 2560),
            mk_info("DP-3", "Unknown", "Unknown", None, 0),
        ];
        let kvm_pairs = match_profile_to_live(&profile, &live_now_unknown).unwrap();
        assert_eq!(kvm_pairs[0].1.name, "DP-2");
        assert_eq!(kvm_pairs[1].1.name, "DP-3");

        // Contradicting make/model on the same connector rejects even without serial.
        let no_serial_profile = DisplayProfile {
            name: "no-serial".into(),
            outputs: vec![OutputRule {
                connector: Some("DP-2".into()),
                make: Some("Samsung".into()),
                model: Some("LC49G95T".into()),
                serial: None,
                ..Default::default()
            }],
        };
        let other_monitor = vec![mk_info("DP-2", "LG", "C3", None, 0)];
        assert!(match_profile_to_live(&no_serial_profile, &other_monitor).is_none());

        // find_matching_profile_preferring picks preferred when two profiles match.
        let p_a = profile_from_live("desk-a", &live_mixed);
        let p_b = profile_from_live("desk-b", &live_mixed);
        let profiles = vec![p_a, p_b];
        assert_eq!(
            find_matching_profile_preferring(&profiles, &live_mixed, Some("desk-b"))
                .map(|p| p.name.as_str()),
            Some("desk-b")
        );
    }

    #[test]
    fn snap_rect_clamps_to_neighbor_seam() {
        let dp3 = LogicalRect {
            x: 0,
            y: 0,
            w: 2560,
            h: 1440,
        };
        let moving = LogicalRect {
            x: 2574,
            y: 12,
            w: 2560,
            h: 1440,
        };
        let (x, y, guides) = snap_rect_to_neighbors(moving, &[dp3], 16, 24);
        assert_eq!((x, y), (2560, 0));
        assert!(guides.contains(&SnapGuide::Vertical(2560)));
        assert!(guides.contains(&SnapGuide::Horizontal(0)));
    }

    #[test]
    fn outputs_match_rules_detects_hz_and_position_drift() {
        let live = vec![mk_info(
            "DP-2",
            "Samsung",
            "LC49G95T",
            Some("H4ZT301461"),
            2560,
        )];
        let mut rules = vec![OutputRule::from_live(&live[0])];
        assert!(outputs_match_rules(&live, &rules));
        rules[0].mode = Some("2560x1440@119.998".into());
        assert!(!outputs_match_rules(&live, &rules));
        rules[0].mode = Some("2560x1440@59.951".into());
        rules[0].position = Some([0, 0]);
        assert!(!outputs_match_rules(&live, &rules));

        // Idle on-demand VRR reports vrr_enabled = false and must not trigger churn.
        let mut vrr_live = live.clone();
        vrr_live[0].vrr_supported = true;
        vrr_live[0].vrr_enabled = false;
        let mut vrr_rules = vec![OutputRule::from_live(&vrr_live[0])];
        vrr_rules[0].vrr = VrrMode::OnDemand;
        assert!(outputs_match_rules(&vrr_live, &vrr_rules));
    }
}

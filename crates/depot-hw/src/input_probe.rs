//! Read-only input device discovery via Linux sysfs so the Input tab shows real
//! hardware names and accurate device counts without polling or root access.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum InputDeviceKind {
    Keyboard,
    Mouse,
    Touchpad,
    Trackpoint,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbedInputDevice {
    pub kind: InputDeviceKind,
    pub name: String,
    pub event: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbedInputs {
    pub keyboards: Vec<ProbedInputDevice>,
    pub mice: Vec<ProbedInputDevice>,
    pub touchpads: Vec<ProbedInputDevice>,
    pub trackpoints: Vec<ProbedInputDevice>,
}

#[cfg(target_os = "linux")]
pub fn probe_inputs() -> ProbedInputs {
    let mut out = ProbedInputs::default();
    let Ok(rd) = std::fs::read_dir("/sys/class/input") else {
        return out;
    };
    let mut entries: Vec<_> = rd
        .flatten()
        .filter_map(|e| {
            let fname = e.file_name().to_string_lossy().into_owned();
            fname.starts_with("event").then_some((fname, e.path()))
        })
        .collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));

    for (ev, path) in entries {
        let dev = path.join("device");
        let name = std::fs::read_to_string(dev.join("name"))
            .map(|s| s.trim().to_owned())
            .unwrap_or_default();
        if name.is_empty() {
            continue;
        }
        let low = name.to_ascii_lowercase();
        let ev_bits = read_hex_bits(&dev.join("capabilities/ev"));
        let key_bits = read_hex_bits(&dev.join("capabilities/key"));
        let rel_bits = read_hex_bits(&dev.join("capabilities/rel"));
        let abs_bits = read_hex_bits(&dev.join("capabilities/abs"));
        let prop_bits = read_hex_bits(&dev.join("properties"));

        // Linux input event codes (linux/input-event-codes.h):
        // EV_KEY = 1, EV_REL = 2, EV_ABS = 3
        // BTN_LEFT = 0x110 (272), BTN_TOUCH = 0x14a (330), BTN_TOOL_FINGER = 0x145 (325)
        // KEY_A = 30, KEY_Q = 16, KEY_ENTER = 28
        // INPUT_PROP_POINTING_STICK = 5, REL_X = 0, REL_Y = 1, ABS_X = 0, ABS_Y = 1
        let has_ev_key = has_bit(&ev_bits, 1);
        let has_ev_rel = has_bit(&ev_bits, 2);
        let has_ev_abs = has_bit(&ev_bits, 3);
        let is_pointing_stick = has_bit(&prop_bits, 5) || low.contains("trackpoint");
        let is_touchpad = has_ev_abs
            && has_bit(&abs_bits, 0)
            && has_bit(&abs_bits, 1)
            && (has_bit(&key_bits, 325) || low.contains("touchpad") || low.contains("trackpad"));
        let is_mouse =
            has_ev_rel && has_bit(&rel_bits, 0) && has_bit(&rel_bits, 1) && has_bit(&key_bits, 272);
        let is_keyboard = has_ev_key
            && has_bit(&key_bits, 16)
            && has_bit(&key_bits, 30)
            && has_bit(&key_bits, 28);

        if is_pointing_stick {
            out.trackpoints.push(ProbedInputDevice {
                kind: InputDeviceKind::Trackpoint,
                name,
                event: ev,
            });
        } else if is_touchpad {
            out.touchpads.push(ProbedInputDevice {
                kind: InputDeviceKind::Touchpad,
                name,
                event: ev,
            });
        } else if is_mouse {
            out.mice.push(ProbedInputDevice {
                kind: InputDeviceKind::Mouse,
                name,
                event: ev,
            });
        } else if is_keyboard {
            out.keyboards.push(ProbedInputDevice {
                kind: InputDeviceKind::Keyboard,
                name,
                event: ev,
            });
        }
    }
    dedup_by_name(&mut out.keyboards);
    dedup_by_name(&mut out.mice);
    dedup_by_name(&mut out.touchpads);
    dedup_by_name(&mut out.trackpoints);
    out
}

#[cfg(not(target_os = "linux"))]
pub fn probe_inputs() -> ProbedInputs {
    ProbedInputs::default()
}

#[cfg(target_os = "linux")]
fn dedup_by_name(list: &mut Vec<ProbedInputDevice>) {
    let mut seen = std::collections::BTreeSet::new();
    list.retain(|d| seen.insert(d.name.clone()));
}

#[cfg(target_os = "linux")]
fn read_hex_bits(path: &std::path::Path) -> Vec<u64> {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    raw.split_whitespace()
        .rev()
        .map(|chunk| u64::from_str_radix(chunk, 16).unwrap_or(0))
        .collect()
}

#[cfg(target_os = "linux")]
fn has_bit(words: &[u64], bit: usize) -> bool {
    let w = bit / 64;
    let b = bit % 64;
    words.get(w).is_some_and(|word| (word & (1u64 << b)) != 0)
}

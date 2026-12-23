//! `lamproom bar`: Waybar / Gantry JSON stream for the standalone theme lamp.

use anyhow::Result;
use bar_anchor::palette::{self, ThemeId};
use serde::Serialize;
use std::io::Write;
use std::time::{Duration, SystemTime};

const ICON: &str = "\u{25d0}";

#[derive(Debug, Serialize)]
struct LampJson {
    text: &'static str,
    alt: &'static str,
    class: &'static str,
    tooltip: String,
}

fn lamp_line(id: ThemeId) -> String {
    let mode = if id.is_light() { "light" } else { "dark" };
    let doc = LampJson {
        text: ICON,
        alt: mode,
        class: mode,
        tooltip: format!(
            "Theme: {} ({mode})\nClick: choose · Right: next · Middle: dark/light",
            id.label()
        ),
    };
    serde_json::to_string(&doc).expect("lamp json serializes")
}

fn file_stamp(path: Option<&std::path::Path>) -> (Option<SystemTime>, Option<u64>) {
    let Some(p) = path else {
        return (None, None);
    };
    match std::fs::metadata(p) {
        Ok(m) => (m.modified().ok(), Some(m.len())),
        Err(_) => (None, None),
    }
}

pub fn run(args: &[String]) -> Result<i32> {
    if args.iter().any(|a| matches!(a.as_str(), "-h" | "--help")) {
        println!("usage: lamproom bar");
        return Ok(0);
    }
    let path = palette::theme_json_path();
    let mut out = std::io::stdout().lock();
    let mut last_stamp = None;
    let mut last_line = String::new();

    loop {
        let stamp = file_stamp(path.as_deref());
        if last_stamp != Some(stamp) {
            last_stamp = Some(stamp);
            let line = lamp_line(palette::active_theme());
            if line != last_line {
                if let Err(e) = writeln!(out, "{line}").and_then(|()| out.flush()) {
                    if e.kind() == std::io::ErrorKind::BrokenPipe {
                        return Ok(0);
                    }
                    return Err(e.into());
                }
                last_line = line;
            }
        }
        std::thread::sleep(Duration::from_millis(300));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emits_dark_and_light_quiet_classes() {
        let dark: serde_json::Value = serde_json::from_str(&lamp_line(ThemeId::Nord)).unwrap();
        assert_eq!(dark["class"], "dark");
        assert_eq!(dark["alt"], "dark");
        assert!(dark["tooltip"].as_str().unwrap().contains("Nord"));

        let light: serde_json::Value = serde_json::from_str(&lamp_line(ThemeId::Latte)).unwrap();
        assert_eq!(light["class"], "light");
        assert_eq!(light["alt"], "light");
        assert!(light["tooltip"].as_str().unwrap().contains("Latte"));
    }
}

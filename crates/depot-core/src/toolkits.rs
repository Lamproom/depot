//! Carries the active suite theme to toolkits that do not read `theme.json`:
//! Qt6 and KDE Frameworks apps (`kdeglobals`, a color scheme file, `qt6ct`),
//! GTK3 and GTK4 (`settings.ini`), and the desktop's `gsettings`.

use crate::portal::PortalConfig;
use crate::proc;
use crate::session::{DEFAULT_CURSOR_THEME, write_atomic};
use bar_anchor::palette::{self, Palette, Rgb, ThemeId};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The scheme's id: KDE Frameworks finds `color-schemes/<id>.colors` by it.
const SCHEME: &str = "Lamproom";
const DEFAULT_FONT: &str = "PragmataPro 11";
const DEFAULT_MONO_FONT: &str = "PragmataPro Mono 11";

type Entries = Vec<(String, String)>;
type Sections = Vec<(String, Entries)>;

/// Where each toolkit keeps its files.
#[derive(Debug, Clone)]
pub struct Dirs {
    pub config: PathBuf,
    pub data: PathBuf,
}

impl Dirs {
    fn from_env() -> Option<Self> {
        let base = |var: &str, rel: &str| {
            std::env::var_os(var)
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(rel)))
        };
        Some(Self {
            config: base("XDG_CONFIG_HOME", ".config")?,
            data: base("XDG_DATA_HOME", ".local/share")?,
        })
    }
}

/// What the toolkits should show for one suite theme.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Look {
    theme: ThemeId,
    gtk_theme: String,
    font: String,
    mono_font: String,
    cursor: String,
}

impl Look {
    fn new(theme: ThemeId, cfg: &PortalConfig) -> Self {
        let set = |v: &Option<String>, default: &str| {
            v.as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(default)
                .to_owned()
        };
        Self {
            theme,
            gtk_theme: if theme.is_light() {
                set(&cfg.gtk_theme_light, "Adwaita")
            } else {
                set(&cfg.gtk_theme_dark, "Nordic")
            },
            font: set(&cfg.font_name, DEFAULT_FONT),
            mono_font: set(&cfg.monospace_font_name, DEFAULT_MONO_FONT),
            cursor: std::env::var("XCURSOR_THEME")
                .ok()
                .filter(|c| !c.is_empty())
                .unwrap_or_else(|| DEFAULT_CURSOR_THEME.to_owned()),
        }
    }

    fn color_scheme(&self) -> &'static str {
        if self.theme.is_light() {
            "prefer-light"
        } else {
            "prefer-dark"
        }
    }

    fn icons(&self) -> &'static str {
        if self.theme.is_light() {
            "breeze"
        } else {
            "breeze-dark"
        }
    }
}

/// Applies the active suite theme to every toolkit and says how it went.
/// `cursor` is the session's cursor theme, for a caller whose own environment
/// does not have it yet.
pub fn sync_active(cursor: Option<&str>) -> String {
    if !cfg!(target_os = "linux") {
        return "skipped (Linux only)".into();
    }
    // Drawer tests point the suite's state elsewhere; the desktop stays as is.
    if std::env::var_os("BAR_ANCHOR_STATE_DIR").is_some() {
        return "skipped (BAR_ANCHOR_STATE_DIR is set)".into();
    }
    let Some(dirs) = Dirs::from_env() else {
        return "error (HOME is not set)".into();
    };
    // The theme is read inside the lock, so when switches overlap, also from
    // several processes, the last one wins. Without a lock file, go on anyway.
    let _held = sync_lock();
    let mut look = Look::new(palette::active_theme(), &PortalConfig::load());
    if let Some(cursor) = cursor.filter(|c| !c.is_empty()) {
        look.cursor = cursor.to_owned();
    }
    let qt6ct = dirs.config.join("qt6ct").is_dir() || proc::find_in_path("qt6ct").is_some();
    let errors = write_files(&dirs, &look, qt6ct);
    apply_gsettings(&look);
    if errors.is_empty() {
        format!("updated ({}, {})", look.color_scheme(), look.gtk_theme)
    } else {
        format!("error ({})", errors.join("; "))
    }
}

/// Waits for any other sync to finish. Dropping the file lets the next one in.
fn sync_lock() -> Option<std::fs::File> {
    let path = crate::session::state_dir()?.join("toolkits.lock");
    std::fs::create_dir_all(path.parent()?).ok()?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
        .ok()?;
    file.lock().ok()?;
    Some(file)
}

/// Writes every file that differs, and returns what failed. One toolkit's
/// failure never keeps the others from being written.
fn write_files(dirs: &Dirs, look: &Look, qt6ct: bool) -> Vec<String> {
    let pal = Palette::for_theme(look.theme);
    let scheme_file = dirs.data.join(format!("color-schemes/{SCHEME}.colors"));
    // Color files go before the settings that name them.
    let mut files = vec![
        (scheme_file, color_scheme_sections(&pal)),
        (dirs.config.join("kdeglobals"), kdeglobals(&pal, look)),
    ];
    for dir in ["gtk-3.0", "gtk-4.0"] {
        files.push((dirs.config.join(dir).join("settings.ini"), gtk(look)));
    }
    if qt6ct {
        let dir = dirs.config.join("qt6ct");
        let colors = dir.join("colors/lamproom.conf");
        let conf = qt6ct_conf(&colors, look);
        files.push((colors, qt6ct_colors(&pal)));
        files.push((dir.join("qt6ct.conf"), conf));
    }
    files
        .iter()
        .filter_map(|(path, sections)| {
            update_ini(path, sections)
                .err()
                .map(|e| format!("{}: {e:#}", path.display()))
        })
        .collect()
}

fn apply_gsettings(look: &Look) {
    if proc::find_in_path("gsettings").is_none() {
        return;
    }
    for (key, val) in [
        ("color-scheme", look.color_scheme()),
        ("gtk-theme", look.gtk_theme.as_str()),
        ("cursor-theme", look.cursor.as_str()),
    ] {
        let _ = Command::new("gsettings")
            .args(["set", "org.gnome.desktop.interface", key, val])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

/// Merges `sections` into the file at `path`. A file that cannot be read as
/// text is left alone, so its other settings are never lost.
fn update_ini(path: &Path, sections: &[(String, Entries)]) -> anyhow::Result<()> {
    let old = match std::fs::read_to_string(path) {
        Ok(s) => Some(s),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    let new = merge_ini(old.as_deref().unwrap_or(""), sections);
    if old.as_deref() == Some(new.as_str()) {
        return Ok(());
    }
    write_atomic(path, new.as_bytes())
}

/// Sets each key in its section and keeps every other line as it was,
/// comments and order included.
fn merge_ini(existing: &str, sections: &[(String, Entries)]) -> String {
    let mut lines: Vec<String> = existing.lines().map(str::to_owned).collect();
    for (section, entries) in sections {
        let header = format!("[{section}]");
        let mut missing: Vec<&(String, String)> = entries.iter().collect();
        let mut inside = false;
        // Where a new key goes: after the section's last line with text.
        let mut end = None;
        for (i, line) in lines.iter_mut().enumerate() {
            let text = line.trim();
            if text.starts_with('[') {
                inside = text == header;
            }
            if !inside || text.is_empty() {
                continue;
            }
            end = Some(i + 1);
            if let Some((key, _)) = text.split_once('=')
                && let Some((k, v)) = entries.iter().find(|(k, _)| k == key.trim_end())
            {
                missing.retain(|(m, _)| m != k);
                *line = format!("{k}={v}");
            }
        }
        let at = end.unwrap_or_else(|| {
            if lines.last().is_some_and(|l| !l.trim().is_empty()) {
                lines.push(String::new());
            }
            lines.push(header);
            lines.len()
        });
        lines.splice(at..at, missing.iter().map(|(k, v)| format!("{k}={v}")));
    }
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

fn section(name: &str, entries: &[(&str, String)]) -> (String, Entries) {
    (
        name.to_owned(),
        entries
            .iter()
            .map(|(k, v)| ((*k).to_owned(), v.clone()))
            .collect(),
    )
}

/// The background of lists, pages and text fields.
fn view(p: &Palette) -> Rgb {
    if p.id.is_light() { p.menu } else { p.well }
}

fn kde_rgb(c: Rgb) -> String {
    format!("{},{},{}", c.0, c.1, c.2)
}

fn kde_colors(p: &Palette) -> Sections {
    let set = |name: &str, bg: Rgb, alt: Rgb| {
        section(
            &format!("Colors:{name}"),
            &[
                ("BackgroundNormal", kde_rgb(bg)),
                ("BackgroundAlternate", kde_rgb(alt)),
                ("DecorationFocus", kde_rgb(p.accent)),
                ("DecorationHover", kde_rgb(p.accent)),
                ("ForegroundNormal", kde_rgb(p.fg)),
                ("ForegroundInactive", kde_rgb(p.dim)),
                ("ForegroundActive", kde_rgb(p.accent)),
                ("ForegroundLink", kde_rgb(p.accent)),
                ("ForegroundVisited", kde_rgb(p.violet)),
                ("ForegroundPositive", kde_rgb(p.go)),
                ("ForegroundNeutral", kde_rgb(p.caution)),
                ("ForegroundNegative", kde_rgb(p.stop)),
            ],
        )
    };
    let mut out = vec![
        set("Window", p.panel, p.rail),
        set("View", view(p), p.tile),
        set("Button", p.tile, p.tile_hover),
        set("Tooltip", p.menu, p.tile),
        set("Header", p.rail, p.panel),
        set("Complementary", p.rail, p.panel),
        set("Selection", p.accent, p.accent),
    ];
    // The palette's colors are made for its backgrounds; on the accent only
    // its ink is readable.
    if let Some((_, selection)) = out.last_mut() {
        for (key, value) in selection {
            if key.starts_with("Foreground") {
                *value = kde_rgb(p.ink);
            }
        }
    }
    out.push(section(
        "WM",
        &[
            ("activeBackground", kde_rgb(p.rail)),
            ("activeForeground", kde_rgb(p.bright)),
            ("activeBlend", kde_rgb(p.bright)),
            ("inactiveBackground", kde_rgb(p.panel)),
            ("inactiveForeground", kde_rgb(p.dim)),
            ("inactiveBlend", kde_rgb(p.dim)),
        ],
    ));
    out
}

fn color_scheme_sections(p: &Palette) -> Sections {
    let mut out = vec![section(
        "General",
        &[
            ("Name", SCHEME.to_owned()),
            ("ColorScheme", SCHEME.to_owned()),
        ],
    )];
    out.extend(kde_colors(p));
    out
}

/// Outside Plasma, KDE Frameworks replaces the colors in `kdeglobals` with
/// Breeze unless `[UiSettings] ColorScheme` names a scheme file, so both the
/// colors and the name are written.
fn kdeglobals(p: &Palette, look: &Look) -> Sections {
    let font = qt_font(&look.font);
    let mut out = vec![
        section(
            "General",
            &[
                ("ColorScheme", SCHEME.to_owned()),
                ("Name", SCHEME.to_owned()),
                ("font", font.clone()),
                ("menuFont", font.clone()),
                ("toolBarFont", font.clone()),
                ("smallestReadableFont", font.clone()),
                ("fixed", qt_font(&look.mono_font)),
            ],
        ),
        section("UiSettings", &[("ColorScheme", SCHEME.to_owned())]),
        section("Icons", &[("Theme", look.icons().to_owned())]),
    ];
    out.extend(kde_colors(p));
    if let Some((_, wm)) = out.last_mut() {
        wm.push(("activeFont".into(), font));
    }
    out
}

/// A Pango font name (`PragmataPro 11`) as the string `QFont` stores.
fn qt_font(pango: &str) -> String {
    let (family, size) = match pango.trim().rsplit_once(' ') {
        Some((family, size)) if size.parse::<f64>().is_ok_and(|n| n > 0.0) => (family.trim(), size),
        _ => (pango.trim(), "11"),
    };
    format!("{family},{size},-1,5,400,0,0,0,0,0,0,0,0,0,0,1")
}

fn gtk(look: &Look) -> Sections {
    vec![section(
        "Settings",
        &[
            ("gtk-theme-name", look.gtk_theme.clone()),
            (
                "gtk-application-prefer-dark-theme",
                (!look.theme.is_light()).to_string(),
            ),
            ("gtk-cursor-theme-name", look.cursor.clone()),
            ("gtk-font-name", look.font.clone()),
        ],
    )]
}

fn qt6ct_conf(colors: &Path, look: &Look) -> Sections {
    vec![
        section(
            "Appearance",
            &[
                ("color_scheme_path", colors.display().to_string()),
                ("custom_palette", "true".into()),
                ("icon_theme", look.icons().to_owned()),
            ],
        ),
        // Quoted, or QSettings reads the commas as a list.
        section(
            "Fonts",
            &[
                ("general", format!("\"{}\"", qt_font(&look.font))),
                ("fixed", format!("\"{}\"", qt_font(&look.mono_font))),
            ],
        ),
    ]
}

/// One color per `QPalette::ColorRole`, in the enum's order.
fn qt6ct_colors(p: &Palette) -> Sections {
    let row = |text: Rgb, highlight: Rgb, highlighted: Rgb| {
        let roles = [
            text,         // WindowText
            p.tile,       // Button
            p.tile_hover, // Light
            p.tile,       // Midlight
            p.well,       // Dark
            p.track,      // Mid
            text,         // Text
            p.bright,     // BrightText
            text,         // ButtonText
            view(p),      // Base
            p.panel,      // Window
            p.border,     // Shadow
            highlight,    // Highlight
            highlighted,  // HighlightedText
            p.accent,     // Link
            p.violet,     // LinkVisited
            p.tile,       // AlternateBase
            p.panel,      // NoRole
            p.menu,       // ToolTipBase
            p.fg,         // ToolTipText
            p.idle,       // PlaceholderText
            p.accent,     // Accent
        ];
        roles
            .iter()
            .map(|c| format!("#ff{:02x}{:02x}{:02x}", c.0, c.1, c.2))
            .collect::<Vec<_>>()
            .join(", ")
    };
    vec![section(
        "ColorScheme",
        &[
            ("active_colors", row(p.fg, p.accent, p.ink)),
            ("inactive_colors", row(p.fg, p.accent, p.ink)),
            ("disabled_colors", row(p.idle, p.track, p.dim)),
        ],
    )]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn get<'a>(sections: &'a Sections, name: &str, key: &str) -> &'a str {
        sections
            .iter()
            .find(|(n, _)| n == name)
            .and_then(|(_, e)| e.iter().find(|(k, _)| k == key))
            .map(|(_, v)| v.as_str())
            .unwrap_or_else(|| panic!("no [{name}] {key}"))
    }

    fn luminance(c: Rgb) -> f64 {
        let ch = |v: u8| {
            let v = f64::from(v) / 255.0;
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * ch(c.0) + 0.7152 * ch(c.1) + 0.0722 * ch(c.2)
    }

    #[test]
    fn every_theme_stays_readable_in_kde_apps() {
        let rgb = |s: &str| {
            let v: Vec<u8> = s.split(',').map(|n| n.parse().unwrap()).collect();
            (v[0], v[1], v[2])
        };
        for id in ThemeId::ALL {
            let look = Look::new(id, &PortalConfig::default());
            let kde = kdeglobals(&Palette::for_theme(id), &look);
            for set in ["Window", "View", "Button", "Selection", "Tooltip"] {
                let name = format!("Colors:{set}");
                let bg = luminance(rgb(get(&kde, &name, "BackgroundNormal")));
                let fg = luminance(rgb(get(&kde, &name, "ForegroundNormal")));
                let ratio = (bg.max(fg) + 0.05) / (bg.min(fg) + 0.05);
                assert!(ratio >= 4.5, "{} {name}: {ratio:.2}", id.as_str());
                if set != "Selection" {
                    assert_eq!(bg > fg, id.is_light(), "{} {name}", id.as_str());
                }
            }
        }
    }

    #[test]
    fn switching_themes_keeps_every_other_setting() {
        let root = std::env::temp_dir().join(format!("depot-toolkits-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dirs = Dirs {
            config: root.join("config"),
            data: root.join("data"),
        };
        std::fs::create_dir_all(dirs.config.join("gtk-3.0")).unwrap();
        let kde = dirs.config.join("kdeglobals");
        let gtk3 = dirs.config.join("gtk-3.0/settings.ini");
        std::fs::write(
            &kde,
            "# mine\n[General]\nBrowserApplication=chrome.desktop\nfont=Noto Sans,10\n\n\
             [KFileDialog Settings]\nShow hidden files=true\nfont=kept",
        )
        .unwrap();
        std::fs::write(
            &gtk3,
            "[Settings]\ngtk-theme-name = Nordic\ngtk-icon-theme-name=Adwaita\n",
        )
        .unwrap();

        let cfg = PortalConfig::default();
        assert!(write_files(&dirs, &Look::new(ThemeId::Nord, &cfg), false).is_empty());
        assert!(!dirs.config.join("qt6ct").exists());
        let nord = std::fs::read_to_string(&kde).unwrap();
        assert!(nord.starts_with(
            "# mine\n[General]\nBrowserApplication=chrome.desktop\nfont=PragmataPro,11,"
        ));
        assert!(nord.contains("[KFileDialog Settings]\nShow hidden files=true\nfont=kept\n"));
        assert!(nord.contains("[UiSettings]\nColorScheme=Lamproom\n"));

        assert!(write_files(&dirs, &Look::new(ThemeId::Paper, &cfg), true).is_empty());
        let gtk = std::fs::read_to_string(&gtk3).unwrap();
        assert!(gtk.contains("gtk-theme-name=Adwaita\ngtk-icon-theme-name=Adwaita\n"));
        assert!(gtk.contains("gtk-application-prefer-dark-theme=false\n"));
        assert!(dirs.config.join("qt6ct/colors/lamproom.conf").exists());

        // Going back leaves exactly what was there: nothing piles up.
        assert!(write_files(&dirs, &Look::new(ThemeId::Nord, &cfg), false).is_empty());
        assert_eq!(std::fs::read_to_string(&kde).unwrap(), nord);
        let _ = std::fs::remove_dir_all(&root);
    }
}

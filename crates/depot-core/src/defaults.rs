//! Declarative XDG default-app management (`mimeapps.list`, `xdg-terminals.list`,
//! `.desktop` catalog, 3-way merge, pruning, and auditing).

use crate::session;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

pub const DEFAULTS_STATE_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CategoryDef {
    pub slug: &'static str,
    pub label: &'static str,
    pub mimes: &'static [&'static str],
    pub is_terminal: bool,
}

pub const CATEGORIES: &[CategoryDef] = &[
    CategoryDef {
        slug: "browser",
        label: "Browser",
        mimes: &[
            "x-scheme-handler/https",
            "x-scheme-handler/http",
            "text/html",
            "application/xhtml+xml",
            "x-scheme-handler/about",
            "x-scheme-handler/unknown",
        ],
        is_terminal: false,
    },
    CategoryDef {
        slug: "files",
        label: "File Manager",
        mimes: &["inode/directory"],
        is_terminal: false,
    },
    CategoryDef {
        slug: "terminal",
        label: "Terminal",
        mimes: &["x-scheme-handler/terminal"],
        is_terminal: true,
    },
    CategoryDef {
        slug: "editor",
        label: "Text & Code",
        mimes: &[
            "text/plain",
            "text/markdown",
            "application/json",
            "application/javascript",
            "text/javascript",
            "application/xml",
            "text/xml",
            "application/toml",
            "text/x-toml",
            "application/x-yaml",
            "text/x-yaml",
            "application/x-shellscript",
            "text/x-shellscript",
            "text/x-python",
            "text/x-rust",
            "text/x-go",
            "text/x-c",
            "text/x-c++",
            "text/x-csrc",
            "text/x-chdr",
            "text/x-c++src",
            "text/x-c++hdr",
            "text/x-makefile",
            "text/css",
            "text/csv",
            "text/x-diff",
            "text/x-patch",
            "text/x-log",
            "inode/x-empty",
        ],
        is_terminal: false,
    },
    CategoryDef {
        slug: "image",
        label: "Images",
        mimes: &[
            "image/png",
            "image/jpeg",
            "image/gif",
            "image/webp",
            "image/tiff",
            "image/avif",
            "image/heif",
            "image/svg+xml",
        ],
        is_terminal: false,
    },
    CategoryDef {
        slug: "pdf",
        label: "PDF & Docs",
        mimes: &["application/pdf"],
        is_terminal: false,
    },
    CategoryDef {
        slug: "audio",
        label: "Audio",
        mimes: &[
            "audio/mpeg",
            "audio/flac",
            "audio/ogg",
            "audio/wav",
            "audio/x-wav",
            "audio/mp4",
            "audio/aac",
            "audio/opus",
            "audio/webm",
        ],
        is_terminal: false,
    },
    CategoryDef {
        slug: "video",
        label: "Video",
        mimes: &[
            "video/mp4",
            "video/x-matroska",
            "video/webm",
            "video/quicktime",
            "video/x-msvideo",
            "video/mpeg",
            "video/ogg",
        ],
        is_terminal: false,
    },
    CategoryDef {
        slug: "archive",
        label: "Archives",
        mimes: &[
            "application/zip",
            "application/x-tar",
            "application/gzip",
            "application/x-compressed-tar",
            "application/x-xz-compressed-tar",
            "application/x-bzip2-compressed-tar",
            "application/x-7z-compressed",
            "application/vnd.rar",
            "application/zstd",
            "application/x-zstd-compressed-tar",
        ],
        is_terminal: false,
    },
    CategoryDef {
        slug: "mail",
        label: "Mail",
        mimes: &["x-scheme-handler/mailto"],
        is_terminal: false,
    },
];

pub fn find_category(slug: &str) -> Option<&'static CategoryDef> {
    let norm = slug.trim().to_ascii_lowercase();
    CATEGORIES.iter().find(|c| c.slug == norm)
}

#[derive(Debug, Clone)]
pub struct DefaultsEnv {
    pub config_home: PathBuf,
    pub state_home: PathBuf,
    pub data_dirs: Vec<PathBuf>,
    pub config_dirs: Vec<PathBuf>,
    pub desktops: Vec<String>,
    pub defaults_config_override: Option<PathBuf>,
    pub chrome_config_dir: PathBuf,
}

fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn split_xdg_list(raw: &str) -> Vec<PathBuf> {
    let sep = if cfg!(windows) { ';' } else { ':' };
    let mut out = Vec::new();
    for part in raw.split(sep) {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        let pb = PathBuf::from(p);
        if !out.contains(&pb) {
            out.push(pb);
        }
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MimeTier {
    ConfigDesktop,
    ConfigUser,
    ConfigSystem,
    DataDesktop,
    DataUser,
    DataSystem,
}

impl MimeTier {
    pub fn is_desktop_specific(self) -> bool {
        matches!(self, MimeTier::ConfigDesktop | MimeTier::DataDesktop)
    }

    pub fn is_user_config(self) -> bool {
        matches!(self, MimeTier::ConfigDesktop | MimeTier::ConfigUser)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MimeFileEntry {
    pub tier: MimeTier,
    pub is_desktop_specific: bool,
    pub path: PathBuf,
}

/// Directory-level grouping used by XDG MIME Apps Spec v1.0.1 resolution so
/// removals in a lower-priority directory never leak upward to hide handlers
/// in a higher-priority `mimeinfo.cache`.
#[derive(Debug, Clone)]
struct PrecedenceLevel {
    files: Vec<MimeFileEntry>,
    cache_path: Option<PathBuf>,
    apps_dir: Option<PathBuf>,
}

impl DefaultsEnv {
    pub fn from_process() -> Self {
        let home = home_dir();
        let config_home = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"));
        let state_home = std::env::var_os("XDG_STATE_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local/state"));
        let data_home = std::env::var_os("XDG_DATA_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local/share"));

        let mut data_dirs = vec![data_home];
        let sys_data = std::env::var("XDG_DATA_DIRS")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| "/usr/local/share:/usr/share".to_owned());
        for d in split_xdg_list(&sys_data) {
            if !data_dirs.contains(&d) {
                data_dirs.push(d);
            }
        }

        let sys_cfg = std::env::var("XDG_CONFIG_DIRS")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| "/etc/xdg".to_owned());
        let config_dirs = split_xdg_list(&sys_cfg);

        let desktops = std::env::var("XDG_CURRENT_DESKTOP")
            .unwrap_or_default()
            .split(':')
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect();

        let defaults_config_override = std::env::var_os("LAMPROOM_DEFAULTS_CONFIG")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);

        let chrome_config_dir = config_home.join("google-chrome");

        Self {
            config_home,
            state_home,
            data_dirs,
            config_dirs,
            desktops,
            defaults_config_override,
            chrome_config_dir,
        }
    }

    pub fn defaults_toml_path(&self) -> PathBuf {
        self.defaults_config_override
            .clone()
            .unwrap_or_else(|| self.config_home.join("lamproom").join("defaults.toml"))
    }

    pub fn defaults_state_path(&self) -> PathBuf {
        self.state_home
            .join("lamproom")
            .join("defaults-applied.json")
    }

    pub fn mimeapps_path(&self) -> PathBuf {
        self.config_home.join("mimeapps.list")
    }

    pub fn xdg_terminals_path(&self) -> PathBuf {
        self.config_home.join("xdg-terminals.list")
    }

    pub fn desktop_mimeapps_paths(&self) -> Vec<PathBuf> {
        self.desktops
            .iter()
            .map(|d| self.config_home.join(format!("{d}-mimeapps.list")))
            .collect()
    }

    pub fn desktop_terminals_paths(&self) -> Vec<PathBuf> {
        self.desktops
            .iter()
            .map(|d| self.config_home.join(format!("{d}-xdg-terminals.list")))
            .collect()
    }

    fn precedence_levels(&self) -> Vec<PrecedenceLevel> {
        let mut seen = HashSet::new();
        let mut levels = Vec::new();

        // 1. $XDG_CONFIG_HOME
        let mut ch_files = Vec::new();
        for d in &self.desktops {
            let p = self.config_home.join(format!("{d}-mimeapps.list"));
            if seen.insert(p.clone()) {
                ch_files.push(MimeFileEntry {
                    tier: MimeTier::ConfigDesktop,
                    is_desktop_specific: true,
                    path: p,
                });
            }
        }
        let um = self.config_home.join("mimeapps.list");
        if seen.insert(um.clone()) {
            ch_files.push(MimeFileEntry {
                tier: MimeTier::ConfigUser,
                is_desktop_specific: false,
                path: um,
            });
        }
        if !ch_files.is_empty() {
            levels.push(PrecedenceLevel {
                files: ch_files,
                cache_path: None,
                apps_dir: None,
            });
        }

        // 2. $XDG_CONFIG_DIRS
        for dir in &self.config_dirs {
            let mut files = Vec::new();
            for d in &self.desktops {
                let p = dir.join(format!("{d}-mimeapps.list"));
                if seen.insert(p.clone()) {
                    files.push(MimeFileEntry {
                        tier: MimeTier::ConfigSystem,
                        is_desktop_specific: true,
                        path: p,
                    });
                }
            }
            let p = dir.join("mimeapps.list");
            if seen.insert(p.clone()) {
                files.push(MimeFileEntry {
                    tier: MimeTier::ConfigSystem,
                    is_desktop_specific: false,
                    path: p,
                });
            }
            if !files.is_empty() {
                levels.push(PrecedenceLevel {
                    files,
                    cache_path: None,
                    apps_dir: None,
                });
            }
        }

        // 3. $XDG_DATA_HOME/applications and each $XDG_DATA_DIRS/applications
        for (idx, dir) in self.data_dirs.iter().enumerate() {
            let apps = dir.join("applications");
            let mut files = Vec::new();
            for d in &self.desktops {
                let p = apps.join(format!("{d}-mimeapps.list"));
                if seen.insert(p.clone()) {
                    files.push(MimeFileEntry {
                        tier: if idx == 0 {
                            MimeTier::DataDesktop
                        } else {
                            MimeTier::DataSystem
                        },
                        is_desktop_specific: true,
                        path: p,
                    });
                }
            }
            let p = apps.join("mimeapps.list");
            if seen.insert(p.clone()) {
                files.push(MimeFileEntry {
                    tier: if idx == 0 {
                        MimeTier::DataUser
                    } else {
                        MimeTier::DataSystem
                    },
                    is_desktop_specific: false,
                    path: p,
                });
            }
            levels.push(PrecedenceLevel {
                files,
                cache_path: Some(apps.join("mimeinfo.cache")),
                apps_dir: Some(apps),
            });
        }

        levels
    }

    /// Full XDG MIME Apps Spec v1.0.1 lookup order.
    pub fn mimeapps_precedence_paths(&self) -> Vec<MimeFileEntry> {
        self.precedence_levels()
            .into_iter()
            .flat_map(|lvl| lvl.files)
            .collect()
    }

    pub fn mimeinfo_cache_paths(&self) -> Vec<PathBuf> {
        self.data_dirs
            .iter()
            .map(|d| d.join("applications").join("mimeinfo.cache"))
            .collect()
    }

    /// Precedence paths for `xdg-terminal-exec`: config dirs first, then
    /// `<data_dir>/xdg-terminal-exec/` per upstream spec.
    pub fn terminal_list_precedence_paths(&self) -> Vec<(MimeTier, PathBuf)> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        let mut push = |tier: MimeTier, path: PathBuf| {
            if seen.insert(path.clone()) {
                out.push((tier, path));
            }
        };
        for d in &self.desktops {
            push(
                MimeTier::ConfigDesktop,
                self.config_home.join(format!("{d}-xdg-terminals.list")),
            );
        }
        push(
            MimeTier::ConfigUser,
            self.config_home.join("xdg-terminals.list"),
        );
        for dir in &self.config_dirs {
            for d in &self.desktops {
                push(
                    MimeTier::ConfigSystem,
                    dir.join(format!("{d}-xdg-terminals.list")),
                );
            }
            push(MimeTier::ConfigSystem, dir.join("xdg-terminals.list"));
        }
        for (idx, dir) in self.data_dirs.iter().enumerate() {
            let term_dir = dir.join("xdg-terminal-exec");
            for d in &self.desktops {
                push(
                    if idx == 0 {
                        MimeTier::DataDesktop
                    } else {
                        MimeTier::DataSystem
                    },
                    term_dir.join(format!("{d}-xdg-terminals.list")),
                );
            }
            push(
                if idx == 0 {
                    MimeTier::DataUser
                } else {
                    MimeTier::DataSystem
                },
                term_dir.join("xdg-terminals.list"),
            );
        }
        out
    }
}

/// Validates and normalizes a desktop ID to `<id>.desktop`.
/// Allows internal ASCII spaces (e.g. `Foo Bar.desktop`) while rejecting path
/// traversal, separators, tabs/newlines/control chars, `;`, `=`, empty stems,
/// and leading dots.
pub fn canonical_desktop_file(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 200 {
        return None;
    }
    if trimmed.contains("..")
        || trimmed
            .bytes()
            .any(|b| b.is_ascii_control() || matches!(b, b'/' | b'\\' | b';' | b'='))
    {
        return None;
    }
    let stem = trimmed.strip_suffix(".desktop").unwrap_or(trimmed);
    if stem.is_empty() || stem.starts_with('.') {
        return None;
    }
    Some(format!("{stem}.desktop"))
}

pub fn desktop_stem(raw: &str) -> String {
    let trimmed = raw.trim();
    trimmed
        .strip_suffix(".desktop")
        .unwrap_or(trimmed)
        .to_owned()
}

pub fn is_valid_mime(mime: &str) -> bool {
    if mime.is_empty() || mime.len() > 128 {
        return false;
    }
    let Some((left, right)) = mime.split_once('/') else {
        return false;
    };
    if left.is_empty() || right.is_empty() || right.contains('/') {
        return false;
    }
    let ok = |s: &str| {
        s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'+' | b'-' | b'_'))
    };
    ok(left) && ok(right)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopEntry {
    pub id: String,
    pub desktop_file: String,
    pub name: String,
    pub generic_name: String,
    pub comment: String,
    pub icon: String,
    pub exec: String,
    pub try_exec: String,
    pub mime_types: Vec<String>,
    pub categories: Vec<String>,
    pub no_display: bool,
    pub hidden: bool,
    pub only_show_in: Vec<String>,
    pub not_show_in: Vec<String>,
    pub terminal: bool,
    #[serde(skip_serializing)]
    pub path: PathBuf,
}

impl DesktopEntry {
    pub fn display_name(&self) -> &str {
        if self.name.is_empty() {
            &self.id
        } else {
            &self.name
        }
    }

    pub fn shown_in_desktop(&self, desktops: &[String]) -> bool {
        let matches = |list: &[String]| {
            list.iter()
                .any(|item| desktops.iter().any(|d| item.eq_ignore_ascii_case(d)))
        };
        if !self.only_show_in.is_empty() && !matches(&self.only_show_in) {
            return false;
        }
        if !self.not_show_in.is_empty() && matches(&self.not_show_in) {
            return false;
        }
        true
    }
}

#[derive(Debug, Clone, Default)]
pub struct DesktopCatalog {
    entries: BTreeMap<String, DesktopEntry>,
    masked: HashSet<String>,
}

impl DesktopCatalog {
    pub fn load(env: &DefaultsEnv) -> Self {
        let mut catalog = Self::default();
        let mut seen = HashSet::new();
        for data_dir in &env.data_dirs {
            let root = data_dir.join("applications");
            let mut files = Vec::new();
            walk_desktop_dir(&root, &root, 0, &mut files);
            files.sort_by(|a, b| a.0.cmp(&b.0));
            for (desktop_file, path) in files {
                if !seen.insert(desktop_file.clone()) {
                    continue;
                }
                let Ok(raw) = std::fs::read_to_string(&path) else {
                    continue;
                };
                let stem = desktop_stem(&desktop_file);
                if let Some(mut entry) = parse_desktop_entry(&stem, &desktop_file, &raw) {
                    entry.path = path;
                    if entry.hidden {
                        catalog.masked.insert(desktop_file);
                    } else {
                        catalog.entries.insert(desktop_file, entry);
                    }
                }
            }
        }
        catalog
    }

    pub fn get(&self, id: &str) -> Option<&DesktopEntry> {
        let file = canonical_desktop_file(id)?;
        if self.masked.contains(&file) {
            return None;
        }
        self.entries.get(&file)
    }

    pub fn entries(&self) -> impl Iterator<Item = &DesktopEntry> {
        self.entries.values()
    }

    /// True when the desktop entry exists, is not masked by `Hidden=true`, and
    /// its `TryExec` binary is available, ignoring `OnlyShowIn`/`NotShowIn`.
    /// Used by `prune` and explicit `xdg-terminals.list` lookups.
    pub fn exists_unmasked(&self, id: &str) -> bool {
        let Some(entry) = self.get(id) else {
            return false;
        };
        !entry.hidden && try_exec_available(&entry.try_exec)
    }

    pub fn is_installed(&self, id: &str, desktops: &[String]) -> bool {
        let Some(entry) = self.get(id) else {
            return false;
        };
        if entry.hidden || !entry.shown_in_desktop(desktops) {
            return false;
        }
        try_exec_available(&entry.try_exec)
    }

    /// Returns installed MIME handlers INCLUDING `NoDisplay=true` entries that
    /// explicitly declare `mime` (such as `okularApplication_pdf.desktop`).
    pub fn candidates_for_mime(&self, mime: &str, desktops: &[String]) -> Vec<&DesktopEntry> {
        let mut out: Vec<&DesktopEntry> = self
            .entries
            .values()
            .filter(|e| {
                !e.hidden
                    && e.shown_in_desktop(desktops)
                    && try_exec_available(&e.try_exec)
                    && e.mime_types.iter().any(|m| m == mime)
            })
            .collect();
        out.sort_by(|a, b| {
            a.display_name()
                .to_ascii_lowercase()
                .cmp(&b.display_name().to_ascii_lowercase())
                .then_with(|| a.desktop_file.cmp(&b.desktop_file))
        });
        out
    }

    pub fn candidates_for_category(
        &self,
        cat: &CategoryDef,
        desktops: &[String],
    ) -> Vec<&DesktopEntry> {
        let primary = cat.mimes.first().copied().unwrap_or("");
        let mut out: Vec<&DesktopEntry> = self
            .entries
            .values()
            .filter(|e| {
                if e.hidden || !e.shown_in_desktop(desktops) || !try_exec_available(&e.try_exec) {
                    return false;
                }
                if cat.is_terminal {
                    e.categories
                        .iter()
                        .any(|c| c.eq_ignore_ascii_case("TerminalEmulator"))
                        || e.mime_types
                            .iter()
                            .any(|m| m == "x-scheme-handler/terminal")
                } else {
                    e.mime_types.iter().any(|m| cat.mimes.contains(&m.as_str()))
                }
            })
            .collect();
        out.sort_by(|a, b| {
            let ap = !cat.is_terminal && a.mime_types.iter().any(|m| m == primary);
            let bp = !cat.is_terminal && b.mime_types.iter().any(|m| m == primary);
            bp.cmp(&ap)
                .then_with(|| {
                    a.display_name()
                        .to_ascii_lowercase()
                        .cmp(&b.display_name().to_ascii_lowercase())
                })
                .then_with(|| a.desktop_file.cmp(&b.desktop_file))
        });
        out
    }

    pub fn all_visible_apps(&self, desktops: &[String]) -> Vec<&DesktopEntry> {
        let mut out: Vec<&DesktopEntry> = self
            .entries
            .values()
            .filter(|e| {
                !e.hidden
                    && !e.no_display
                    && e.shown_in_desktop(desktops)
                    && try_exec_available(&e.try_exec)
            })
            .collect();
        out.sort_by(|a, b| {
            a.display_name()
                .to_ascii_lowercase()
                .cmp(&b.display_name().to_ascii_lowercase())
                .then_with(|| a.desktop_file.cmp(&b.desktop_file))
        });
        out
    }

    pub fn all_known_mimes(&self, desktops: &[String]) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        for e in self.entries.values() {
            if !e.hidden && e.shown_in_desktop(desktops) && try_exec_available(&e.try_exec) {
                for m in &e.mime_types {
                    if is_valid_mime(m) {
                        out.insert(m.clone());
                    }
                }
            }
        }
        out
    }

    /// Precomputes `mime -> candidate entries` in a single pass so UI pickers
    /// never touch the filesystem on the main thread.
    pub fn all_mime_candidates(&self, desktops: &[String]) -> BTreeMap<String, Vec<&DesktopEntry>> {
        let mut map: BTreeMap<String, Vec<&DesktopEntry>> = BTreeMap::new();
        for e in self.entries.values() {
            if e.hidden || !e.shown_in_desktop(desktops) || !try_exec_available(&e.try_exec) {
                continue;
            }
            for m in &e.mime_types {
                if is_valid_mime(m) {
                    map.entry(m.clone()).or_default().push(e);
                }
            }
        }
        for list in map.values_mut() {
            list.sort_by(|a, b| {
                a.display_name()
                    .to_ascii_lowercase()
                    .cmp(&b.display_name().to_ascii_lowercase())
                    .then_with(|| a.desktop_file.cmp(&b.desktop_file))
            });
            list.dedup_by(|a, b| a.desktop_file == b.desktop_file);
        }
        map
    }
}

fn try_exec_available(try_exec: &str) -> bool {
    let t = try_exec.trim();
    if t.is_empty() {
        return true;
    }
    let p = Path::new(t);
    if p.is_absolute() {
        p.exists()
    } else {
        crate::proc::find_in_path(t).is_some()
    }
}

fn walk_desktop_dir(root: &Path, dir: &Path, depth: u32, out: &mut Vec<(String, PathBuf)>) {
    if depth > 2 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        let is_dir = ft.is_dir() || (ft.is_symlink() && path.is_dir());
        if is_dir {
            walk_desktop_dir(root, &path, depth + 1, out);
        } else if path.extension().and_then(|s| s.to_str()) == Some("desktop") {
            let id = if depth == 0 {
                entry.file_name().to_string_lossy().into_owned()
            } else if let Ok(rel) = path.strip_prefix(root) {
                rel.to_string_lossy().replace(['/', '\\'], "-")
            } else {
                continue;
            };
            out.push((id, path));
        }
    }
}

fn parse_semicolon_list(v: &str) -> Vec<String> {
    v.split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

pub fn parse_desktop_entry(id: &str, desktop_file: &str, raw: &str) -> Option<DesktopEntry> {
    let mut in_main = false;
    let mut seen_main = false;
    let mut is_app = false;
    let mut name = String::new();
    let mut generic_name = String::new();
    let mut comment = String::new();
    let mut icon = String::new();
    let mut exec = String::new();
    let mut try_exec = String::new();
    let mut mime_types = Vec::new();
    let mut categories = Vec::new();
    let mut no_display = false;
    let mut hidden = false;
    let mut only_show_in = Vec::new();
    let mut not_show_in = Vec::new();
    let mut terminal = false;

    for line in raw.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        if t.starts_with('[') && t.ends_with(']') {
            if seen_main {
                break;
            }
            in_main = &t[1..t.len() - 1] == "Desktop Entry";
            seen_main |= in_main;
            continue;
        }
        if !in_main {
            continue;
        }
        let Some((k, v)) = t.split_once('=') else {
            continue;
        };
        let v = v.trim();
        match k.trim() {
            "Type" => is_app = v == "Application",
            "Name" => name = v.to_owned(),
            "GenericName" => generic_name = v.to_owned(),
            "Comment" => comment = v.to_owned(),
            "Icon" => icon = v.to_owned(),
            "Exec" => exec = v.to_owned(),
            "TryExec" => try_exec = v.to_owned(),
            "MimeType" => mime_types = parse_semicolon_list(v),
            "Categories" => categories = parse_semicolon_list(v),
            "NoDisplay" => no_display = v.eq_ignore_ascii_case("true"),
            "Hidden" => hidden = v.eq_ignore_ascii_case("true"),
            "OnlyShowIn" => only_show_in = parse_semicolon_list(v),
            "NotShowIn" => not_show_in = parse_semicolon_list(v),
            "Terminal" => terminal = v.eq_ignore_ascii_case("true"),
            _ => {}
        }
    }
    if hidden {
        return Some(DesktopEntry {
            id: id.to_owned(),
            desktop_file: desktop_file.to_owned(),
            name,
            generic_name,
            comment,
            icon,
            exec,
            try_exec,
            mime_types,
            categories,
            no_display,
            hidden: true,
            only_show_in,
            not_show_in,
            terminal,
            path: PathBuf::new(),
        });
    }
    if !is_app || name.is_empty() {
        return None;
    }
    Some(DesktopEntry {
        id: id.to_owned(),
        desktop_file: desktop_file.to_owned(),
        name,
        generic_name,
        comment,
        icon,
        exec,
        try_exec,
        mime_types,
        categories,
        no_display,
        hidden,
        only_show_in,
        not_show_in,
        terminal,
        path: PathBuf::new(),
    })
}

pub const SEC_DEFAULT: &str = "Default Applications";
pub const SEC_ADDED: &str = "Added Associations";
pub const SEC_REMOVED: &str = "Removed Associations";

#[derive(Debug, Clone, PartialEq, Eq)]
enum MimeLine {
    Raw(String),
    Section(String),
    Entry {
        section: String,
        key: String,
        values: Vec<String>,
        trailing_semi: bool,
    },
}

/// Comment- and ordering-preserving representation of a `mimeapps.list` file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MimeAppsFile {
    lines: Vec<MimeLine>,
}

impl MimeAppsFile {
    /// Reads a `mimeapps.list` file, returning `Ok(default)` ONLY on `NotFound`.
    /// Any other error (invalid UTF-8, permission denied, directory) is returned
    /// so write paths never overwrite an unreadable file.
    pub fn load_checked(path: &Path) -> Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(raw) => Ok(Self::parse(&raw)),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    pub fn load(path: &Path) -> Self {
        Self::load_checked(path).unwrap_or_default()
    }

    pub fn parse(raw: &str) -> Self {
        let mut lines = Vec::new();
        let mut current = String::new();
        for line in raw.lines() {
            let t = line.trim();
            if t.starts_with('[') && t.ends_with(']') {
                current = t[1..t.len() - 1].to_owned();
                lines.push(MimeLine::Section(current.clone()));
                continue;
            }
            if t.is_empty() || t.starts_with('#') || t.starts_with(';') {
                lines.push(MimeLine::Raw(line.to_owned()));
                continue;
            }
            if let Some((k, v)) = t.split_once('=') {
                let key = k.trim().to_owned();
                let vt = v.trim();
                let trailing_semi = vt.ends_with(';');
                let values = parse_semicolon_list(vt);
                lines.push(MimeLine::Entry {
                    section: current.clone(),
                    key,
                    values,
                    trailing_semi,
                });
            } else {
                lines.push(MimeLine::Raw(line.to_owned()));
            }
        }
        Self { lines }
    }

    pub fn get_list(&self, section: &str, key: &str) -> Vec<String> {
        let mut out = Vec::new();
        for line in &self.lines {
            if let MimeLine::Entry {
                section: s,
                key: k,
                values,
                ..
            } = line
                && s == section
                && k == key
            {
                for v in values {
                    if !out.contains(v) {
                        out.push(v.clone());
                    }
                }
            }
        }
        out
    }

    /// Collects values across all matching `keys` in `section`, preserving the
    /// exact file line order (needed to match `gio` alias tie-breaking).
    pub fn get_list_for_keys(&self, section: &str, keys: &[String]) -> Vec<String> {
        let mut out = Vec::new();
        for line in &self.lines {
            if let MimeLine::Entry {
                section: s,
                key: k,
                values,
                ..
            } = line
                && s == section
                && keys.iter().any(|wanted| wanted == k)
            {
                for v in values {
                    if !out.contains(v) {
                        out.push(v.clone());
                    }
                }
            }
        }
        out
    }

    pub fn get_default(&self, mime: &str) -> Option<String> {
        self.get_list(SEC_DEFAULT, mime).into_iter().next()
    }

    pub fn keys_in_section(&self, section: &str) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        for line in &self.lines {
            if let MimeLine::Entry {
                section: s, key, ..
            } = line
                && s == section
            {
                out.insert(key.clone());
            }
        }
        out
    }

    pub fn all_entries_in_section(&self, section: &str) -> Vec<(String, Vec<String>)> {
        let mut map: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for line in &self.lines {
            if let MimeLine::Entry {
                section: s,
                key,
                values,
                ..
            } = line
                && s == section
            {
                let slot = map.entry(key.clone()).or_default();
                for v in values {
                    if !slot.contains(v) {
                        slot.push(v.clone());
                    }
                }
            }
        }
        map.into_iter().collect()
    }

    /// Removes `desktop_file` from `[Removed Associations]` for `mime`,
    /// dropping the key line if no values remain.
    pub fn remove_from_removed(&mut self, mime: &str, desktop_file: &str) -> bool {
        let mut changed = false;
        let mut next = Vec::with_capacity(self.lines.len());
        for line in self.lines.drain(..) {
            match line {
                MimeLine::Entry {
                    section,
                    key,
                    mut values,
                    trailing_semi,
                } if section == SEC_REMOVED && key == mime => {
                    let before = values.len();
                    values.retain(|v| v != desktop_file);
                    if values.len() != before {
                        changed = true;
                    }
                    if !values.is_empty() {
                        next.push(MimeLine::Entry {
                            section,
                            key,
                            values,
                            trailing_semi,
                        });
                    }
                }
                other => next.push(other),
            }
        }
        self.lines = next;
        changed
    }

    pub fn set_default(&mut self, mime: &str, desktop_file: &str) {
        self.remove_from_removed(mime, desktop_file);
        let mut replaced = false;
        let mut next = Vec::with_capacity(self.lines.len() + 2);
        let mut in_sec = false;
        let mut saw_sec = false;
        let mut insert_at = None;

        for line in self.lines.drain(..) {
            match &line {
                MimeLine::Section(s) => {
                    if in_sec && !replaced {
                        insert_at = Some(next.len());
                    }
                    in_sec = s == SEC_DEFAULT;
                    saw_sec |= in_sec;
                    next.push(line);
                }
                MimeLine::Entry { section, key, .. } if section == SEC_DEFAULT && key == mime => {
                    if !replaced {
                        next.push(MimeLine::Entry {
                            section: SEC_DEFAULT.to_owned(),
                            key: mime.to_owned(),
                            values: vec![desktop_file.to_owned()],
                            trailing_semi: false,
                        });
                        replaced = true;
                    }
                }
                _ => next.push(line),
            }
        }
        if !replaced {
            let entry = MimeLine::Entry {
                section: SEC_DEFAULT.to_owned(),
                key: mime.to_owned(),
                values: vec![desktop_file.to_owned()],
                trailing_semi: false,
            };
            if saw_sec {
                if let Some(pos) = insert_at {
                    let mut p = pos;
                    while p > 0 && matches!(&next[p - 1], MimeLine::Raw(r) if r.trim().is_empty()) {
                        p -= 1;
                    }
                    next.insert(p, entry);
                } else {
                    next.push(entry);
                }
            } else {
                if !next.is_empty()
                    && !matches!(next.last(), Some(MimeLine::Raw(r)) if r.trim().is_empty())
                {
                    next.push(MimeLine::Raw(String::new()));
                }
                next.push(MimeLine::Section(SEC_DEFAULT.to_owned()));
                next.push(entry);
            }
        }
        self.lines = next;
    }

    pub fn add_removed(&mut self, mime: &str, desktop_file: &str) -> bool {
        if self
            .get_list(SEC_REMOVED, mime)
            .iter()
            .any(|v| v == desktop_file)
        {
            return false;
        }
        let mut updated = false;
        let mut in_sec = false;
        let mut saw_sec = false;
        let mut insert_at = None;
        let mut next = Vec::with_capacity(self.lines.len() + 2);

        for mut line in self.lines.drain(..) {
            match &mut line {
                MimeLine::Section(s) => {
                    if in_sec && !updated {
                        insert_at = Some(next.len());
                    }
                    in_sec = s == SEC_REMOVED;
                    saw_sec |= in_sec;
                    next.push(line);
                }
                MimeLine::Entry {
                    section,
                    key,
                    values,
                    trailing_semi,
                } if section == SEC_REMOVED && key == mime => {
                    if !updated {
                        values.push(desktop_file.to_owned());
                        *trailing_semi = true;
                        updated = true;
                    }
                    next.push(line);
                }
                _ => next.push(line),
            }
        }
        if !updated {
            let entry = MimeLine::Entry {
                section: SEC_REMOVED.to_owned(),
                key: mime.to_owned(),
                values: vec![desktop_file.to_owned()],
                trailing_semi: true,
            };
            if saw_sec {
                if let Some(pos) = insert_at {
                    let mut p = pos;
                    while p > 0 && matches!(&next[p - 1], MimeLine::Raw(r) if r.trim().is_empty()) {
                        p -= 1;
                    }
                    next.insert(p, entry);
                } else {
                    next.push(entry);
                }
            } else {
                if !next.is_empty()
                    && !matches!(next.last(), Some(MimeLine::Raw(r)) if r.trim().is_empty())
                {
                    next.push(MimeLine::Raw(String::new()));
                }
                next.push(MimeLine::Section(SEC_REMOVED.to_owned()));
                next.push(entry);
            }
        }
        self.lines = next;
        true
    }

    /// Prunes dead entries ONLY from `[Default Applications]` and
    /// `[Added Associations]`. Never touches `[Removed Associations]`.
    pub fn prune_missing(
        &mut self,
        mut is_valid: impl FnMut(&str) -> bool,
    ) -> Vec<(String, String, String)> {
        let mut removed = Vec::new();
        let mut next = Vec::with_capacity(self.lines.len());
        for line in self.lines.drain(..) {
            match line {
                MimeLine::Entry {
                    section,
                    key,
                    values,
                    trailing_semi,
                } if matches!(section.as_str(), SEC_DEFAULT | SEC_ADDED) => {
                    let mut kept = Vec::with_capacity(values.len());
                    for v in values {
                        if is_valid(&v) {
                            kept.push(v);
                        } else {
                            removed.push((section.clone(), key.clone(), v));
                        }
                    }
                    if !kept.is_empty() {
                        next.push(MimeLine::Entry {
                            section,
                            key,
                            values: kept,
                            trailing_semi,
                        });
                    }
                }
                other => next.push(other),
            }
        }
        self.lines = next;
        removed
    }

    pub fn render(&self) -> String {
        if self.lines.is_empty() {
            return String::new();
        }
        let mut out = String::new();
        for line in &self.lines {
            match line {
                MimeLine::Raw(s) => {
                    out.push_str(s);
                    out.push('\n');
                }
                MimeLine::Section(s) => {
                    out.push('[');
                    out.push_str(s);
                    out.push_str("]\n");
                }
                MimeLine::Entry {
                    key,
                    values,
                    trailing_semi,
                    ..
                } => {
                    out.push_str(key);
                    out.push('=');
                    out.push_str(&values.join(";"));
                    if *trailing_semi {
                        out.push(';');
                    }
                    out.push('\n');
                }
            }
        }
        out
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        session::write_atomic(path, self.render().as_bytes())
    }
}

/// Parsed entry from an `xdg-terminals.list` file (`[+|-]<id>.desktop[:<action>]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalSpec {
    pub prefix: Option<char>,
    pub desktop_file: String,
    pub action: Option<String>,
    pub raw: String,
}

pub fn parse_terminal_line(line: &str) -> Option<TerminalSpec> {
    let t = line.trim();
    if t.is_empty() || t.starts_with('#') || t.starts_with('/') {
        return None;
    }
    let (prefix, rest) = if let Some(s) = t.strip_prefix('+') {
        (Some('+'), s.trim())
    } else if let Some(s) = t.strip_prefix('-') {
        (Some('-'), s.trim())
    } else {
        (None, t)
    };
    if rest.is_empty() {
        return None;
    }
    let (id_part, action) = match rest.split_once(':') {
        Some((id, act)) => (
            id.trim(),
            Some(act.trim().to_owned()).filter(|a| !a.is_empty()),
        ),
        None => (rest, None),
    };
    let desktop_file = canonical_desktop_file(id_part)?;
    Some(TerminalSpec {
        prefix,
        desktop_file,
        action,
        raw: line.to_owned(),
    })
}

/// Comment- and directive-preserving representation of `xdg-terminals.list`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TerminalsListFile {
    lines: Vec<String>,
}

impl TerminalsListFile {
    /// Reads `xdg-terminals.list`, returning `Ok(default)` ONLY on `NotFound`.
    pub fn load_checked(path: &Path) -> Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(raw) => Ok(Self::parse(&raw)),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    pub fn load(path: &Path) -> Self {
        Self::load_checked(path).unwrap_or_default()
    }

    pub fn parse(raw: &str) -> Self {
        Self {
            lines: raw.lines().map(str::to_owned).collect(),
        }
    }

    pub fn parsed_entries(&self) -> Vec<TerminalSpec> {
        self.lines
            .iter()
            .filter_map(|l| parse_terminal_line(l))
            .collect()
    }

    /// Returns ONLY unprefixed entries: per upstream `xdg-terminal-exec`,
    /// `+` and `-` lines only affect automatic fallback, never explicit selection.
    pub fn entries(&self) -> Vec<String> {
        self.parsed_entries()
            .into_iter()
            .filter(|s| s.prefix.is_none())
            .map(|s| s.desktop_file)
            .collect()
    }

    pub fn primary(&self) -> Option<String> {
        self.entries().into_iter().next()
    }

    pub fn set_primary(&mut self, desktop_file: &str) {
        let mut next = Vec::with_capacity(self.lines.len() + 1);
        let mut placed = false;
        for line in self.lines.drain(..) {
            let t = line.trim();
            if t.is_empty() || t.starts_with('#') || t.starts_with('/') {
                next.push(line);
                continue;
            }
            if let Some(spec) = parse_terminal_line(&line)
                && spec.prefix.is_none()
                && spec.desktop_file == desktop_file
                && spec.action.is_none()
            {
                continue;
            }
            if !placed {
                next.push(desktop_file.to_owned());
                placed = true;
            }
            next.push(line);
        }
        if !placed {
            next.push(desktop_file.to_owned());
        }
        self.lines = next;
    }

    /// Prunes only normal/`+` entries whose desktop file does not exist or is
    /// masked. Always preserves comments, blanks, `/` directives, and `-` exclusions.
    pub fn prune_missing(&mut self, mut is_valid: impl FnMut(&str) -> bool) -> Vec<String> {
        let mut removed = Vec::new();
        let mut next = Vec::with_capacity(self.lines.len());
        for line in self.lines.drain(..) {
            let t = line.trim();
            if t.is_empty() || t.starts_with('#') || t.starts_with('/') {
                next.push(line);
                continue;
            }
            match parse_terminal_line(&line) {
                Some(spec) if spec.prefix == Some('-') => next.push(line),
                Some(spec) if is_valid(&spec.desktop_file) => next.push(line),
                Some(spec) => {
                    removed.push(spec.raw);
                }
                None => {
                    // Preserve unrecognized directives rather than silently deleting them.
                    next.push(line);
                }
            }
        }
        self.lines = next;
        removed
    }

    pub fn render(&self) -> String {
        if self.lines.is_empty() {
            return String::new();
        }
        let mut out = self.lines.join("\n");
        out.push('\n');
        out
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        session::write_atomic(path, self.render().as_bytes())
    }
}

pub fn load_all_cached_mimes(env: &DefaultsEnv) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for path in env.mimeinfo_cache_paths() {
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        let mut in_cache = false;
        for line in raw.lines() {
            let t = line.trim();
            if t.starts_with('[') && t.ends_with(']') {
                in_cache = &t[1..t.len() - 1] == "MIME Cache";
                continue;
            }
            if in_cache
                && let Some((k, _)) = t.split_once('=')
                && is_valid_mime(k.trim())
            {
                out.insert(k.trim().to_owned());
            }
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "path", rename_all = "snake_case")]
pub enum MimeSource {
    DesktopDefault(PathBuf),
    UserDefault(PathBuf),
    SystemDefault(PathBuf),
    Added(PathBuf),
    Cache(PathBuf),
    Auto(PathBuf),
    None,
}

impl MimeSource {
    pub fn label(&self) -> &'static str {
        match self {
            MimeSource::DesktopDefault(p)
                if p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.ends_with("xdg-terminals.list")) =>
            {
                "desktop xdg-terminals.list"
            }
            MimeSource::DesktopDefault(_) => "desktop override",
            MimeSource::UserDefault(p)
                if p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.ends_with("xdg-terminals.list")) =>
            {
                "xdg-terminals.list"
            }
            MimeSource::UserDefault(_) => "mimeapps.list",
            MimeSource::SystemDefault(p)
                if p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.ends_with("xdg-terminals.list")) =>
            {
                "system xdg-terminals.list"
            }
            MimeSource::SystemDefault(_) => "system default",
            MimeSource::Added(_) => "added association",
            MimeSource::Cache(_) => "mimeinfo.cache",
            MimeSource::Auto(_) => "auto",
            MimeSource::None => "unset",
        }
    }

    pub fn is_explicit(&self) -> bool {
        matches!(
            self,
            MimeSource::DesktopDefault(_)
                | MimeSource::UserDefault(_)
                | MimeSource::SystemDefault(_)
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceStep {
    pub path: PathBuf,
    pub section: String,
    pub apps: Vec<String>,
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MimeResolution {
    pub mime: String,
    pub effective: Option<String>,
    pub effective_name: Option<String>,
    pub source: MimeSource,
    pub shadowed_by_desktop: Option<(PathBuf, String)>,
    #[serde(default)]
    pub shadowed_user_default: Option<String>,
    pub dead_defaults: Vec<(PathBuf, String)>,
    pub trace: Vec<TraceStep>,
}

struct LoadedLevel {
    files: Vec<(MimeFileEntry, MimeAppsFile)>,
    cache: Option<(PathBuf, BTreeMap<String, Vec<String>>)>,
    apps_dir: Option<PathBuf>,
}

fn load_precedence_levels(env: &DefaultsEnv) -> Vec<LoadedLevel> {
    env.precedence_levels()
        .into_iter()
        .map(|lvl| {
            let files = lvl
                .files
                .into_iter()
                .filter(|e| e.path.exists())
                .map(|e| {
                    let f = MimeAppsFile::load(&e.path);
                    (e, f)
                })
                .collect();
            let cache = lvl.cache_path.and_then(|path| {
                let raw = std::fs::read_to_string(&path).ok()?;
                let mut map = BTreeMap::new();
                let mut in_cache = false;
                for line in raw.lines() {
                    let t = line.trim();
                    if t.starts_with('[') && t.ends_with(']') {
                        in_cache = &t[1..t.len() - 1] == "MIME Cache";
                        continue;
                    }
                    if in_cache && let Some((k, v)) = t.split_once('=') {
                        map.insert(k.trim().to_owned(), parse_semicolon_list(v));
                    }
                }
                Some((path, map))
            });
            LoadedLevel {
                files,
                cache,
                apps_dir: lvl.apps_dir,
            }
        })
        .collect()
}

#[derive(Debug, Clone, Default)]
struct MimeAliases {
    to_canonical: BTreeMap<String, String>,
    to_aliases: BTreeMap<String, Vec<String>>,
}

impl MimeAliases {
    fn load(env: &DefaultsEnv) -> Self {
        let mut out = Self::default();
        for dir in &env.data_dirs {
            let path = dir.join("mime").join("aliases");
            let Ok(raw) = std::fs::read_to_string(&path) else {
                continue;
            };
            for line in raw.lines() {
                let t = line.trim();
                if t.is_empty() || t.starts_with('#') {
                    continue;
                }
                let mut parts = t.split_whitespace();
                let (Some(alias), Some(canon)) = (parts.next(), parts.next()) else {
                    continue;
                };
                if alias == canon || !is_valid_mime(alias) || !is_valid_mime(canon) {
                    continue;
                }
                out.to_canonical
                    .entry(alias.to_owned())
                    .or_insert_with(|| canon.to_owned());
            }
        }
        for (alias, canon) in &out.to_canonical {
            let list = out.to_aliases.entry(canon.clone()).or_default();
            if !list.iter().any(|a| a == alias) {
                list.push(alias.clone());
            }
        }
        out
    }

    fn equivalents(&self, mime: &str) -> Vec<String> {
        let canon = self
            .to_canonical
            .get(mime)
            .map(String::as_str)
            .unwrap_or(mime);
        let mut out = Vec::new();
        if canon != mime && !self.to_canonical.contains_key(canon) {
            out.push(canon.to_owned());
        }
        if let Some(aliases) = self.to_aliases.get(canon) {
            for a in aliases {
                if a != mime && self.to_canonical.get(a).map(String::as_str) == Some(canon) {
                    out.push(a.clone());
                }
            }
        }
        out
    }
}

struct LoadedDefaults {
    levels: Vec<LoadedLevel>,
    aliases: MimeAliases,
}

fn load_preloaded_defaults(env: &DefaultsEnv) -> LoadedDefaults {
    LoadedDefaults {
        levels: load_precedence_levels(env),
        aliases: MimeAliases::load(env),
    }
}

pub fn resolve_mime(env: &DefaultsEnv, catalog: &DesktopCatalog, mime: &str) -> MimeResolution {
    let loaded = load_preloaded_defaults(env);
    resolve_mime_preloaded(catalog, &loaded, mime)
}

fn resolve_mime_preloaded(
    catalog: &DesktopCatalog,
    loaded: &LoadedDefaults,
    mime: &str,
) -> MimeResolution {
    let eqs = loaded.aliases.equivalents(mime);
    let mut keys = Vec::with_capacity(1 + eqs.len());
    keys.push(mime.to_owned());
    keys.extend(eqs);
    let mut sorted_keys: Vec<&str> = keys.iter().map(String::as_str).collect();
    sorted_keys.sort_unstable();
    let levels = &loaded.levels;

    let mut effective: Option<String> = None;
    let mut source = MimeSource::None;
    let mut dead_defaults = Vec::new();
    let mut trace = Vec::new();
    let mut config_desktop_valid: Option<(PathBuf, String)> = None;
    let mut config_user_valid: Option<String> = None;

    // Pass 1: [Default Applications] across precedence levels.
    // Merge mime + alias/canonical keys per file in file line order to match gio.
    // Explicit defaults ignore [Removed Associations] and honor OnlyShowIn/NotShowIn
    // via exists_unmasked (matching gio/xdg-mime). Only user-config dead defaults
    // enter dead_defaults; system entries stay in trace.
    for lvl in levels {
        for (entry, file) in &lvl.files {
            let defs = file.get_list_for_keys(SEC_DEFAULT, &keys);
            if defs.is_empty() {
                continue;
            }
            let mut step_status = "skipped".to_owned();
            for app in &defs {
                if catalog.exists_unmasked(app) {
                    if entry.tier == MimeTier::ConfigDesktop && config_desktop_valid.is_none() {
                        config_desktop_valid = Some((entry.path.clone(), app.clone()));
                    }
                    if entry.tier == MimeTier::ConfigUser && config_user_valid.is_none() {
                        config_user_valid = Some(app.clone());
                    }
                    if effective.is_none() {
                        effective = Some(app.clone());
                        source = match entry.tier {
                            MimeTier::ConfigDesktop | MimeTier::DataDesktop => {
                                MimeSource::DesktopDefault(entry.path.clone())
                            }
                            MimeTier::ConfigUser | MimeTier::DataUser => {
                                MimeSource::UserDefault(entry.path.clone())
                            }
                            MimeTier::ConfigSystem | MimeTier::DataSystem => {
                                MimeSource::SystemDefault(entry.path.clone())
                            }
                        };
                        step_status = format!("winner: {app}");
                    }
                    break;
                } else {
                    if entry.tier.is_user_config() {
                        dead_defaults.push((entry.path.clone(), app.clone()));
                    }
                    if step_status == "skipped" {
                        step_status = format!("missing: {app}");
                    }
                }
            }
            trace.push(TraceStep {
                path: entry.path.clone(),
                section: SEC_DEFAULT.to_owned(),
                apps: defs,
                status: step_status,
            });
        }
    }

    // Pass 2: [Added Associations] / [Removed Associations] / mimeinfo.cache fallback,
    // scoped strictly per directory level per XDG MIME Apps Spec v1.0.1.
    // Desktop-specific files NEVER contribute Added/Removed associations.
    // Match gio by merging alias/canonical keys and accepting unmasked entries
    // regardless of OnlyShowIn/NotShowIn.
    if effective.is_none() {
        let mut removed = HashSet::new();
        let mut earlier_apps_dirs: Vec<&Path> = Vec::new();
        let masked_by_higher_dir = |app: &str, earlier: &[&Path]| -> bool {
            !earlier.is_empty()
                && catalog
                    .get(app)
                    .is_some_and(|e| earlier.iter().any(|dir| e.path.starts_with(dir)))
        };
        for lvl in levels {
            for (entry, file) in &lvl.files {
                if entry.is_desktop_specific {
                    continue;
                }
                let added = file.get_list_for_keys(SEC_ADDED, &keys);
                if !added.is_empty() {
                    let mut status = "skipped".to_owned();
                    for app in &added {
                        if removed.contains(app) {
                            continue;
                        }
                        if catalog.exists_unmasked(app)
                            && !masked_by_higher_dir(app, &earlier_apps_dirs)
                            && effective.is_none()
                        {
                            effective = Some(app.clone());
                            source = MimeSource::Added(entry.path.clone());
                            status = format!("winner: {app}");
                            break;
                        }
                    }
                    trace.push(TraceStep {
                        path: entry.path.clone(),
                        section: SEC_ADDED.to_owned(),
                        apps: added,
                        status,
                    });
                }
                let rem = file.get_list_for_keys(SEC_REMOVED, &keys);
                if !rem.is_empty() {
                    trace.push(TraceStep {
                        path: entry.path.clone(),
                        section: SEC_REMOVED.to_owned(),
                        apps: rem.clone(),
                        status: "removed".to_owned(),
                    });
                    for app in rem {
                        removed.insert(app);
                    }
                }
            }
            if effective.is_some() {
                break;
            }
            if let Some((cache_path, cache_map)) = &lvl.cache {
                let mut cached = Vec::new();
                for k in &sorted_keys {
                    if let Some(list) = cache_map.get(*k) {
                        for app in list {
                            if !cached.contains(app) {
                                cached.push(app.clone());
                            }
                        }
                    }
                }
                if !cached.is_empty() {
                    let mut status = "skipped".to_owned();
                    for app in &cached {
                        if !removed.contains(app)
                            && catalog.exists_unmasked(app)
                            && !masked_by_higher_dir(app, &earlier_apps_dirs)
                        {
                            effective = Some(app.clone());
                            source = MimeSource::Cache(cache_path.clone());
                            status = format!("fallback: {app}");
                            break;
                        }
                    }
                    trace.push(TraceStep {
                        path: cache_path.clone(),
                        section: "MIME Cache".to_owned(),
                        apps: cached,
                        status,
                    });
                    if effective.is_some() {
                        break;
                    }
                }
            }
            if let Some(dir) = &lvl.apps_dir {
                earlier_apps_dirs.push(dir.as_path());
            }
        }
    }

    let (shadowed_by_desktop, shadowed_user_default) =
        match (&config_desktop_valid, &config_user_valid) {
            (Some((dp, dapp)), Some(uapp)) if dapp != uapp => {
                (Some((dp.clone(), dapp.clone())), Some(uapp.clone()))
            }
            _ => (None, None),
        };

    let effective_name = effective
        .as_deref()
        .and_then(|id| catalog.get(id))
        .map(|e| e.display_name().to_owned());

    MimeResolution {
        mime: mime.to_owned(),
        effective,
        effective_name,
        source,
        shadowed_by_desktop,
        shadowed_user_default,
        dead_defaults,
        trace,
    }
}

pub fn resolve_terminal(env: &DefaultsEnv, catalog: &DesktopCatalog) -> MimeResolution {
    resolve_terminal_preloaded(env, catalog)
}

fn resolve_terminal_preloaded(env: &DefaultsEnv, catalog: &DesktopCatalog) -> MimeResolution {
    let mut effective: Option<String> = None;
    let mut source = MimeSource::None;
    let mut dead_defaults = Vec::new();
    let mut trace = Vec::new();
    let mut config_desktop_valid: Option<(PathBuf, String)> = None;
    let mut config_user_valid: Option<String> = None;
    // Per upstream xdg-terminal-exec: `+id` protects from lower `-id`, `-id`
    // excludes from automatic fallback only; only unprefixed lines select explicitly.
    let mut protected = HashSet::new();
    let mut excluded = HashSet::new();

    for (tier, path) in env.terminal_list_precedence_paths() {
        if !path.exists() {
            continue;
        }
        let tf = TerminalsListFile::load(&path);
        let specs = tf.parsed_entries();
        if specs.is_empty() {
            continue;
        }
        let apps_list: Vec<String> = specs.iter().map(|s| s.raw.trim().to_owned()).collect();
        let mut status = "skipped".to_owned();
        for spec in &specs {
            match spec.prefix {
                Some('+') => {
                    if !excluded.contains(&spec.desktop_file) {
                        protected.insert(spec.desktop_file.clone());
                    }
                    continue;
                }
                Some('-') => {
                    if !protected.contains(&spec.desktop_file) {
                        excluded.insert(spec.desktop_file.clone());
                    }
                    continue;
                }
                Some(_) => continue,
                None => {}
            }
            if catalog.exists_unmasked(&spec.desktop_file) {
                if tier == MimeTier::ConfigDesktop && config_desktop_valid.is_none() {
                    config_desktop_valid = Some((path.clone(), spec.desktop_file.clone()));
                }
                if tier == MimeTier::ConfigUser && config_user_valid.is_none() {
                    config_user_valid = Some(spec.desktop_file.clone());
                }
                if effective.is_none() {
                    effective = Some(spec.desktop_file.clone());
                    source = match tier {
                        MimeTier::ConfigDesktop | MimeTier::DataDesktop => {
                            MimeSource::DesktopDefault(path.clone())
                        }
                        MimeTier::ConfigUser | MimeTier::DataUser => {
                            MimeSource::UserDefault(path.clone())
                        }
                        MimeTier::ConfigSystem | MimeTier::DataSystem => {
                            MimeSource::SystemDefault(path.clone())
                        }
                    };
                    status = format!("winner: {}", spec.desktop_file);
                }
                break;
            } else {
                if tier.is_user_config() {
                    dead_defaults.push((path.clone(), spec.desktop_file.clone()));
                }
                if status == "skipped" {
                    status = format!("missing: {}", spec.desktop_file);
                }
            }
        }
        trace.push(TraceStep {
            path,
            section: "xdg-terminals.list".to_owned(),
            apps: apps_list,
            status,
        });
    }

    if effective.is_none() {
        // Automatic fallback over installed TerminalEmulator desktop entries,
        // preferring higher-priority data dirs first (within one dir, upstream
        // uses filesystem order; we sort by name).
        if let Some(cat) = find_category("terminal") {
            let mut candidates: Vec<_> = catalog
                .candidates_for_category(cat, &env.desktops)
                .into_iter()
                .filter(|entry| {
                    entry
                        .categories
                        .iter()
                        .any(|c| c.eq_ignore_ascii_case("TerminalEmulator"))
                        && !excluded.contains(&entry.desktop_file)
                })
                .collect();
            let dir_rank = |p: &Path| {
                env.data_dirs
                    .iter()
                    .position(|d| p.starts_with(d.join("applications")))
                    .unwrap_or(usize::MAX)
            };
            candidates.sort_by_key(|e| dir_rank(&e.path));
            if let Some(entry) = candidates.first() {
                effective = Some(entry.desktop_file.clone());
                source = MimeSource::Auto(entry.path.clone());
                trace.push(TraceStep {
                    path: entry.path.clone(),
                    section: "TerminalEmulator fallback".to_owned(),
                    apps: vec![entry.desktop_file.clone()],
                    status: format!("auto: {}", entry.desktop_file),
                });
            }
        }
    }

    let (shadowed_by_desktop, shadowed_user_default) =
        match (&config_desktop_valid, &config_user_valid) {
            (Some((dp, dapp)), Some(uapp)) if dapp != uapp => {
                (Some((dp.clone(), dapp.clone())), Some(uapp.clone()))
            }
            _ => (None, None),
        };
    let effective_name = effective
        .as_deref()
        .and_then(|id| catalog.get(id))
        .map(|e| e.display_name().to_owned());

    MimeResolution {
        mime: "xdg-terminals.list".to_owned(),
        effective,
        effective_name,
        source,
        shadowed_by_desktop,
        shadowed_user_default,
        dead_defaults,
        trace,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CategoryHealth {
    Ok,
    Fallback,
    Split,
    Broken,
    Unset,
}

impl CategoryHealth {
    pub fn label(self) -> &'static str {
        match self {
            CategoryHealth::Ok => "ok",
            CategoryHealth::Fallback => "fallback",
            CategoryHealth::Split => "split",
            CategoryHealth::Broken => "broken",
            CategoryHealth::Unset => "unset",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CategoryStatus {
    pub slug: String,
    pub label: String,
    pub is_terminal: bool,
    pub health: CategoryHealth,
    pub effective: Option<String>,
    pub effective_name: Option<String>,
    pub source: MimeSource,
    pub handlers: BTreeMap<String, Vec<String>>,
    pub dead_defaults: Vec<(PathBuf, String)>,
    pub shadowed_by_desktop: Option<(PathBuf, String)>,
    #[serde(default)]
    pub shadowed_user_default: Option<String>,
}

pub fn resolve_category(
    env: &DefaultsEnv,
    catalog: &DesktopCatalog,
    cat: &CategoryDef,
) -> CategoryStatus {
    let loaded = load_preloaded_defaults(env);
    resolve_category_preloaded(env, catalog, &loaded, cat)
}

fn resolve_category_preloaded(
    env: &DefaultsEnv,
    catalog: &DesktopCatalog,
    loaded: &LoadedDefaults,
    cat: &CategoryDef,
) -> CategoryStatus {
    if cat.is_terminal {
        let term = resolve_terminal_preloaded(env, catalog);
        let scheme = resolve_mime_preloaded(catalog, loaded, "x-scheme-handler/terminal");
        let mut handlers: BTreeMap<String, Vec<String>> = BTreeMap::new();
        if let Some(eff) = &term.effective {
            handlers
                .entry(eff.clone())
                .or_default()
                .push("xdg-terminals.list".to_owned());
        }
        if scheme.source.is_explicit()
            && let Some(s_eff) = &scheme.effective
        {
            handlers
                .entry(s_eff.clone())
                .or_default()
                .push("x-scheme-handler/terminal".to_owned());
        }
        let mut dead_defaults = term.dead_defaults;
        for dd in scheme.dead_defaults {
            if !dead_defaults.contains(&dd) {
                dead_defaults.push(dd);
            }
        }
        let (shadowed_by_desktop, shadowed_user_default) = if term.shadowed_by_desktop.is_some() {
            (term.shadowed_by_desktop, term.shadowed_user_default)
        } else {
            (scheme.shadowed_by_desktop, scheme.shadowed_user_default)
        };
        let term_from_list = matches!(
            &term.source,
            MimeSource::DesktopDefault(p)
                | MimeSource::UserDefault(p)
                | MimeSource::SystemDefault(p)
                if p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.ends_with("xdg-terminals.list"))
        );
        let health = if !dead_defaults.is_empty() {
            CategoryHealth::Broken
        } else if term.effective.is_none() {
            CategoryHealth::Unset
        } else if handlers.len() > 1 {
            CategoryHealth::Split
        } else if !term_from_list {
            CategoryHealth::Fallback
        } else {
            CategoryHealth::Ok
        };
        return CategoryStatus {
            slug: cat.slug.to_owned(),
            label: cat.label.to_owned(),
            is_terminal: true,
            health,
            effective: term.effective,
            effective_name: term.effective_name,
            source: term.source,
            handlers,
            dead_defaults,
            shadowed_by_desktop,
            shadowed_user_default,
        };
    }

    let mut handlers: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut dead_defaults = Vec::new();
    let mut any_fallback = false;
    let mut unset_count = 0usize;
    let mut shadowed_by_desktop = None;
    let mut shadowed_user_default = None;
    let mut primary_res: Option<MimeResolution> = None;

    for (idx, mime) in cat.mimes.iter().enumerate() {
        let res = resolve_mime_preloaded(catalog, loaded, mime);
        if !res.dead_defaults.is_empty() {
            dead_defaults.extend(res.dead_defaults.clone());
        }
        if shadowed_by_desktop.is_none() && res.shadowed_by_desktop.is_some() {
            shadowed_by_desktop = res.shadowed_by_desktop.clone();
            shadowed_user_default = res.shadowed_user_default.clone();
        }
        if let Some(eff) = &res.effective {
            handlers
                .entry(eff.clone())
                .or_default()
                .push((*mime).to_owned());
            if !res.source.is_explicit() {
                any_fallback = true;
            }
        } else {
            unset_count += 1;
        }
        if idx == 0 {
            primary_res = Some(res);
        }
    }

    let primary = primary_res.expect("category has at least one mime");
    let health = if !dead_defaults.is_empty() {
        CategoryHealth::Broken
    } else if handlers.is_empty() {
        CategoryHealth::Unset
    } else if handlers.len() > 1 || unset_count > 0 || primary.effective.is_none() {
        CategoryHealth::Split
    } else if any_fallback {
        CategoryHealth::Fallback
    } else {
        CategoryHealth::Ok
    };

    CategoryStatus {
        slug: cat.slug.to_owned(),
        label: cat.label.to_owned(),
        is_terminal: false,
        health,
        effective: primary.effective,
        effective_name: primary.effective_name,
        source: primary.source,
        handlers,
        dead_defaults,
        shadowed_by_desktop,
        shadowed_user_default,
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BrowserRouteRule {
    pub zone: String,
    pub profile: String,
    pub patterns: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BrowserRoutingConfig {
    pub default_profile: String,
    pub browser_bin: String,
    pub rules: Vec<BrowserRouteRule>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserRouteMatch {
    pub url: String,
    pub profile: String,
    pub zone: String,
    pub matched_pattern: Option<String>,
}

pub fn resolve_browser_route(cfg: &BrowserRoutingConfig, url: &str) -> BrowserRouteMatch {
    let default_profile = if cfg.default_profile.trim().is_empty() {
        "Default".to_owned()
    } else {
        cfg.default_profile.trim().to_owned()
    };
    let fallback = || BrowserRouteMatch {
        url: url.to_owned(),
        profile: default_profile.clone(),
        zone: "default".to_owned(),
        matched_pattern: None,
    };

    let Some((host, path)) = parse_http_url(url) else {
        return fallback();
    };

    // Precedence: tier 3 (host + path prefix) > tier 2 (exact host) > tier 1 (wildcard suffix).
    let mut best: Option<((u8, usize, usize), &BrowserRouteRule, &str)> = None;
    for rule in &cfg.rules {
        if rule.profile.trim().is_empty() {
            continue;
        }
        for pat_raw in &rule.patterns {
            if let Some(score) = score_browser_pattern(pat_raw, &host, &path)
                && best.is_none_or(|(b, _, _)| score > b)
            {
                best = Some((score, rule, pat_raw.as_str()));
            }
        }
    }

    match best {
        Some((_, rule, pat)) => BrowserRouteMatch {
            url: url.to_owned(),
            profile: rule.profile.trim().to_owned(),
            zone: if rule.zone.trim().is_empty() {
                "custom".to_owned()
            } else {
                rule.zone.trim().to_owned()
            },
            matched_pattern: Some(pat.to_owned()),
        },
        None => fallback(),
    }
}

fn parse_http_url(raw: &str) -> Option<(String, String)> {
    let s = raw.trim();
    let (scheme, rest) = s.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    let auth_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..auth_end];
    let host_port = authority
        .rsplit_once('@')
        .map(|(_, h)| h)
        .unwrap_or(authority);
    let host = if host_port.starts_with('[') {
        host_port
            .find(']')
            .map(|i| &host_port[..=i])
            .unwrap_or(host_port)
    } else {
        host_port.split(':').next().unwrap_or(host_port)
    }
    .to_ascii_lowercase();
    if host.is_empty() {
        return None;
    }
    let tail = &rest[auth_end..];
    let path_end = tail.find(['?', '#']).unwrap_or(tail.len());
    let path_part = &tail[..path_end];
    let path = if path_part.is_empty() {
        "/".to_owned()
    } else {
        path_part.to_ascii_lowercase()
    };
    Some((host, path))
}

fn score_browser_pattern(pat_raw: &str, host: &str, path: &str) -> Option<(u8, usize, usize)> {
    let p = pat_raw.trim().to_ascii_lowercase();
    if p.is_empty() {
        return None;
    }
    let p = p
        .strip_prefix("https://")
        .or_else(|| p.strip_prefix("http://"))
        .unwrap_or(&p);
    let (pat_host, pat_path_raw) = match p.split_once('/') {
        Some((h, rest)) => (h, Some(format!("/{rest}"))),
        None => (p, None),
    };
    let pat_path = pat_path_raw.map(|pp| {
        let trimmed = pp.trim_end_matches("/**").trim_end_matches("/*");
        trimmed.trim_end_matches('/').to_owned()
    });
    let path_matches = match pat_path.as_deref() {
        None | Some("") => true,
        Some(prefix) => path == prefix || path.starts_with(&format!("{prefix}/")),
    };
    if !path_matches {
        return None;
    }
    let path_len = pat_path.as_deref().map_or(0, str::len);
    if let Some(suffix) = pat_host.strip_prefix("*.") {
        if suffix.is_empty() {
            return None;
        }
        let dot_suffix = format!(".{suffix}");
        if host.ends_with(&dot_suffix) && host.len() > dot_suffix.len() {
            let tier = if path_len > 0 { 3 } else { 1 };
            return Some((tier, path_len, suffix.len()));
        }
        return None;
    }
    if host == pat_host {
        let tier = if path_len > 0 { 3 } else { 2 };
        return Some((tier, path_len, pat_host.len()));
    }
    None
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DefaultsConfig {
    pub categories: BTreeMap<String, String>,
    pub mime: BTreeMap<String, String>,
    pub remove: BTreeMap<String, Vec<String>>,
    pub browser_routing: BrowserRoutingConfig,
}

impl DefaultsConfig {
    pub fn load(env: &DefaultsEnv) -> Result<Option<Self>> {
        let path = env.defaults_toml_path();
        if !path.exists() {
            return Ok(None);
        }
        let raw = std::fs::read_to_string(&path)
            .with_context(|| format!("reading {}", path.display()))?;
        let cfg: Self =
            toml::from_str(&raw).with_context(|| format!("parsing {}", path.display()))?;
        Ok(Some(cfg))
    }

    pub fn desired_mime_and_terminal(&self) -> (BTreeMap<String, String>, Option<String>) {
        let mut desired_mime = BTreeMap::new();
        let mut desired_terminal = None;
        for (cat_slug, app) in &self.categories {
            if let Some(cat) = find_category(cat_slug) {
                if cat.is_terminal {
                    desired_terminal = Some(app.clone());
                }
                for m in cat.mimes {
                    desired_mime.insert((*m).to_owned(), app.clone());
                }
            }
        }
        for (mime, app) in &self.mime {
            desired_mime.insert(mime.clone(), app.clone());
        }
        (desired_mime, desired_terminal)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DefaultsState {
    pub version: u32,
    pub applied_mime: BTreeMap<String, String>,
    pub applied_terminal: Option<String>,
}

impl Default for DefaultsState {
    fn default() -> Self {
        Self {
            version: DEFAULTS_STATE_VERSION,
            applied_mime: BTreeMap::new(),
            applied_terminal: None,
        }
    }
}

impl DefaultsState {
    pub fn load(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let bytes = serde_json::to_vec_pretty(self)?;
        session::write_atomic(path, &bytes)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum ApplyKind {
    Write,
    Unchanged,
    Conflict {
        live: String,
        last_applied: Option<String>,
    },
    SkipMissing,
    Invalid {
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplyItem {
    pub target: String,
    pub is_terminal: bool,
    pub desired: String,
    pub kind: ApplyKind,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplyPlan {
    pub items: Vec<ApplyItem>,
    pub remove_additions: Vec<(String, String)>,
    pub unknown_categories: Vec<String>,
    pub next_state: DefaultsState,
}

impl ApplyPlan {
    pub fn pending_writes(&self) -> usize {
        self.items
            .iter()
            .filter(|i| matches!(i.kind, ApplyKind::Write))
            .count()
            + self.remove_additions.len()
    }

    pub fn conflicts(&self) -> usize {
        self.items
            .iter()
            .filter(|i| matches!(i.kind, ApplyKind::Conflict { .. }))
            .count()
    }

    pub fn skipped_missing(&self) -> usize {
        self.items
            .iter()
            .filter(|i| matches!(i.kind, ApplyKind::SkipMissing))
            .count()
    }

    pub fn invalid_count(&self) -> usize {
        self.unknown_categories.len()
            + self
                .items
                .iter()
                .filter(|i| matches!(i.kind, ApplyKind::Invalid { .. }))
                .count()
    }
}

pub fn plan_apply(
    env: &DefaultsEnv,
    catalog: &DesktopCatalog,
    cfg: &DefaultsConfig,
    force: bool,
) -> Result<ApplyPlan> {
    let user_mime = MimeAppsFile::load_checked(&env.mimeapps_path())?;
    let user_term = TerminalsListFile::load_checked(&env.xdg_terminals_path())?;
    Ok(plan_apply_with_files(
        env, catalog, cfg, force, &user_mime, &user_term,
    ))
}

fn plan_apply_with_files(
    env: &DefaultsEnv,
    catalog: &DesktopCatalog,
    cfg: &DefaultsConfig,
    force: bool,
    user_mime: &MimeAppsFile,
    user_term: &TerminalsListFile,
) -> ApplyPlan {
    let prev_state = DefaultsState::load(&env.defaults_state_path());
    let mut next_state = prev_state.clone();
    let mut items = Vec::new();
    let mut unknown_categories = Vec::new();

    for cat_slug in cfg.categories.keys() {
        if find_category(cat_slug).is_none() {
            unknown_categories.push(cat_slug.clone());
        }
    }

    let (desired_mime, desired_terminal) = cfg.desired_mime_and_terminal();

    if let Some(raw_term) = desired_terminal {
        match canonical_desktop_file(&raw_term) {
            None => items.push(ApplyItem {
                target: "xdg-terminals.list".to_owned(),
                is_terminal: true,
                desired: raw_term,
                kind: ApplyKind::Invalid {
                    reason: "invalid desktop id".to_owned(),
                },
            }),
            Some(desired) => {
                if !catalog.exists_unmasked(&desired) {
                    items.push(ApplyItem {
                        target: "xdg-terminals.list".to_owned(),
                        is_terminal: true,
                        desired,
                        kind: ApplyKind::SkipMissing,
                    });
                } else {
                    let live = user_term.primary();
                    let live_broken = live.as_deref().is_some_and(|l| !catalog.exists_unmasked(l));
                    let last = prev_state.applied_terminal.as_deref();
                    let kind = if live.as_deref() == Some(desired.as_str()) {
                        next_state.applied_terminal = Some(desired.clone());
                        ApplyKind::Unchanged
                    } else if force || live.is_none() || live_broken || last == live.as_deref() {
                        next_state.applied_terminal = Some(desired.clone());
                        ApplyKind::Write
                    } else {
                        ApplyKind::Conflict {
                            live: live.unwrap_or_default(),
                            last_applied: last.map(str::to_owned),
                        }
                    };
                    items.push(ApplyItem {
                        target: "xdg-terminals.list".to_owned(),
                        is_terminal: true,
                        desired,
                        kind,
                    });
                }
            }
        }
    }

    let mut desired_canon: BTreeMap<String, String> = BTreeMap::new();
    for (mime, raw_app) in desired_mime {
        if !is_valid_mime(&mime) {
            items.push(ApplyItem {
                target: mime,
                is_terminal: false,
                desired: raw_app,
                kind: ApplyKind::Invalid {
                    reason: "invalid MIME type".to_owned(),
                },
            });
            continue;
        }
        let Some(desired) = canonical_desktop_file(&raw_app) else {
            items.push(ApplyItem {
                target: mime,
                is_terminal: false,
                desired: raw_app,
                kind: ApplyKind::Invalid {
                    reason: "invalid desktop id".to_owned(),
                },
            });
            continue;
        };
        desired_canon.insert(mime.clone(), desired.clone());
        if !catalog.exists_unmasked(&desired) {
            items.push(ApplyItem {
                target: mime,
                is_terminal: false,
                desired,
                kind: ApplyKind::SkipMissing,
            });
            continue;
        }
        let live = user_mime.get_default(&mime);
        let live_broken = live.as_deref().is_some_and(|l| !catalog.exists_unmasked(l));
        let last = prev_state.applied_mime.get(&mime).map(String::as_str);
        let kind = if live.as_deref() == Some(desired.as_str()) {
            next_state
                .applied_mime
                .insert(mime.clone(), desired.clone());
            ApplyKind::Unchanged
        } else if force || live.is_none() || live_broken || last == live.as_deref() {
            next_state
                .applied_mime
                .insert(mime.clone(), desired.clone());
            ApplyKind::Write
        } else {
            ApplyKind::Conflict {
                live: live.unwrap_or_default(),
                last_applied: last.map(str::to_owned),
            }
        };
        items.push(ApplyItem {
            target: mime,
            is_terminal: false,
            desired,
            kind,
        });
    }

    let mut remove_additions = Vec::new();
    for (mime, apps) in &cfg.remove {
        if !is_valid_mime(mime) {
            items.push(ApplyItem {
                target: mime.clone(),
                is_terminal: false,
                desired: apps.join(";"),
                kind: ApplyKind::Invalid {
                    reason: "invalid MIME type in [remove]".to_owned(),
                },
            });
            continue;
        }
        let existing = user_mime.get_list(SEC_REMOVED, mime);
        for raw_app in apps {
            let Some(app) = canonical_desktop_file(raw_app) else {
                items.push(ApplyItem {
                    target: mime.clone(),
                    is_terminal: false,
                    desired: raw_app.clone(),
                    kind: ApplyKind::Invalid {
                        reason: "invalid desktop id in [remove]".to_owned(),
                    },
                });
                continue;
            };
            if desired_canon.get(mime).is_some_and(|d| d == &app) {
                items.push(ApplyItem {
                    target: mime.clone(),
                    is_terminal: false,
                    desired: app,
                    kind: ApplyKind::Invalid {
                        reason: "app is both default and in [remove]".to_owned(),
                    },
                });
                continue;
            }
            if !existing.contains(&app)
                && !remove_additions.iter().any(|(m, a)| m == mime && a == &app)
            {
                remove_additions.push((mime.clone(), app));
            }
        }
    }

    ApplyPlan {
        items,
        remove_additions,
        unknown_categories,
        next_state,
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ApplyResult {
    pub wrote_mime: usize,
    pub wrote_terminal: bool,
    pub added_removed_assoc: usize,
    pub conflicts: usize,
    pub skipped_missing: usize,
    pub invalid: usize,
}

pub fn execute_apply(env: &DefaultsEnv, plan: &ApplyPlan) -> Result<ApplyResult> {
    let mime_path = env.mimeapps_path();
    let term_path = env.xdg_terminals_path();
    let mut mime_file = MimeAppsFile::load_checked(&mime_path)?;
    let mut term_file = TerminalsListFile::load_checked(&term_path)?;
    let mut result = ApplyResult {
        conflicts: plan.conflicts(),
        skipped_missing: plan.skipped_missing(),
        invalid: plan.invalid_count(),
        ..Default::default()
    };

    for item in &plan.items {
        if !matches!(item.kind, ApplyKind::Write) {
            continue;
        }
        if item.is_terminal {
            term_file.set_primary(&item.desired);
            result.wrote_terminal = true;
        } else {
            mime_file.set_default(&item.target, &item.desired);
            result.wrote_mime += 1;
        }
    }
    for (mime, app) in &plan.remove_additions {
        if mime_file.add_removed(mime, app) {
            result.added_removed_assoc += 1;
        }
    }

    if result.wrote_mime > 0 || result.added_removed_assoc > 0 {
        mime_file.save(&mime_path)?;
    }
    if result.wrote_terminal {
        term_file.save(&term_path)?;
    }
    plan.next_state.save(&env.defaults_state_path())?;
    Ok(result)
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PruneEntry {
    pub file: PathBuf,
    pub section: String,
    pub key: String,
    pub app: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PruneReport {
    pub dry_run: bool,
    pub removed: Vec<PruneEntry>,
}

pub fn prune(env: &DefaultsEnv, catalog: &DesktopCatalog, dry_run: bool) -> Result<PruneReport> {
    let mime_path = env.mimeapps_path();
    let term_path = env.xdg_terminals_path();
    let mut removed = Vec::new();

    if mime_path.exists() {
        let mut mf = MimeAppsFile::load_checked(&mime_path)?;
        // Only prune missing/masked files; ignore OnlyShowIn/NotShowIn and never touch SEC_REMOVED.
        let dead = mf.prune_missing(|app| catalog.exists_unmasked(app));
        if !dead.is_empty() {
            for (section, key, app) in dead {
                removed.push(PruneEntry {
                    file: mime_path.clone(),
                    section,
                    key,
                    app,
                });
            }
            if !dry_run {
                mf.save(&mime_path)?;
            }
        }
    }

    if term_path.exists() {
        let mut tf = TerminalsListFile::load_checked(&term_path)?;
        let dead = tf.prune_missing(|app| catalog.exists_unmasked(app));
        if !dead.is_empty() {
            for app in dead {
                removed.push(PruneEntry {
                    file: term_path.clone(),
                    section: "xdg-terminals.list".to_owned(),
                    key: "terminal".to_owned(),
                    app,
                });
            }
            if !dry_run {
                tf.save(&term_path)?;
            }
        }
    }

    Ok(PruneReport { dry_run, removed })
}

pub fn write_mime_default_direct(env: &DefaultsEnv, mime: &str, desktop_file: &str) -> Result<()> {
    if !is_valid_mime(mime) {
        bail!("invalid MIME type '{mime}'");
    }
    let canon = canonical_desktop_file(desktop_file)
        .ok_or_else(|| anyhow::anyhow!("invalid desktop id '{desktop_file}'"))?;
    let path = env.mimeapps_path();
    let mut mf = MimeAppsFile::load_checked(&path)?;
    mf.set_default(mime, &canon);
    mf.save(&path)
}

fn find_preceding_alias_key(
    mf: &MimeAppsFile,
    aliases: &MimeAliases,
    mime: &str,
    winning_app: &str,
) -> Option<String> {
    let eqs = aliases.equivalents(mime);
    if eqs.is_empty() {
        return None;
    }
    for line in &mf.lines {
        if let MimeLine::Entry {
            section,
            key,
            values,
            ..
        } = line
            && section == SEC_DEFAULT
        {
            if key == mime {
                break;
            }
            if eqs.iter().any(|eq| eq == key) && values.iter().any(|v| v == winning_app) {
                return Some(key.clone());
            }
        }
    }
    None
}

pub fn set_mime_default(
    env: &DefaultsEnv,
    catalog: &DesktopCatalog,
    mime: &str,
    desktop_id: &str,
    allow_missing: bool,
) -> Result<Vec<String>> {
    if !is_valid_mime(mime) {
        bail!("invalid MIME type '{mime}'");
    }
    let canon = canonical_desktop_file(desktop_id)
        .ok_or_else(|| anyhow::anyhow!("invalid desktop id '{desktop_id}'"))?;
    if !allow_missing && !catalog.exists_unmasked(&canon) {
        bail!("desktop entry '{canon}' is not installed (pass --allow-missing to override)");
    }
    write_mime_default_direct(env, mime, &canon)?;
    let mut warnings = Vec::new();
    let loaded = load_preloaded_defaults(env);
    let res = resolve_mime_preloaded(catalog, &loaded, mime);
    if let Some((p, shadow_app)) = res.shadowed_by_desktop {
        warnings.push(format!(
            "{} shadows {} with {shadow_app}",
            p.display(),
            env.mimeapps_path().display()
        ));
    } else if res.effective.as_deref() != Some(canon.as_str()) {
        let got = res.effective.as_deref().unwrap_or("unset");
        let mf = MimeAppsFile::load(&env.mimeapps_path());
        if let Some(alias_key) = find_preceding_alias_key(&mf, &loaded.aliases, mime, got) {
            warnings.push(format!(
                "effective handler for {mime} is '{got}' instead of '{canon}' (alias '{alias_key}' in {} precedes {mime})",
                env.mimeapps_path().display()
            ));
        } else {
            warnings.push(format!(
                "effective handler for {mime} is '{got}' instead of '{canon}'"
            ));
        }
    }
    Ok(warnings)
}

pub fn set_category_default(
    env: &DefaultsEnv,
    catalog: &DesktopCatalog,
    cat_slug: &str,
    desktop_id: &str,
    allow_missing: bool,
) -> Result<Vec<String>> {
    let cat =
        find_category(cat_slug).ok_or_else(|| anyhow::anyhow!("unknown category '{cat_slug}'"))?;
    let canon = canonical_desktop_file(desktop_id)
        .ok_or_else(|| anyhow::anyhow!("invalid desktop id '{desktop_id}'"))?;
    if !allow_missing && !catalog.exists_unmasked(&canon) {
        bail!("desktop entry '{canon}' is not installed (pass --allow-missing to override)");
    }
    let mime_path = env.mimeapps_path();
    let mut mf = MimeAppsFile::load_checked(&mime_path)?;
    if cat.is_terminal {
        let term_path = env.xdg_terminals_path();
        let mut tf = TerminalsListFile::load_checked(&term_path)?;
        tf.set_primary(&canon);
        tf.save(&term_path)?;
    }
    for m in cat.mimes {
        mf.set_default(m, &canon);
    }
    mf.save(&mime_path)?;
    let mut warnings = Vec::new();
    if cat.is_terminal
        && let Some(entry) = catalog.get(&canon)
        && !entry
            .categories
            .iter()
            .any(|c| c.eq_ignore_ascii_case("TerminalEmulator"))
    {
        warnings.push(format!(
            "'{canon}' does not declare the TerminalEmulator category"
        ));
    }
    let loaded = load_preloaded_defaults(env);
    if cat.is_terminal {
        let tr = resolve_terminal_preloaded(env, catalog);
        if let Some((p, shadow_app)) = tr.shadowed_by_desktop {
            warnings.push(format!(
                "{} shadows {} with {shadow_app}",
                p.display(),
                env.xdg_terminals_path().display()
            ));
        } else if tr.effective.as_deref() != Some(canon.as_str()) {
            let got = tr.effective.as_deref().unwrap_or("unset");
            warnings.push(format!(
                "effective handler for {} is '{got}' instead of '{canon}'",
                cat.slug
            ));
        }
    }
    for m in cat.mimes {
        let mres = resolve_mime_preloaded(catalog, &loaded, m);
        if let Some((p, shadow_app)) = mres.shadowed_by_desktop {
            warnings.push(format!(
                "{} shadows {} ({m}) with {shadow_app}",
                p.display(),
                mime_path.display()
            ));
        } else if mres.effective.as_deref() != Some(canon.as_str()) {
            let got = mres.effective.as_deref().unwrap_or("unset");
            if let Some(alias_key) = find_preceding_alias_key(&mf, &loaded.aliases, m, got) {
                warnings.push(format!(
                    "effective handler for {m} is '{got}' instead of '{canon}' (alias '{alias_key}' in {} precedes {m})",
                    mime_path.display()
                ));
            } else {
                warnings.push(format!(
                    "effective handler for {m} is '{got}' instead of '{canon}'"
                ));
            }
        }
    }
    Ok(warnings)
}

/// Exports `defaults.toml` preserving exact current behavior: emits a
/// `[categories]` entry only when EVERY MIME in that category has an explicit
/// default in user `mimeapps.list` (or `xdg-terminals.list` for terminal) equal
/// to the effective handler. Fails if user files are unreadable.
pub fn export_toml(env: &DefaultsEnv, catalog: &DesktopCatalog) -> Result<String> {
    let mut cfg = DefaultsConfig::default();
    let mut covered_mimes = HashSet::new();
    let mf = MimeAppsFile::load_checked(&env.mimeapps_path())?;
    let tf = TerminalsListFile::load_checked(&env.xdg_terminals_path())?;
    let loaded = load_preloaded_defaults(env);

    for cat in CATEGORIES {
        let st = resolve_category_preloaded(env, catalog, &loaded, cat);
        let Some(eff) = st.effective.as_deref() else {
            continue;
        };
        if st.health != CategoryHealth::Ok {
            continue;
        }
        let all_explicit_user = if cat.is_terminal {
            tf.primary().as_deref() == Some(eff)
                && cat
                    .mimes
                    .iter()
                    .all(|m| mf.get_default(m).as_deref() == Some(eff))
        } else {
            st.handlers.len() == 1
                && st
                    .handlers
                    .get(eff)
                    .is_some_and(|v| v.len() == cat.mimes.len())
                && cat
                    .mimes
                    .iter()
                    .all(|m| mf.get_default(m).as_deref() == Some(eff))
        };
        if all_explicit_user {
            cfg.categories.insert(cat.slug.to_owned(), eff.to_owned());
            for m in cat.mimes {
                covered_mimes.insert((*m).to_owned());
            }
        }
    }
    for (mime, apps) in mf.all_entries_in_section(SEC_DEFAULT) {
        let Some(first) = apps.first() else {
            continue;
        };
        if !catalog.exists_unmasked(first) {
            continue;
        }
        if covered_mimes.contains(&mime) {
            let matches_cat = CATEGORIES.iter().any(|c| {
                c.mimes.contains(&mime.as_str())
                    && cfg.categories.get(c.slug).is_some_and(|a| a == first)
            });
            if matches_cat {
                continue;
            }
        }
        cfg.mime.insert(mime, first.clone());
    }
    let (desired_mime, _) = cfg.desired_mime_and_terminal();
    for (mime, apps) in mf.all_entries_in_section(SEC_REMOVED) {
        let desired_for_mime = desired_mime
            .get(&mime)
            .and_then(|d| canonical_desktop_file(d));
        let filtered: Vec<String> = apps
            .into_iter()
            .filter(|a| {
                let ca = canonical_desktop_file(a);
                !(desired_for_mime.is_some() && ca == desired_for_mime)
            })
            .collect();
        if !filtered.is_empty() {
            cfg.remove.insert(mime, filtered);
        }
    }
    Ok(toml::to_string_pretty(&cfg)?)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueSeverity {
    Warn,
    Fail,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueKind {
    DeadDefault,
    DeadAdded,
    DeadTerminal,
    Shadowed,
    BrokenCategory,
    SplitCategory,
    UnsetCategory,
    SchemeIssue,
    Drift,
    Conflict,
    InvalidConfig,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditIssue {
    pub severity: IssueSeverity,
    pub kind: IssueKind,
    pub target: String,
    pub message: String,
    pub fix: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DefaultsAudit {
    pub issues: Vec<AuditIssue>,
    pub categories: Vec<CategoryStatus>,
    pub dead_count: usize,
    pub shadow_count: usize,
    pub drift_count: usize,
    pub conflict_count: usize,
}

impl DefaultsAudit {
    pub fn ok(&self) -> bool {
        self.issues.is_empty()
    }
}

pub fn audit_defaults(
    env: &DefaultsEnv,
    catalog: &DesktopCatalog,
    cfg: Option<&DefaultsConfig>,
) -> DefaultsAudit {
    audit_defaults_with_cfg_error(env, catalog, cfg, None)
}

pub fn audit_defaults_with_cfg_error(
    env: &DefaultsEnv,
    catalog: &DesktopCatalog,
    cfg: Option<&DefaultsConfig>,
    cfg_error: Option<&str>,
) -> DefaultsAudit {
    let mut audit = DefaultsAudit::default();

    let user_mime = match MimeAppsFile::load_checked(&env.mimeapps_path()) {
        Ok(f) => f,
        Err(e) => {
            audit.issues.push(AuditIssue {
                severity: IssueSeverity::Fail,
                kind: IssueKind::InvalidConfig,
                target: "mimeapps.list".to_owned(),
                message: format!("cannot read mimeapps.list: {e:#}"),
                fix: format!("fix {}", env.mimeapps_path().display()),
            });
            MimeAppsFile::default()
        }
    };
    let user_term = match TerminalsListFile::load_checked(&env.xdg_terminals_path()) {
        Ok(f) => f,
        Err(e) => {
            audit.issues.push(AuditIssue {
                severity: IssueSeverity::Fail,
                kind: IssueKind::InvalidConfig,
                target: "xdg-terminals.list".to_owned(),
                message: format!("cannot read xdg-terminals.list: {e:#}"),
                fix: format!("fix {}", env.xdg_terminals_path().display()),
            });
            TerminalsListFile::default()
        }
    };

    if let Some(err) = cfg_error {
        audit.issues.push(AuditIssue {
            severity: IssueSeverity::Fail,
            kind: IssueKind::InvalidConfig,
            target: "defaults.toml".to_owned(),
            message: format!("invalid defaults.toml: {err}"),
            fix: format!("edit {}", env.defaults_toml_path().display()),
        });
    }

    // Dead defaults and added associations in user mimeapps.list.
    // Match prune's rule: only flag entries that do not exist or are masked.
    for (mime, apps) in user_mime.all_entries_in_section(SEC_DEFAULT) {
        for app in apps {
            if !catalog.exists_unmasked(&app) {
                audit.dead_count += 1;
                audit.issues.push(AuditIssue {
                    severity: IssueSeverity::Fail,
                    kind: IssueKind::DeadDefault,
                    target: mime.clone(),
                    message: format!("default '{app}' for {mime} is missing or hidden"),
                    fix: "lamproom defaults prune".to_owned(),
                });
            }
        }
    }
    for (mime, apps) in user_mime.all_entries_in_section(SEC_ADDED) {
        for app in apps {
            if !catalog.exists_unmasked(&app) {
                audit.dead_count += 1;
                audit.issues.push(AuditIssue {
                    severity: IssueSeverity::Warn,
                    kind: IssueKind::DeadAdded,
                    target: mime.clone(),
                    message: format!("added association '{app}' for {mime} is missing or hidden"),
                    fix: "lamproom defaults prune".to_owned(),
                });
            }
        }
    }
    for spec in user_term.parsed_entries() {
        if spec.prefix == Some('-') {
            continue;
        }
        if !catalog.exists_unmasked(&spec.desktop_file) {
            audit.dead_count += 1;
            audit.issues.push(AuditIssue {
                severity: IssueSeverity::Fail,
                kind: IssueKind::DeadTerminal,
                target: "xdg-terminals.list".to_owned(),
                message: format!(
                    "terminal '{}' in xdg-terminals.list is missing or hidden",
                    spec.desktop_file
                ),
                fix: "lamproom defaults prune".to_owned(),
            });
        }
    }

    // Desktop-specific shadow overrides in $XDG_CONFIG_HOME.
    let mut seen_shadows = HashSet::new();
    for path in env.desktop_mimeapps_paths() {
        if !path.exists() {
            continue;
        }
        let df = MimeAppsFile::load(&path);
        for (mime, dapps) in df.all_entries_in_section(SEC_DEFAULT) {
            let Some(dapp) = dapps.iter().find(|a| catalog.exists_unmasked(a)) else {
                continue;
            };
            let uapps = user_mime.get_list(SEC_DEFAULT, &mime);
            if let Some(uapp) = uapps.iter().find(|a| catalog.exists_unmasked(a))
                && dapp != uapp
                && seen_shadows.insert((path.clone(), mime.clone()))
            {
                audit.shadow_count += 1;
                audit.issues.push(AuditIssue {
                    severity: IssueSeverity::Warn,
                    kind: IssueKind::Shadowed,
                    target: mime.clone(),
                    message: format!(
                        "{} overrides {mime} ({dapp} instead of {uapp})",
                        path.file_name()
                            .and_then(|s| s.to_str())
                            .unwrap_or("desktop-mimeapps.list")
                    ),
                    fix: format!("edit {}", path.display()),
                });
            }
        }
    }
    for path in env.desktop_terminals_paths() {
        if !path.exists() {
            continue;
        }
        let dtf = TerminalsListFile::load(&path);
        let dapps = dtf.entries();
        let Some(dapp) = dapps.iter().find(|a| catalog.exists_unmasked(a)) else {
            continue;
        };
        let uapps = user_term.entries();
        if let Some(uapp) = uapps.iter().find(|a| catalog.exists_unmasked(a))
            && dapp != uapp
            && seen_shadows.insert((path.clone(), "xdg-terminals.list".to_owned()))
        {
            audit.shadow_count += 1;
            audit.issues.push(AuditIssue {
                severity: IssueSeverity::Warn,
                kind: IssueKind::Shadowed,
                target: "xdg-terminals.list".to_owned(),
                message: format!(
                    "{} overrides xdg-terminals.list ({dapp} instead of {uapp})",
                    path.file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("desktop-xdg-terminals.list")
                ),
                fix: format!("edit {}", path.display()),
            });
        }
    }

    // Preload precedence files, caches, and MIME aliases once for all categories + schemes.
    let loaded = load_preloaded_defaults(env);

    for cat in CATEGORIES {
        let st = resolve_category_preloaded(env, catalog, &loaded, cat);
        match st.health {
            CategoryHealth::Broken => {
                let user_mime_p = env.mimeapps_path();
                let user_term_p = env.xdg_terminals_path();
                let fix = if let Some((other_p, _)) = st
                    .dead_defaults
                    .iter()
                    .find(|(p, _)| p != &user_mime_p && p != &user_term_p)
                {
                    format!("edit {}", other_p.display())
                } else {
                    format!("lamproom defaults set {} <app.desktop>", cat.slug)
                };
                audit.issues.push(AuditIssue {
                    severity: IssueSeverity::Fail,
                    kind: IssueKind::BrokenCategory,
                    target: cat.slug.to_owned(),
                    message: format!("{} has missing handler(s)", cat.label),
                    fix,
                });
            }
            CategoryHealth::Split => {
                let list: Vec<String> = st.handlers.keys().cloned().collect();
                audit.issues.push(AuditIssue {
                    severity: IssueSeverity::Warn,
                    kind: IssueKind::SplitCategory,
                    target: cat.slug.to_owned(),
                    message: if list.len() <= 1 {
                        format!(
                            "{} is partially unset (some types have no direct handler)",
                            cat.label
                        )
                    } else {
                        format!("{} is split across {}", cat.label, list.join(", "))
                    },
                    fix: format!("lamproom defaults set {} <app.desktop>", cat.slug),
                });
            }
            CategoryHealth::Unset => {
                audit.issues.push(AuditIssue {
                    severity: IssueSeverity::Warn,
                    kind: IssueKind::UnsetCategory,
                    target: cat.slug.to_owned(),
                    message: format!("{} has no handler", cat.label),
                    fix: format!("lamproom defaults set {} <app.desktop>", cat.slug),
                });
            }
            CategoryHealth::Ok | CategoryHealth::Fallback => {}
        }
        audit.categories.push(st);
    }

    // Extra URI scheme checks (steam when installed, magnet if configured).
    if catalog.is_installed("steam.desktop", &env.desktops) {
        let steam = resolve_mime_preloaded(catalog, &loaded, "x-scheme-handler/steam");
        if steam.effective.is_none() || !steam.dead_defaults.is_empty() {
            audit.issues.push(AuditIssue {
                severity: IssueSeverity::Warn,
                kind: IssueKind::SchemeIssue,
                target: "x-scheme-handler/steam".to_owned(),
                message: "steam.desktop is installed but x-scheme-handler/steam is unset or broken"
                    .to_owned(),
                fix: "lamproom defaults set x-scheme-handler/steam steam.desktop".to_owned(),
            });
        }
    }
    let magnet = resolve_mime_preloaded(catalog, &loaded, "x-scheme-handler/magnet");
    if !magnet.dead_defaults.is_empty() {
        audit.issues.push(AuditIssue {
            severity: IssueSeverity::Warn,
            kind: IssueKind::SchemeIssue,
            target: "x-scheme-handler/magnet".to_owned(),
            message: "x-scheme-handler/magnet points to a missing handler".to_owned(),
            fix: "lamproom defaults prune".to_owned(),
        });
    }

    // Drift & manual-tweak conflicts vs defaults.toml.
    if let Some(cfg) = cfg {
        let plan = plan_apply_with_files(env, catalog, cfg, false, &user_mime, &user_term);
        for cat in &plan.unknown_categories {
            audit.issues.push(AuditIssue {
                severity: IssueSeverity::Warn,
                kind: IssueKind::InvalidConfig,
                target: cat.clone(),
                message: format!("unknown category '{cat}' in defaults.toml"),
                fix: format!("edit {}", env.defaults_toml_path().display()),
            });
        }
        for item in &plan.items {
            match &item.kind {
                ApplyKind::Write => {
                    audit.drift_count += 1;
                    audit.issues.push(AuditIssue {
                        severity: IssueSeverity::Warn,
                        kind: IssueKind::Drift,
                        target: item.target.clone(),
                        message: format!(
                            "defaults.toml wants {} for {}",
                            item.desired, item.target
                        ),
                        fix: "lamproom defaults apply".to_owned(),
                    });
                }
                ApplyKind::Conflict { live, .. } => {
                    audit.conflict_count += 1;
                    audit.issues.push(AuditIssue {
                        severity: IssueSeverity::Warn,
                        kind: IssueKind::Conflict,
                        target: item.target.clone(),
                        message: format!(
                            "manual override '{live}' kept for {} (defaults.toml has {})",
                            item.target, item.desired
                        ),
                        fix: "lamproom defaults apply --force".to_owned(),
                    });
                }
                ApplyKind::Invalid { reason } => {
                    audit.issues.push(AuditIssue {
                        severity: IssueSeverity::Warn,
                        kind: IssueKind::InvalidConfig,
                        target: item.target.clone(),
                        message: format!(
                            "invalid defaults.toml entry for {}: {reason}",
                            item.target
                        ),
                        fix: format!("edit {}", env.defaults_toml_path().display()),
                    });
                }
                ApplyKind::Unchanged | ApplyKind::SkipMissing => {}
            }
        }
        if !plan.remove_additions.is_empty() {
            audit.drift_count += plan.remove_additions.len();
            audit.issues.push(AuditIssue {
                severity: IssueSeverity::Warn,
                kind: IssueKind::Drift,
                target: "Removed Associations".to_owned(),
                message: format!(
                    "{} [remove] association(s) in defaults.toml not yet applied",
                    plan.remove_additions.len()
                ),
                fix: "lamproom defaults apply".to_owned(),
            });
        }
        if !cfg.browser_routing.rules.is_empty() {
            let bin = cfg.browser_routing.browser_bin.trim();
            if !bin.is_empty() {
                let bp = Path::new(bin);
                let ok = if bp.is_absolute() {
                    bp.is_file()
                } else {
                    crate::proc::find_in_path(bin).is_some()
                };
                if !ok {
                    audit.issues.push(AuditIssue {
                        severity: IssueSeverity::Fail,
                        kind: IssueKind::InvalidConfig,
                        target: "browser_routing.browser_bin".to_owned(),
                        message: format!("browser binary '{bin}' not found"),
                        fix: format!("edit {}", env.defaults_toml_path().display()),
                    });
                }
            }
            let mut checked_profiles = BTreeSet::new();
            if !cfg.browser_routing.default_profile.trim().is_empty() {
                checked_profiles.insert(cfg.browser_routing.default_profile.trim());
            }
            for rule in &cfg.browser_routing.rules {
                if !rule.profile.trim().is_empty() {
                    checked_profiles.insert(rule.profile.trim());
                }
            }
            for prof in checked_profiles {
                if !env.chrome_config_dir.join(prof).is_dir() {
                    audit.issues.push(AuditIssue {
                        severity: IssueSeverity::Warn,
                        kind: IssueKind::InvalidConfig,
                        target: format!("browser_routing.{prof}"),
                        message: format!(
                            "Chrome profile '{}' not found under {}",
                            prof,
                            env.chrome_config_dir.display()
                        ),
                        fix: "sign into the profile in Chrome or update defaults.toml".to_owned(),
                    });
                }
            }
            if cfg.categories.get("browser").map(String::as_str) != Some("lamproom-browser.desktop")
            {
                audit.issues.push(AuditIssue {
                    severity: IssueSeverity::Warn,
                    kind: IssueKind::Drift,
                    target: "browser_routing".to_owned(),
                    message: "browser_routing rules are set, but categories.browser is not lamproom-browser.desktop".to_owned(),
                    fix: "set browser = \"lamproom-browser.desktop\" in defaults.toml and run lamproom defaults apply --force".to_owned(),
                });
            }
        }
    }

    audit
}

/// Summary row for raw MIME/scheme listing in CLI and UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MimeOverviewRow {
    pub mime: String,
    pub effective: Option<String>,
    pub effective_name: Option<String>,
    pub source: MimeSource,
    pub is_user_override: bool,
    pub is_scheme: bool,
    pub has_issue: bool,
    pub shadowed_by: Option<String>,
    #[serde(default)]
    pub shadowed_user_default: Option<String>,
}

pub fn list_mime_overview(env: &DefaultsEnv, catalog: &DesktopCatalog) -> Vec<MimeOverviewRow> {
    let loaded = load_preloaded_defaults(env);
    let user_mime = MimeAppsFile::load(&env.mimeapps_path());
    let overrides = user_mime.keys_in_section(SEC_DEFAULT);
    let mut all = catalog.all_known_mimes(&env.desktops);
    for lvl in &loaded.levels {
        if let Some((_, cmap)) = &lvl.cache {
            for k in cmap.keys() {
                if is_valid_mime(k) {
                    all.insert(k.clone());
                }
            }
        }
    }
    all.extend(overrides.iter().cloned());
    for cat in CATEGORIES {
        if !cat.is_terminal {
            for m in cat.mimes {
                all.insert((*m).to_owned());
            }
        }
    }
    let mut rows = Vec::with_capacity(all.len());
    for mime in all {
        let res = resolve_mime_preloaded(catalog, &loaded, &mime);
        let is_user_override = overrides.contains(&mime);
        let is_scheme = mime.starts_with("x-scheme-handler/");
        let has_issue = !res.dead_defaults.is_empty()
            || res.shadowed_by_desktop.is_some()
            || (is_user_override && res.effective.is_none());
        let shadowed_by = res.shadowed_by_desktop.map(|(p, _)| {
            p.file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("desktop-mimeapps.list")
                .to_owned()
        });
        rows.push(MimeOverviewRow {
            mime,
            effective: res.effective,
            effective_name: res.effective_name,
            source: res.source,
            is_user_override,
            is_scheme,
            has_issue,
            shadowed_by,
            shadowed_user_default: res.shadowed_user_default,
        });
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn make_temp_env(tag: &str) -> (PathBuf, DefaultsEnv) {
        static CTR: AtomicU64 = AtomicU64::new(0);
        let n = CTR.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("depot-defaults-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let config_home = root.join("config");
        let state_home = root.join("state");
        let data_home = root.join("data");
        let sys_data = root.join("sysdata");
        let sys_cfg = root.join("syscfg");
        for d in [
            config_home.clone(),
            state_home.clone(),
            data_home.join("applications"),
            sys_data.join("applications"),
            sys_cfg.clone(),
        ] {
            std::fs::create_dir_all(d).unwrap();
        }
        let chrome_config_dir = config_home.join("google-chrome");
        let env = DefaultsEnv {
            config_home,
            state_home,
            data_dirs: vec![data_home, sys_data],
            config_dirs: vec![sys_cfg],
            desktops: vec!["niri".to_owned()],
            defaults_config_override: None,
            chrome_config_dir,
        };
        (root, env)
    }

    fn write_file(path: &Path, body: &str) {
        if let Some(p) = path.parent() {
            std::fs::create_dir_all(p).unwrap();
        }
        std::fs::write(path, body).unwrap();
    }

    #[test]
    fn desktop_id_and_mime_validation() {
        assert_eq!(
            canonical_desktop_file("kitty").as_deref(),
            Some("kitty.desktop")
        );
        assert_eq!(
            canonical_desktop_file("Foo Bar.desktop").as_deref(),
            Some("Foo Bar.desktop")
        );
        assert_eq!(
            canonical_desktop_file("okularApplication_pdf.desktop").as_deref(),
            Some("okularApplication_pdf.desktop")
        );
        assert!(canonical_desktop_file("../evil.desktop").is_none());
        assert!(canonical_desktop_file("a/b.desktop").is_none());
        assert!(canonical_desktop_file(".desktop").is_none());
        assert!(canonical_desktop_file("bad;name").is_none());
        assert!(canonical_desktop_file("bad\nname").is_none());
        assert!(is_valid_mime("application/pdf"));
        assert!(is_valid_mime("x-scheme-handler/https"));
        assert!(is_valid_mime("image/svg+xml"));
        assert!(!is_valid_mime("application/pdf/extra"));
        assert!(!is_valid_mime("no-slash"));
        assert!(!is_valid_mime(""));
    }

    #[test]
    fn unreadable_mimeapps_aborts_writes_without_clobbering() {
        let (root, env) = make_temp_env("latin1");
        let raw_bytes: &[u8] =
            b"# \xe9 latin1 comment\n[Default Applications]\ntext/plain=a.desktop\n";
        std::fs::write(env.mimeapps_path(), raw_bytes).unwrap();
        write_file(
            &env.data_dirs[1].join("applications/a.desktop"),
            "[Desktop Entry]\nType=Application\nName=A\nExec=true\n",
        );
        let cat = DesktopCatalog::load(&env);
        assert!(set_mime_default(&env, &cat, "text/plain", "a.desktop", false).is_err());
        assert!(set_category_default(&env, &cat, "pdf", "a.desktop", false).is_err());
        assert!(prune(&env, &cat, false).is_err());
        let cfg = DefaultsConfig::default();
        assert!(plan_apply(&env, &cat, &cfg, false).is_err());
        assert_eq!(std::fs::read(env.mimeapps_path()).unwrap(), raw_bytes);
        let audit = audit_defaults(&env, &cat, None);
        assert!(
            audit
                .issues
                .iter()
                .any(|i| i.severity == IssueSeverity::Fail && i.target == "mimeapps.list")
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn nodisplay_mime_handlers_included_and_hidden_masks_system() {
        let (root, env) = make_temp_env("catalog");
        write_file(
            &env.data_dirs[1].join("applications/okularApplication_pdf.desktop"),
            "[Desktop Entry]\nType=Application\nName=Okular PDF\nExec=okular %U\nNoDisplay=true\nMimeType=application/pdf;\n",
        );
        write_file(
            &env.data_dirs[1].join("applications/masked.desktop"),
            "[Desktop Entry]\nType=Application\nName=Masked\nExec=masked %U\nMimeType=application/pdf;\n",
        );
        write_file(
            &env.data_dirs[0].join("applications/masked.desktop"),
            "[Desktop Entry]\nType=Application\nName=Masked\nHidden=true\n",
        );
        let cat = DesktopCatalog::load(&env);
        assert!(cat.is_installed("okularApplication_pdf.desktop", &env.desktops));
        assert!(!cat.is_installed("masked.desktop", &env.desktops));
        assert!(!cat.exists_unmasked("masked.desktop"));
        let pdf_apps: Vec<&str> = cat
            .candidates_for_mime("application/pdf", &env.desktops)
            .iter()
            .map(|e| e.desktop_file.as_str())
            .collect();
        assert_eq!(pdf_apps, vec!["okularApplication_pdf.desktop"]);
        assert!(cat.all_visible_apps(&env.desktops).is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn precedence_desktop_specific_ignores_added_removed_and_no_false_shadow() {
        let (root, env) = make_temp_env("prec");
        for (id, mime) in [
            ("alpha.desktop", "application/pdf"),
            ("beta.desktop", "application/pdf"),
            ("gamma.desktop", "text/plain"),
            ("mine.desktop", "audio/mpeg"),
        ] {
            write_file(
                &env.data_dirs[1].join("applications").join(id),
                &format!(
                    "[Desktop Entry]\nType=Application\nName={id}\nExec=true\nMimeType={mime};\n"
                ),
            );
        }
        write_file(
            &env.mimeapps_path(),
            "[Default Applications]\napplication/pdf=beta.desktop\ntext/csv=gamma.desktop\n[Removed Associations]\ntext/plain=gamma.desktop;\n",
        );
        // Desktop-specific file sets Default Applications (valid), but its Removed Associations
        // must be ignored per XDG spec v1.0.1.
        write_file(
            &env.config_home.join("niri-mimeapps.list"),
            "[Default Applications]\napplication/pdf=alpha.desktop\n[Removed Associations]\nimage/png=alpha.desktop;\n",
        );
        // Lower-priority ~/.local/share/applications/niri-mimeapps.list must NOT falsely shadow ~/.config/mimeapps.list.
        write_file(
            &env.data_dirs[0].join("applications/niri-mimeapps.list"),
            "[Default Applications]\ntext/csv=alpha.desktop\n",
        );
        // System-level removal must NOT hide user data_home mimeinfo.cache handler.
        write_file(
            &env.data_dirs[0].join("applications/mimeinfo.cache"),
            "[MIME Cache]\naudio/mpeg=mine.desktop;\n",
        );
        write_file(
            &env.data_dirs[1].join("applications/mimeapps.list"),
            "[Default Applications]\napplication/pdf=evince.desktop\n[Removed Associations]\naudio/mpeg=mine.desktop;\n",
        );
        write_file(
            &env.data_dirs[1].join("applications/mimeinfo.cache"),
            "[MIME Cache]\ntext/plain=gamma.desktop;\nimage/png=alpha.desktop;\n",
        );

        let cat = DesktopCatalog::load(&env);
        let pdf = resolve_mime(&env, &cat, "application/pdf");
        assert_eq!(pdf.effective.as_deref(), Some("alpha.desktop"));
        assert!(matches!(pdf.source, MimeSource::DesktopDefault(_)));
        assert_eq!(
            pdf.shadowed_by_desktop.as_ref().map(|(_, a)| a.as_str()),
            Some("alpha.desktop")
        );
        assert_eq!(pdf.shadowed_user_default.as_deref(), Some("beta.desktop"));
        // Dead system default ranked BELOW valid winner must not break the category.
        assert!(pdf.dead_defaults.is_empty());

        // Non-desktop-specific removal in mimeapps.list DOES hide lower cache entry.
        assert_eq!(resolve_mime(&env, &cat, "text/plain").effective, None);
        // Desktop-specific removal in niri-mimeapps.list does NOT hide cache entry.
        assert_eq!(
            resolve_mime(&env, &cat, "image/png").effective.as_deref(),
            Some("alpha.desktop")
        );
        // System removal does NOT leak upward into user data_home cache.
        assert_eq!(
            resolve_mime(&env, &cat, "audio/mpeg").effective.as_deref(),
            Some("mine.desktop")
        );
        // Data-home niri-mimeapps.list does NOT shadow config-home mimeapps.list.
        let csv = resolve_mime(&env, &cat, "text/csv");
        assert_eq!(csv.effective.as_deref(), Some("gamma.desktop"));
        assert!(csv.shadowed_by_desktop.is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn default_listed_in_removed_still_wins() {
        let (root, env) = make_temp_env("def-rem");
        write_file(
            &env.data_dirs[1].join("applications/a.desktop"),
            "[Desktop Entry]\nType=Application\nName=A\nExec=true\n",
        );
        // Matches gio and xdg-mime: explicit user default wins even when also in Removed.
        write_file(
            &env.mimeapps_path(),
            "[Default Applications]\ntext/plain=a.desktop\n[Removed Associations]\ntext/plain=a.desktop;\n",
        );
        let cat = DesktopCatalog::load(&env);
        assert_eq!(
            resolve_mime(&env, &cat, "text/plain").effective.as_deref(),
            Some("a.desktop")
        );
        // System default also wins even when user has app in [Removed Associations].
        write_file(
            &env.mimeapps_path(),
            "[Removed Associations]\ntext/plain=a.desktop;\n",
        );
        write_file(
            &env.data_dirs[1].join("applications/mimeapps.list"),
            "[Default Applications]\ntext/plain=a.desktop\n",
        );
        assert_eq!(
            resolve_mime(&env, &cat, "text/plain").effective.as_deref(),
            Some("a.desktop")
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn terminal_syntax_data_path_and_safe_prune() {
        let (root, env) = make_temp_env("term-prune");
        write_file(
            &env.data_dirs[1].join("applications/kitty.desktop"),
            "[Desktop Entry]\nType=Application\nName=kitty\nExec=kitty\nCategories=TerminalEmulator;\n",
        );
        write_file(
            &env.data_dirs[1].join("applications/foot.desktop"),
            "[Desktop Entry]\nType=Application\nName=foot\nExec=foot\nCategories=TerminalEmulator;\n",
        );
        write_file(
            &env.data_dirs[1].join("applications/gnome-only.desktop"),
            "[Desktop Entry]\nType=Application\nName=GnomeOnly\nExec=true\nOnlyShowIn=GNOME;\n",
        );
        write_file(
            &env.data_dirs[1].join("applications/Foo Bar.desktop"),
            "[Desktop Entry]\nType=Application\nName=Foo Bar\nExec=true\n",
        );
        // Distro terminal default under xdg-terminal-exec/ (not applications/).
        write_file(
            &env.data_dirs[1].join("xdg-terminal-exec/xdg-terminals.list"),
            "foot.desktop\n",
        );
        write_file(
            &env.xdg_terminals_path(),
            "# comment\n/execarg_default:-e\n-xterm.desktop\n+foot.desktop\nkitty.desktop:new-window\ngone.desktop\n",
        );
        write_file(
            &env.mimeapps_path(),
            "# header comment\n[Default Applications]\ntext/plain=gnome-only.desktop\ntext/csv=Foo Bar.desktop\napplication/pdf=dead.desktop\n\n[Added Associations]\ntext/plain=vim.desktop;\n\n[Removed Associations]\ntext/plain=uninstalled-app.desktop;\n",
        );
        let cat = DesktopCatalog::load(&env);
        // Upstream xdg-terminal-exec: `+foot.desktop` and `-xterm.desktop` only affect
        // automatic fallback, so the first unprefixed entry (`kitty.desktop:new-window`) wins.
        let tr = resolve_terminal(&env, &cat);
        assert_eq!(tr.effective.as_deref(), Some("kitty.desktop"));
        assert_eq!(tr.source.label(), "xdg-terminals.list");
        assert_eq!(
            TerminalsListFile::load(&env.xdg_terminals_path())
                .primary()
                .as_deref(),
            Some("kitty.desktop")
        );

        // `-kitty.desktop` before unprefixed `kitty.desktop` does NOT block explicit selection.
        write_file(
            &env.xdg_terminals_path(),
            "-kitty.desktop\nkitty.desktop\nfoot.desktop\n",
        );
        assert_eq!(
            resolve_terminal(&env, &cat).effective.as_deref(),
            Some("kitty.desktop")
        );

        // Automatic fallback honors `-foot.desktop` and picks `kitty.desktop` as Auto.
        std::fs::remove_file(env.data_dirs[1].join("xdg-terminal-exec/xdg-terminals.list"))
            .unwrap();
        write_file(&env.xdg_terminals_path(), "-foot.desktop\n");
        let auto = resolve_terminal(&env, &cat);
        assert_eq!(auto.effective.as_deref(), Some("kitty.desktop"));
        assert!(matches!(auto.source, MimeSource::Auto(_)));
        assert_eq!(auto.source.label(), "auto");

        // Higher-priority `+foot.desktop` protects against lower `-foot.desktop`.
        write_file(
            &env.data_dirs[1].join("xdg-terminal-exec/xdg-terminals.list"),
            "-foot.desktop\n",
        );
        write_file(&env.xdg_terminals_path(), "+foot.desktop\n-kitty.desktop\n");
        let prot = resolve_terminal(&env, &cat);
        assert_eq!(prot.effective.as_deref(), Some("foot.desktop"));
        assert!(matches!(prot.source, MimeSource::Auto(_)));

        // Restore system default and rich terminal file for prune safety test.
        write_file(
            &env.data_dirs[1].join("xdg-terminal-exec/xdg-terminals.list"),
            "foot.desktop\n",
        );
        write_file(
            &env.xdg_terminals_path(),
            "# comment\n/execarg_default:-e\n-xterm.desktop\n+foot.desktop\nkitty.desktop:new-window\ngone.desktop\n",
        );
        let dry = prune(&env, &cat, true).unwrap();
        assert_eq!(dry.removed.len(), 3); // dead.desktop, vim.desktop, gone.desktop ONLY
        let applied = prune(&env, &cat, false).unwrap();
        assert_eq!(applied.removed.len(), 3);

        let mime_out = std::fs::read_to_string(env.mimeapps_path()).unwrap();
        assert!(mime_out.contains("# header comment"));
        assert!(mime_out.contains("gnome-only.desktop"));
        assert!(mime_out.contains("Foo Bar.desktop"));
        assert!(mime_out.contains("uninstalled-app.desktop"));
        assert!(!mime_out.contains("dead.desktop"));
        assert!(!mime_out.contains("vim.desktop"));

        let term_out = std::fs::read_to_string(env.xdg_terminals_path()).unwrap();
        assert!(term_out.contains("/execarg_default:-e"));
        assert!(term_out.contains("-xterm.desktop"));
        assert!(term_out.contains("+foot.desktop"));
        assert!(term_out.contains("kitty.desktop:new-window"));
        assert!(!term_out.contains("gone.desktop"));

        // Verify system xdg-terminal-exec/ path resolves when user file is absent.
        std::fs::remove_file(env.xdg_terminals_path()).unwrap();
        assert_eq!(
            resolve_terminal(&env, &cat).effective.as_deref(),
            Some("foot.desktop")
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn three_way_merge_preserves_manual_tweaks_and_flags_invalid_remove() {
        let (root, env) = make_temp_env("merge");
        for id in [
            "chrome.desktop",
            "firefox.desktop",
            "manual.desktop",
            "kitty.desktop",
        ] {
            write_file(
                &env.data_dirs[1].join("applications").join(id),
                &format!(
                    "[Desktop Entry]\nType=Application\nName={id}\nExec=true\nCategories=TerminalEmulator;\n"
                ),
            );
        }
        write_file(
            &env.mimeapps_path(),
            "# keep comment\n[Default Applications]\napplication/pdf=gone.desktop\ntext/plain=manual.desktop\ntext/html=chrome.desktop\n",
        );
        let mut prev = DefaultsState::default();
        prev.applied_mime
            .insert("text/plain".to_owned(), "chrome.desktop".to_owned());
        prev.applied_mime
            .insert("text/html".to_owned(), "chrome.desktop".to_owned());
        prev.save(&env.defaults_state_path()).unwrap();

        let mut cfg = DefaultsConfig::default();
        cfg.categories
            .insert("terminal".to_owned(), "kitty.desktop".to_owned());
        cfg.mime
            .insert("application/pdf".to_owned(), "chrome.desktop".to_owned());
        cfg.mime
            .insert("text/plain".to_owned(), "firefox.desktop".to_owned());
        cfg.mime
            .insert("text/html".to_owned(), "firefox.desktop".to_owned());
        cfg.mime
            .insert("audio/mpeg".to_owned(), "missing-player.desktop".to_owned());
        cfg.remove.insert(
            "application/pdf".to_owned(),
            vec!["manual.desktop".to_owned()],
        );
        cfg.remove
            .insert("bad-mime".to_owned(), vec!["manual.desktop".to_owned()]);
        cfg.remove
            .insert("text/plain".to_owned(), vec!["../bad.desktop".to_owned()]);

        let cat = DesktopCatalog::load(&env);
        let plan = plan_apply(&env, &cat, &cfg, false).unwrap();
        assert_eq!(plan.conflicts(), 1);
        assert_eq!(plan.skipped_missing(), 1);
        assert_eq!(plan.invalid_count(), 2);
        let res = execute_apply(&env, &plan).unwrap();
        assert!(res.wrote_terminal);
        assert_eq!(res.added_removed_assoc, 1);

        let updated = std::fs::read_to_string(env.mimeapps_path()).unwrap();
        assert!(updated.contains("# keep comment"));
        let mf = MimeAppsFile::parse(&updated);
        assert_eq!(
            mf.get_default("application/pdf").as_deref(),
            Some("chrome.desktop")
        );
        assert_eq!(
            mf.get_default("text/html").as_deref(),
            Some("firefox.desktop")
        );
        assert_eq!(
            mf.get_default("text/plain").as_deref(),
            Some("manual.desktop")
        );
        assert!(
            mf.get_list(SEC_REMOVED, "application/pdf")
                .contains(&"manual.desktop".to_owned())
        );
        assert_eq!(
            TerminalsListFile::load(&env.xdg_terminals_path())
                .primary()
                .as_deref(),
            Some("kitty.desktop")
        );
        assert_eq!(
            mf.get_default("x-scheme-handler/terminal").as_deref(),
            Some("kitty.desktop")
        );

        let forced = plan_apply(&env, &cat, &cfg, true).unwrap();
        assert_eq!(forced.conflicts(), 0);
        execute_apply(&env, &forced).unwrap();
        assert_eq!(
            MimeAppsFile::load(&env.mimeapps_path())
                .get_default("text/plain")
                .as_deref(),
            Some("firefox.desktop")
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn partial_category_is_split_and_export_round_trips_with_zero_writes() {
        let (root, env) = make_temp_env("export");
        for id in ["png.desktop", "svg.desktop"] {
            write_file(
                &env.data_dirs[1].join("applications").join(id),
                &format!("[Desktop Entry]\nType=Application\nName={id}\nExec=true\n"),
            );
        }
        write_file(
            &env.mimeapps_path(),
            "[Default Applications]\nimage/png=png.desktop\nimage/gif=png.desktop\n",
        );
        let cat = DesktopCatalog::load(&env);
        let img = resolve_category(&env, &cat, find_category("image").unwrap());
        assert_eq!(img.health, CategoryHealth::Split);

        let exported = export_toml(&env, &cat).unwrap();
        let cfg: DefaultsConfig = toml::from_str(&exported).unwrap();
        assert!(!cfg.categories.contains_key("image"));
        assert_eq!(
            cfg.mime.get("image/png").map(String::as_str),
            Some("png.desktop")
        );
        let plan = plan_apply(&env, &cat, &cfg, false).unwrap();
        assert_eq!(plan.pending_writes(), 0);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn round2_regressions_removed_system_dead_onlyshowin_export_and_terminal_roundtrip() {
        let (root, env) = make_temp_env("r2");
        for (id, body) in [
            (
                "app.desktop",
                "[Desktop Entry]\nType=Application\nName=App\nExec=true\n",
            ),
            (
                "gnome-only.desktop",
                "[Desktop Entry]\nType=Application\nName=GnomeOnly\nExec=true\nOnlyShowIn=GNOME;\n",
            ),
            (
                "kitty.desktop",
                "[Desktop Entry]\nType=Application\nName=kitty\nExec=kitty\nCategories=TerminalEmulator;\n",
            ),
        ] {
            write_file(&env.data_dirs[1].join("applications").join(id), body);
        }

        // MEDIUM #2: setting an app currently in [Removed Associations] clears it.
        write_file(
            &env.mimeapps_path(),
            "[Removed Associations]\ntext/plain=app.desktop;\n",
        );
        let cat = DesktopCatalog::load(&env);
        let warns = set_mime_default(&env, &cat, "text/plain", "app.desktop", false).unwrap();
        assert!(warns.is_empty());
        assert_eq!(
            resolve_mime(&env, &cat, "text/plain").effective.as_deref(),
            Some("app.desktop")
        );
        assert!(
            MimeAppsFile::load(&env.mimeapps_path())
                .get_list(SEC_REMOVED, "text/plain")
                .is_empty()
        );

        // Shadowed set emits a warning.
        write_file(
            &env.config_home.join("niri-mimeapps.list"),
            "[Default Applications]\ntext/plain=gnome-only.desktop\n",
        );
        let shadow_warns =
            set_mime_default(&env, &cat, "text/plain", "app.desktop", false).unwrap();
        assert!(!shadow_warns.is_empty());
        std::fs::remove_file(env.config_home.join("niri-mimeapps.list")).unwrap();

        // MEDIUM #3: dead system defaults never break a category or enter dead_defaults.
        write_file(
            &env.data_dirs[1].join("applications/mimeapps.list"),
            "[Default Applications]\napplication/pdf=notinstalled.desktop;app.desktop;\n[Added Associations]\ntext/csv=app.desktop;\n",
        );
        let pdf = resolve_category(&env, &cat, find_category("pdf").unwrap());
        assert_eq!(pdf.effective.as_deref(), Some("app.desktop"));
        assert!(pdf.dead_defaults.is_empty());
        assert_eq!(pdf.health, CategoryHealth::Ok);

        // LOW #1: lower-priority [Added Associations] never cancels user [Removed Associations].
        write_file(
            &env.mimeapps_path(),
            "[Removed Associations]\ntext/csv=app.desktop;\n",
        );
        assert_eq!(resolve_mime(&env, &cat, "text/csv").effective, None);

        // MEDIUM #4: explicit OnlyShowIn=GNOME default works under niri.
        let gw = set_mime_default(&env, &cat, "text/html", "gnome-only.desktop", false).unwrap();
        assert!(gw.is_empty());
        assert_eq!(
            resolve_mime(&env, &cat, "text/html").effective.as_deref(),
            Some("gnome-only.desktop")
        );

        // Terminal set only in xdg-terminals.list exports without duplicating category and round-trips with 0 writes.
        write_file(&env.mimeapps_path(), "");
        write_file(&env.xdg_terminals_path(), "kitty.desktop\n");
        let exported_only_term = export_toml(&env, &cat).unwrap();
        let cfg_only_term: DefaultsConfig = toml::from_str(&exported_only_term).unwrap();
        assert!(!cfg_only_term.categories.contains_key("terminal"));
        assert_eq!(
            plan_apply(&env, &cat, &cfg_only_term, false)
                .unwrap()
                .pending_writes(),
            0
        );

        // After set_category_default("terminal", ...), export sets categories.terminal without
        // duplicating x-scheme-handler/terminal in [mime], and round-trips with 0 writes.
        let tw = set_category_default(&env, &cat, "terminal", "kitty.desktop", false).unwrap();
        assert!(tw.is_empty());
        let exported = export_toml(&env, &cat).unwrap();
        let cfg: DefaultsConfig = toml::from_str(&exported).unwrap();
        assert_eq!(
            cfg.categories.get("terminal").map(String::as_str),
            Some("kitty.desktop")
        );
        assert!(!cfg.mime.contains_key("x-scheme-handler/terminal"));
        assert_eq!(
            plan_apply(&env, &cat, &cfg, false)
                .unwrap()
                .pending_writes(),
            0
        );

        // MEDIUM #7: export_toml fails on unreadable Latin-1 mimeapps.list.
        std::fs::write(env.mimeapps_path(), b"# \xe9\n").unwrap();
        assert!(export_toml(&env, &cat).is_err());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn defaults_config_rejects_unknown_fields_and_audit_reports_cfg_error() {
        let bad = "[category]\nbrowser = \"chrome.desktop\"\n";
        assert!(toml::from_str::<DefaultsConfig>(bad).is_err());

        let (root, env) = make_temp_env("audit");
        for id in ["a.desktop", "b.desktop"] {
            write_file(
                &env.data_dirs[1].join("applications").join(id),
                &format!("[Desktop Entry]\nType=Application\nName={id}\nExec=true\n"),
            );
        }
        write_file(
            &env.mimeapps_path(),
            "[Default Applications]\nimage/png=a.desktop\nimage/jpeg=b.desktop\napplication/pdf=dead.desktop\n",
        );
        let cat = DesktopCatalog::load(&env);
        let audit = audit_defaults_with_cfg_error(&env, &cat, None, Some("unknown field category"));
        assert!(audit.dead_count >= 1);
        assert!(
            audit
                .issues
                .iter()
                .any(|i| i.kind == IssueKind::InvalidConfig
                    && i.target == "defaults.toml"
                    && i.severity == IssueSeverity::Fail)
        );
        assert!(
            audit
                .issues
                .iter()
                .any(|i| i.kind == IssueKind::SplitCategory && i.target == "image")
        );
        assert!(
            audit
                .issues
                .iter()
                .any(|i| i.kind == IssueKind::DeadDefault && i.target == "application/pdf")
        );
        assert!(
            audit
                .issues
                .iter()
                .any(|i| i.kind == IssueKind::BrokenCategory && i.target == "pdf")
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn round3_regressions_apply_export_audit_terminal_and_aliases() {
        let (root, env) = make_temp_env("r3");
        for (id, body) in [
            (
                "okular.desktop",
                "[Desktop Entry]\nType=Application\nName=Okular\nExec=true\n",
            ),
            (
                "chrome.desktop",
                "[Desktop Entry]\nType=Application\nName=Chrome\nExec=true\n",
            ),
            (
                "a.desktop",
                "[Desktop Entry]\nType=Application\nName=A\nExec=true\n",
            ),
            (
                "b.desktop",
                "[Desktop Entry]\nType=Application\nName=B\nExec=true\n",
            ),
            (
                "gnome-only.desktop",
                "[Desktop Entry]\nType=Application\nName=GnomeOnly\nExec=true\nOnlyShowIn=GNOME;\n",
            ),
            (
                "kitty.desktop",
                "[Desktop Entry]\nType=Application\nName=kitty\nExec=kitty\nCategories=TerminalEmulator;\n",
            ),
            (
                "foot.desktop",
                "[Desktop Entry]\nType=Application\nName=foot\nExec=foot\nCategories=TerminalEmulator;\n",
            ),
            (
                "scheme-only-term.desktop",
                "[Desktop Entry]\nType=Application\nName=SchemeOnly\nExec=true\nMimeType=x-scheme-handler/terminal;\n",
            ),
            (
                "editor.desktop",
                "[Desktop Entry]\nType=Application\nName=Editor\nExec=true\n",
            ),
            (
                "fileroller.desktop",
                "[Desktop Entry]\nType=Application\nName=File Roller\nExec=true\nMimeType=application/x-bzip-compressed-tar;\n",
            ),
        ] {
            write_file(&env.data_dirs[1].join("applications").join(id), body);
        }
        let cat = DesktopCatalog::load(&env);

        // HIGH #1: non-force apply keeps manual override even when desired is in [Removed Associations].
        write_file(
            &env.mimeapps_path(),
            "[Default Applications]\napplication/pdf=okular.desktop\n[Removed Associations]\napplication/pdf=chrome.desktop;\n",
        );
        let mut cfg = DefaultsConfig::default();
        cfg.mime
            .insert("application/pdf".to_owned(), "chrome.desktop".to_owned());
        let plan = plan_apply(&env, &cat, &cfg, false).unwrap();
        assert_eq!(plan.conflicts(), 1);
        assert_eq!(plan.pending_writes(), 0);
        execute_apply(&env, &plan).unwrap();
        let mf_after = MimeAppsFile::load(&env.mimeapps_path());
        assert_eq!(
            mf_after.get_default("application/pdf").as_deref(),
            Some("okular.desktop")
        );
        assert!(
            mf_after
                .get_list(SEC_REMOVED, "application/pdf")
                .contains(&"chrome.desktop".to_owned())
        );

        // MEDIUM #2: export omits default apps from [remove] and settles with 0 writes;
        // hand-crafted [mime]+[remove] conflict is flagged Invalid and skipped.
        write_file(
            &env.mimeapps_path(),
            "[Default Applications]\ntext/plain=a.desktop\n[Removed Associations]\ntext/plain=a.desktop;b.desktop;\n",
        );
        let exported = export_toml(&env, &cat).unwrap();
        let exp_cfg: DefaultsConfig = toml::from_str(&exported).unwrap();
        assert_eq!(
            exp_cfg.remove.get("text/plain"),
            Some(&vec!["b.desktop".to_owned()])
        );
        let exp_plan = plan_apply(&env, &cat, &exp_cfg, false).unwrap();
        assert_eq!(exp_plan.pending_writes(), 0);
        assert_eq!(exp_plan.invalid_count(), 0);

        let mut conflict_cfg = DefaultsConfig::default();
        conflict_cfg
            .mime
            .insert("text/plain".to_owned(), "a.desktop".to_owned());
        conflict_cfg
            .remove
            .insert("text/plain".to_owned(), vec!["a.desktop".to_owned()]);
        let conflict_plan = plan_apply(&env, &cat, &conflict_cfg, false).unwrap();
        assert_eq!(conflict_plan.invalid_count(), 1);
        assert!(conflict_plan.remove_additions.is_empty());

        // MEDIUM #3:
        // (a) shadow check inspects first exists_unmasked entry (skipping dead, honoring OnlyShowIn).
        // (b) BrokenCategory fix names the desktop-specific file when dead entry lives there.
        // (c) single-handler partially unset category says "partially unset".
        write_file(
            &env.mimeapps_path(),
            "[Default Applications]\napplication/pdf=a.desktop\nimage/png=a.desktop\n",
        );
        write_file(
            &env.config_home.join("niri-mimeapps.list"),
            "[Default Applications]\napplication/pdf=gone.desktop;gnome-only.desktop;\ntext/plain=dead.desktop\n",
        );
        let audit = audit_defaults(&env, &cat, None);
        assert!(audit.shadow_count >= 1);
        assert!(
            audit
                .issues
                .iter()
                .any(|i| i.kind == IssueKind::Shadowed && i.target == "application/pdf")
        );
        let broken = audit
            .issues
            .iter()
            .find(|i| i.kind == IssueKind::BrokenCategory && i.target == "editor")
            .expect("editor broken");
        assert!(broken.fix.starts_with("edit "));
        assert!(broken.fix.contains("niri-mimeapps.list"));
        let split_img = audit
            .issues
            .iter()
            .find(|i| i.kind == IssueKind::SplitCategory && i.target == "image")
            .expect("image split");
        assert!(split_img.message.contains("partially unset"));
        std::fs::remove_file(env.config_home.join("niri-mimeapps.list")).unwrap();

        // MEDIUM #5 + LOW #1/2/3: terminal applies both files, detects divergence as Split,
        // detects desktop terminal shadows, ignores scheme-only auto fallback, and warns on
        // non-TerminalEmulator set.
        set_category_default(&env, &cat, "terminal", "foot.desktop", false).unwrap();
        let mut tcfg = DefaultsConfig::default();
        tcfg.categories
            .insert("terminal".to_owned(), "kitty.desktop".to_owned());
        let tplan = plan_apply(&env, &cat, &tcfg, true).unwrap();
        execute_apply(&env, &tplan).unwrap();
        assert_eq!(
            TerminalsListFile::load(&env.xdg_terminals_path())
                .primary()
                .as_deref(),
            Some("kitty.desktop")
        );
        assert_eq!(
            MimeAppsFile::load(&env.mimeapps_path())
                .get_default("x-scheme-handler/terminal")
                .as_deref(),
            Some("kitty.desktop")
        );

        // Divergent terminal files report Split.
        write_file(
            &env.mimeapps_path(),
            "[Default Applications]\nx-scheme-handler/terminal=foot.desktop\n",
        );
        let tcat = resolve_category(&env, &cat, find_category("terminal").unwrap());
        assert_eq!(tcat.health, CategoryHealth::Split);
        let taudit = audit_defaults(&env, &cat, None);
        assert!(
            taudit
                .issues
                .iter()
                .any(|i| i.kind == IssueKind::SplitCategory && i.target == "terminal")
        );

        // Desktop xdg-terminals.list shadow warning names xdg-terminals.list and appears in audit.
        write_file(
            &env.config_home.join("niri-xdg-terminals.list"),
            "foot.desktop\n",
        );
        let swarns = set_category_default(&env, &cat, "terminal", "kitty.desktop", false).unwrap();
        assert!(swarns.iter().any(|w| w.contains("xdg-terminals.list")));
        let sa = audit_defaults(&env, &cat, None);
        assert!(
            sa.issues
                .iter()
                .any(|i| i.kind == IssueKind::Shadowed && i.target == "xdg-terminals.list")
        );
        std::fs::remove_file(env.config_home.join("niri-xdg-terminals.list")).unwrap();

        // Auto fallback skips scheme-only-term.desktop when TerminalEmulator entries are excluded.
        write_file(&env.mimeapps_path(), "");
        write_file(&env.xdg_terminals_path(), "-kitty.desktop\n-foot.desktop\n");
        assert_eq!(resolve_terminal(&env, &cat).effective, None);

        // Setting non-TerminalEmulator app warns.
        let ewarns = set_category_default(&env, &cat, "terminal", "editor.desktop", false).unwrap();
        assert!(ewarns.iter().any(|w| w.contains("TerminalEmulator")));

        // LOW #4 + LOW #5: Pass 2 accepts OnlyShowIn=GNOME in mimeinfo.cache, and MIME aliases
        // resolve bidirectionally (bzip2-compressed-tar <-> bzip-compressed-tar).
        write_file(
            &env.data_dirs[1].join("applications/mimeinfo.cache"),
            "[MIME Cache]\ntext/csv=gnome-only.desktop;\napplication/x-bzip-compressed-tar=fileroller.desktop;\n",
        );
        write_file(
            &env.data_dirs[1].join("mime/aliases"),
            "application/x-bzip-compressed-tar application/x-bzip2-compressed-tar\n",
        );
        assert_eq!(
            resolve_mime(&env, &cat, "text/csv").effective.as_deref(),
            Some("gnome-only.desktop")
        );
        assert_eq!(
            resolve_mime(&env, &cat, "application/x-bzip2-compressed-tar")
                .effective
                .as_deref(),
            Some("fileroller.desktop")
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn round4_regressions_alias_removals_explicit_override_shadows_and_terminal_scheme() {
        let (root, env) = make_temp_env("r4");
        for (id, body) in [
            (
                "foo.desktop",
                "[Desktop Entry]\nType=Application\nName=Foo\nExec=true\n",
            ),
            (
                "wine.desktop",
                "[Desktop Entry]\nType=Application\nName=Wine\nExec=true\n",
            ),
            (
                "neovide.desktop",
                "[Desktop Entry]\nType=Application\nName=Neovide\nExec=true\n",
            ),
            (
                "kitty.desktop",
                "[Desktop Entry]\nType=Application\nName=kitty\nExec=kitty\nCategories=TerminalEmulator;\n",
            ),
            (
                "foot.desktop",
                "[Desktop Entry]\nType=Application\nName=foot\nExec=foot\nCategories=TerminalEmulator;\n",
            ),
        ] {
            write_file(&env.data_dirs[1].join("applications").join(id), body);
        }
        let cat = DesktopCatalog::load(&env);

        // MEDIUM #1(a): [Removed Associations] on an alias hides both alias and canonical cache entries.
        write_file(
            &env.data_dirs[1].join("mime/aliases"),
            "application/javascript text/javascript\napplication/bat application/x-bat\ntext/x-msdos-batch application/x-bat\napplication/x-msdos-program application/x-bat\n",
        );
        write_file(
            &env.data_dirs[1].join("applications/mimeinfo.cache"),
            "[MIME Cache]\ntext/javascript=foo.desktop;\napplication/javascript=foo.desktop;\napplication/x-bat=wine.desktop;\napplication/x-msdos-program=wine.desktop;\n",
        );
        write_file(
            &env.mimeapps_path(),
            "[Removed Associations]\napplication/javascript=foo.desktop;\n",
        );
        assert_eq!(
            resolve_mime(&env, &cat, "application/javascript").effective,
            None
        );
        assert_eq!(resolve_mime(&env, &cat, "text/javascript").effective, None);

        // MEDIUM #1(b): explicit default on an equivalent beats cache entries on all equivalents.
        write_file(
            &env.mimeapps_path(),
            "[Default Applications]\ntext/x-msdos-batch=neovide.desktop\n",
        );
        for mime in [
            "application/bat",
            "application/x-bat",
            "application/x-msdos-program",
        ] {
            assert_eq!(
                resolve_mime(&env, &cat, mime).effective.as_deref(),
                Some("neovide.desktop"),
                "expected neovide.desktop for {mime}"
            );
        }

        // LOW #1: user-side dead first entry does not trigger false shadow warnings.
        write_file(
            &env.mimeapps_path(),
            "[Default Applications]\napplication/pdf=gone.desktop;foo.desktop\n",
        );
        write_file(
            &env.config_home.join("niri-mimeapps.list"),
            "[Default Applications]\napplication/pdf=foo.desktop\n",
        );
        write_file(&env.xdg_terminals_path(), "gone.desktop\nfoo.desktop\n");
        write_file(
            &env.config_home.join("niri-xdg-terminals.list"),
            "foo.desktop\n",
        );
        let shadow_audit = audit_defaults(&env, &cat, None);
        assert_eq!(shadow_audit.shadow_count, 0);
        assert!(
            !shadow_audit
                .issues
                .iter()
                .any(|i| i.kind == IssueKind::Shadowed)
        );
        std::fs::remove_file(env.config_home.join("niri-mimeapps.list")).unwrap();
        std::fs::remove_file(env.config_home.join("niri-xdg-terminals.list")).unwrap();
        std::fs::remove_file(env.xdg_terminals_path()).unwrap();

        // LOW #2: without xdg-terminals.list, explicit x-scheme-handler/terminal never reports Ok.
        // Auto fallback picks foot.desktop before kitty.desktop alphabetically.
        write_file(
            &env.mimeapps_path(),
            "[Default Applications]\nx-scheme-handler/terminal=kitty.desktop\n",
        );
        let t_split = resolve_category(&env, &cat, find_category("terminal").unwrap());
        assert_eq!(t_split.effective.as_deref(), Some("foot.desktop"));
        assert_eq!(t_split.health, CategoryHealth::Split);

        write_file(
            &env.mimeapps_path(),
            "[Default Applications]\nx-scheme-handler/terminal=foot.desktop\n",
        );
        let t_fb = resolve_category(&env, &cat, find_category("terminal").unwrap());
        assert_eq!(t_fb.effective.as_deref(), Some("foot.desktop"));
        assert_eq!(t_fb.health, CategoryHealth::Fallback);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn round5_regressions_merged_alias_resolution_and_terminal_fallback() {
        let (root, env) = make_temp_env("r5");
        for (id, body) in [
            (
                "foo.desktop",
                "[Desktop Entry]\nType=Application\nName=Foo\nExec=true\n",
            ),
            (
                "bar.desktop",
                "[Desktop Entry]\nType=Application\nName=Bar\nExec=true\n",
            ),
            (
                "aterm.desktop",
                "[Desktop Entry]\nType=Application\nName=ATerm\nExec=true\nCategories=TerminalEmulator;\n",
            ),
        ] {
            write_file(&env.data_dirs[1].join("applications").join(id), body);
        }
        // Higher-priority user data dir terminal sorts alphabetically after aterm.
        write_file(
            &env.data_dirs[0].join("applications/zterm.desktop"),
            "[Desktop Entry]\nType=Application\nName=ZTerm\nExec=true\nCategories=TerminalEmulator;\n",
        );
        write_file(
            &env.data_dirs[1].join("mime/aliases"),
            "application/x-pdf application/pdf\napplication/javascript text/javascript\napplication/x-x509-ca-cert application/pkix-cert\n",
        );
        let cat = DesktopCatalog::load(&env);

        // Same-tier file-order tie: earlier alias line beats later canonical line.
        write_file(
            &env.mimeapps_path(),
            "[Default Applications]\napplication/x-pdf=foo.desktop\napplication/pdf=bar.desktop\n",
        );
        assert_eq!(
            resolve_mime(&env, &cat, "application/pdf")
                .effective
                .as_deref(),
            Some("foo.desktop")
        );
        // Setting pdf when an earlier alias entry exists emits a warning and detects foo wins.
        write_file(
            &env.mimeapps_path(),
            "[Default Applications]\napplication/x-pdf=foo.desktop\n",
        );
        let pdf_warns = set_category_default(&env, &cat, "pdf", "bar.desktop", false).unwrap();
        assert!(!pdf_warns.is_empty());
        assert_eq!(
            resolve_mime(&env, &cat, "application/pdf")
                .effective
                .as_deref(),
            Some("foo.desktop")
        );

        // Tier order across aliases: ConfigUser beats lower DataDesktop.
        write_file(
            &env.mimeapps_path(),
            "[Default Applications]\ntext/javascript=foo.desktop\n",
        );
        write_file(
            &env.data_dirs[0].join("applications/niri-mimeapps.list"),
            "[Default Applications]\napplication/javascript=bar.desktop\n",
        );
        assert_eq!(
            resolve_mime(&env, &cat, "text/javascript")
                .effective
                .as_deref(),
            Some("foo.desktop")
        );
        assert_eq!(
            resolve_mime(&env, &cat, "application/javascript")
                .effective
                .as_deref(),
            Some("foo.desktop")
        );
        std::fs::remove_file(env.data_dirs[0].join("applications/niri-mimeapps.list")).unwrap();

        // [Added Associations] on alias beats mimeinfo.cache on canonical.
        write_file(
            &env.mimeapps_path(),
            "[Added Associations]\napplication/javascript=foo.desktop;\n",
        );
        write_file(
            &env.data_dirs[1].join("applications/mimeinfo.cache"),
            "[MIME Cache]\ntext/javascript=bar.desktop;\napplication/x-x509-ca-cert=bar.desktop;\n",
        );
        assert_eq!(
            resolve_mime(&env, &cat, "text/javascript")
                .effective
                .as_deref(),
            Some("foo.desktop")
        );

        // Cache directory order across aliases: user cache canonical beats system cache alias.
        write_file(&env.mimeapps_path(), "");
        write_file(
            &env.data_dirs[0].join("applications/mimeinfo.cache"),
            "[MIME Cache]\napplication/pkix-cert=foo.desktop;\n",
        );
        assert_eq!(
            resolve_mime(&env, &cat, "application/x-x509-ca-cert")
                .effective
                .as_deref(),
            Some("foo.desktop")
        );

        // LOW #2: auto terminal fallback prefers higher-priority data dir over display name.
        assert_eq!(
            resolve_terminal(&env, &cat).effective.as_deref(),
            Some("zterm.desktop")
        );

        // LOW #1: scheme-only terminal never counts as a working xdg-terminals.list handler.
        write_file(
            &env.xdg_terminals_path(),
            "-aterm.desktop\n-zterm.desktop\n",
        );
        write_file(
            &env.mimeapps_path(),
            "[Default Applications]\nx-scheme-handler/terminal=aterm.desktop\n",
        );
        assert_eq!(resolve_terminal(&env, &cat).effective, None);
        let t_unset = resolve_category(&env, &cat, find_category("terminal").unwrap());
        assert_eq!(t_unset.health, CategoryHealth::Unset);
        assert!(
            !t_unset
                .handlers
                .values()
                .any(|v| v.iter().any(|s| s == "xdg-terminals.list"))
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn round6_regressions_category_alias_warn_higher_dir_mask_nested_rank_and_aliases() {
        let (root, env) = make_temp_env("r6");
        for (id, body) in [
            (
                "foo.desktop",
                "[Desktop Entry]\nType=Application\nName=Foo\nExec=true\n",
            ),
            (
                "bar.desktop",
                "[Desktop Entry]\nType=Application\nName=Bar\nExec=true\n",
            ),
        ] {
            write_file(&env.data_dirs[1].join("applications").join(id), body);
        }
        write_file(
            &env.data_dirs[1].join("mime/aliases"),
            "audio/x-flac audio/flac\napplication/pkcs12 application/x-pkcs12\napplication/x-pkcs12 application/pkcs12\napplication/x-custom text/custom-b\n",
        );

        // Finding #1: set_category_default warns on non-primary category MIME beaten by an alias line.
        write_file(
            &env.mimeapps_path(),
            "[Default Applications]\naudio/x-flac=foo.desktop\n",
        );
        let cat = DesktopCatalog::load(&env);
        let audio_warns = set_category_default(&env, &cat, "audio", "bar.desktop", false).unwrap();
        assert!(
            audio_warns
                .iter()
                .any(|w| w.contains("audio/flac") && w.contains("audio/x-flac")),
            "expected warning mentioning audio/flac and audio/x-flac, got {audio_warns:?}"
        );

        // Finding #2: overriding bar.desktop in user data dir without regenerating cache skips
        // bar.desktop in lower-dir mimeinfo.cache and [Added Associations].
        write_file(&env.mimeapps_path(), "");
        write_file(
            &env.data_dirs[1].join("applications/mimeinfo.cache"),
            "[MIME Cache]\napplication/pdf=bar.desktop;foo.desktop;\n",
        );
        write_file(
            &env.data_dirs[1].join("applications/mimeapps.list"),
            "[Added Associations]\ntext/csv=bar.desktop;foo.desktop;\n",
        );
        write_file(
            &env.data_dirs[0].join("applications/bar.desktop"),
            "[Desktop Entry]\nType=Application\nName=Bar Override\nExec=true\n",
        );
        let cat_override = DesktopCatalog::load(&env);
        assert_eq!(
            resolve_mime(&env, &cat_override, "application/pdf")
                .effective
                .as_deref(),
            Some("foo.desktop")
        );
        assert_eq!(
            resolve_mime(&env, &cat_override, "text/csv")
                .effective
                .as_deref(),
            Some("foo.desktop")
        );

        // Finding #3: nested data dir under data_home (e.g. flatpak exports) does not inherit rank 0.
        let mut nested_env = env.clone();
        let flatpak_share = env.data_dirs[0].join("flatpak/exports/share");
        nested_env.data_dirs.push(flatpak_share.clone());
        write_file(
            &env.data_dirs[0].join("applications/zterm.desktop"),
            "[Desktop Entry]\nType=Application\nName=ZTerm\nExec=true\nCategories=TerminalEmulator;\n",
        );
        write_file(
            &flatpak_share.join("applications/aterm.desktop"),
            "[Desktop Entry]\nType=Application\nName=ATerm\nExec=true\nCategories=TerminalEmulator;\n",
        );
        let nested_cat = DesktopCatalog::load(&nested_env);
        assert_eq!(
            resolve_terminal(&nested_env, &nested_cat)
                .effective
                .as_deref(),
            Some("zterm.desktop")
        );

        // Finding #4: mutual aliases stay separate, and overridden aliases do not leak into lower buckets.
        write_file(
            &env.mimeapps_path(),
            "[Default Applications]\napplication/x-pkcs12=foo.desktop\napplication/pkcs12=bar.desktop\n",
        );
        assert_eq!(
            resolve_mime(&env, &cat, "application/pkcs12")
                .effective
                .as_deref(),
            Some("bar.desktop")
        );
        assert!(
            set_mime_default(&env, &cat, "application/pkcs12", "bar.desktop", false)
                .unwrap()
                .is_empty()
        );

        write_file(
            &env.data_dirs[0].join("mime/aliases"),
            "application/x-custom text/custom-a\n",
        );
        write_file(
            &env.mimeapps_path(),
            "[Default Applications]\napplication/x-custom=foo.desktop\n",
        );
        assert_eq!(
            resolve_mime(&env, &cat, "text/custom-a")
                .effective
                .as_deref(),
            Some("foo.desktop")
        );
        assert_eq!(resolve_mime(&env, &cat, "text/custom-b").effective, None);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn browser_routing_precedence_and_audit() {
        let cfg = BrowserRoutingConfig {
            default_profile: "Profile 3".to_owned(),
            browser_bin: "sh".to_owned(),
            rules: vec![
                BrowserRouteRule {
                    zone: "work".to_owned(),
                    profile: "Profile 1".to_owned(),
                    patterns: vec![
                        "gitlab.com/digitalturbine".to_owned(),
                        "*.atlassian.net".to_owned(),
                    ],
                },
                BrowserRouteRule {
                    zone: "personal".to_owned(),
                    profile: "Profile 3".to_owned(),
                    patterns: vec!["github.com".to_owned(), "frosty.house".to_owned()],
                },
            ],
        };
        let r1 = resolve_browser_route(&cfg, "https://gitlab.com/digitalturbine/foo");
        assert_eq!(
            (r1.profile.as_str(), r1.zone.as_str()),
            ("Profile 1", "work")
        );
        let r2 = resolve_browser_route(&cfg, "https://github.com/Lamproom/depot");
        assert_eq!(
            (r2.profile.as_str(), r2.zone.as_str()),
            ("Profile 3", "personal")
        );
        let r3 = resolve_browser_route(&cfg, "https://digital-turbine.atlassian.net/browse/DT-1");
        assert_eq!(
            (r3.profile.as_str(), r3.zone.as_str()),
            ("Profile 1", "work")
        );
        let r4 = resolve_browser_route(&cfg, "https://frosty.house/status");
        assert_eq!(
            (r4.profile.as_str(), r4.zone.as_str()),
            ("Profile 3", "personal")
        );
        let r5 = resolve_browser_route(&cfg, "https://example.org");
        assert_eq!(
            (r5.profile.as_str(), r5.zone.as_str()),
            ("Profile 3", "default")
        );
        let r6 = resolve_browser_route(&cfg, "file:///tmp/index.html");
        assert_eq!(
            (r6.profile.as_str(), r6.zone.as_str()),
            ("Profile 3", "default")
        );

        let (root, env) = make_temp_env("browser-routing");
        std::fs::create_dir_all(env.chrome_config_dir.join("Profile 1")).unwrap();
        let cat = DesktopCatalog::load(&env);
        let dcfg = DefaultsConfig {
            browser_routing: cfg,
            ..Default::default()
        };
        let audit = audit_defaults(&env, &cat, Some(&dcfg));
        assert!(
            audit
                .issues
                .iter()
                .any(|i| i.target == "browser_routing.Profile 3")
        );
        assert!(audit.issues.iter().any(|i| i.target == "browser_routing"));
        let _ = std::fs::remove_dir_all(&root);
    }
}

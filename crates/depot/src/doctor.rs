//! `lamproom doctor [--json] [--fast] [--mime] [--app <id>]`

use crate::proc;
use anyhow::{Result, bail};
use bar_anchor::catalog::{self, AppSpec};
use bar_anchor::palette;
use serde::Serialize;
use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Ok,
    Warn,
    Fail,
    Info,
}

#[derive(Debug, Clone, Serialize)]
pub struct Check {
    pub name: String,
    pub level: Level,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct AppCheck {
    pub id: String,
    pub name: String,
    pub command: String,
    pub level: Level,
    pub duration_ms: u64,
    pub summary: String,
    pub output: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fallback_used: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DoctorReport {
    pub ok: bool,
    pub shared: Vec<Check>,
    pub apps: Vec<AppCheck>,
    pub total_ms: u64,
}

pub fn run(args: &[String]) -> Result<i32> {
    let mut as_json = false;
    let mut fast = false;
    let mut mime_only = false;
    let mut filter_app: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => as_json = true,
            "--fast" => fast = true,
            "--mime" => mime_only = true,
            "--app" => {
                i += 1;
                let Some(id) = args.get(i) else {
                    bail!("--app requires an app id");
                };
                if catalog::find(id).is_none() {
                    bail!("unknown app '{id}'");
                }
                filter_app = Some(id.clone());
            }
            "-h" | "--help" => {
                println!("usage: lamproom doctor [--json] [--fast] [--mime] [--app <id>]");
                return Ok(0);
            }
            other => bail!("unknown flag '{other}' for lamproom doctor"),
        }
        i += 1;
    }

    if mime_only {
        if fast || filter_app.is_some() {
            bail!("--mime cannot be combined with --app or --fast");
        }
        return crate::defaults_cmd::run_doctor_mime(as_json);
    }

    let t0 = Instant::now();
    let shared = if filter_app.is_none() {
        run_shared_checks()
    } else {
        Vec::new()
    };

    let selected: Vec<&'static AppSpec> = catalog::APPS
        .iter()
        .filter(|s| match filter_app.as_deref() {
            Some(f) => s.id == f,
            // Shared checks already cover depot's theme, bar host, and drawers.
            None => s.id != "depot",
        })
        .collect();

    let timeout = if fast {
        Duration::from_secs(5)
    } else {
        Duration::from_secs(10)
    };
    let apps: Vec<AppCheck> = std::thread::scope(|scope| {
        let handles: Vec<_> = selected
            .into_iter()
            .map(|spec| scope.spawn(move || check_app(spec, fast, timeout)))
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().expect("doctor worker thread panicked"))
            .collect()
    });

    let has_fail = shared.iter().any(|c| c.level == Level::Fail)
        || apps.iter().any(|a| a.level == Level::Fail);
    let report = DoctorReport {
        ok: !has_fail,
        shared,
        apps,
        total_ms: t0.elapsed().as_millis() as u64,
    };

    if as_json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print_report(&report);
    }
    Ok(if report.ok { 0 } else { 1 })
}

fn run_shared_checks() -> Vec<Check> {
    std::thread::scope(|scope| {
        let comp_h = scope.spawn(|| match bar_anchor::compositor() {
            Some(c) => Check {
                name: "compositor".into(),
                level: Level::Ok,
                detail: c.into(),
            },
            None => Check {
                name: "compositor".into(),
                level: Level::Warn,
                detail: "no Wayland compositor IPC detected".into(),
            },
        });

        let proc_h = scope.spawn(|| {
            let snap = proc::scan_snapshot();
            let mut checks = Vec::with_capacity(3);
            checks.push(match (snap.gantry_running, snap.waybar_running) {
                (true, false) => Check {
                    name: "bar host".into(),
                    level: Level::Ok,
                    detail: "gantry-bar running".into(),
                },
                (false, true) => Check {
                    name: "bar host".into(),
                    level: Level::Ok,
                    detail: "waybar running".into(),
                },
                (true, true) => Check {
                    name: "bar host".into(),
                    level: Level::Warn,
                    detail: "both gantry-bar and waybar are running".into(),
                },
                (false, false) => Check {
                    name: "bar host".into(),
                    level: Level::Warn,
                    detail: "neither gantry-bar nor waybar is running".into(),
                },
            });

            let stale = proc::find_deleted_exes(&snap.suite_procs);
            if stale.is_empty() {
                checks.push(Check {
                    name: "binaries".into(),
                    level: Level::Ok,
                    detail: "no running suite process uses a deleted binary".into(),
                });
            } else {
                let items: Vec<String> = stale
                    .iter()
                    .map(|p| format!("{}({})", p.comm, p.pid))
                    .collect();
                checks.push(Check {
                    name: "binaries".into(),
                    level: Level::Warn,
                    detail: format!("stale after upgrade (restart needed): {}", items.join(", ")),
                });
            }

            let dups = proc::find_duplicate_bars(&snap.suite_procs);
            if dups.is_empty() {
                checks.push(Check {
                    name: "bar procs".into(),
                    level: Level::Ok,
                    detail: "no duplicate `<app> bar` processes".into(),
                });
            } else {
                let parts: Vec<String> = dups
                    .iter()
                    .map(|d| {
                        let rss = proc::total_rss_kib(&d.procs) as f64 / 1024.0;
                        format!("{} x{} ({:.1} MiB)", d.app, d.procs.len(), rss)
                    })
                    .collect();
                checks.push(Check {
                    name: "bar procs".into(),
                    level: Level::Warn,
                    detail: format!("duplicate bar streams: {}", parts.join(", ")),
                });
            }
            checks
        });

        let shadow_h = scope.spawn(|| {
            let usr_bin = PathBuf::from("/usr/bin");
            let mut found = Vec::new();
            if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
                for s in proc::find_path_shadows(&home.join(".local/bin"), usr_bin.as_path()) {
                    found.push(format!("~/.local/bin/{}", s.binary));
                }
            }
            #[cfg(unix)]
            for s in proc::find_path_shadows(
                PathBuf::from("/usr/local/bin").as_path(),
                usr_bin.as_path(),
            ) {
                found.push(format!("/usr/local/bin/{}", s.binary));
            }
            Some(if found.is_empty() {
                Check {
                    name: "PATH shadow".into(),
                    level: Level::Ok,
                    detail: "no ~/.local/bin or /usr/local/bin binaries shadow /usr/bin".into(),
                }
            } else {
                Check {
                    name: "PATH shadow".into(),
                    level: Level::Warn,
                    detail: format!("shadows /usr/bin: {}", found.join(", ")),
                }
            })
        });

        let theme_h = scope.spawn(|| {
            let theme_id = palette::active_theme();
            let json_ok = palette::theme_json_path().is_some_and(|p| p.exists());
            let css_ok = palette::theme_css_path().is_some_and(|p| p.exists());
            let dp_theme = proc::detect_daypress_theme();
            if json_ok && css_ok {
                let detail = match dp_theme {
                    Some(dp) if dp != theme_id => {
                        format!(
                            "bar-anchor={}, daypress={} (run `lamproom theme {}` to sync)",
                            theme_id.as_str(),
                            dp.as_str(),
                            theme_id.as_str()
                        )
                    }
                    Some(dp) => format!("synced ({})", dp.as_str()),
                    None => format!("active ({})", theme_id.as_str()),
                };
                Check {
                    name: "theme".into(),
                    level: if dp_theme.is_some_and(|d| d != theme_id) {
                        Level::Warn
                    } else {
                        Level::Ok
                    },
                    detail,
                }
            } else {
                Check {
                    name: "theme".into(),
                    level: Level::Info,
                    detail: format!(
                        "default ({}); run `lamproom theme nord` to write shared files",
                        theme_id.as_str()
                    ),
                }
            }
        });

        let drawers_h = scope.spawn(|| {
            let dir = proc::drawer_socket_dir()?;
            let rd = std::fs::read_dir(&dir).ok()?;
            let mut stale_socks = Vec::new();
            for entry in rd.flatten() {
                let path = entry.path();
                if path.extension().and_then(|s| s.to_str()) == Some("sock")
                    && !proc::socket_alive(&path)
                    && let Some(name) = path.file_name().and_then(|s| s.to_str())
                {
                    stale_socks.push(name.to_owned());
                }
            }
            stale_socks.sort();
            Some(if stale_socks.is_empty() {
                Check {
                    name: "drawers".into(),
                    level: Level::Ok,
                    detail: "no stale drawer sockets".into(),
                }
            } else {
                Check {
                    name: "drawers".into(),
                    level: Level::Warn,
                    detail: format!("stale sockets: {}", stale_socks.join(", ")),
                }
            })
        });

        #[cfg(target_os = "linux")]
        let systemd_h = scope.spawn(|| {
            let out_cmd = Command::new("systemctl")
                .args(["--user", "--failed", "--no-legend", "--plain"])
                .output()
                .ok()?;
            if !out_cmd.status.success() {
                return None;
            }
            let failed_units: Vec<String> = String::from_utf8_lossy(&out_cmd.stdout)
                .lines()
                .filter_map(|line| {
                    let unit = line.split_whitespace().next()?;
                    catalog::APPS
                        .iter()
                        .any(|s| s.service == Some(unit))
                        .then(|| unit.to_owned())
                })
                .collect();
            Some(if failed_units.is_empty() {
                Check {
                    name: "systemd".into(),
                    level: Level::Ok,
                    detail: "no failed suite user units".into(),
                }
            } else {
                Check {
                    name: "systemd".into(),
                    level: Level::Fail,
                    detail: format!("failed user units: {}", failed_units.join(", ")),
                }
            })
        });

        #[cfg(target_os = "linux")]
        let polkit_h = scope.spawn(check_polkit);

        #[cfg(target_os = "linux")]
        let portal_h = scope.spawn(check_portals);

        #[cfg(target_os = "linux")]
        let session_h = scope.spawn(check_session_health);

        #[cfg(target_os = "linux")]
        let hw_h = scope.spawn(check_hardware);

        let defaults_h = scope.spawn(check_default_apps);
        let zones_h = scope.spawn(check_zone_hygiene);

        let mut out = Vec::with_capacity(16);
        out.push(comp_h.join().expect("compositor check panicked"));
        out.extend(proc_h.join().expect("proc check panicked"));
        if let Some(c) = shadow_h.join().expect("PATH shadow check panicked") {
            out.push(c);
        }
        out.push(theme_h.join().expect("theme check panicked"));
        if let Some(c) = drawers_h.join().expect("drawers check panicked") {
            out.push(c);
        }
        #[cfg(target_os = "linux")]
        if let Some(c) = systemd_h.join().expect("systemd check panicked") {
            out.push(c);
        }
        #[cfg(target_os = "linux")]
        out.push(polkit_h.join().expect("polkit check panicked"));
        #[cfg(target_os = "linux")]
        out.push(portal_h.join().expect("portal check panicked"));
        #[cfg(target_os = "linux")]
        out.extend(session_h.join().expect("session check panicked"));
        #[cfg(target_os = "linux")]
        out.push(hw_h.join().expect("hardware check panicked"));
        out.push(defaults_h.join().expect("default apps check panicked"));
        out.push(zones_h.join().expect("zone hygiene check panicked"));
        out
    })
}

fn check_zone_hygiene() -> Check {
    use depot_core::defaults::{DefaultsConfig, DefaultsEnv};
    let env = DefaultsEnv::from_process();
    let home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let sites = home.join("Sites");
    let broker_installed = proc::find_in_path("broker").is_some();
    let audit =
        depot_core::zones::audit_zone_hygiene(&home, &env.config_home, &sites, broker_installed);
    let routing_note = match DefaultsConfig::load(&env) {
        Ok(Some(cfg)) if !cfg.browser_routing.rules.is_empty() => {
            format!("{} browser rule(s)", cfg.browser_routing.rules.len())
        }
        _ => "browser routing off".to_owned(),
    };
    if audit.ok {
        return Check {
            name: "zone hygiene".into(),
            level: Level::Ok,
            detail: format!(
                "{} work / {} personal repo(s) isolated, zones.toml {}, {routing_note}",
                audit.work_repos,
                audit.personal_repos,
                if audit.broker_zones_present {
                    "present"
                } else {
                    "absent"
                }
            ),
        };
    }
    Check {
        name: "zone hygiene".into(),
        level: Level::Fail,
        detail: audit.issues.join("; "),
    }
}

fn check_default_apps() -> Check {
    use depot_core::defaults::{self, DefaultsConfig, DefaultsEnv, DesktopCatalog, IssueSeverity};
    let env = DefaultsEnv::from_process();
    let catalog = DesktopCatalog::load(&env);
    let (cfg, cfg_err) = match DefaultsConfig::load(&env) {
        Ok(c) => (c, None),
        Err(e) => (None, Some(format!("{e:#}"))),
    };
    let audit =
        defaults::audit_defaults_with_cfg_error(&env, &catalog, cfg.as_ref(), cfg_err.as_deref());
    if audit.ok() {
        return Check {
            name: "default apps".into(),
            level: Level::Ok,
            detail: format!("{} categories clean", audit.categories.len()),
        };
    }
    let level = if audit
        .issues
        .iter()
        .any(|i| i.severity == IssueSeverity::Fail)
    {
        Level::Fail
    } else {
        Level::Warn
    };
    let mut parts = Vec::new();
    if cfg_err.is_some() {
        parts.push("invalid defaults.toml".to_owned());
    }
    if audit.dead_count > 0 {
        parts.push(format!("{} dead", audit.dead_count));
    }
    if audit.shadow_count > 0 {
        parts.push(format!("{} shadowed", audit.shadow_count));
    }
    if audit.drift_count > 0 {
        parts.push(format!("{} drift", audit.drift_count));
    }
    if audit.conflict_count > 0 {
        parts.push(format!("{} conflict", audit.conflict_count));
    }
    let summary = if parts.is_empty() {
        format!("{} issue(s)", audit.issues.len())
    } else {
        parts.join(", ")
    };
    let hint = if audit.dead_count > 0 {
        "run `lamproom defaults prune`"
    } else if audit.drift_count > 0 {
        "run `lamproom defaults apply`"
    } else {
        "run `lamproom defaults doctor`"
    };
    Check {
        name: "default apps".into(),
        level,
        detail: format!("{summary} ({hint})"),
    }
}

/// Checks session slice placement, systemd/GPU env parity, and the last boot timeline.
#[cfg(target_os = "linux")]
fn check_session_health() -> Vec<Check> {
    use depot_core::session;
    let mut out = Vec::with_capacity(4);

    if let (_, Some(err)) = session::SessionConfig::load_checked() {
        out.push(Check {
            name: "session config".into(),
            level: Level::Fail,
            detail: err,
        });
    }

    let drift = session::audit_session_slices();
    if drift.is_empty() {
        out.push(Check {
            name: "session slices".into(),
            level: Level::Ok,
            detail: "active shell daemons run in a session slice".into(),
        });
    } else {
        let items: Vec<String> = drift
            .iter()
            .map(|d| format!("{}({})", d.unit, d.slice))
            .collect();
        out.push(Check {
            name: "session slices".into(),
            level: Level::Warn,
            detail: format!(
                "outside session slice (run `lamproom session setup --apply`): {}",
                items.join(", ")
            ),
        });
    }

    let env_map = proc::query_user_environment();
    let gpu = session::detect_gpu();
    let env_issues = session::audit_env_parity(&env_map, gpu);
    if env_issues.is_empty() {
        out.push(Check {
            name: "session env".into(),
            level: Level::Ok,
            detail: format!("gpu={:?} env consistent", gpu.vendor),
        });
    } else {
        out.push(Check {
            name: "session env".into(),
            level: Level::Warn,
            detail: env_issues.join("; "),
        });
    }

    if let Some(tl) = session::timeline_path().and_then(|p| session::read_timeline(&p)) {
        let warns = tl
            .spans
            .iter()
            .filter(|s| s.status == session::SpanStatus::Warn)
            .count();
        let fails = tl
            .spans
            .iter()
            .filter(|s| s.status == session::SpanStatus::Fail)
            .count();
        let level = if fails > 0 {
            Level::Fail
        } else if warns > 0 {
            Level::Warn
        } else {
            Level::Ok
        };
        out.push(Check {
            name: "boot timeline".into(),
            level,
            detail: format!(
                "{} ms (profile={}, compositor={}, warn={}, fail={})",
                tl.total_ms, tl.profile, tl.compositor, warns, fails
            ),
        });
    } else {
        out.push(Check {
            name: "boot timeline".into(),
            level: Level::Info,
            detail: "no lamproom-session boot timeline recorded yet".into(),
        });
    }

    out
}

/// Checks display/input drop-in includes, conflicts, validation, and the
/// optional `lamproom-display.service` hotplug watcher.
#[cfg(target_os = "linux")]
fn check_hardware() -> Check {
    let check = |level, detail: String| Check {
        name: "hardware".into(),
        level,
        detail,
    };
    let Ok(backend) = depot_hw::detect_backend() else {
        return check(
            Level::Info,
            "no display/input backend for this compositor".into(),
        );
    };
    let cfg = depot_hw::model::HardwareConfig::load();
    let has_displays = !cfg.displays.profiles.is_empty()
        || backend.displays_dropin_path().is_some_and(|p| p.exists());
    let has_input = cfg.input.is_some() || backend.input_dropin_path().is_some_and(|p| p.exists());
    if !has_displays && !has_input {
        return check(
            Level::Info,
            "not initialized; run `lamproom display init --write` to opt in".into(),
        );
    }
    let conflicts = depot_hw::backend::active_conflicts(backend.as_ref(), &cfg);
    if !conflicts.is_empty() {
        let first = &conflicts[0];
        let loc = if first.line > 0 {
            format!("{}:{}", first.file.display(), first.line)
        } else {
            first.file.display().to_string()
        };
        return check(
            Level::Warn,
            format!(
                "{} conflict(s) (first: {} at {loc}); run `lamproom input conflicts`",
                conflicts.len(),
                first.key
            ),
        );
    }
    if let Err(e) = backend.validate_current() {
        return check(Level::Fail, format!("{e:#}"));
    }
    let units = proc::query_user_units(&["lamproom-display.service"]);
    let watch_state = units
        .get("lamproom-display.service")
        .and_then(|u| u.active_state.as_deref())
        .unwrap_or("off");
    check(
        Level::Ok,
        format!(
            "{} includes clean (hotplug watch: {watch_state})",
            backend.version_label()
        ),
    )
}

/// The Polkit agent is optional: another one may serve the session, so only a
/// unit that is enabled and not running is a problem.
#[cfg(target_os = "linux")]
fn check_polkit() -> Check {
    const BINARY: &str = "lamproom-polkit";
    const UNIT: &str = "lamproom-polkit.service";
    let check = |level, detail: String| Check {
        name: "polkit agent".into(),
        level,
        detail,
    };
    if proc::find_in_path(BINARY).is_none() {
        return check(Level::Info, format!("{BINARY} is not installed"));
    }
    let units = proc::query_user_units(&[UNIT]);
    let unit = units.get(UNIT);
    match unit.and_then(|u| u.active_state.as_deref()) {
        Some("active") => check(Level::Ok, format!("{UNIT} running")),
        Some("failed") => check(
            Level::Fail,
            format!("{UNIT} failed; see `journalctl --user -u {UNIT}`"),
        ),
        _ if unit.is_some_and(|u| u.is_enabled()) => {
            check(Level::Warn, format!("{UNIT} is enabled but not running"))
        }
        _ => check(
            Level::Info,
            format!("{UNIT} is off; `systemctl --user enable --now {UNIT}` turns it on"),
        ),
    }
}

/// Checks `lamproom-portal`, `niri-portals.conf` routing, live `Settings`
/// parity, and `niri-shortcuts.kdl` validity/include when shortcut grants exist.
#[cfg(target_os = "linux")]
fn check_portals() -> Check {
    use depot_core::portal::{PortalGrants, PortalStatus, PortalsConf};

    const BINARY: &str = "lamproom-portal";
    const UNIT: &str = "lamproom-portal.service";
    let check = |level, detail: String| Check {
        name: "portals".into(),
        level,
        detail,
    };
    if proc::find_in_path(BINARY).is_none() {
        return check(Level::Info, format!("{BINARY} is not installed"));
    }
    let units = proc::query_user_units(&[UNIT]);
    let unit = units.get(UNIT);
    match unit.and_then(|u| u.active_state.as_deref()) {
        Some("failed") => {
            return check(
                Level::Fail,
                format!("{UNIT} failed; see `journalctl --user -u {UNIT}`"),
            );
        }
        Some("active") => {}
        _ if unit.is_some_and(|u| u.is_enabled()) => {
            return check(Level::Warn, format!("{UNIT} is enabled but not running"));
        }
        _ => {
            return check(
                Level::Info,
                format!("{UNIT} is off; `systemctl --user enable --now {UNIT}` turns it on"),
            );
        }
    }

    let Some(conf) = PortalsConf::load() else {
        return check(
            Level::Warn,
            "lamproom-portal active, but no niri-portals.conf found".into(),
        );
    };
    let settings_route = conf.effective_backend("Settings");
    if settings_route.first().map(String::as_str) != Some("lamproom") {
        return check(
            Level::Warn,
            format!(
                "Settings portal routed to {} (expected lamproom)",
                settings_route.join(";")
            ),
        );
    }

    // Lineside serves two portals, and xdg-desktop-portal asks it only where
    // this file names it.
    if proc::find_in_path("lineside").is_some() {
        let elsewhere: Vec<String> = ["ScreenCast", "Screenshot"]
            .into_iter()
            .filter(|p| conf.effective_backend(p).first().map(String::as_str) != Some("lineside"))
            .map(|p| format!("org.freedesktop.impl.portal.{p}=lineside"))
            .collect();
        if !elsewhere.is_empty() {
            return check(
                Level::Warn,
                format!(
                    "Lineside is installed but not routed; add {}",
                    elsewhere.join(" and ")
                ),
            );
        }
    }

    let st = PortalStatus::load();
    if !st.shortcuts_kdl_valid
        && let Some(err) = st.shortcuts_error.as_deref()
    {
        return check(Level::Fail, format!("niri-shortcuts.kdl invalid: {err}"));
    }
    let grants = PortalGrants::load();
    if !grants.shortcuts.is_empty() && !st.shortcuts_include_present {
        return check(
            Level::Warn,
            format!(
                "add `{}` to config.kdl for GlobalShortcuts",
                depot_hw::niri::shortcuts_include_line()
            ),
        );
    }

    // Quick parity probe against frontend Settings portal when busctl is present.
    if proc::find_in_path("busctl").is_some()
        && let Ok((0, out)) = run_with_timeout(
            &[
                "busctl",
                "--user",
                "call",
                "org.freedesktop.portal.Desktop",
                "/org/freedesktop/portal/desktop",
                "org.freedesktop.portal.Settings",
                "ReadOne",
                "ss",
                "org.freedesktop.appearance",
                "color-scheme",
            ],
            Duration::from_millis(800),
        )
    {
        let want = if palette::active_theme().is_light() {
            "u 2"
        } else {
            "u 1"
        };
        if !out.contains(want) {
            return check(
                Level::Warn,
                format!(
                    "Settings color-scheme mismatch (expected {want}, got {})",
                    out.trim()
                ),
            );
        }
    }

    check(
        Level::Ok,
        format!(
            "lamproom-portal active (theme={}, {} holds, {} shortcuts)",
            palette::active_theme().as_str(),
            st.active_inhibits.len(),
            st.shortcuts_count
        ),
    )
}

fn check_app(spec: &'static AppSpec, fast: bool, timeout: Duration) -> AppCheck {
    let primary_str = spec.doctor_cmd.join(" ");
    if proc::find_in_path(spec.binary).is_none() {
        return AppCheck {
            id: spec.id.into(),
            name: spec.name.into(),
            command: primary_str,
            level: Level::Info,
            duration_ms: 0,
            summary: "not installed".into(),
            output: String::new(),
            fallback_used: None,
        };
    }

    // `layover doctor` makes a network probe against Immich (~340ms); --fast skips it.
    if fast && spec.id == "layover" {
        return AppCheck {
            id: spec.id.into(),
            name: spec.name.into(),
            command: primary_str,
            level: Level::Info,
            duration_ms: 0,
            summary: "skipped (--fast: network probe)".into(),
            output: String::new(),
            fallback_used: None,
        };
    }

    let t0 = Instant::now();
    let res = run_with_timeout(spec.doctor_cmd, timeout);
    let mut fallback_used = None;
    let final_res = match res {
        Ok((rc, output))
            if rc != 0
                && !spec.fallback_doctor_cmd.is_empty()
                && looks_like_missing_subcommand(rc, &output) =>
        {
            fallback_used = Some(spec.fallback_doctor_cmd.join(" "));
            run_with_timeout(spec.fallback_doctor_cmd, timeout)
        }
        other => other,
    };
    let duration_ms = t0.elapsed().as_millis() as u64;

    match final_res {
        Ok((0, output)) => {
            let level = if output
                .lines()
                .any(|l| l.trim_start().starts_with("warn") || l.contains("warn:"))
            {
                Level::Warn
            } else {
                Level::Ok
            };
            AppCheck {
                id: spec.id.into(),
                name: spec.name.into(),
                command: primary_str,
                level,
                duration_ms,
                summary: summarize_output(&output, "ok"),
                output,
                fallback_used,
            }
        }
        Ok((rc, output)) => AppCheck {
            id: spec.id.into(),
            name: spec.name.into(),
            command: primary_str,
            level: Level::Fail,
            duration_ms,
            summary: summarize_output(&output, &format!("exit {rc}")),
            output,
            fallback_used,
        },
        Err(msg) => AppCheck {
            id: spec.id.into(),
            name: spec.name.into(),
            command: primary_str,
            level: Level::Fail,
            duration_ms,
            summary: msg.clone(),
            output: msg,
            fallback_used,
        },
    }
}

fn looks_like_missing_subcommand(rc: i32, output: &str) -> bool {
    if rc == 64 {
        return true;
    }
    let low = output.to_ascii_lowercase();
    low.contains("unknown command")
        || low.contains("unknown subcommand")
        || low.contains("unrecognized subcommand")
        || low.contains("unexpected argument")
}

fn summarize_output(output: &str, fallback: &str) -> String {
    let lines: Vec<&str> = output
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if let Some(bad) = lines
        .iter()
        .find(|l| l.starts_with("fail") || l.starts_with("error"))
    {
        return (*bad).chars().take(72).collect();
    }
    if let Some(w) = lines.iter().find(|l| l.starts_with("warn")) {
        return (*w).chars().take(72).collect();
    }
    lines
        .first()
        .map(|l| (*l).chars().take(72).collect())
        .unwrap_or_else(|| fallback.to_owned())
}

fn spawn_pipe_reader<R: Read + Send + 'static>(
    mut stream: R,
    is_stderr: bool,
    tx: std::sync::mpsc::Sender<(bool, String)>,
) {
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stream.read_to_end(&mut buf);
        let _ = tx.send((is_stderr, String::from_utf8_lossy(&buf).into_owned()));
    });
}

fn run_with_timeout(cmd: &[&str], timeout: Duration) -> Result<(i32, String), String> {
    let Some((prog, args)) = cmd.split_first() else {
        return Err("empty command".into());
    };
    let mut child = Command::new(prog)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to spawn {prog}: {e}"))?;

    // Drain stdout and stderr concurrently so large output on either pipe never deadlocks try_wait.
    let (tx, rx) = std::sync::mpsc::channel();
    let mut expected = 0usize;
    if let Some(out) = child.stdout.take() {
        spawn_pipe_reader(out, false, tx.clone());
        expected += 1;
    }
    if let Some(err) = child.stderr.take() {
        spawn_pipe_reader(err, true, tx);
        expected += 1;
    } else {
        drop(tx);
    }

    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut stdout = String::new();
                let mut stderr = String::new();
                for _ in 0..expected {
                    let wait = deadline
                        .saturating_duration_since(Instant::now())
                        .max(Duration::from_millis(50));
                    match rx.recv_timeout(wait) {
                        Ok((false, s)) => stdout = s,
                        Ok((true, s)) => stderr = s,
                        Err(_) => break,
                    }
                }
                let combined = if stderr.trim().is_empty() {
                    stdout
                } else if stdout.trim().is_empty() {
                    stderr
                } else {
                    format!("{stdout}\n{stderr}")
                };
                return Ok((status.code().unwrap_or(1), combined.trim().to_owned()));
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("timed out after {}s", timeout.as_secs()));
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => return Err(format!("wait error: {e}")),
        }
    }
}

fn level_tag(level: Level) -> &'static str {
    match level {
        Level::Ok => "ok  ",
        Level::Warn => "warn",
        Level::Fail => "fail",
        Level::Info => "info",
    }
}

fn print_report(report: &DoctorReport) {
    if !report.shared.is_empty() {
        println!("shared checks:");
        for c in &report.shared {
            println!("  {}  {:<12} {}", level_tag(c.level), c.name, c.detail);
        }
        println!();
    }
    println!("apps ({} ms total):", report.total_ms);
    for a in &report.apps {
        let fb = a
            .fallback_used
            .as_deref()
            .map(|s| format!(" [via {s}]"))
            .unwrap_or_default();
        println!(
            "  {}  {:<12} {:>4} ms  {}{}",
            level_tag(a.level),
            a.id,
            a.duration_ms,
            a.summary,
            fb
        );
    }
    let issues: Vec<&AppCheck> = report
        .apps
        .iter()
        .filter(|a| matches!(a.level, Level::Fail | Level::Warn) && !a.output.is_empty())
        .collect();
    if !issues.is_empty() {
        println!("\ndetails:");
        for a in issues {
            println!("--- {} ({}) ---", a.id, level_tag(a.level).trim());
            for line in a.output.lines() {
                if line.starts_with("fail")
                    || line.starts_with("warn")
                    || line.starts_with("error")
                    || a.level == Level::Fail
                {
                    println!("  {line}");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_missing_subcommand_messages() {
        assert!(looks_like_missing_subcommand(64, "usage"));
        assert!(looks_like_missing_subcommand(
            1,
            "unknown command \"doctor\""
        ));
        assert!(!looks_like_missing_subcommand(1, "daemon is down"));
    }

    #[test]
    fn summarizes_failures_first() {
        let out = "ok config\nwarn cache stale\nfail daemon stopped\n";
        assert_eq!(summarize_output(out, "ok"), "fail daemon stopped");
    }

    #[cfg(unix)]
    #[test]
    fn run_with_timeout_drains_large_concurrent_stdout_and_stderr() {
        // 256 KiB exceeds the 64 KiB pipe buffer, so sequential reading deadlocks until timeout.
        let script = "s=0123456789abcdef; i=0; while [ $i -lt 14 ]; do s=\"$s$s\"; i=$((i+1)); done; \
                      printf '%s' \"$s\" >&2; printf '%s' \"$s\"";
        let t0 = Instant::now();
        let (rc, combined) =
            run_with_timeout(&["sh", "-c", script], Duration::from_secs(3)).unwrap();
        assert_eq!(rc, 0);
        assert!(t0.elapsed() < Duration::from_secs(2));
        // 262144 bytes stdout + '\n' + 262144 bytes stderr.
        assert_eq!(combined.len(), 262_144 * 2 + 1);
    }

    #[cfg(unix)]
    #[test]
    fn run_with_timeout_kills_slow_process() {
        let err =
            run_with_timeout(&["sh", "-c", "sleep 5"], Duration::from_millis(120)).unwrap_err();
        assert!(err.contains("timed out"));
    }
}

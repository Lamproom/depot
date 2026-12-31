//! Stage 0 through Stage 3 lifecycle orchestration.

use crate::compositor::{self, CompositorKind};
use crate::env;
use crate::mode;
use crate::recovery;
use crate::run;
use crate::setup;
use crate::teardown;
use crate::util;
use anyhow::{Context, Result, bail};
use bar_anchor::catalog::{self, ServiceTier};
use depot_core::session::{
    self, BootTimeline, ReadinessKind, SessionConfig, SpanStatus, StageSpan,
};
use std::collections::BTreeMap;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub fn start_cli(args: &[String]) -> Result<i32> {
    let mut profile_opt: Option<String> = None;
    let mut comp_opt: Option<String> = None;
    let mut no_recovery = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--profile" => {
                i += 1;
                profile_opt = Some(args.get(i).context("--profile requires a name")?.clone());
            }
            "--compositor" => {
                i += 1;
                comp_opt = Some(args.get(i).context("--compositor requires a name")?.clone());
            }
            "--no-recovery" => no_recovery = true,
            "-h" | "--help" => {
                println!(
                    "usage: lamproom-session start [--profile <desk|game|safe|name>] [--compositor <niri|sway|hyprland|roadbed>] [--no-recovery]"
                );
                return Ok(0);
            }
            other => bail!("unknown flag '{other}' for start"),
        }
        i += 1;
    }

    let cli_kind = comp_opt.as_deref().map(CompositorKind::parse).transpose()?;

    // Re-exec once through a login shell so greetd logins pick up ~/.bash_profile
    // (PATH, ANDROID_HOME, etc.) instead of overriding environment.d with minimal defaults.
    ensure_login_shell_env(args, cli_kind.unwrap_or(CompositorKind::Niri))?;

    let (mut cfg, mut cfg_err) = SessionConfig::load_checked();
    if let Some(ref e) = cfg_err {
        eprintln!("lamproom-session: warning: {e}");
    }
    let mut profile = profile_opt
        .clone()
        .unwrap_or_else(|| cfg.default_profile.clone());
    let (mut kind, mut initial_comp_err) = match cli_kind {
        Some(k) => (k, None),
        None => match CompositorKind::parse(&cfg.compositor) {
            Ok(k) => (k, None),
            Err(e) => (CompositorKind::Niri, Some(format!("{e:#}"))),
        },
    };

    // Refuse starting inside an already-active graphical session BEFORE mutating
    // env or triggering any shutdown target cleanup.
    if session_already_active(kind) {
        bail!(
            "a graphical session is already active; refusing to start lamproom-session from inside it"
        );
    }

    // Acquire single-session lock before mutating env or launching anything.
    let _lock = env::acquire_session_lock()?;

    // Check crash-loop guard before launching normal profiles.
    let mut reload_cfg = false;
    if profile != "safe" {
        let crashes_path = session::crashes_path();
        let records = crashes_path
            .as_deref()
            .map(session::read_crashes)
            .unwrap_or_default();
        let now_s = util::now_epoch_s();
        if session::is_crash_loop(now_s, &records) {
            eprintln!("lamproom-session: detected >=2 compositor crashes in the last 60s");
            if recovery::is_tty() && !no_recovery {
                match recovery::prompt_after_crash(
                    kind,
                    &profile,
                    "crash loop detected (>=2 failures in 60s)",
                    None,
                )? {
                    recovery::RecoveryChoice::Retry => reload_cfg = true,
                    recovery::RecoveryChoice::Safe => profile = "safe".into(),
                    recovery::RecoveryChoice::Quit => return Ok(1),
                }
            } else {
                return Ok(1);
            }
        }
    }

    loop {
        if reload_cfg {
            let (new_cfg, new_err) = SessionConfig::load_checked();
            if let Some(ref e) = new_err {
                eprintln!("lamproom-session: warning: {e}");
            }
            cfg = new_cfg;
            cfg_err = new_err;
            initial_comp_err = None;
            if comp_opt.is_none() {
                match CompositorKind::parse(&cfg.compositor) {
                    Ok(k) => kind = k,
                    Err(e) => {
                        let msg = format!("{e:#}");
                        if let Some(rc) = handle_invalid_compositor(
                            kind,
                            &mut profile,
                            &mut reload_cfg,
                            no_recovery,
                            &msg,
                        )? {
                            return Ok(rc);
                        }
                        continue;
                    }
                }
            }
            if profile_opt.is_none() && profile != "safe" {
                profile = cfg.default_profile.clone();
            }
            reload_cfg = false;
        }

        if profile != "safe"
            && let Some(msg) = initial_comp_err.take()
        {
            if let Some(rc) =
                handle_invalid_compositor(kind, &mut profile, &mut reload_cfg, no_recovery, &msg)?
            {
                return Ok(rc);
            }
            continue;
        }

        if profile == "safe" {
            let rc = run_safe_mode(&cfg, kind)?;
            return Ok(rc);
        }

        match run_managed_session(&cfg, cfg_err.as_deref(), kind, &profile) {
            Ok(SessionExit::Clean) => return Ok(0),
            Ok(SessionExit::Crashed {
                exit_code,
                result,
                summary,
                compositor_started,
            }) => {
                let validation = compositor::validate_config(kind, None);
                recovery::record_and_cleanup(
                    &cfg,
                    &recovery::CrashInfo {
                        kind,
                        profile: &profile,
                        exit_code,
                        result: &result,
                        summary: &summary,
                        validation_err: validation.as_deref(),
                        compositor_started,
                    },
                );
                if !recovery::is_tty() || no_recovery {
                    return Ok(1);
                }
                match recovery::prompt_after_crash(kind, &profile, &summary, validation.as_deref())?
                {
                    recovery::RecoveryChoice::Retry => {
                        reload_cfg = true;
                        continue;
                    }
                    recovery::RecoveryChoice::Safe => {
                        profile = "safe".into();
                        continue;
                    }
                    recovery::RecoveryChoice::Quit => return Ok(1),
                }
            }
            Err(e) => {
                let msg = format!("{e:#}");
                let validation = compositor::validate_config(kind, None);
                recovery::record_and_cleanup(
                    &cfg,
                    &recovery::CrashInfo {
                        kind,
                        profile: &profile,
                        exit_code: Some(1),
                        result: "launch-error",
                        summary: &msg,
                        validation_err: validation.as_deref(),
                        compositor_started: false,
                    },
                );
                if !recovery::is_tty() || no_recovery {
                    eprintln!("error: {msg}");
                    return Ok(1);
                }
                match recovery::prompt_after_crash(kind, &profile, &msg, validation.as_deref())? {
                    recovery::RecoveryChoice::Retry => {
                        reload_cfg = true;
                        continue;
                    }
                    recovery::RecoveryChoice::Safe => {
                        profile = "safe".into();
                        continue;
                    }
                    recovery::RecoveryChoice::Quit => return Ok(1),
                }
            }
        }
    }
}

fn handle_invalid_compositor(
    kind: CompositorKind,
    profile: &mut String,
    reload_cfg: &mut bool,
    no_recovery: bool,
    msg: &str,
) -> Result<Option<i32>> {
    if !recovery::is_tty() || no_recovery {
        eprintln!("error: {msg}");
        return Ok(Some(1));
    }
    match recovery::prompt_after_crash(kind, profile, msg, None)? {
        recovery::RecoveryChoice::Retry => {
            *reload_cfg = true;
            Ok(None)
        }
        recovery::RecoveryChoice::Safe => {
            *profile = "safe".into();
            *reload_cfg = false;
            Ok(None)
        }
        recovery::RecoveryChoice::Quit => Ok(Some(1)),
    }
}

fn pick_login_shell(shell_env: Option<&str>) -> String {
    if let Some(s) = shell_env {
        let p = std::path::Path::new(s);
        let ok_name = p
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| matches!(n, "bash" | "zsh" | "sh" | "dash" | "ksh"));
        if ok_name && p.is_file() {
            return s.to_owned();
        }
    }
    "/bin/bash".to_owned()
}

fn build_login_shell_reexec(
    shell_env: Option<&str>,
    exe: &std::path::Path,
    args: &[String],
) -> Command {
    let mut cmd = Command::new(pick_login_shell(shell_env));
    cmd.args(["-l", "-c", "exec \"$@\"", "--"]);
    cmd.arg(exe);
    cmd.arg("start");
    cmd.args(args);
    cmd.env("LAMPROOM_SESSION", "1");
    cmd.env("LAMPROOM_SESSION_LOGIN_ENV", "1");
    cmd
}

fn ensure_login_shell_env(args: &[String], check_kind: CompositorKind) -> Result<()> {
    if std::env::var_os("LAMPROOM_SESSION_LOGIN_ENV").as_deref() == Some(std::ffi::OsStr::new("1"))
    {
        unsafe {
            std::env::remove_var("LAMPROOM_SESSION_LOGIN_ENV");
        }
        return Ok(());
    }
    if session_already_active(check_kind) {
        bail!(
            "a graphical session is already active; refusing to start lamproom-session from inside it"
        );
    }
    let exe = std::env::current_exe().context("cannot determine lamproom-session path")?;
    let mut cmd = build_login_shell_reexec(std::env::var("SHELL").ok().as_deref(), &exe, args);
    let err = std::os::unix::process::CommandExt::exec(&mut cmd);
    Err(err).context("failed to re-exec lamproom-session through a login shell")
}

fn session_already_active(kind: CompositorKind) -> bool {
    if std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty()) {
        return true;
    }
    let comp_unit = kind.unit_name();
    util::unit_is_active("graphical-session.target")
        || util::unit_is_active("lamproom-session.target")
        || util::unit_is_active(&comp_unit)
}

enum SessionExit {
    Clean,
    Crashed {
        exit_code: Option<i32>,
        result: String,
        summary: String,
        compositor_started: bool,
    },
}

/// Runs a minimal compositor directly in the foreground without starting
/// `graphical-session.target` or any Stage 2/3 daemons, for break-glass recovery.
fn run_safe_mode(cfg: &SessionConfig, kind: CompositorKind) -> Result<i32> {
    eprintln!("lamproom-session: starting safe mode ({})", kind.as_str());
    let crash_log = session::last_crash_log_path();
    let status = match kind {
        CompositorKind::Roadbed => {
            let safe_cfg = compositor::write_safe_niri_config(crash_log.as_deref())?;
            let bin = if depot_core::proc::find_in_path("roadbed").is_some() {
                "roadbed"
            } else {
                "niri"
            };
            Command::new(bin).arg("-c").arg(safe_cfg).status()?
        }
        CompositorKind::Niri => {
            let safe_cfg = compositor::write_safe_niri_config(crash_log.as_deref())?;
            let bin = if depot_core::proc::find_in_path("niri").is_some() {
                "niri"
            } else {
                "roadbed"
            };
            Command::new(bin).arg("-c").arg(safe_cfg).status()?
        }
        CompositorKind::Sway => Command::new("sway").status()?,
        CompositorKind::Hyprland => {
            let bin = if depot_core::proc::find_in_path("Hyprland").is_some() {
                "Hyprland"
            } else {
                "hyprland"
            };
            Command::new(bin).status()?
        }
    };
    teardown::revoke_grants_if_configured(cfg);
    teardown::clear_profile_skip_markers();
    Ok(status.code().unwrap_or(1))
}

const AWWW_DAEMON_PATH: &str = "/usr/bin/awww-daemon";
const DAYPRESS_DEFAULT_APPLY_CMD: &str =
    "awww img {path} --transition-type fade --transition-duration 2";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WallpaperMode {
    Builtin,
    Awww,
    CustomCommand,
}

fn cmd_uses_awww(cmd: &str) -> bool {
    cmd.split_whitespace()
        .any(|tok| tok == "awww" || tok.ends_with("/awww"))
}

fn resolve_wallpaper_mode(
    awww_bin_exists: bool,
    daypress_installed: bool,
    daypress_cfg: Option<&str>,
    env_apply_cmd: Option<&str>,
) -> WallpaperMode {
    if !daypress_installed {
        return if awww_bin_exists {
            WallpaperMode::Awww
        } else {
            WallpaperMode::CustomCommand
        };
    }

    let parsed = daypress_cfg.and_then(|raw| toml::from_str::<toml::Value>(raw).ok());
    let backend = parsed
        .as_ref()
        .and_then(|v| v.get("backend"))
        .and_then(toml::Value::as_str)
        .map(str::trim)
        .unwrap_or("auto");
    let apply_cmd = parsed
        .as_ref()
        .and_then(|v| v.get("apply_cmd"))
        .and_then(toml::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let env_cmd = env_apply_cmd.map(str::trim).filter(|s| !s.is_empty());

    let cmd_mode = |cmd: &str| {
        if awww_bin_exists && cmd_uses_awww(cmd) {
            WallpaperMode::Awww
        } else {
            WallpaperMode::CustomCommand
        }
    };

    match backend {
        "builtin" => WallpaperMode::Builtin,
        "command" => cmd_mode(env_cmd.or(apply_cmd).unwrap_or("awww")),
        _ => {
            if let Some(cmd) = env_cmd {
                cmd_mode(cmd)
            } else if let Some(cmd) = apply_cmd
                && cmd != DAYPRESS_DEFAULT_APPLY_CMD
            {
                cmd_mode(cmd)
            } else {
                WallpaperMode::Builtin
            }
        }
    }
}

fn daypress_config_path() -> Option<std::path::PathBuf> {
    if let Some(dir) = std::env::var_os("DAYPRESS_CONFIG_DIR").filter(|v| !v.is_empty()) {
        return Some(std::path::PathBuf::from(dir).join("config.toml"));
    }
    if let Some(cfg_home) = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_absolute())
    {
        return Some(cfg_home.join("daypress/config.toml"));
    }
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(|h| std::path::PathBuf::from(h).join(".config/daypress/config.toml"))
}

fn resolve_wallpaper_mode_live() -> WallpaperMode {
    let awww_exists = std::path::Path::new(AWWW_DAEMON_PATH).is_file();
    let daypress_installed = depot_core::proc::find_in_path("daypress").is_some();
    let daypress_cfg = daypress_config_path().and_then(|p| std::fs::read_to_string(p).ok());
    let env_apply_cmd = std::env::var("DAYPRESS_APPLY_CMD").ok();
    resolve_wallpaper_mode(
        awww_exists,
        daypress_installed,
        daypress_cfg.as_deref(),
        env_apply_cmd.as_deref(),
    )
}

fn is_profile_unit_excluded(
    profile: &depot_core::session::ProfileConfig,
    unit: &str,
    wp_mode: WallpaperMode,
) -> bool {
    (unit == "gantry.service" && !profile.bar)
        || (unit == "daypress.service" && (!profile.wallpaper || wp_mode != WallpaperMode::Builtin))
        || !should_start_service(profile, unit)
}

fn write_profile_skip_markers(profile: &depot_core::session::ProfileConfig) -> Result<()> {
    teardown::clear_profile_skip_markers();
    let Some(dir) = session::profile_skip_dir() else {
        return Ok(());
    };
    let wp_mode = resolve_wallpaper_mode_live();
    let mut skipped = Vec::new();
    for unit in setup::managed_profile_units() {
        if is_profile_unit_excluded(profile, unit, wp_mode) {
            skipped.push(unit);
        }
    }
    if skipped.is_empty() {
        return Ok(());
    }
    std::fs::create_dir_all(&dir)?;
    for unit in skipped {
        std::fs::write(dir.join(unit), b"")?;
    }
    Ok(())
}

fn run_managed_session(
    cfg: &SessionConfig,
    cfg_err: Option<&str>,
    kind: CompositorKind,
    profile: &str,
) -> Result<SessionExit> {
    let boot_start = Instant::now();
    let started_epoch_ms = util::now_epoch_ms();
    let session_id = util::make_session_id();
    let mut spans = Vec::new();

    if let Some(err) = cfg_err {
        spans.push(StageSpan {
            stage: 0,
            name: "session.toml".into(),
            unit: None,
            slice: None,
            readiness: ReadinessKind::Oneshot,
            start_ms: 0,
            duration_ms: 0,
            status: SpanStatus::Warn,
            detail: Some(err.to_owned()),
        });
    }

    // Validate compositor config up front so syntax errors jump straight to recovery.
    let profile_cfg = cfg.profile(profile);
    let override_path = profile_cfg.compositor_config.as_deref().map(|p| {
        std::path::PathBuf::from(depot_core::session::expand_value(
            p,
            &env::current_env_map(),
        ))
    });
    if let Some(err) = compositor::validate_config(kind, override_path.as_deref()) {
        return Ok(SessionExit::Crashed {
            exit_code: Some(1),
            result: "config-invalid".into(),
            summary: err,
            compositor_started: false,
        });
    }

    // Stage 0: profile skip markers, curated env, GPU detection, theme pre-sync, socket sweep.
    let _ = write_profile_skip_markers(&profile_cfg);

    let s0_env_start = boot_start.elapsed().as_millis() as u64;
    let (env_map, gpu_desc) = env::build_and_export(cfg, kind.as_str(), profile, &session_id)?;
    spans.push(StageSpan {
        stage: 0,
        name: "env+gpu".into(),
        unit: None,
        slice: None,
        readiness: ReadinessKind::Oneshot,
        start_ms: s0_env_start,
        duration_ms: (boot_start.elapsed().as_millis() as u64).saturating_sub(s0_env_start),
        status: SpanStatus::Ok,
        detail: Some(gpu_desc),
    });

    let s0_theme_start = boot_start.elapsed().as_millis() as u64;
    let theme_detail = env::presync_theme(
        env_map.get("XCURSOR_THEME").map(String::as_str),
        kind.as_str(),
    );
    let swept = util::sweep_stale_drawer_sockets();
    spans.push(StageSpan {
        stage: 0,
        name: "theme+sockets".into(),
        unit: None,
        slice: None,
        readiness: ReadinessKind::Oneshot,
        start_ms: s0_theme_start,
        duration_ms: (boot_start.elapsed().as_millis() as u64).saturating_sub(s0_theme_start),
        status: SpanStatus::Ok,
        detail: Some(format!("{theme_detail}, swept={swept}")),
    });

    let _ = util::systemctl_user(&["reset-failed"]);

    // Write partial timeline so Stage 2 and Stage 3 append to the same boot record.
    let tl = BootTimeline {
        version: 1,
        session_id: session_id.clone(),
        profile: profile.to_owned(),
        compositor: kind.as_str().to_owned(),
        started_epoch_ms,
        total_ms: boot_start.elapsed().as_millis() as u64,
        spans,
    };
    if let Some(path) = session::timeline_path() {
        let _ = session::write_atomic(&path, &serde_json::to_vec_pretty(&tl)?);
    }

    // Stage 1: start compositor unit and wait for it to end.
    let comp_unit = kind.unit_name();
    let start_rc = util::systemctl_user(&["--wait", "start", &comp_unit])
        .with_context(|| format!("failed to start {comp_unit}"))?;

    // Inspect actual systemd unit outcome (niri-session famously exited 0 on crash).
    let states = depot_core::proc::query_user_units(&[comp_unit.as_str()]);
    let st = states.get(&comp_unit);
    let result_str = st
        .and_then(|u| u.result.clone())
        .unwrap_or_else(|| "unknown".into());
    let exit_code = st
        .and_then(|u| u.exec_main_status)
        .or_else(|| start_rc.code());
    let failed = !start_rc.success()
        || st.is_some_and(|u| u.active_state.as_deref() == Some("failed"))
        || (result_str != "success" && result_str != "unknown");

    if failed {
        return Ok(SessionExit::Crashed {
            exit_code,
            result: result_str.clone(),
            summary: format!(
                "{comp_unit} ended abnormally (result={result_str}, code={exit_code:?})"
            ),
            compositor_started: true,
        });
    }

    // Clean exit teardown (covers direct niri quit as well as lamproom-session stop).
    teardown::revoke_grants_if_configured(cfg);
    let _ = util::systemctl_user_quiet(&[
        "start",
        "--job-mode=replace-irreversibly",
        "lamproom-shutdown.target",
    ]);
    util::sweep_stale_drawer_sockets();
    util::remove_bar_click_file();
    teardown::clear_profile_skip_markers();
    env::unset_session_env();
    Ok(SessionExit::Clean)
}

/// Helper used by `ExecStartPre` drop-ins (e.g. `points.service`) to wait for an
/// upstream daemon socket when running under `lamproom-session`.
pub fn wait_dep(unit: &str, sock_rel: &str) -> Result<i32> {
    if std::env::var_os("LAMPROOM_SESSION").is_none() {
        return Ok(0);
    }
    if let Some(skip_dir) = session::profile_skip_dir()
        && skip_dir.join(unit).exists()
    {
        return Ok(0);
    }
    if !util::unit_is_enabled(unit) {
        return Ok(0);
    }
    if let Some(rt) = util::xdg_runtime_dir() {
        let sock = rt.join(sock_rel);
        if !util::wait_for_socket(&sock, Duration::from_secs(4)) {
            eprintln!("lamproom-session: warning: {unit} socket timeout at {sock_rel}");
        }
    }
    Ok(0)
}

/// Runs inside `lamproom-stage2-ready.service` (Wave 2.1 -> Wave 2.2), exiting 0
/// once core daemon sockets and wallpaper are ready so `gantry.service` starts cleanly.
pub fn stage2_wait() -> Result<i32> {
    let cfg = SessionConfig::load();
    let profile_name =
        std::env::var("LAMPROOM_SESSION_PROFILE").unwrap_or_else(|_| cfg.default_profile.clone());
    if profile_name == "safe" {
        return Ok(0);
    }
    let profile = cfg.profile(&profile_name);
    let tl_path = session::timeline_path();
    let mut tl = tl_path
        .as_deref()
        .and_then(session::read_timeline)
        .unwrap_or_else(|| BootTimeline {
            version: 1,
            session_id: std::env::var("LAMPROOM_SESSION_ID")
                .unwrap_or_else(|_| util::make_session_id()),
            profile: profile_name.clone(),
            compositor: cfg.compositor.clone(),
            started_epoch_ms: util::now_epoch_ms(),
            total_ms: 0,
            spans: Vec::new(),
        });
    let base_ms = util::now_epoch_ms().saturating_sub(tl.started_epoch_ms);
    let stage_t0 = Instant::now();
    let rt = util::xdg_runtime_dir();

    // Stage 1 output settle check (ensures G9 PBP dual-link settles before painting).
    let out_start = base_ms + stage_t0.elapsed().as_millis() as u64;
    let out_res = compositor::wait_outputs_settled(&cfg.outputs);
    tl.spans.push(StageSpan {
        stage: 1,
        name: "outputs-settled".into(),
        unit: None,
        slice: Some("session.slice".into()),
        readiness: ReadinessKind::Output,
        start_ms: out_start,
        duration_ms: (base_ms + stage_t0.elapsed().as_millis() as u64).saturating_sub(out_start),
        status: if out_res.is_ok() {
            SpanStatus::Ok
        } else {
            SpanStatus::Warn
        },
        detail: Some(match out_res {
            Ok(n) => format!("{n} output(s)"),
            Err(e) => e,
        }),
    });
    mode::notify_roadbed_profile(&profile_name);

    // Wave 2.1: Core shell daemons (parallel start, then wait for sockets/active).
    let mut wave1: Vec<(&str, Option<String>)> = Vec::new();
    for spec in catalog::APPS {
        if spec.service_tier != ServiceTier::ShellCore {
            continue;
        }
        let Some(unit) = spec.service else {
            continue;
        };
        // The wallpaper has its own step below, which knows the backend.
        if unit == "daypress.service" || !should_start_service(&profile, unit) {
            continue;
        }
        if util::unit_is_enabled(unit) {
            let _ = util::systemctl_user_quiet(&["start", "--no-block", unit]);
            wave1.push((unit, spec.daemon_socket.map(str::to_owned)));
        }
    }
    if should_start_service(&profile, "lamproom-polkit.service")
        && util::unit_is_enabled("lamproom-polkit.service")
    {
        let _ = util::systemctl_user_quiet(&["start", "--no-block", "lamproom-polkit.service"]);
        wave1.push(("lamproom-polkit.service", None));
    }
    if should_start_service(&profile, "lamproom-portal.service")
        && util::unit_is_enabled("lamproom-portal.service")
    {
        let _ = util::systemctl_user_quiet(&["start", "--no-block", "lamproom-portal.service"]);
        wave1.push((
            "lamproom-portal.service",
            Some("lamproom/portal.sock".into()),
        ));
    }
    let wp_mode = resolve_wallpaper_mode_live();
    if profile.wallpaper {
        match wp_mode {
            WallpaperMode::Awww => {
                let _ =
                    util::systemctl_user_quiet(&["start", "--no-block", "lamproom-awww.service"]);
                let wp_sock = std::env::var("WAYLAND_DISPLAY")
                    .ok()
                    .filter(|w| !w.is_empty())
                    .map(|w| format!("{w}-awww-daemon.sock"));
                wave1.push(("lamproom-awww.service", wp_sock));
            }
            WallpaperMode::Builtin => {
                if should_start_service(&profile, "daypress.service")
                    && util::unit_is_enabled("daypress.service")
                {
                    let _ =
                        util::systemctl_user_quiet(&["start", "--no-block", "daypress.service"]);
                    wave1.push(("daypress.service", Some("daypress/daemon.sock".to_owned())));
                }
            }
            WallpaperMode::CustomCommand => {}
        }
    }

    let wave1_spans = wait_wave_units(
        wave1,
        rt.as_deref(),
        base_ms,
        stage_t0,
        Duration::from_secs(4),
    );
    tl.spans.extend(wave1_spans);

    // Wave 2.2: Dependents (points after coupler/wireplumber, daypress after daemon).
    let mut wave2: Vec<(&str, Option<String>)> = Vec::new();
    for spec in catalog::APPS {
        if spec.service_tier != ServiceTier::ShellDependent {
            continue;
        }
        let Some(unit) = spec.service else {
            continue;
        };
        if should_start_service(&profile, unit) && util::unit_is_enabled(unit) {
            let _ = util::systemctl_user_quiet(&["start", "--no-block", unit]);
            wave2.push((unit, spec.daemon_socket.map(str::to_owned)));
        }
    }
    if profile.wallpaper
        && depot_core::proc::find_in_path("daypress").is_some()
        && (wp_mode != WallpaperMode::Builtin || should_start_service(&profile, "daypress.service"))
    {
        wave2.push(("lamproom-daypress.service", None));
    }
    let wave2_spans = wait_wave_units(
        wave2,
        rt.as_deref(),
        base_ms,
        stage_t0,
        Duration::from_secs(6),
    );
    tl.spans.extend(wave2_spans);

    tl.total_ms = util::now_epoch_ms().saturating_sub(tl.started_epoch_ms);
    if let Some(ref p) = tl_path {
        let _ = session::write_atomic(p, &serde_json::to_vec_pretty(&tl)?);
    }
    Ok(0)
}

fn should_start_service(profile: &depot_core::session::ProfileConfig, unit: &str) -> bool {
    if profile.exclude_services.iter().any(|u| u == unit) {
        return false;
    }
    if !profile.include_services.is_empty() {
        return profile.include_services.iter().any(|u| u == unit);
    }
    true
}

fn wait_wave_units(
    units: Vec<(&str, Option<String>)>,
    rt: Option<&std::path::Path>,
    base_ms: u64,
    stage_t0: Instant,
    timeout: Duration,
) -> Vec<StageSpan> {
    if units.is_empty() {
        return Vec::new();
    }
    let rt_owned = rt.map(std::path::Path::to_path_buf);
    std::thread::scope(|scope| {
        let handles: Vec<_> = units
            .into_iter()
            .map(|(unit, sock_rel)| {
                let rt_buf = rt_owned.clone();
                scope.spawn(move || {
                    let start_ms = base_ms + stage_t0.elapsed().as_millis() as u64;
                    let (status, readiness, detail) =
                        if let (Some(rt), Some(rel)) = (rt_buf.as_deref(), sock_rel.as_deref()) {
                            let sock = rt.join(rel);
                            if util::wait_for_socket(&sock, timeout) {
                                (SpanStatus::Ok, ReadinessKind::Socket, None)
                            } else {
                                (
                                    SpanStatus::Warn,
                                    ReadinessKind::Socket,
                                    Some(format!("socket timeout: {rel}")),
                                )
                            }
                        } else if unit == "lamproom-daypress.service" {
                            // Blocking start avoids racing an inactive previous oneshot state;
                            // neither daypress nor awww orders against lamproom-stage2-ready.service.
                            match util::run_cmd_timeout(
                                "systemctl",
                                &["--user", "start", unit],
                                timeout,
                            ) {
                                Ok((0, _)) => (SpanStatus::Ok, ReadinessKind::Oneshot, None),
                                Ok((rc, out)) => (
                                    SpanStatus::Warn,
                                    ReadinessKind::Oneshot,
                                    Some(format!("exit {rc}: {}", out.trim())),
                                ),
                                Err(e) => (SpanStatus::Warn, ReadinessKind::Oneshot, Some(e)),
                            }
                        } else {
                            let deadline = Instant::now() + timeout;
                            loop {
                                if util::unit_is_active(unit) {
                                    break (SpanStatus::Ok, ReadinessKind::Dbus, None);
                                }
                                if Instant::now() >= deadline {
                                    break (
                                        SpanStatus::Warn,
                                        ReadinessKind::Dbus,
                                        Some("unit not active in time".into()),
                                    );
                                }
                                std::thread::sleep(Duration::from_millis(40));
                            }
                        };
                    let duration_ms =
                        (base_ms + stage_t0.elapsed().as_millis() as u64).saturating_sub(start_ms);
                    StageSpan {
                        stage: 2,
                        name: unit.to_owned(),
                        unit: Some(unit.to_owned()),
                        slice: Some("session-lamproom.slice".into()),
                        readiness,
                        start_ms,
                        duration_ms,
                        status,
                        detail,
                    }
                })
            })
            .collect();
        handles.into_iter().filter_map(|h| h.join().ok()).collect()
    })
}

/// Runs inside `lamproom-daypress.service`: waits for `awww-daemon`'s socket
/// when configured to use `awww`, then runs `daypress apply`.
pub fn daypress_apply() -> Result<i32> {
    if depot_core::proc::find_in_path("daypress").is_none() {
        return Ok(0);
    }
    if resolve_wallpaper_mode_live() == WallpaperMode::Awww
        && let (Some(rt), Ok(wd)) = (util::xdg_runtime_dir(), std::env::var("WAYLAND_DISPLAY"))
        && !wd.is_empty()
    {
        let sock = rt.join(format!("{wd}-awww-daemon.sock"));
        if !util::wait_for_socket(&sock, Duration::from_secs(5)) {
            eprintln!(
                "lamproom-session: warning: awww-daemon socket did not appear at {}",
                sock.display()
            );
        }
    }
    let status = Command::new("daypress")
        .arg("apply")
        .stdin(Stdio::null())
        .status()
        .context("failed to run daypress apply")?;
    Ok(status.code().unwrap_or(1))
}

/// Runs inside `lamproom-stage3.service` after the visual paint barrier:
/// launches configured profile apps in `app.slice` scopes, applies profile
/// layover/bar policy, and persists the finished boot timeline.
pub fn stage3_launch() -> Result<i32> {
    let cfg = SessionConfig::load();
    let profile_name =
        std::env::var("LAMPROOM_SESSION_PROFILE").unwrap_or_else(|_| cfg.default_profile.clone());
    if profile_name == "safe" {
        return Ok(0);
    }
    let profile = cfg.profile(&profile_name);
    let tl_path = session::timeline_path();
    let mut tl = tl_path
        .as_deref()
        .and_then(session::read_timeline)
        .unwrap_or_else(|| BootTimeline {
            version: 1,
            session_id: std::env::var("LAMPROOM_SESSION_ID")
                .unwrap_or_else(|_| util::make_session_id()),
            profile: profile_name.clone(),
            compositor: cfg.compositor.clone(),
            started_epoch_ms: util::now_epoch_ms(),
            total_ms: 0,
            spans: Vec::new(),
        });
    let base_ms = util::now_epoch_ms().saturating_sub(tl.started_epoch_ms);
    let stage_t0 = Instant::now();

    // Wait for Gantry bar paint barrier if enabled for this profile.
    if profile.bar
        && should_start_service(&profile, "gantry.service")
        && util::unit_is_enabled("gantry.service")
    {
        let g_start = base_ms + stage_t0.elapsed().as_millis() as u64;
        let ready = depot_core::proc::gantry_socket_path()
            .is_some_and(|p| util::wait_for_socket(&p, Duration::from_secs(5)));
        tl.spans.push(StageSpan {
            stage: 2,
            name: "gantry.service".into(),
            unit: Some("gantry.service".into()),
            slice: Some("session-lamproom.slice".into()),
            readiness: ReadinessKind::Socket,
            start_ms: g_start,
            duration_ms: (base_ms + stage_t0.elapsed().as_millis() as u64).saturating_sub(g_start),
            status: if ready {
                SpanStatus::Ok
            } else {
                SpanStatus::Warn
            },
            detail: (!ready).then(|| "gantry.sock timeout".into()),
        });
        if ready && profile.bar_hidden {
            let _ = util::set_gantry_visible(false);
        }
    }

    if let Some(ref hold) = profile.layover_hold {
        let _ = mode::apply_layover_profile(Some(hold));
    }

    // Launch Stage 3 workspace apps concurrently in `app.slice` scopes.
    let env_map: BTreeMap<String, String> = std::env::vars().collect();
    if !profile.apps.is_empty() {
        let app_spans: Vec<StageSpan> = std::thread::scope(|scope| {
            let handles: Vec<_> = profile
                .apps
                .iter()
                .map(|app| {
                    let env_ref = &env_map;
                    scope.spawn(move || {
                        let start_ms = base_ms + stage_t0.elapsed().as_millis() as u64;
                        let res = run::launch_app_entry(app, env_ref);
                        let duration_ms = (base_ms + stage_t0.elapsed().as_millis() as u64)
                            .saturating_sub(start_ms);
                        StageSpan {
                            stage: 3,
                            name: app.id.clone(),
                            unit: None,
                            slice: Some("app.slice".into()),
                            readiness: if app.wait_window.is_some() {
                                ReadinessKind::Window
                            } else {
                                ReadinessKind::Oneshot
                            },
                            start_ms,
                            duration_ms,
                            status: if res.is_ok() {
                                SpanStatus::Ok
                            } else {
                                SpanStatus::Warn
                            },
                            detail: res.err().map(|e| format!("{e:#}")),
                        }
                    })
                })
                .collect();
            handles.into_iter().filter_map(|h| h.join().ok()).collect()
        });
        tl.spans.extend(app_spans);
    }

    tl.total_ms = util::now_epoch_ms().saturating_sub(tl.started_epoch_ms);
    if let Some(ref p) = tl_path {
        let _ = session::write_atomic(p, &serde_json::to_vec_pretty(&tl)?);
    }
    if let Some(hp) = session::history_path() {
        let _ = session::append_history(&hp, &tl.to_history_entry(), 30);
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_shell_reexec_falls_back_to_bash_and_sets_guards() {
        let exe = std::path::Path::new("/usr/bin/lamproom-session");
        let args = vec!["--profile".to_owned(), "desk".to_owned()];

        let cmd_none = build_login_shell_reexec(None, exe, &args);
        assert_eq!(cmd_none.get_program(), "/bin/bash");
        let argv: Vec<_> = cmd_none
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            argv,
            vec![
                "-l",
                "-c",
                "exec \"$@\"",
                "--",
                "/usr/bin/lamproom-session",
                "start",
                "--profile",
                "desk",
            ]
        );
        let envs: BTreeMap<_, _> = cmd_none
            .get_envs()
            .filter_map(|(k, v)| Some((k.to_str()?.to_owned(), v?.to_str()?.to_owned())))
            .collect();
        assert_eq!(envs.get("LAMPROOM_SESSION").map(String::as_str), Some("1"));
        assert_eq!(
            envs.get("LAMPROOM_SESSION_LOGIN_ENV").map(String::as_str),
            Some("1")
        );

        let cmd_fish = build_login_shell_reexec(Some("/usr/bin/fish"), exe, &args);
        assert_eq!(cmd_fish.get_program(), "/bin/bash");

        let cmd_bash = build_login_shell_reexec(Some("/bin/bash"), exe, &args);
        assert_eq!(cmd_bash.get_program(), "/bin/bash");
    }

    #[test]
    fn wallpaper_mode_avoids_running_both_daemons_and_checks_awww_path() {
        assert_eq!(
            resolve_wallpaper_mode(false, false, None, None),
            WallpaperMode::CustomCommand
        );
        assert_eq!(
            resolve_wallpaper_mode(true, true, None, None),
            WallpaperMode::Builtin
        );
        assert_eq!(
            resolve_wallpaper_mode(true, true, Some("backend = \"builtin\"\n"), None),
            WallpaperMode::Builtin
        );
        assert_eq!(
            resolve_wallpaper_mode(true, true, Some("backend = \"command\"\n"), None),
            WallpaperMode::Awww
        );
        assert_eq!(
            resolve_wallpaper_mode(
                true,
                true,
                Some("backend = \"command\"\napply_cmd = \"swaybg -i {path}\"\n"),
                None
            ),
            WallpaperMode::CustomCommand
        );
        assert_eq!(
            resolve_wallpaper_mode(
                true,
                true,
                Some("backend = \"auto\"\n"),
                Some("awww img {path}")
            ),
            WallpaperMode::Awww
        );
        assert_eq!(
            resolve_wallpaper_mode(true, false, None, None),
            WallpaperMode::Awww
        );
    }

    #[test]
    fn profile_exclusion_gates_daypress_service_on_wallpaper_and_mode() {
        let profiles = depot_core::session::default_profiles();
        let desk = &profiles["desk"];
        let game = &profiles["game"];
        let safe = &profiles["safe"];
        let no_wp = depot_core::session::ProfileConfig {
            wallpaper: false,
            ..Default::default()
        };

        assert!(!is_profile_unit_excluded(
            desk,
            "daypress.service",
            WallpaperMode::Builtin
        ));
        assert!(is_profile_unit_excluded(
            game,
            "daypress.service",
            WallpaperMode::Builtin
        ));
        assert!(is_profile_unit_excluded(
            safe,
            "daypress.service",
            WallpaperMode::Builtin
        ));
        assert!(is_profile_unit_excluded(
            &no_wp,
            "daypress.service",
            WallpaperMode::Builtin
        ));
        assert!(is_profile_unit_excluded(
            desk,
            "daypress.service",
            WallpaperMode::Awww
        ));
    }
}

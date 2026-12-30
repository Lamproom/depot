//! `lamproom defaults` (alias `lamproom mime`): inspect, set, apply, prune,
//! export, and audit XDG default apps (`mimeapps.list` + `xdg-terminals.list`).

use anyhow::{Result, bail};
use depot_core::defaults::{
    self, ApplyKind, CATEGORIES, CategoryHealth, DefaultsConfig, DefaultsEnv, DesktopCatalog,
    IssueSeverity,
};
use std::path::Path;
use std::process::{Command, Stdio};

pub fn run(args: &[String]) -> Result<i32> {
    let sub = args.first().map(String::as_str).unwrap_or("list");
    let rest = if args.is_empty() { args } else { &args[1..] };

    match sub {
        "list" | "ls" => cmd_list(rest),
        "--json" => cmd_list(args),
        "get" => cmd_get(rest),
        "set" => cmd_set(rest),
        "apps" => cmd_apps(rest),
        "apply" => cmd_apply(rest),
        "prune" => cmd_prune(rest),
        "doctor" | "check" => cmd_doctor(rest),
        "export" => cmd_export(),
        "route" => cmd_route(rest),
        "open" => cmd_open(rest),
        "-h" | "--help" | "help" => {
            print_help();
            Ok(0)
        }
        other => bail!("unknown defaults subcommand '{other}'; run 'lamproom defaults --help'"),
    }
}

fn print_help() {
    println!(
        "usage: lamproom defaults <command> [args]\n\n\
         Commands:\n  \
           list [--json]                             Show all built-in categories and effective handlers\n  \
           get <category|mime|path> [--json]         Resolve effective handler and precedence trace\n  \
           set <category|mime> <app.desktop> [--allow-missing]\n                                                     \
                                                     Set default handler for a category or MIME type\n  \
           apps [<category|mime>] [--all] [--json]   List candidate desktop entries\n  \
           apply [--dry-run] [--force] [--strict] [--json]\n                                                     \
                                                     3-way merge defaults.toml into mimeapps.list\n  \
           prune [--dry-run] [--json]                Remove missing/hidden entries from user files\n  \
           doctor [--json]                           Audit defaults, dead entries, shadows, and drift\n  \
           export                                    Print defaults.toml from current live defaults\n  \
           route <URL> [--json]                      Resolve target Chrome profile and zone for a URL\n  \
           open <URL...>                             Open URL(s) in their routed Chrome profile"
    );
}

fn cmd_list(args: &[String]) -> Result<i32> {
    let mut as_json = false;
    for a in args {
        match a.as_str() {
            "--json" => as_json = true,
            "-h" | "--help" => {
                println!("usage: lamproom defaults list [--json]");
                return Ok(0);
            }
            other => bail!("unknown flag '{other}' for defaults list"),
        }
    }
    let env = DefaultsEnv::from_process();
    let catalog = DesktopCatalog::load(&env);
    let statuses: Vec<_> = CATEGORIES
        .iter()
        .map(|c| defaults::resolve_category(&env, &catalog, c))
        .collect();
    if as_json {
        println!("{}", serde_json::to_string_pretty(&statuses)?);
        return Ok(0);
    }
    for st in &statuses {
        let eff = st.effective.as_deref().unwrap_or("(none)");
        let src = st.source.label();
        let flag = match st.health {
            CategoryHealth::Ok => "ok      ",
            CategoryHealth::Fallback => "fallback",
            CategoryHealth::Split => "split   ",
            CategoryHealth::Broken => "broken  ",
            CategoryHealth::Unset => "unset   ",
        };
        println!("  {flag}  {:<10} {:<36} [{}]", st.slug, eff, src);
    }
    Ok(0)
}

fn query_file_mime(path: &Path) -> Option<String> {
    if depot_core::proc::find_in_path("xdg-mime").is_some()
        && let Ok(out) = Command::new("xdg-mime")
            .args(["query", "filetype"])
            .arg(path)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
        && out.status.success()
    {
        let s = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if defaults::is_valid_mime(&s) {
            return Some(s);
        }
    }
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())?;
    let guess = match ext.as_str() {
        "pdf" => "application/pdf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "mp4" => "video/mp4",
        "mkv" => "video/x-matroska",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "flac" => "audio/flac",
        "ogg" => "audio/ogg",
        "wav" => "audio/wav",
        "zip" => "application/zip",
        "tar" => "application/x-tar",
        "gz" => "application/gzip",
        "txt" | "log" => "text/plain",
        "md" => "text/markdown",
        "json" => "application/json",
        "toml" => "application/toml",
        "yaml" | "yml" => "application/x-yaml",
        "html" | "htm" => "text/html",
        "rs" => "text/x-rust",
        "py" => "text/x-python",
        "sh" => "application/x-shellscript",
        _ => return None,
    };
    Some(guess.to_owned())
}

fn cmd_get(args: &[String]) -> Result<i32> {
    let mut as_json = false;
    let mut target: Option<String> = None;
    for a in args {
        match a.as_str() {
            "--json" => as_json = true,
            "-h" | "--help" => {
                println!("usage: lamproom defaults get <category|mime|path> [--json]");
                return Ok(0);
            }
            s if s.starts_with('-') => bail!("unknown flag '{s}' for defaults get"),
            s if target.is_none() => target = Some(s.to_owned()),
            s => bail!("unexpected argument '{s}' for defaults get"),
        }
    }
    let Some(target) = target else {
        bail!("usage: lamproom defaults get <category|mime|path> [--json]");
    };

    let env = DefaultsEnv::from_process();
    let catalog = DesktopCatalog::load(&env);

    if let Some(cat) = defaults::find_category(&target) {
        let st = defaults::resolve_category(&env, &catalog, cat);
        if as_json {
            println!("{}", serde_json::to_string_pretty(&st)?);
        } else {
            println!(
                "{}: {} ({}, {})",
                st.slug,
                st.effective.as_deref().unwrap_or("(none)"),
                st.source.label(),
                st.health.label()
            );
            if let Some((p, app)) = &st.shadowed_by_desktop {
                println!("  shadowed by {}: {app}", p.display());
            }
            for (p, dead) in &st.dead_defaults {
                println!("  dead default in {}: {dead}", p.display());
            }
            if st.handlers.len() > 1 {
                for (app, mimes) in &st.handlers {
                    println!("  handler {app}: {}", mimes.join(", "));
                }
            }
        }
        return Ok(0);
    }

    let path = Path::new(&target);
    let mime = if path.exists() {
        if path.is_dir() {
            "inode/directory".to_owned()
        } else {
            query_file_mime(path)
                .ok_or_else(|| anyhow::anyhow!("could not determine MIME type for '{target}'"))?
        }
    } else if defaults::is_valid_mime(&target) {
        target
    } else {
        bail!("'{target}' is not a known category, valid MIME type, or existing path");
    };

    let res = defaults::resolve_mime(&env, &catalog, &mime);
    if as_json {
        println!("{}", serde_json::to_string_pretty(&res)?);
    } else {
        println!(
            "{}: {} [{}]",
            res.mime,
            res.effective.as_deref().unwrap_or("(none)"),
            res.source.label()
        );
        if let Some((p, app)) = &res.shadowed_by_desktop {
            println!("  shadowed by {}: {app}", p.display());
        }
        for step in &res.trace {
            println!(
                "  {} [{}] -> {} ({})",
                step.path.display(),
                step.section,
                step.apps.join(";"),
                step.status
            );
        }
    }
    Ok(0)
}

fn cmd_set(args: &[String]) -> Result<i32> {
    let mut allow_missing = false;
    let mut pos = Vec::new();
    for a in args {
        match a.as_str() {
            "--allow-missing" => allow_missing = true,
            "-h" | "--help" => {
                println!(
                    "usage: lamproom defaults set <category|mime> <app.desktop> [--allow-missing]"
                );
                return Ok(0);
            }
            s if s.starts_with('-') => bail!("unknown flag '{s}' for defaults set"),
            s => pos.push(s.to_owned()),
        }
    }
    if pos.len() != 2 {
        bail!("usage: lamproom defaults set <category|mime> <app.desktop> [--allow-missing]");
    }
    let env = DefaultsEnv::from_process();
    let catalog = DesktopCatalog::load(&env);
    let warnings = if defaults::find_category(&pos[0]).is_some() {
        defaults::set_category_default(&env, &catalog, &pos[0], &pos[1], allow_missing)?
    } else {
        defaults::set_mime_default(&env, &catalog, &pos[0], &pos[1], allow_missing)?
    };
    let app = defaults::canonical_desktop_file(&pos[1]).unwrap_or_else(|| pos[1].clone());
    println!("set {} -> {app}", pos[0]);
    for w in warnings {
        eprintln!("warning: {w}");
    }
    Ok(0)
}

fn cmd_apps(args: &[String]) -> Result<i32> {
    let mut as_json = false;
    let mut show_all = false;
    let mut target: Option<String> = None;
    for a in args {
        match a.as_str() {
            "--json" => as_json = true,
            "--all" => show_all = true,
            "-h" | "--help" => {
                println!("usage: lamproom defaults apps [<category|mime>] [--all] [--json]");
                return Ok(0);
            }
            s if s.starts_with('-') => bail!("unknown flag '{s}' for defaults apps"),
            s if target.is_none() => target = Some(s.to_owned()),
            s => bail!("unexpected argument '{s}' for defaults apps"),
        }
    }
    let env = DefaultsEnv::from_process();
    let catalog = DesktopCatalog::load(&env);
    let entries = if show_all || target.is_none() {
        catalog.all_visible_apps(&env.desktops)
    } else if let Some(cat) = target.as_deref().and_then(defaults::find_category) {
        catalog.candidates_for_category(cat, &env.desktops)
    } else if let Some(m) = target.as_deref() {
        if !defaults::is_valid_mime(m) {
            bail!("'{m}' is not a known category or valid MIME type");
        }
        catalog.candidates_for_mime(m, &env.desktops)
    } else {
        catalog.all_visible_apps(&env.desktops)
    };
    if as_json {
        println!("{}", serde_json::to_string_pretty(&entries)?);
        return Ok(0);
    }
    for e in entries {
        let nd = if e.no_display { " (NoDisplay)" } else { "" };
        println!("  {:<42} {}{nd}", e.desktop_file, e.display_name());
    }
    Ok(0)
}

fn cmd_apply(args: &[String]) -> Result<i32> {
    let mut dry_run = false;
    let mut force = false;
    let mut strict = false;
    let mut as_json = false;
    for a in args {
        match a.as_str() {
            "--dry-run" => dry_run = true,
            "--force" => force = true,
            "--strict" => strict = true,
            "--json" => as_json = true,
            "-h" | "--help" => {
                println!(
                    "usage: lamproom defaults apply [--dry-run] [--force] [--strict] [--json]"
                );
                return Ok(0);
            }
            other => bail!("unknown flag '{other}' for defaults apply"),
        }
    }
    let env = DefaultsEnv::from_process();
    let Some(cfg) = DefaultsConfig::load(&env)? else {
        bail!(
            "no defaults config found at {}",
            env.defaults_toml_path().display()
        );
    };
    let catalog = DesktopCatalog::load(&env);
    let plan = defaults::plan_apply(&env, &catalog, &cfg, force)?;
    let invalid_count = plan.invalid_count();

    if dry_run {
        if as_json {
            println!("{}", serde_json::to_string_pretty(&plan)?);
        } else {
            for cat in &plan.unknown_categories {
                println!("  invalid  unknown category '{cat}'");
            }
            for item in &plan.items {
                match &item.kind {
                    ApplyKind::Write => println!("  write    {} -> {}", item.target, item.desired),
                    ApplyKind::Conflict { live, .. } => println!(
                        "  conflict {} (live: {live}, desired: {})",
                        item.target, item.desired
                    ),
                    ApplyKind::SkipMissing => {
                        println!(
                            "  skip     {} ({} not installed)",
                            item.target, item.desired
                        )
                    }
                    ApplyKind::Invalid { reason } => {
                        println!("  invalid  {} ({reason})", item.target)
                    }
                    ApplyKind::Unchanged => {}
                }
            }
            for (mime, app) in &plan.remove_additions {
                println!("  remove   {mime} -= {app}");
            }
            println!(
                "plan: {} write(s), {} conflict(s), {} missing, {} invalid",
                plan.pending_writes(),
                plan.conflicts(),
                plan.skipped_missing(),
                invalid_count
            );
        }
        return Ok(
            if invalid_count > 0 || plan.pending_writes() > 0 || (strict && plan.conflicts() > 0) {
                2
            } else {
                0
            },
        );
    }

    let res = defaults::execute_apply(&env, &plan)?;
    if as_json {
        println!("{}", serde_json::to_string_pretty(&res)?);
    } else {
        println!(
            "applied: {} mime, terminal={}, {} removed-assoc, {} conflict(s) kept, {} missing skipped, {} invalid",
            res.wrote_mime,
            res.wrote_terminal,
            res.added_removed_assoc,
            res.conflicts,
            res.skipped_missing,
            res.invalid
        );
        for cat in &plan.unknown_categories {
            eprintln!("  invalid: unknown category '{cat}'");
        }
        for item in &plan.items {
            match &item.kind {
                ApplyKind::Conflict { live, .. } => {
                    println!(
                        "  kept manual override: {} = {live} (defaults.toml wants {})",
                        item.target, item.desired
                    );
                }
                ApplyKind::Invalid { reason } => {
                    eprintln!("  invalid: {} ({reason})", item.target);
                }
                _ => {}
            }
        }
    }
    Ok(if invalid_count > 0 || (strict && res.conflicts > 0) {
        2
    } else {
        0
    })
}

fn cmd_prune(args: &[String]) -> Result<i32> {
    let mut dry_run = false;
    let mut as_json = false;
    for a in args {
        match a.as_str() {
            "--dry-run" => dry_run = true,
            "--json" => as_json = true,
            "-h" | "--help" => {
                println!("usage: lamproom defaults prune [--dry-run] [--json]");
                return Ok(0);
            }
            other => bail!("unknown flag '{other}' for defaults prune"),
        }
    }
    let env = DefaultsEnv::from_process();
    let catalog = DesktopCatalog::load(&env);
    let report = defaults::prune(&env, &catalog, dry_run)?;
    if as_json {
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(0);
    }
    if report.removed.is_empty() {
        println!("no dead entries found");
        return Ok(0);
    }
    let verb = if dry_run { "would remove" } else { "removed" };
    for r in &report.removed {
        println!(
            "  {verb}: {} [{}] {} -> {}",
            r.file.display(),
            r.section,
            r.key,
            r.app
        );
    }
    println!("{verb} {} dead entry/entries", report.removed.len());
    Ok(0)
}

pub fn run_doctor_mime(as_json: bool) -> Result<i32> {
    let env = DefaultsEnv::from_process();
    let catalog = DesktopCatalog::load(&env);
    let (cfg, cfg_err) = match DefaultsConfig::load(&env) {
        Ok(c) => (c, None),
        Err(e) => (None, Some(format!("{e:#}"))),
    };
    let audit =
        defaults::audit_defaults_with_cfg_error(&env, &catalog, cfg.as_ref(), cfg_err.as_deref());
    let has_fail = audit
        .issues
        .iter()
        .any(|i| i.severity == IssueSeverity::Fail);
    if as_json {
        println!("{}", serde_json::to_string_pretty(&audit)?);
        return Ok(if has_fail { 1 } else { 0 });
    }
    if audit.ok() {
        println!(
            "ok    default apps clean ({} categories checked)",
            audit.categories.len()
        );
        return Ok(0);
    }
    for issue in &audit.issues {
        let tag = match issue.severity {
            IssueSeverity::Fail => "fail",
            IssueSeverity::Warn => "warn",
        };
        println!(
            "  {tag}  {:<28} {} (fix: {})",
            issue.target, issue.message, issue.fix
        );
    }
    Ok(if has_fail { 1 } else { 0 })
}

fn cmd_doctor(args: &[String]) -> Result<i32> {
    let mut as_json = false;
    for a in args {
        match a.as_str() {
            "--json" => as_json = true,
            "-h" | "--help" => {
                println!("usage: lamproom defaults doctor [--json]");
                return Ok(0);
            }
            other => bail!("unknown flag '{other}' for defaults doctor"),
        }
    }
    run_doctor_mime(as_json)
}

fn cmd_export() -> Result<i32> {
    let env = DefaultsEnv::from_process();
    let catalog = DesktopCatalog::load(&env);
    print!("{}", defaults::export_toml(&env, &catalog)?);
    Ok(0)
}

fn cmd_route(args: &[String]) -> Result<i32> {
    let mut as_json = false;
    let mut url: Option<String> = None;
    for a in args {
        match a.as_str() {
            "--json" => as_json = true,
            "-h" | "--help" => {
                println!("usage: lamproom defaults route <URL> [--json]");
                return Ok(0);
            }
            s if s.starts_with('-') => bail!("unknown flag '{s}' for defaults route"),
            s if url.is_none() => url = Some(s.to_owned()),
            s => bail!("unexpected argument '{s}' for defaults route"),
        }
    }
    let Some(url) = url else {
        bail!("usage: lamproom defaults route <URL> [--json]");
    };
    let env = DefaultsEnv::from_process();
    let cfg = DefaultsConfig::load(&env)?.unwrap_or_default();
    let m = defaults::resolve_browser_route(&cfg.browser_routing, &url);
    if as_json {
        println!("{}", serde_json::to_string_pretty(&m)?);
    } else {
        let pat = m.matched_pattern.as_deref().unwrap_or("default");
        println!("{}  zone={}  rule={pat}", m.profile, m.zone);
    }
    Ok(0)
}

fn cmd_open(args: &[String]) -> Result<i32> {
    let mut urls = Vec::new();
    for a in args {
        match a.as_str() {
            "-h" | "--help" => {
                println!("usage: lamproom defaults open <URL...>");
                return Ok(0);
            }
            s => urls.push(s.to_owned()),
        }
    }
    if urls.is_empty() {
        bail!("usage: lamproom defaults open <URL...>");
    }
    let env = DefaultsEnv::from_process();
    let cfg = DefaultsConfig::load(&env)?.unwrap_or_default();
    let bin = {
        let raw = cfg.browser_routing.browser_bin.trim();
        if raw.is_empty() {
            "google-chrome-stable"
        } else {
            raw
        }
    };
    let mut order: Vec<String> = Vec::new();
    let mut groups: std::collections::BTreeMap<String, Vec<String>> =
        std::collections::BTreeMap::new();
    for url in urls {
        let m = defaults::resolve_browser_route(&cfg.browser_routing, &url);
        if !groups.contains_key(&m.profile) {
            order.push(m.profile.clone());
        }
        groups.entry(m.profile).or_default().push(url);
    }
    for prof in order {
        let list = &groups[&prof];
        let mut cmd = Command::new(bin);
        cmd.arg(format!("--profile-directory={prof}"))
            .args(list)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        cmd.spawn()
            .map_err(|e| anyhow::anyhow!("launching '{bin}' for profile '{prof}': {e}"))?;
    }
    Ok(0)
}

//! Work vs personal context firewall hygiene checks.

use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZoneHygieneAudit {
    pub ok: bool,
    pub git_credentials_file: bool,
    pub store_helper: bool,
    pub include_if_count: usize,
    pub work_repos: usize,
    pub personal_repos: usize,
    pub leaked_repos: Vec<String>,
    pub broker_zones_present: bool,
    pub broker_installed: bool,
    pub issues: Vec<String>,
}

/// Inspects `~/.git-credentials`, `~/.gitconfig`, direct repositories under
/// `sites_dir`, and `$XDG_CONFIG_HOME/broker/zones.toml` without spawning git
/// per repo or reading secret values.
pub fn audit_zone_hygiene(
    home: &Path,
    config_home: &Path,
    sites_dir: &Path,
    broker_installed: bool,
) -> ZoneHygieneAudit {
    let mut audit = ZoneHygieneAudit {
        ok: true,
        broker_installed,
        ..Default::default()
    };

    if home.join(".git-credentials").exists() {
        audit.git_credentials_file = true;
        audit.ok = false;
        audit.issues.push(
            "~/.git-credentials exists on disk (migrate to gh/glab keyring helpers and remove it)"
                .to_owned(),
        );
    }

    let global_cfg = home.join(".gitconfig");
    let parsed_global = parse_git_config(&global_cfg);
    audit.store_helper = parsed_global.store_helper;
    audit.include_if_count = parsed_global.include_ifs.len();
    if parsed_global.store_helper {
        audit.ok = false;
        audit
            .issues
            .push("~/.gitconfig uses [credential] helper = store (plaintext storage)".to_owned());
    }

    let mut rules: Vec<(String, String)> = Vec::new();
    for (cond, target_raw) in &parsed_global.include_ifs {
        let expanded = expand_home(target_raw, home);
        let target = if expanded.is_absolute() {
            expanded
        } else {
            home.join(expanded)
        };
        let target_cfg = parse_git_config(&target);
        if let Some(email) = target_cfg.user_email {
            rules.push((cond.clone(), email));
        }
    }

    if let Ok(entries) = std::fs::read_dir(sites_dir) {
        let mut names: Vec<_> = entries.flatten().collect();
        names.sort_by_key(|e| e.file_name());
        for entry in names.into_iter().take(200) {
            let repo = entry.path();
            if !repo.is_dir() {
                continue;
            }
            let Some(git_common) = find_git_common_dir(&repo) else {
                continue;
            };
            let cfg = parse_git_config(&git_common.join("config"));
            if cfg.remotes.is_empty() {
                continue;
            }
            let is_work = cfg
                .remotes
                .iter()
                .any(|r| match_remote("gitlab.com/digitalturbine/**", r));
            if is_work {
                audit.work_repos += 1;
            } else {
                audit.personal_repos += 1;
            }
            let mut effective = cfg.user_email.clone();
            if effective.is_none() {
                for (cond, email) in &rules {
                    if match_include_if(cond, &cfg.remotes, &repo, home) {
                        effective = Some(email.clone());
                    }
                }
            }
            if effective.is_none() {
                effective = parsed_global.user_email.clone();
            }
            let em = effective.unwrap_or_default().to_ascii_lowercase();
            let repo_name = entry.file_name().to_string_lossy().to_string();
            let is_work_email = em.ends_with("@digitalturbine.com");
            if is_work != is_work_email {
                audit.leaked_repos.push(repo_name);
            }
        }
    }
    audit.leaked_repos.sort();
    if !audit.leaked_repos.is_empty() {
        audit.ok = false;
        audit.issues.push(format!(
            "cross-zone git user.email on: {}",
            audit.leaked_repos.join(", ")
        ));
    }

    let zones_path = config_home.join("broker/zones.toml");
    audit.broker_zones_present = zones_path.exists();
    if broker_installed && !audit.broker_zones_present {
        audit.ok = false;
        audit.issues.push(format!(
            "missing {} (run broker zone status)",
            zones_path.display()
        ));
    }

    audit
}

#[derive(Default)]
struct ParsedGitConfig {
    user_email: Option<String>,
    store_helper: bool,
    include_ifs: Vec<(String, String)>,
    remotes: Vec<String>,
}

fn parse_git_config(path: &Path) -> ParsedGitConfig {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return ParsedGitConfig::default();
    };
    let mut out = ParsedGitConfig::default();
    let mut sec = String::new();
    let mut inc_cond = String::new();
    for line in raw.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') || t.starts_with(';') {
            continue;
        }
        if t.starts_with('[') && t.ends_with(']') {
            let header = t[1..t.len() - 1].trim();
            let lower = header.to_ascii_lowercase();
            inc_cond.clear();
            if lower == "user" {
                sec = "user".to_owned();
            } else if lower == "credential" {
                sec = "credential".to_owned();
            } else if lower.starts_with("remote ") {
                sec = "remote".to_owned();
            } else if lower.starts_with("includeif ") {
                sec = "includeif".to_owned();
                let rest = header["includeif ".len()..].trim();
                inc_cond = rest.trim_matches('"').to_owned();
            } else {
                sec = lower;
            }
            continue;
        }
        let Some((k_raw, v_raw)) = t.split_once('=') else {
            continue;
        };
        let key = k_raw.trim().to_ascii_lowercase();
        let val = v_raw.trim();
        match sec.as_str() {
            "user" if key == "email" && !val.is_empty() => out.user_email = Some(val.to_owned()),
            "credential" if key == "helper" && val.eq_ignore_ascii_case("store") => {
                out.store_helper = true;
            }
            "remote" if key == "url" && !val.is_empty() => out.remotes.push(val.to_owned()),
            "includeif" if key == "path" && !inc_cond.is_empty() && !val.is_empty() => {
                out.include_ifs.push((inc_cond.clone(), val.to_owned()));
            }
            _ => {}
        }
    }
    out
}

fn find_git_common_dir(repo: &Path) -> Option<std::path::PathBuf> {
    let dot_git = repo.join(".git");
    if dot_git.is_dir() {
        return Some(dot_git);
    }
    if dot_git.is_file() {
        let raw = std::fs::read_to_string(&dot_git).ok()?;
        let line = raw.lines().next()?.trim();
        let gitdir_raw = line.strip_prefix("gitdir:")?.trim();
        let gitdir = if Path::new(gitdir_raw).is_absolute() {
            std::path::PathBuf::from(gitdir_raw)
        } else {
            repo.join(gitdir_raw)
        };
        if let Ok(common_raw) = std::fs::read_to_string(gitdir.join("commondir")) {
            let common_rel = common_raw.trim();
            if !common_rel.is_empty() {
                let common = if Path::new(common_rel).is_absolute() {
                    std::path::PathBuf::from(common_rel)
                } else {
                    gitdir.join(common_rel)
                };
                return Some(common);
            }
        }
        return Some(gitdir);
    }
    None
}

fn expand_home(raw: &str, home: &Path) -> std::path::PathBuf {
    if raw == "~" {
        return home.to_path_buf();
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        return home.join(rest);
    }
    std::path::PathBuf::from(raw)
}

fn normalize_remote(raw: &str) -> String {
    let s = raw.trim().to_ascii_lowercase();
    let s = s
        .strip_prefix("https://")
        .or_else(|| s.strip_prefix("http://"))
        .or_else(|| s.strip_prefix("ssh://"))
        .unwrap_or(&s);
    let s = if let Some(idx) = s.find('@') {
        &s[idx + 1..]
    } else {
        s
    };
    let s = s.replace(':', "/");
    let s = s.trim_end_matches(".git");
    s.trim_end_matches('/').to_owned()
}

fn match_remote(pattern: &str, remote: &str) -> bool {
    let pat = normalize_remote(pattern);
    let rem = normalize_remote(remote);
    if let Some(prefix) = pat.strip_suffix("/**") {
        rem == prefix || rem.starts_with(&format!("{prefix}/"))
    } else if let Some(prefix) = pat.strip_suffix("/*") {
        rem.starts_with(&format!("{prefix}/"))
    } else {
        rem == pat
    }
}

fn match_include_if(cond: &str, remotes: &[String], repo: &Path, home: &Path) -> bool {
    if let Some(pat) = cond.strip_prefix("hasconfig:remote.*.url:") {
        return remotes.iter().any(|r| match_remote(pat, r));
    }
    if let Some(dir) = cond.strip_prefix("gitdir:") {
        let base = expand_home(dir.trim_end_matches('/'), home);
        return repo.starts_with(base);
    }
    if let Some(dir) = cond.strip_prefix("gitdir/i:") {
        let base = expand_home(dir.trim_end_matches('/'), home);
        return repo
            .to_string_lossy()
            .to_ascii_lowercase()
            .starts_with(&base.to_string_lossy().to_ascii_lowercase());
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn make_temp(tag: &str) -> std::path::PathBuf {
        static CTR: AtomicU64 = AtomicU64::new(0);
        let n = CTR.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("depot-zones-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("config/broker")).unwrap();
        std::fs::create_dir_all(dir.join("Sites/work-app/.git")).unwrap();
        std::fs::create_dir_all(dir.join("Sites/personal-app/.git")).unwrap();
        std::fs::write(
            dir.join("Sites/work-app/.git/config"),
            "[remote \"origin\"]\n\turl = git@gitlab.com:digitalturbine/work-app.git\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("Sites/personal-app/.git/config"),
            "[remote \"origin\"]\n\turl = https://github.com/nathanielinman/personal-app.git\n",
        )
        .unwrap();
        dir
    }

    #[test]
    fn clean_setup_passes() {
        let dir = make_temp("clean");
        std::fs::write(
            dir.join(".gitconfig"),
            "[user]\n\temail = nate@theoestudio.com\n[includeIf \"hasconfig:remote.*.url:git@gitlab.com:digitalturbine/**\"]\n\tpath = ~/.gitconfig-work\n",
        )
        .unwrap();
        std::fs::write(
            dir.join(".gitconfig-work"),
            "[user]\n\temail = nathaniel.inman@digitalturbine.com\n",
        )
        .unwrap();
        std::fs::write(dir.join("config/broker/zones.toml"), "mode = \"enforce\"\n").unwrap();

        let res = audit_zone_hygiene(&dir, &dir.join("config"), &dir.join("Sites"), true);
        assert!(res.ok, "unexpected issues: {:?}", res.issues);
        assert_eq!(res.work_repos, 1);
        assert_eq!(res.personal_repos, 1);
        assert!(res.leaked_repos.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn detects_credentials_store_and_email_leak() {
        let dir = make_temp("dirty");
        std::fs::write(dir.join(".git-credentials"), "placeholder").unwrap();
        std::fs::write(
            dir.join(".gitconfig"),
            "[user]\n\temail = nate@theoestudio.com\n[credential]\n\thelper = store\n",
        )
        .unwrap();

        let res = audit_zone_hygiene(&dir, &dir.join("config"), &dir.join("Sites"), true);
        assert!(!res.ok);
        assert!(res.git_credentials_file);
        assert!(res.store_helper);
        assert_eq!(res.leaked_repos, vec!["work-app"]);
        assert!(!res.broker_zones_present);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

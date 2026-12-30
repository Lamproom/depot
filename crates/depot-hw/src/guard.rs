//! Out-of-process 15-second dead-man rollback watchdog for display changes.
//!
//! Protocol:
//! 1. Caller writes `pending-display.json` with `armed: false` and a unique token.
//! 2. Caller spawns detached `lamproom display commit-guard --token <tok> --timeout <secs>`.
//! 3. Caller waits until `commit-guard` sets `armed: true` and writes its `guard_pid`.
//! 4. Only then does the caller apply transient IPC changes (zero disk config writes).
//! 5. On `Keep`: caller removes `pending-display.json` (disarming the guard), then
//!    validates and atomically writes `hardware.toml` and the compositor drop-in.
//! 6. On `Revert`, timeout, UI crash, or OOM kill: `commit-guard` sees the matching
//!    token still on disk at deadline, replays `snapshot` unconditionally, removes
//!    `pending-display.json`, and clears the countdown in `hw-status.json`.

use crate::backend::{CompositorBackend, active_conflicts};
use crate::model::{
    DEFAULT_REVERT_SECS, DisplayProfile, HardwareConfig, OutputRule, clean_edid, now_epoch_ms,
    pending_display_path, write_atomic_preserving_symlink,
};
use crate::profile::{has_enabled_output, match_profile_to_live, overlay_profile_fields};
use crate::status::HwBarStatus;
#[cfg(unix)]
use anyhow::Context;
use anyhow::{Result, anyhow, bail};
use bar_anchor::OutputInfo;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

static CLAIM_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PendingDisplayTx {
    pub token: String,
    pub started_epoch_ms: u64,
    pub deadline_epoch_ms: u64,
    pub timeout_secs: u64,
    pub profile_name: Option<String>,
    pub summary: String,
    pub snapshot: Vec<OutputRule>,
    pub proposed: Vec<OutputRule>,
    pub armed: bool,
    pub guard_pid: Option<u32>,
}

impl PendingDisplayTx {
    pub fn load() -> Option<Self> {
        Self::load_from(&pending_display_path())
    }

    pub fn load_from(path: &Path) -> Option<Self> {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        let bytes = serde_json::to_vec_pretty(self)?;
        write_atomic_preserving_symlink(path, &bytes)
    }

    pub fn secs_left(&self) -> u64 {
        let now = now_epoch_ms();
        if self.deadline_epoch_ms <= now {
            0
        } else {
            (self.deadline_epoch_ms - now).div_ceil(1000)
        }
    }
}

fn new_token() -> String {
    format!("{}-{}", std::process::id(), now_epoch_ms())
}

#[cfg(unix)]
fn resolve_lamproom_exe() -> PathBuf {
    if let Ok(cur) = std::env::current_exe() {
        if cur.file_name().and_then(|n| n.to_str()) == Some("lamproom") {
            return cur;
        }
        if let Some(parent) = cur.parent() {
            let sibling = parent.join("lamproom");
            if sibling.is_file() {
                return sibling;
            }
        }
    }
    PathBuf::from("lamproom")
}

/// Atomically creates `path` only if it does not already exist (no race
/// between concurrent callers).
fn create_tx_exclusive(path: &Path, tx: &PendingDisplayTx) -> Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| anyhow!("tx path has no parent: {}", path.display()))?;
    std::fs::create_dir_all(parent)?;
    let bytes = serde_json::to_vec_pretty(tx)?;
    #[cfg(unix)]
    {
        let seq = CLAIM_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = parent.join(format!(".pending.tmp.{}.{seq}", std::process::id()));
        std::fs::write(&tmp, &bytes)?;
        let res = std::fs::hard_link(&tmp, path);
        let _ = std::fs::remove_file(&tmp);
        res.map_err(|e| {
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                anyhow!("another display change is already starting; retry in a moment")
            } else {
                e.into()
            }
        })
    }
    #[cfg(not(unix))]
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .map_err(|e| {
                if e.kind() == std::io::ErrorKind::AlreadyExists {
                    anyhow!("another display change is already starting; retry in a moment")
                } else {
                    e.into()
                }
            })?;
        f.write_all(&bytes)?;
        Ok(())
    }
}

/// Starts a rollback-guarded transient display transition.
pub fn begin_transaction(
    backend: &dyn CompositorBackend,
    proposed: Vec<OutputRule>,
    profile_name: Option<String>,
    summary: String,
    timeout_secs: u64,
) -> Result<PendingDisplayTx> {
    if !has_enabled_output(&proposed) {
        bail!("refusing to disable every output; at least one monitor must stay enabled");
    }
    let tx_path = pending_display_path();
    if tx_path.exists() && PendingDisplayTx::load_from(&tx_path).is_none() {
        std::thread::sleep(Duration::from_millis(50));
        if tx_path.exists() && PendingDisplayTx::load_from(&tx_path).is_none() {
            let _ = std::fs::remove_file(&tx_path);
        }
    }
    if let Some(existing) = PendingDisplayTx::load_from(&tx_path) {
        if existing.secs_left() > 0 {
            bail!(
                "another display change is awaiting confirmation ({}s left); confirm or revert it first",
                existing.secs_left()
            );
        }
        // Recover an expired transaction whose watchdog died or has not polled yet
        // BEFORE snapshotting live outputs.
        if let Some(claimed) = claim_transaction(&tx_path, Some(&existing.token))? {
            replay_with_backoff(backend, &claimed.tx.snapshot, &claimed.claim_path)?;
            let tx = claimed.finish();
            clear_bar_revert(&tx.token);
        }
    }

    let live_outputs = backend.query_outputs()?;
    let cfg = HardwareConfig::load();
    let snapshot = snapshot_from_live(&live_outputs, &cfg);
    if !has_enabled_output(&snapshot) {
        bail!("cannot snapshot displays: no currently enabled outputs found");
    }

    let secs = if timeout_secs == 0 {
        DEFAULT_REVERT_SECS
    } else {
        timeout_secs
    };
    let now = now_epoch_ms();
    let token = new_token();
    let tx = PendingDisplayTx {
        token: token.clone(),
        started_epoch_ms: now,
        deadline_epoch_ms: now + secs * 1000,
        timeout_secs: secs,
        profile_name,
        summary: summary.clone(),
        snapshot: snapshot.clone(),
        proposed: proposed.clone(),
        armed: false,
        guard_pid: None,
    };
    create_tx_exclusive(&tx_path, &tx)?;

    // Spawn the detached dead-man guard BEFORE touching any output mode.
    if let Err(e) = spawn_commit_guard(&token, secs) {
        if let Ok(Some(c)) = claim_transaction(&tx_path, Some(&token)) {
            c.finish();
        }
        return Err(e);
    }

    // Wait up to 1500ms for the guard to arm itself (systemd-run can take ~150ms)
    // before the compositor switches modes.
    let deadline = Instant::now() + Duration::from_millis(1500);
    let armed_tx = loop {
        if let Some(cur) = PendingDisplayTx::load_from(&tx_path)
            && cur.token == token
            && cur.armed
        {
            break cur;
        }
        if Instant::now() >= deadline {
            if let Ok(Some(c)) = claim_transaction(&tx_path, Some(&token)) {
                c.finish();
            }
            bail!("timed out waiting for commit-guard watchdog to arm; no display change applied");
        }
        std::thread::sleep(Duration::from_millis(15));
    };

    let _ = HwBarStatus::update(|st| {
        st.revert_token = Some(token.clone());
        st.revert_deadline_epoch_ms = Some(armed_tx.deadline_epoch_ms);
        st.revert_summary = Some(summary.clone());
    });

    if let Err(apply_err) = backend.apply_outputs_transient(&proposed) {
        // Keep `pending-display.json` armed while replaying so the detached
        // watchdog stays active if this process dies or retries fail.
        if let Err(rb_err) = replay_with_backoff(backend, &snapshot, &tx_path) {
            bail!("display apply failed ({apply_err:#}); rollback also failed ({rb_err:#})");
        }
        if let Ok(Some(c)) = claim_transaction(&tx_path, Some(&token)) {
            c.finish();
        }
        clear_bar_revert(&token);
        return Err(apply_err);
    }

    Ok(armed_tx)
}

#[cfg(unix)]
fn spawn_commit_guard(token: &str, timeout_secs: u64) -> Result<()> {
    use std::os::unix::process::CommandExt;
    let exe = resolve_lamproom_exe();
    let timeout_s = timeout_secs.to_string();

    // Launch inside its own transient systemd user unit so crashing/restarting
    // gantry.service (KillMode=control-group) cannot take the watchdog down.
    let unit = format!(
        "lamproom-display-guard-{}",
        token.replace(|c: char| !c.is_ascii_alphanumeric() && c != '-', "-")
    );
    let mut sd = Command::new("systemd-run");
    sd.args(["--user", "--collect", "--quiet", &format!("--unit={unit}")]);
    for var in [
        "ROADBED_SOCKET",
        "NIRI_SOCKET",
        "SWAYSOCK",
        "WAYLAND_DISPLAY",
        "XDG_RUNTIME_DIR",
        "XDG_CONFIG_HOME",
        "XDG_STATE_HOME",
        "BAR_ANCHOR_RUNTIME_DIR",
        "BAR_ANCHOR_STATE_DIR",
        "LAMPROOM_HARDWARE_CONFIG",
        "LAMPROOM_COMPOSITOR_STATE_DIR",
        "HOME",
        "PATH",
    ] {
        if let Ok(val) = std::env::var(var) {
            sd.arg(format!("--setenv={var}={val}"));
        }
    }
    sd.arg("--")
        .arg(&exe)
        .args([
            "display",
            "commit-guard",
            "--token",
            token,
            "--timeout",
            &timeout_s,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if sd.status().is_ok_and(|s| s.success()) {
        return Ok(());
    }

    Command::new(&exe)
        .args([
            "display",
            "commit-guard",
            "--token",
            token,
            "--timeout",
            &timeout_s,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .with_context(|| format!("spawning `{}` commit-guard", exe.display()))?;
    Ok(())
}

#[cfg(not(unix))]
fn spawn_commit_guard(_token: &str, _timeout_secs: u64) -> Result<()> {
    bail!("display commit-guard requires Linux Wayland")
}

struct ClaimedTx {
    tx: PendingDisplayTx,
    claim_path: PathBuf,
}

impl ClaimedTx {
    fn finish(self) -> PendingDisplayTx {
        let _ = std::fs::remove_file(&self.claim_path);
        self.tx
    }
}

/// Atomically claims `path` by renaming it aside when its `token` matches, so
/// exactly one of `{confirm, revert, commit-guard}` can win the transaction.
/// Keeps `claim_path` on disk until `finish()` so failed rollbacks stay recoverable.
fn claim_transaction(path: &Path, token: Option<&str>) -> Result<Option<ClaimedTx>> {
    let Some(cur) = PendingDisplayTx::load_from(path) else {
        return Ok(None);
    };
    if let Some(want) = token
        && cur.token != want
    {
        return Ok(None);
    }
    let seq = CLAIM_SEQ.fetch_add(1, Ordering::Relaxed);
    let claim_path = path.with_extension(format!("claim.{}.{seq}", std::process::id()));
    match std::fs::rename(path, &claim_path) {
        Ok(()) => {
            let Some(claimed) = PendingDisplayTx::load_from(&claim_path) else {
                let _ = std::fs::remove_file(&claim_path);
                return Ok(None);
            };
            if let Some(want) = token
                && claimed.token != want
            {
                // A newer transaction replaced ours between read and rename; restore it.
                let _ = std::fs::rename(&claim_path, path);
                return Ok(None);
            }
            Ok(Some(ClaimedTx {
                tx: claimed,
                claim_path,
            }))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn replay_with_backoff(
    backend: &dyn CompositorBackend,
    snapshot: &[OutputRule],
    recovery_path: &Path,
) -> Result<()> {
    let mut last_err = None;
    for delay_ms in [0u64, 200, 400, 600, 800, 1000] {
        if delay_ms > 0 {
            std::thread::sleep(Duration::from_millis(delay_ms));
        }
        match backend.apply_outputs_transient(snapshot) {
            Ok(()) => return Ok(()),
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err
        .unwrap_or_else(|| anyhow!("rollback failed"))
        .context(format!(
            "rollback snapshot preserved at {}",
            recovery_path.display()
        )))
}

/// Runs inside the detached watchdog process. Exits 0 cleanly if disarmed by
/// `confirm` or `revert`; otherwise replays `snapshot` at deadline with retries.
pub fn run_commit_guard(
    backend: &dyn CompositorBackend,
    token: &str,
    timeout_secs: u64,
) -> Result<()> {
    let tx_path = pending_display_path();
    run_commit_guard_at(backend, token, timeout_secs, &tx_path, true)
}

fn run_commit_guard_at(
    backend: &dyn CompositorBackend,
    token: &str,
    timeout_secs: u64,
    tx_path: &Path,
    update_status: bool,
) -> Result<()> {
    // Update in place (no create/rename) so a concurrent timeout claim in
    // `begin_transaction` cannot be undone by recreating the file.
    arm_transaction_in_place(tx_path, token)?;

    let deadline = Instant::now() + Duration::from_secs(timeout_secs.max(1));
    loop {
        let Some(cur) = PendingDisplayTx::load_from(tx_path) else {
            return Ok(());
        };
        if cur.token != token {
            return Ok(());
        }
        let secs = cur.secs_left();
        if Instant::now() >= deadline || secs == 0 {
            let Some(claimed) = claim_transaction(tx_path, Some(token))? else {
                return Ok(());
            };
            let res = replay_with_backoff(backend, &claimed.tx.snapshot, &claimed.claim_path);
            if res.is_ok() {
                claimed.finish();
            }
            if update_status {
                clear_bar_revert(token);
            }
            return res;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn snapshot_from_live(live_outputs: &[OutputInfo], cfg: &HardwareConfig) -> Vec<OutputRule> {
    let mut snapshot: Vec<OutputRule> = live_outputs.iter().map(OutputRule::from_live).collect();
    // Overlay only from the currently active profile (never the target profile
    // or an arbitrary match), so reverting never enables unapplied settings.
    if let Some(active_name) = cfg.displays.active_profile.as_deref()
        && let Some(active) = cfg.find_profile(active_name)
        && match_profile_to_live(active, live_outputs).is_some()
    {
        overlay_profile_fields(&mut snapshot, live_outputs, active);
    }
    snapshot
}

fn arm_transaction_in_place(tx_path: &Path, token: &str) -> Result<bool> {
    use std::io::{Read, Seek, SeekFrom, Write};
    let mut f = match std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(tx_path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    let mut raw = String::new();
    f.read_to_string(&mut raw)?;
    let Ok(mut tx) = serde_json::from_str::<PendingDisplayTx>(&raw) else {
        return Ok(false);
    };
    if tx.token != token {
        return Ok(false);
    }
    tx.armed = true;
    tx.guard_pid = Some(std::process::id());
    let mut bytes = serde_json::to_vec_pretty(&tx)?;
    // Pad with trailing spaces instead of truncating so the file is never empty
    // or unparseable if the process dies mid-write.
    if bytes.len() < raw.len() {
        bytes.resize(raw.len(), b' ');
    }
    f.seek(SeekFrom::Start(0))?;
    f.write_all(&bytes)?;
    f.flush()?;
    Ok(true)
}

fn rules_compatible(a: &[OutputRule], b: &[OutputRule]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut map_a: std::collections::BTreeMap<String, &OutputRule> =
        std::collections::BTreeMap::new();
    for r in a {
        let Some(c) = r.connector.as_deref() else {
            return false;
        };
        if map_a.insert(c.to_ascii_lowercase(), r).is_some() {
            return false;
        }
    }
    let differs = |x: Option<&str>, y: Option<&str>| -> bool {
        matches!(
            (clean_edid(x), clean_edid(y)),
            (Some(lx), Some(ly)) if !lx.eq_ignore_ascii_case(&ly)
        )
    };
    let mut seen_b = std::collections::BTreeSet::new();
    for r in b {
        let Some(c) = r.connector.as_deref() else {
            return false;
        };
        let key = c.to_ascii_lowercase();
        if !seen_b.insert(key.clone()) {
            return false;
        }
        let Some(other) = map_a.get(&key) else {
            return false;
        };
        if differs(other.make.as_deref(), r.make.as_deref())
            || differs(other.model.as_deref(), r.model.as_deref())
            || differs(other.serial.as_deref(), r.serial.as_deref())
        {
            return false;
        }
    }
    true
}

fn choose_profile_name(
    cfg: &HardwareConfig,
    proposed: &[OutputRule],
    explicit: Option<&str>,
) -> String {
    if let Some(name) = explicit {
        return name.to_owned();
    }
    let want: std::collections::BTreeSet<String> = proposed
        .iter()
        .filter_map(|r| r.connector.as_deref().map(|s| s.to_ascii_lowercase()))
        .collect();
    if let Some(active) = cfg.displays.active_profile.as_deref()
        && let Some(p) = cfg.displays.profiles.iter().find(|p| p.name == active)
        && rules_compatible(&p.outputs, proposed)
    {
        return p.name.clone();
    }
    if let Some(p) = cfg
        .displays
        .profiles
        .iter()
        .find(|p| rules_compatible(&p.outputs, proposed))
    {
        return p.name.clone();
    }
    let base = if want.is_empty() {
        "custom".to_owned()
    } else {
        want.into_iter().collect::<Vec<_>>().join("-")
    };
    if cfg.find_profile(&base).is_none() {
        return base;
    }
    for n in 2..=99 {
        let cand = format!("{base}-{n}");
        if cfg.find_profile(&cand).is_none() {
            return cand;
        }
    }
    format!("{base}-{}", now_epoch_ms())
}

/// Confirms a pending transaction: validates config and drop-in BEFORE disarming
/// the watchdog, then atomically claims, writes drop-in and `hardware.toml`.
pub fn confirm_transaction(
    backend: &dyn CompositorBackend,
    token: Option<&str>,
) -> Result<PendingDisplayTx> {
    let tx_path = pending_display_path();
    let cfg_path = crate::model::hardware_config_path();
    confirm_transaction_at(backend, token, &tx_path, cfg_path.as_deref(), true)
}

fn confirm_transaction_at(
    backend: &dyn CompositorBackend,
    token: Option<&str>,
    tx_path: &Path,
    cfg_path: Option<&Path>,
    update_status: bool,
) -> Result<PendingDisplayTx> {
    let peek = PendingDisplayTx::load_from(tx_path)
        .ok_or_else(|| anyhow!("no matching pending display transaction to confirm"))?;
    if let Some(want) = token
        && peek.token != want
    {
        bail!("pending display transaction token mismatch");
    }

    // Fail BEFORE disarming if hardware.toml is corrupt or drop-in validation fails.
    let mut cfg = match cfg_path {
        Some(p) => HardwareConfig::load_strict(p)?,
        None => HardwareConfig::load_strict_default()?,
    };
    if let Err(e) = backend.validate_displays(&peek.proposed) {
        if update_status {
            let _ = HwBarStatus::update(|st| st.validation_error = Some(e.to_string()));
        }
        return Err(e);
    }

    let claimed = claim_transaction(tx_path, Some(&peek.token))?
        .ok_or_else(|| anyhow!("no matching pending display transaction to confirm"))?;
    if update_status {
        clear_bar_revert(&claimed.tx.token);
    }

    let profile_name = choose_profile_name(
        &cfg,
        &claimed.tx.proposed,
        claimed.tx.profile_name.as_deref(),
    );
    cfg.upsert_profile(DisplayProfile {
        name: profile_name.clone(),
        outputs: claimed.tx.proposed.clone(),
    });
    cfg.displays.active_profile = Some(profile_name.clone());
    cfg.sanitize();

    if let Err(e) = backend.validate_and_write_displays(&claimed.tx.proposed) {
        if update_status {
            let _ = HwBarStatus::update(|st| st.validation_error = Some(e.to_string()));
        }
        claimed.finish();
        return Err(e);
    }
    let save_res = match cfg_path {
        Some(p) => cfg.save_to(p),
        None => cfg.save().map(|_| ()),
    };
    let tx = claimed.finish();
    save_res?;
    if update_status {
        let conflicts = active_conflicts(backend, &cfg);
        let _ = HwBarStatus::update(|st| {
            st.active_profile = Some(profile_name);
            st.validation_error = None;
            st.conflict_summary = conflicts
                .first()
                .map(|c| format!("{}: {}", c.key, c.detail));
        });
    }
    Ok(tx)
}

/// Immediately reverts a pending transaction by replaying its snapshot while
/// the transaction stays armed, then atomically claiming it on success.
pub fn revert_transaction(
    backend: &dyn CompositorBackend,
    token: Option<&str>,
) -> Result<PendingDisplayTx> {
    let tx_path = pending_display_path();
    revert_transaction_at(backend, token, &tx_path, true)
}

fn revert_transaction_at(
    backend: &dyn CompositorBackend,
    token: Option<&str>,
    tx_path: &Path,
    update_status: bool,
) -> Result<PendingDisplayTx> {
    let peek = PendingDisplayTx::load_from(tx_path)
        .ok_or_else(|| anyhow!("no pending display transaction to revert"))?;
    if let Some(want) = token
        && peek.token != want
    {
        bail!("pending display transaction token does not match");
    }
    replay_with_backoff(backend, &peek.snapshot, tx_path)?;
    if let Some(claimed) = claim_transaction(tx_path, Some(&peek.token))? {
        claimed.finish();
    }
    if update_status {
        clear_bar_revert(&peek.token);
    }
    Ok(peek)
}

fn clear_bar_revert(token: &str) {
    let _ = HwBarStatus::update(|st| {
        if st.revert_token.as_deref() == Some(token) {
            st.revert_token = None;
            st.revert_deadline_epoch_ms = None;
            st.revert_summary = None;
            st.validation_error = None;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::{BackendKind, Capabilities, ConfigConflict};
    use crate::model::InputConfig;
    use bar_anchor::{OutputInfo, OutputMode, OutputTransform};
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    struct FakeBackend {
        applied: Arc<Mutex<Vec<Vec<OutputRule>>>>,
        persisted: Arc<Mutex<Vec<Vec<OutputRule>>>>,
        live: Vec<OutputInfo>,
        fail_validate: bool,
        fail_apply_times: Arc<Mutex<usize>>,
    }

    impl CompositorBackend for FakeBackend {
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
            "Fake".into()
        }
        fn query_outputs(&self) -> Result<Vec<OutputInfo>> {
            Ok(self.live.clone())
        }
        fn apply_outputs_transient(&self, rules: &[OutputRule]) -> Result<()> {
            let mut rem = self.fail_apply_times.lock().unwrap();
            if *rem > 0 {
                *rem -= 1;
                bail!("transient IPC failure");
            }
            self.applied.lock().unwrap().push(rules.to_vec());
            Ok(())
        }
        fn compile_displays(&self, _rules: &[OutputRule]) -> String {
            String::new()
        }
        fn compile_input(&self, _cfg: &InputConfig) -> String {
            String::new()
        }
        fn displays_dropin_path(&self) -> Option<PathBuf> {
            None
        }
        fn input_dropin_path(&self) -> Option<PathBuf> {
            None
        }
        fn main_config_path(&self) -> Option<PathBuf> {
            None
        }
        fn validate_displays(&self, _rules: &[OutputRule]) -> Result<()> {
            if self.fail_validate {
                bail!("validation rejected");
            }
            Ok(())
        }
        fn validate_and_write_displays(&self, rules: &[OutputRule]) -> Result<PathBuf> {
            self.persisted.lock().unwrap().push(rules.to_vec());
            Ok(PathBuf::from("/tmp/fake.kdl"))
        }
        fn validate_and_write_input(&self, _cfg: &InputConfig) -> Result<PathBuf> {
            Ok(PathBuf::from("/tmp/fake-input.kdl"))
        }
        fn validate_current(&self) -> Result<()> {
            Ok(())
        }
        fn apply_input_live(&self, _cfg: &InputConfig) -> Result<()> {
            Ok(())
        }
        fn reload_config(&self) -> Result<()> {
            Ok(())
        }
        fn detect_conflicts(&self) -> Vec<ConfigConflict> {
            Vec::new()
        }
        fn workspace_pins(&self) -> BTreeMap<String, Vec<String>> {
            BTreeMap::new()
        }
        fn include_snippet(&self) -> String {
            String::new()
        }
    }

    #[test]
    fn guard_reverts_when_unconfirmed_and_skips_when_disarmed() {
        let dir = std::env::temp_dir().join(format!(
            "depot-hw-guard-test-{}-{}",
            std::process::id(),
            now_epoch_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let tx_path = dir.join("pending-display.json");
        let cfg_path = dir.join("hardware.toml");
        let applied = Arc::new(Mutex::new(Vec::new()));
        let persisted = Arc::new(Mutex::new(Vec::new()));
        let fail_apply_times = Arc::new(Mutex::new(0usize));
        let backend = FakeBackend {
            applied: applied.clone(),
            persisted: persisted.clone(),
            fail_validate: false,
            fail_apply_times: fail_apply_times.clone(),
            live: vec![OutputInfo {
                name: "DP-2".into(),
                make: "Samsung".into(),
                model: "LC49G95T".into(),
                serial: Some("H4ZT301461".into()),
                physical_mm: Some([1190, 340]),
                enabled: true,
                focused: true,
                x: 0,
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
            }],
        };

        let snapshot = vec![OutputRule::from_live(&backend.live[0])];
        let mut proposed = snapshot.clone();
        proposed[0].mode = Some("2560x1440@119.998".into());
        let mk_tx = |tok: &str, deadline_ms: u64| PendingDisplayTx {
            token: tok.into(),
            started_epoch_ms: now_epoch_ms(),
            deadline_epoch_ms: deadline_ms,
            timeout_secs: 1,
            profile_name: Some("test".into()),
            summary: "DP-2 -> 120Hz".into(),
            snapshot: snapshot.clone(),
            proposed: proposed.clone(),
            armed: false,
            guard_pid: None,
        };

        // 1. Atomic claim: wrong token leaves file intact; only first matching claim wins.
        mk_tx("tok-claim", now_epoch_ms() + 10_000)
            .save_to(&tx_path)
            .unwrap();
        assert!(
            claim_transaction(&tx_path, Some("wrong-token"))
                .unwrap()
                .is_none()
        );
        assert!(tx_path.exists());
        assert_eq!(
            claim_transaction(&tx_path, Some("tok-claim"))
                .unwrap()
                .unwrap()
                .tx
                .token,
            "tok-claim"
        );
        assert!(
            claim_transaction(&tx_path, Some("tok-claim"))
                .unwrap()
                .is_none()
        );
        assert!(!tx_path.exists());

        // 2. Expired unconfirmed transaction retries transient IPC failure and cleans claim file on success.
        *fail_apply_times.lock().unwrap() = 1;
        mk_tx("tok-expire", now_epoch_ms().saturating_sub(100))
            .save_to(&tx_path)
            .unwrap();
        run_commit_guard_at(&backend, "tok-expire", 1, &tx_path, false).unwrap();
        assert!(!tx_path.exists());
        assert_eq!(*applied.lock().unwrap(), vec![snapshot.clone()]);
        applied.lock().unwrap().clear();

        // 3. Confirmed transaction disarms guard, persists config + drop-in, and skips revert.
        mk_tx("tok-confirm", now_epoch_ms() + 10_000)
            .save_to(&tx_path)
            .unwrap();
        confirm_transaction_at(
            &backend,
            Some("tok-confirm"),
            &tx_path,
            Some(&cfg_path),
            false,
        )
        .unwrap();
        assert!(!tx_path.exists());
        assert_eq!(*persisted.lock().unwrap(), vec![proposed.clone()]);
        let saved = HardwareConfig::load_strict(&cfg_path).unwrap();
        assert_eq!(saved.displays.active_profile.as_deref(), Some("test"));
        assert_eq!(saved.find_profile("test").unwrap().outputs, proposed);
        run_commit_guard_at(&backend, "tok-confirm", 1, &tx_path, false).unwrap();
        assert!(applied.lock().unwrap().is_empty());

        // 4. Validation failure keeps transaction armed (S10).
        let bad_backend = FakeBackend {
            applied: applied.clone(),
            persisted: persisted.clone(),
            live: backend.live.clone(),
            fail_validate: true,
            fail_apply_times: Arc::new(Mutex::new(0)),
        };
        mk_tx("tok-bad-val", now_epoch_ms() + 10_000)
            .save_to(&tx_path)
            .unwrap();
        assert!(
            confirm_transaction_at(
                &bad_backend,
                Some("tok-bad-val"),
                &tx_path,
                Some(&cfg_path),
                false,
            )
            .is_err()
        );
        assert!(tx_path.exists());
        claim_transaction(&tx_path, Some("tok-bad-val"))
            .unwrap()
            .unwrap()
            .finish();

        // 5. Corrupt hardware.toml refuses confirm without disarming or overwriting (S2).
        let corrupt_cfg = dir.join("corrupt.toml");
        std::fs::write(&corrupt_cfg, "not valid = [toml").unwrap();
        mk_tx("tok-corrupt", now_epoch_ms() + 10_000)
            .save_to(&tx_path)
            .unwrap();
        assert!(
            confirm_transaction_at(
                &backend,
                Some("tok-corrupt"),
                &tx_path,
                Some(&corrupt_cfg),
                false,
            )
            .is_err()
        );
        assert!(tx_path.exists());
        assert_eq!(
            std::fs::read_to_string(&corrupt_cfg).unwrap(),
            "not valid = [toml"
        );
        claim_transaction(&tx_path, Some("tok-corrupt"))
            .unwrap()
            .unwrap()
            .finish();

        // 6. Unmatched profile_name=None never overwrites existing two-output profile (S3).
        let two_out_cfg = dir.join("two-out.toml");
        let mut cfg = HardwareConfig::default();
        cfg.upsert_profile(DisplayProfile {
            name: "g9-pbp-desk".into(),
            outputs: vec![
                OutputRule {
                    connector: Some("DP-3".into()),
                    ..Default::default()
                },
                OutputRule {
                    connector: Some("DP-2".into()),
                    ..Default::default()
                },
            ],
        });
        cfg.displays.active_profile = Some("g9-pbp-desk".into());
        cfg.save_to(&two_out_cfg).unwrap();
        let mut single_tx = mk_tx("tok-single", now_epoch_ms() + 10_000);
        single_tx.profile_name = None;
        single_tx.save_to(&tx_path).unwrap();
        confirm_transaction_at(
            &backend,
            Some("tok-single"),
            &tx_path,
            Some(&two_out_cfg),
            false,
        )
        .unwrap();
        let updated = HardwareConfig::load_strict(&two_out_cfg).unwrap();
        assert_eq!(
            updated.find_profile("g9-pbp-desk").unwrap().outputs.len(),
            2
        );
        assert_eq!(updated.displays.active_profile.as_deref(), Some("dp-2"));

        // 7. Same connector with contradicting EDID never overwrites saved profile (S3).
        let edid_cfg = dir.join("edid.toml");
        let mut cfg = HardwareConfig::default();
        cfg.upsert_profile(DisplayProfile {
            name: "home".into(),
            outputs: vec![OutputRule {
                connector: Some("HDMI-A-1".into()),
                make: Some("LG".into()),
                enabled: true,
                ..Default::default()
            }],
        });
        cfg.displays.active_profile = Some("home".into());
        cfg.save_to(&edid_cfg).unwrap();
        let mut dell_tx = mk_tx("tok-dell", now_epoch_ms() + 10_000);
        dell_tx.profile_name = None;
        dell_tx.proposed = vec![OutputRule {
            connector: Some("HDMI-A-1".into()),
            make: Some("Dell".into()),
            enabled: true,
            ..Default::default()
        }];
        dell_tx.save_to(&tx_path).unwrap();
        confirm_transaction_at(&backend, Some("tok-dell"), &tx_path, Some(&edid_cfg), false)
            .unwrap();
        let updated = HardwareConfig::load_strict(&edid_cfg).unwrap();
        assert_eq!(
            updated.find_profile("home").unwrap().outputs[0]
                .make
                .as_deref(),
            Some("LG")
        );
        assert_eq!(updated.displays.active_profile.as_deref(), Some("hdmi-a-1"));

        // 8. Revert leaves transaction armed if all replay retries fail (R2-3).
        let failing_backend = FakeBackend {
            applied: applied.clone(),
            persisted: persisted.clone(),
            live: backend.live.clone(),
            fail_validate: false,
            fail_apply_times: Arc::new(Mutex::new(99)),
        };
        mk_tx("tok-fail-rb", now_epoch_ms() + 10_000)
            .save_to(&tx_path)
            .unwrap();
        assert!(
            revert_transaction_at(&failing_backend, Some("tok-fail-rb"), &tx_path, false).is_err()
        );
        assert!(tx_path.exists());
        claim_transaction(&tx_path, Some("tok-fail-rb"))
            .unwrap()
            .unwrap()
            .finish();

        // 9. Arming in place does not recreate a deleted/claimed transaction (R2-5).
        assert!(!arm_transaction_in_place(&tx_path, "tok-gone").unwrap());
        assert!(!tx_path.exists());

        // 10. Snapshot overlays only active_profile, never target or arbitrary match (R2-6).
        let vrr_live = vec![OutputInfo {
            name: "DP-1".into(),
            make: "Test".into(),
            model: "Vrr".into(),
            serial: Some("1".into()),
            physical_mm: None,
            enabled: true,
            focused: true,
            x: 0,
            y: 0,
            width: 2560,
            height: 1440,
            scale: 1.0,
            transform: OutputTransform::Normal,
            vrr_supported: true,
            vrr_enabled: false,
            modes: vec![OutputMode {
                width: 2560,
                height: 1440,
                refresh_mhz: 144000,
                preferred: true,
                current: true,
            }],
        }];
        let mut two_prof = HardwareConfig::default();
        let mut desk_rule = OutputRule::from_live(&vrr_live[0]);
        desk_rule.vrr = crate::model::VrrMode::Off;
        let mut game_rule = OutputRule::from_live(&vrr_live[0]);
        game_rule.vrr = crate::model::VrrMode::OnDemand;
        two_prof.upsert_profile(DisplayProfile {
            name: "desk".into(),
            outputs: vec![desk_rule],
        });
        two_prof.upsert_profile(DisplayProfile {
            name: "game".into(),
            outputs: vec![game_rule],
        });
        two_prof.displays.active_profile = Some("desk".into());
        assert_eq!(
            snapshot_from_live(&vrr_live, &two_prof)[0].vrr,
            crate::model::VrrMode::Off
        );
        two_prof.displays.active_profile = None;
        assert_eq!(
            snapshot_from_live(&vrr_live, &two_prof)[0].vrr,
            crate::model::VrrMode::Off
        );
        two_prof.displays.active_profile = Some("game".into());
        assert_eq!(
            snapshot_from_live(&vrr_live, &two_prof)[0].vrr,
            crate::model::VrrMode::OnDemand
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}

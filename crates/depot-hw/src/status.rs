//! Shared runtime status emitted for `lamproom bar` and `lamproom-board`.

use crate::model::{hw_status_path, now_epoch_ms, write_atomic_preserving_symlink};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct HwBarStatus {
    pub active_profile: Option<String>,
    pub revert_token: Option<String>,
    pub revert_deadline_epoch_ms: Option<u64>,
    pub revert_summary: Option<String>,
    pub conflict_summary: Option<String>,
    pub validation_error: Option<String>,
}

impl HwBarStatus {
    pub fn load() -> Self {
        Self::load_from(&hw_status_path())
    }

    pub fn load_from(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> Result<()> {
        self.save_to(&hw_status_path())
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        let bytes = serde_json::to_vec_pretty(self)?;
        write_atomic_preserving_symlink(path, &bytes)
    }

    /// Remaining seconds for an active display rollback countdown, if unexpired.
    pub fn revert_secs_left(&self) -> Option<u64> {
        let _ = self.revert_token.as_ref()?;
        let deadline = self.revert_deadline_epoch_ms?;
        let now = now_epoch_ms();
        (deadline > now).then(|| (deadline - now).div_ceil(1000))
    }

    /// Updates a single slot cleanly via read-modify-write.
    pub fn update(f: impl FnOnce(&mut Self)) -> Result<()> {
        let path = hw_status_path();
        let mut st = Self::load_from(&path);
        f(&mut st);
        st.save_to(&path)
    }
}

//! Shared privacy-module metadata, file-change status, and health-check types
//! exchanged over the session bus between `shisa-agent`, `shisa-settings`, and
//! `shisa-cli`.

use serde::{Deserialize, Serialize};
use zbus::zvariant::Type;

pub const HEALTH_OK: u8 = 0;
pub const HEALTH_NOTE: u8 = 1;
pub const HEALTH_WARN: u8 = 2;
pub const HEALTH_PROBLEM: u8 = 3;

/// Summary of user-owned files or desktop keys managed by a single privacy module.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct ModuleFileStatus {
    pub module_id: String,
    pub name_en: String,
    pub name_zh: String,
    pub pending: bool,
    /// User configuration paths or logical setting labels (for example GSettings).
    pub targets: Vec<String>,
    /// Number of tracked items (saved app entries or edited settings).
    pub item_count: u32,
    /// Count unit hint (`"apps"` or `"settings"`).
    pub item_unit: String,
    pub snapshot_available: bool,
    /// Non-empty when live config or private backup journal is unreadable.
    pub error: String,
}

/// Runtime and file-change snapshot for one registered privacy module.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct ModuleStatusReport {
    pub id: String,
    pub name_en: String,
    pub name_zh: String,
    pub active: bool,
    pub modifies_user_files: bool,
    pub detail_en: String,
    pub detail_zh: String,
    pub file_status: ModuleFileStatus,
}

/// One structured self-check item exposed to `shisa doctor` and GUI onboarding.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct HealthCheckItem {
    pub module_id: String,
    pub check_id: String,
    pub severity: u8,
    pub summary_en: String,
    pub summary_zh: String,
    pub fix_en: String,
    pub fix_zh: String,
}

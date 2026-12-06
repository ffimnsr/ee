//! Frontend-safe workspace-memory types.
//!
//! Kept apart from the storage facade so the host module stays below the
//! repository file-size threshold. No storage implementation types cross the
//! frontend boundary.

use std::path::PathBuf;
use std::time::Duration;

use ee_agent_memory::{MemoryConfig, MemoryQuotas};

/// Host-owned durable-store quotas. No storage implementation types cross frontend boundary.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WorkspaceMemoryQuotas {
    pub max_value_bytes: usize,
    pub max_active_facts: usize,
    pub max_active_bytes: usize,
    pub max_total_facts: usize,
    pub max_total_bytes: usize,
    pub max_recall_results: usize,
}

impl Default for WorkspaceMemoryQuotas {
    fn default() -> Self {
        let quotas = MemoryQuotas::default();
        Self {
            max_value_bytes: quotas.max_value_bytes,
            max_active_facts: quotas.max_active_facts,
            max_active_bytes: quotas.max_active_bytes,
            max_total_facts: quotas.max_total_facts,
            max_total_bytes: quotas.max_total_bytes,
            max_recall_results: quotas.max_recall_results,
        }
    }
}

impl From<&WorkspaceMemoryQuotas> for MemoryQuotas {
    fn from(value: &WorkspaceMemoryQuotas) -> Self {
        Self {
            max_value_bytes: value.max_value_bytes,
            max_active_facts: value.max_active_facts,
            max_active_bytes: value.max_active_bytes,
            max_total_facts: value.max_total_facts,
            max_total_bytes: value.max_total_bytes,
            max_recall_results: value.max_recall_results,
        }
    }
}

/// Explicit proof that frontend confirmation completed before a management mutation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceMemoryMutationApproval {
    Approved,
}

/// Sanitized host availability state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceMemoryAvailability {
    Disabled,
    Unavailable,
    Available,
}

/// Frontend-safe workspace-memory status. Database path and raw errors are omitted.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WorkspaceMemoryHostStatus {
    pub enabled: bool,
    pub availability: WorkspaceMemoryAvailability,
    pub trusted_root_count: usize,
    pub primary_workspace_id: Option<String>,
    pub active_facts: usize,
    pub active_bytes: usize,
    pub quotas: WorkspaceMemoryQuotas,
    pub schema_version: u32,
}

/// Stable sanitized management error code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceMemoryHostErrorCode {
    Disabled,
    Unavailable,
    InvalidFact,
    SensitiveMaterial,
    Conflict,
    NotFound,
    InvalidTransition,
    QuotaExceeded,
    InvalidExport,
}

/// Frontend-safe management failure. Never contains paths, values, or raw database errors.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WorkspaceMemoryHostError {
    pub code: WorkspaceMemoryHostErrorCode,
    pub message: String,
}

impl std::fmt::Display for WorkspaceMemoryHostError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for WorkspaceMemoryHostError {}

/// Frontend-safe exported provenance.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WorkspaceMemoryExportProvenance {
    pub source_kind: String,
    pub source_id: String,
    pub revision: Option<String>,
    pub fingerprint: Option<String>,
    pub verified_at: Option<String>,
}

/// One bounded exported fact. Value is absent for redacted exports.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WorkspaceMemoryExportedFact {
    pub namespace: String,
    pub key: String,
    pub value: Option<String>,
    pub kind: String,
    pub authority: String,
    pub freshness: String,
    pub provenance: WorkspaceMemoryExportProvenance,
    pub expires_at: Option<String>,
    pub content_hash: String,
}

/// Versioned frontend-safe workspace-memory export.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WorkspaceMemoryExportDto {
    pub schema_version: u32,
    pub workspace_id: String,
    pub redacted: bool,
    pub facts: Vec<WorkspaceMemoryExportedFact>,
}

/// Result for clear/import operations without an exact key.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WorkspaceMemoryBulkMutationResult {
    pub operation: String,
    pub affected: u64,
}

/// Resolved workspace-memory settings supplied by frontend configuration.
#[derive(Debug, Clone)]
pub struct WorkspaceMemoryHostConfig {
    /// Explicit opt-in. Disabled by default.
    pub enabled: bool,
    /// Explicit trusted workspace roots. Roots must already exist.
    pub trusted_roots: Vec<PathBuf>,
    /// Optional storage override intended for tests and embedding hosts.
    pub database_path: Option<PathBuf>,
    /// Durable-store quotas.
    pub quotas: WorkspaceMemoryQuotas,
    /// Bounded SQLite busy timeout.
    pub busy_timeout: Duration,
    /// Deterministic expiry and historical-record retention policy.
    pub retention: ee_agent_memory::MemoryRetention,
}

impl Default for WorkspaceMemoryHostConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            trusted_roots: Vec::new(),
            database_path: None,
            quotas: WorkspaceMemoryQuotas::default(),
            busy_timeout: MemoryConfig::default().busy_timeout,
            retention: ee_agent_memory::MemoryRetention::default(),
        }
    }
}

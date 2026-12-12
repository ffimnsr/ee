//! Default on-disk location for the durable workspace-memory database.

use std::path::PathBuf;

use crate::MemoryError;

/// Resolves `workspace-memory.sqlite3` under the shared `ee` state directory.
///
/// Uses [`ee_paths::user_state_dir`] so the agent store and editor state share
/// the same platform fallbacks (notably `~/Library/Application Support/ee` on
/// macOS, where `dirs::state_dir` is unavailable).
pub(super) fn default_database_path() -> Result<PathBuf, MemoryError> {
    let state = ee_paths::user_state_dir().ok_or(MemoryError::StateDirectoryUnavailable)?;
    Ok(state.join("workspace-memory.sqlite3"))
}

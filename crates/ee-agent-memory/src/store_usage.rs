//! Workspace usage accounting and quota enforcement.

use chrono::Utc;
use rusqlite::{Connection, params};

use crate::{MemoryConfig, MemoryError, migrations::db};

pub(super) fn usage(
    connection: &Connection,
    workspace: &str,
) -> Result<(usize, usize), MemoryError> {
    let (facts, bytes): (i64, i64) = connection.query_row("SELECT COUNT(*),COALESCE(SUM(value_bytes),0) FROM facts WHERE workspace_digest=?1 AND state='active' AND freshness!='stale' AND (expires_at IS NULL OR expires_at>?2)",
        params![workspace, Utc::now().to_rfc3339()], |row| Ok((row.get(0)?, row.get(1)?))).map_err(db)?;
    Ok((facts as usize, bytes as usize))
}

fn total_usage(connection: &Connection, workspace: &str) -> Result<(usize, usize), MemoryError> {
    let (facts, bytes): (i64, i64) = connection
        .query_row(
            "SELECT COUNT(*),COALESCE(SUM(value_bytes),0) FROM facts WHERE workspace_digest=?1",
            [workspace],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(db)?;
    Ok((facts as usize, bytes as usize))
}

pub(super) fn enforce_quota(
    connection: &Connection,
    workspace: &str,
    added_active_bytes: usize,
    added_active_facts: usize,
    added_total_bytes: usize,
    added_total_facts: usize,
    config: &MemoryConfig,
) -> Result<(), MemoryError> {
    let (active_facts, active_bytes) = usage(connection, workspace)?;
    if active_facts.saturating_add(added_active_facts) > config.quotas.max_active_facts {
        return Err(MemoryError::QuotaExceeded("active fact count"));
    }
    if active_bytes.saturating_add(added_active_bytes) > config.quotas.max_active_bytes {
        return Err(MemoryError::QuotaExceeded("active fact bytes"));
    }
    let (total_facts, total_bytes) = total_usage(connection, workspace)?;
    if total_facts.saturating_add(added_total_facts) > config.quotas.max_total_facts {
        return Err(MemoryError::QuotaExceeded("total fact count"));
    }
    if total_bytes.saturating_add(added_total_bytes) > config.quotas.max_total_bytes {
        return Err(MemoryError::QuotaExceeded("total fact bytes"));
    }
    Ok(())
}

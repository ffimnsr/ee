//! `ee do agent sessions` command implementations.

use std::collections::BTreeSet;
use std::io;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::agent_session_store::{
    SessionArchiveMeta, WorkspaceSessionArchive, delete_session_at, list_all_sessions,
    load_transcript_at, prune_sessions,
};
use crate::args::{
    AgentSessionsDeleteArgs, AgentSessionsExportArgs, AgentSessionsListArgs,
    AgentSessionsPruneArgs, AgentSessionsTargetArgs,
};

/// Lists durable sessions across every workspace.
pub(crate) fn list(args: &AgentSessionsListArgs) -> io::Result<()> {
    let root = archive_root()?;
    let filter = args.filter.as_deref().map(str::to_ascii_lowercase);
    let mut records = list_all_sessions(&root)
        .map_err(|error| io::Error::other(format!("agent session list failed: {error}")))?;
    if let Some(filter) = &filter {
        records.retain(|record| {
            record.session_id.to_ascii_lowercase().contains(filter)
                || record.agent_id.to_ascii_lowercase().contains(filter)
                || record
                    .session_name
                    .as_deref()
                    .is_some_and(|name| name.to_ascii_lowercase().contains(filter))
        });
    }
    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&records)
                .map_err(|error| io::Error::other(error.to_string()))?
        );
        return Ok(());
    }
    if records.is_empty() {
        println!("no durable agent sessions");
        return Ok(());
    }
    for record in records {
        println!(
            "{} agent={} name={} items={} updated={}",
            record.session_id,
            record.agent_id,
            record.session_name.as_deref().unwrap_or("-"),
            record.items,
            record.updated_at
        );
    }
    Ok(())
}

/// Prints one session's metadata and transcript size.
pub(crate) fn inspect(args: &AgentSessionsTargetArgs) -> io::Result<()> {
    let root = archive_root()?;
    let record = resolve_session(&root, &args.session)?;
    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&record)
                .map_err(|error| io::Error::other(error.to_string()))?
        );
        return Ok(());
    }
    println!("session {}", record.session_id);
    println!("agent {}", record.agent_id);
    if let Some(name) = &record.session_name {
        println!("name {name}");
    }
    println!("workspace {}", record.workspace_identity);
    println!("items {}", record.items);
    println!("created {}", record.created_at);
    println!("updated {}", record.updated_at);
    println!("archived {}", record.archived);
    Ok(())
}

/// Exports one transcript as JSON, to stdout or a file.
pub(crate) fn export(args: &AgentSessionsExportArgs) -> io::Result<()> {
    let root = archive_root()?;
    let record = resolve_session(&root, &args.session)?;
    let transcript = load_transcript_at(&root, &record.workspace_identity, &record.session_id)
        .map_err(|error| io::Error::other(format!("agent session export failed: {error}")))?
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "session transcript is missing"))?;
    let text = serde_json::to_string_pretty(&serde_json::json!({
        "session": record,
        "transcript": transcript,
    }))
    .map_err(|error| io::Error::other(error.to_string()))?;
    match &args.output {
        Some(path) => {
            std::fs::write(path, text.as_bytes()).map_err(|error| {
                io::Error::new(error.kind(), format!("cannot write {}: {error}", path.display()))
            })?;
            println!("exported {} to {}", record.session_id, path.display());
        }
        None => println!("{text}"),
    }
    Ok(())
}

/// Deletes one transcript after an explicit `--yes` or interactive confirmation.
pub(crate) fn delete(args: &AgentSessionsDeleteArgs) -> io::Result<()> {
    if !crate::setup_prompt::destructive_confirmed(
        args.yes,
        &format!("Delete durable session {}? [y/N]: ", args.session),
    )
    .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?
    {
        println!("cancelled");
        return Ok(());
    }
    let root = archive_root()?;
    let record = resolve_session(&root, &args.session)?;
    let removed = delete_session_at(&root, &record.workspace_identity, &record.session_id)
        .map_err(|error| io::Error::other(format!("agent session delete failed: {error}")))?;
    if removed {
        println!("deleted {}", record.session_id);
    } else {
        println!("session {} was already absent", record.session_id);
    }
    Ok(())
}

fn archive_root() -> io::Result<std::path::PathBuf> {
    WorkspaceSessionArchive::default_root().ok_or_else(|| {
        io::Error::new(io::ErrorKind::NotFound, "cannot resolve the user data directory")
    })
}

fn resolve_session(root: &std::path::Path, query: &str) -> io::Result<SessionArchiveMeta> {
    let records = list_all_sessions(root)
        .map_err(|error| io::Error::other(format!("agent session lookup failed: {error}")))?;
    let exact: Vec<_> = records.iter().filter(|record| record.session_id == query).collect();
    let matches = if exact.is_empty() {
        records.iter().filter(|record| record.session_id.starts_with(query)).collect::<Vec<_>>()
    } else {
        exact
    };
    match matches.as_slice() {
        [] => Err(io::Error::new(io::ErrorKind::NotFound, format!("unknown session {query:?}"))),
        [record] => Ok((*record).clone()),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("session prefix {query:?} is ambiguous; use a longer id"),
        )),
    }
}

/// Prunes archived transcripts and provider session logs under the user data
/// directory. Live session ids from the client registry are always protected.
pub(crate) fn prune(args: &AgentSessionsPruneArgs) -> io::Result<()> {
    let root = WorkspaceSessionArchive::default_root().ok_or_else(|| {
        io::Error::new(io::ErrorKind::NotFound, "cannot resolve the user data directory")
    })?;
    let state_dir = crate::logs::state_dir().ok_or_else(|| {
        io::Error::new(io::ErrorKind::NotFound, "cannot resolve the user state directory")
    })?;
    prune_at(&root, &state_dir, args)
}

/// Testable prune entry point with explicit data and state roots.
pub(crate) fn prune_at(
    root: &std::path::Path,
    state_dir: &std::path::Path,
    args: &AgentSessionsPruneArgs,
) -> io::Result<()> {
    let live = live_session_ids_at(state_dir)?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |duration| duration.as_secs());
    let cutoff = now.saturating_sub(args.older_than_days.saturating_mul(24 * 60 * 60));
    let report = prune_sessions(root, cutoff, args.all, &live, args.dry_run)
        .map_err(|error| io::Error::other(format!("agent session prune failed: {error}")))?;
    let prefix = if args.dry_run { "would prune" } else { "pruned" };
    println!(
        "{prefix} {} transcript session(s) and {} provider session log(s), {} byte(s); {} live session(s) protected",
        report.transcripts, report.session_logs, report.bytes, report.skipped_live
    );
    if report.transcripts == 0 && report.session_logs == 0 {
        println!("agent session prune: nothing to remove");
    }
    Ok(())
}

/// Reads the client registry and returns every live session id across all
/// workspaces. A malformed registry fails closed instead of risking deletion.
fn live_session_ids_at(state_dir: &std::path::Path) -> io::Result<BTreeSet<String>> {
    let path = state_dir.join("agent-sessions.json");
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(error) => {
            return Err(io::Error::other(format!(
                "failed to read the agent session registry {}: {error}",
                path.display()
            )));
        }
    };
    let documents: serde_json::Value = serde_json::from_str(&text).map_err(|error| {
        io::Error::other(format!("agent session registry {} is malformed: {error}", path.display()))
    })?;
    let mut live = BTreeSet::new();
    let Some(documents) = documents.as_object() else {
        return Err(io::Error::other("agent session registry is not an object"));
    };
    for document in documents.values() {
        let Some(sessions) = document.get("sessions").and_then(|value| value.as_array()) else {
            continue;
        };
        for session in sessions {
            if let Some(session_id) = session.get("session_id").and_then(|value| value.as_str()) {
                live.insert(session_id.to_string());
            }
        }
    }
    Ok(live)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_session_store::SessionArchiveRecord;
    use crate::policy::WorkspaceIdentity;

    #[test]
    fn list_resolve_export_and_delete_across_workspaces() {
        let root = tempfile::tempdir().unwrap();
        let identity = WorkspaceIdentity::from_canonical_root_bytes(b"/tmp/workspace");
        let archive =
            WorkspaceSessionArchive::open(root.path().to_path_buf(), identity).expect("archive");
        archive.save(&SessionArchiveRecord::new("agent-a", "sess-1", None), &[]).expect("save");

        let records = list_all_sessions(root.path()).expect("list");
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].session_id, "sess-1");

        let resolved = resolve_session(root.path(), "sess").expect("prefix resolves");
        assert_eq!(resolved.session_id, "sess-1");
        assert!(resolve_session(root.path(), "missing").is_err());

        assert!(delete_session_at(root.path(), &identity.as_string(), "sess-1").expect("delete"));
        assert!(list_all_sessions(root.path()).expect("list after delete").is_empty());
    }
}

//! `ee agent sessions` command implementations.
//!
//! Two durable stores are visible here: the workspace transcript archive and
//! the provider session log written by the orchestrator runtime. Every
//! list/inspect/export/delete operation resolves both so a provider-only
//! session is never invisible just because its workspace archive is missing.

use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use ee_agent_orchestrator::session_log::session_log_root;
use ee_agent_orchestrator::{SessionLogConfig, SessionLogStore};

use crate::agent_session_store::{
    SessionArchiveMeta, WorkspaceSessionArchive, delete_session_at, list_all_sessions,
    load_transcript_at, prune_sessions,
};
use crate::args::{
    AgentSessionsDeleteArgs, AgentSessionsExportArgs, AgentSessionsListArgs,
    AgentSessionsPruneArgs, AgentSessionsTargetArgs,
};

/// Lists durable sessions across every workspace and provider log.
pub(crate) fn list(args: &AgentSessionsListArgs) -> io::Result<()> {
    list_at(&archive_root()?, args)
}

pub(crate) fn list_at(root: &Path, args: &AgentSessionsListArgs) -> io::Result<()> {
    let filter = args.filter.as_deref().map(str::to_ascii_lowercase);
    let mut records = list_all_sessions(root)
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
    let archived: BTreeSet<String> =
        records.iter().map(|record| record.session_id.clone()).collect();
    let provider = provider_session_ids(root)?
        .into_iter()
        .filter(|id| !archived.contains(id))
        .filter(|id| filter.as_ref().is_none_or(|filter| id.to_ascii_lowercase().contains(filter)))
        .collect::<Vec<_>>();
    if args.json {
        let provider_logs =
            provider.iter().map(|id| provider_summary(root, id)).collect::<io::Result<Vec<_>>>()?;
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "sessions": records,
                "provider_logs": provider_logs,
            }))
            .map_err(|error| io::Error::other(error.to_string()))?
        );
        return Ok(());
    }
    if records.is_empty() && provider.is_empty() {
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
    if !provider.is_empty() {
        if archived.is_empty() {
            println!("provider session logs:");
        }
        for id in provider {
            let summary = provider_summary(root, &id)?;
            println!(
                "{id} source=provider-log records={} updated={}",
                summary["records"].as_u64().unwrap_or(0),
                summary["updated_at"].as_u64().unwrap_or(0)
            );
        }
    }
    Ok(())
}

/// Prints one session's metadata and transcript/log size.
pub(crate) fn inspect(args: &AgentSessionsTargetArgs) -> io::Result<()> {
    inspect_at(&archive_root()?, args)
}

pub(crate) fn inspect_at(root: &Path, args: &AgentSessionsTargetArgs) -> io::Result<()> {
    let archived = resolve_archived(root, &args.session)?;
    let provider = resolve_provider(root, &args.session)?;
    if archived.is_none() && provider.is_none() {
        return Err(unknown_session(&args.session));
    }
    if args.json {
        let value = serde_json::json!({
            "archived": archived,
            "provider_log": provider
                .as_deref()
                .map(|id| provider_summary(root, id))
                .transpose()?,
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&value)
                .map_err(|error| io::Error::other(error.to_string()))?
        );
        return Ok(());
    }
    if let Some(record) = &archived {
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
    }
    if let Some(id) = provider {
        let summary = provider_summary(root, &id)?;
        println!("provider session {id}");
        println!("provider records {}", summary["records"].as_u64().unwrap_or(0));
        println!("provider path {}", summary["path"].as_str().unwrap_or("-"));
    }
    Ok(())
}

/// Exports one transcript/provider log as JSON, to stdout or a file.
pub(crate) fn export(args: &AgentSessionsExportArgs) -> io::Result<()> {
    export_at(&archive_root()?, args)
}

pub(crate) fn export_at(root: &Path, args: &AgentSessionsExportArgs) -> io::Result<()> {
    let archived = resolve_archived(root, &args.session)?;
    let provider = resolve_provider(root, &args.session)?;
    if archived.is_none() && provider.is_none() {
        return Err(unknown_session(&args.session));
    }
    let transcript = match &archived {
        Some(record) => Some(
            load_transcript_at(root, &record.workspace_identity, &record.session_id)
                .map_err(|error| io::Error::other(format!("agent session export failed: {error}")))?
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::NotFound, "session transcript is missing")
                })?,
        ),
        None => None,
    };
    let provider_log = match &provider {
        Some(id) => Some(provider_export(root, id)?),
        None => None,
    };
    let text = serde_json::to_string_pretty(&serde_json::json!({
        "session": archived,
        "transcript": transcript,
        "provider_session": provider,
        "provider_log": provider_log,
    }))
    .map_err(|error| io::Error::other(error.to_string()))?;
    match &args.output {
        Some(path) => {
            std::fs::write(path, text.as_bytes()).map_err(|error| {
                io::Error::new(error.kind(), format!("cannot write {}: {error}", path.display()))
            })?;
            println!("exported {} to {}", args.session, path.display());
        }
        None => println!("{text}"),
    }
    Ok(())
}

/// Deletes one transcript and provider log after an explicit `--yes` or
/// interactive confirmation.
pub(crate) fn delete(args: &AgentSessionsDeleteArgs) -> io::Result<()> {
    delete_at(&archive_root()?, args)
}

pub(crate) fn delete_at(root: &Path, args: &AgentSessionsDeleteArgs) -> io::Result<()> {
    let archived = resolve_archived(root, &args.session)?;
    let provider = resolve_provider(root, &args.session)?;
    if archived.is_none() && provider.is_none() {
        return Err(unknown_session(&args.session));
    }
    if !crate::setup_prompt::destructive_confirmed(
        args.yes,
        &format!("Delete durable session {}? [y/N]: ", args.session),
    )
    .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?
    {
        println!("cancelled");
        return Ok(());
    }
    let mut removed = Vec::new();
    if let Some(record) = &archived {
        let existed = delete_session_at(root, &record.workspace_identity, &record.session_id)
            .map_err(|error| io::Error::other(format!("agent session delete failed: {error}")))?;
        if existed {
            removed.push(record.session_id.clone());
        }
    }
    if let Some(id) = &provider
        && delete_provider_log(root, id)?
    {
        removed.push(format!("{id} (provider log)"));
    }
    if removed.is_empty() {
        println!("session {} was already absent", args.session);
    } else {
        println!("deleted {}", removed.join(", "));
    }
    Ok(())
}

fn archive_root() -> io::Result<PathBuf> {
    WorkspaceSessionArchive::default_root().ok_or_else(|| {
        io::Error::new(io::ErrorKind::NotFound, "cannot resolve the user data directory")
    })
}

/// Resolves an archived session by exact id or unique prefix.
pub(crate) fn resolve_archived(root: &Path, query: &str) -> io::Result<Option<SessionArchiveMeta>> {
    let records = list_all_sessions(root)
        .map_err(|error| io::Error::other(format!("agent session lookup failed: {error}")))?;
    let ids = records
        .iter()
        .map(|record| record.session_id.as_str())
        .filter(|id| id.starts_with(query))
        .collect::<Vec<_>>();
    match unique_str_match(ids, query)? {
        Some(id) => {
            let id = id.to_string();
            Ok(records.into_iter().find(|record| record.session_id == id))
        }
        None => Ok(None),
    }
}

/// Resolves a provider-only session by exact id or unique prefix.
pub(crate) fn resolve_provider(root: &Path, query: &str) -> io::Result<Option<String>> {
    let ids = provider_session_ids(root)?;
    let matches =
        ids.iter().map(String::as_str).filter(|id| id.starts_with(query)).collect::<Vec<_>>();
    Ok(unique_str_match(matches, query)?.map(str::to_string))
}

fn unique_str_match<'a>(matches: Vec<&'a str>, query: &str) -> io::Result<Option<&'a str>> {
    if let Some(exact) = matches.iter().copied().find(|id| *id == query) {
        return Ok(Some(exact));
    }
    match matches.as_slice() {
        [] => Ok(None),
        [only] => Ok(Some(*only)),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("session prefix {query:?} is ambiguous; use a longer id"),
        )),
    }
}

fn unknown_session(query: &str) -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, format!("unknown session {query:?}"))
}

fn provider_log_root(root: &Path) -> PathBuf {
    root.join("session-log")
}

fn provider_store(root: &Path) -> Option<std::sync::Arc<SessionLogStore>> {
    SessionLogStore::from_config(&SessionLogConfig::durable(provider_log_root(root)))
}

pub(crate) fn provider_session_ids(root: &Path) -> io::Result<Vec<String>> {
    let Some(store) = provider_store(root) else {
        return Ok(Vec::new());
    };
    Ok(store.session_ids().into_iter().filter(|id| !id.is_empty()).collect())
}

fn provider_summary(root: &Path, session_id: &str) -> io::Result<serde_json::Value> {
    let store = provider_store(root)
        .ok_or_else(|| io::Error::other("provider session log store is unavailable"))?;
    let records = store
        .records(session_id)
        .map_err(|error| io::Error::other(format!("provider session read failed: {error}")))?;
    let path = session_log_root(&provider_log_root(root), session_id);
    Ok(serde_json::json!({
        "session_id": session_id,
        "source": "provider-log",
        "records": records.len(),
        "updated_at": modified_secs(&path),
        "path": path.display().to_string(),
    }))
}

fn provider_export(root: &Path, session_id: &str) -> io::Result<String> {
    let store = provider_store(root)
        .ok_or_else(|| io::Error::other("provider session log store is unavailable"))?;
    store
        .log_for(session_id)
        .export_redacted_jsonl()
        .map_err(|error| io::Error::other(format!("provider session export failed: {error}")))
}

fn delete_provider_log(root: &Path, session_id: &str) -> io::Result<bool> {
    let path = session_log_root(&provider_log_root(root), session_id);
    let meta = match std::fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => {
            return Err(io::Error::other(format!("provider log inspect failed: {error}")));
        }
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(io::Error::other(format!(
            "refusing non-directory provider session path {}",
            path.display()
        )));
    }
    std::fs::remove_dir_all(&path)
        .map_err(|error| io::Error::other(format!("provider log delete failed: {error}")))?;
    Ok(true)
}

fn modified_secs(path: &Path) -> u64 {
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |duration| duration.as_secs())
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
    Ok(())
}

/// Reads the client-side live session registry, failing closed on malformed
/// data so a prune can never delete a session that is still running.
pub(crate) fn live_session_ids_at(state_dir: &std::path::Path) -> io::Result<BTreeSet<String>> {
    let path = state_dir.join("agent-sessions.json");
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(error) => {
            return Err(io::Error::other(format!("cannot read session registry: {error}")));
        }
    };
    let value: serde_json::Value = serde_json::from_str(&text)
        .map_err(|error| io::Error::other(format!("invalid session registry: {error}")))?;
    let mut ids = BTreeSet::new();
    let Some(workspaces) = value.as_object() else {
        return Err(io::Error::other("invalid session registry: root is not an object"));
    };
    for workspace in workspaces.values() {
        let Some(sessions) = workspace.get("sessions").and_then(serde_json::Value::as_array) else {
            return Err(io::Error::other("invalid session registry: missing sessions array"));
        };
        for session in sessions {
            let id = session
                .get("session_id")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| io::Error::other("invalid session registry: missing session_id"))?;
            ids.insert(id.to_string());
        }
    }
    Ok(ids)
}

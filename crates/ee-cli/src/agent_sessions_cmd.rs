//! `ee agent sessions` command implementations.
//!
//! Two durable stores are visible here: the workspace transcript archive and
//! the provider session log written by the orchestrator runtime. Every
//! list/inspect/export/delete operation resolves one unified candidate table so
//! a provider-only session is never invisible just because its workspace
//! archive is missing, and an archive id (`acp:123`) never silently pairs with
//! an unrelated provider directory (`acp_456`).
//!
//! Archive ids are logical session ids; provider logs live under
//! [`sanitize_component`]`(session_id)` directory names. The table maps each
//! archive id to that exact on-disk provider name and keeps provider-only
//! directories under their exact names — raw directory names are never
//! re-sanitized before a delete.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use ee_agent_orchestrator::sanitize_component;
use ee_agent_orchestrator::{SessionLogConfig, SessionLogStore};

use crate::agent_session_store::{
    SessionArchiveMeta, WorkspaceSessionArchive, delete_session_at, list_all_sessions,
    load_transcript_at, prune_sessions,
};
use crate::args::{
    AgentSessionsDeleteArgs, AgentSessionsExportArgs, AgentSessionsListArgs,
    AgentSessionsPruneArgs, AgentSessionsTargetArgs,
};

/// One logical session resolved across the archive and provider-log stores.
#[derive(Debug, Clone)]
pub(crate) struct ResolvedSession {
    /// Archive records sharing this logical id, one per workspace.
    pub(crate) archives: Vec<SessionArchiveMeta>,
    /// Exact on-disk provider log directory name.
    pub(crate) provider_id: Option<String>,
}

impl ResolvedSession {
    /// The id shown to the user: the archive id when present.
    fn display_id(&self) -> &str {
        self.archives
            .first()
            .map(|record| record.session_id.as_str())
            .or(self.provider_id.as_deref())
            .unwrap_or("<unknown>")
    }

    /// Every string a query may match for this logical session.
    fn match_keys(&self) -> Vec<Cow<'_, str>> {
        let mut keys = Vec::new();
        for record in &self.archives {
            keys.push(Cow::Borrowed(record.session_id.as_str()));
            let sanitized = sanitize_component(&record.session_id);
            if sanitized != record.session_id {
                keys.push(Cow::Owned(sanitized));
            }
        }
        if let Some(id) = &self.provider_id {
            keys.push(Cow::Borrowed(id.as_str()));
        }
        keys
    }

    /// Human-readable id plus every store it resolves to.
    fn describe(&self) -> String {
        let mut stores = Vec::new();
        for record in &self.archives {
            stores.push(format!("archive workspace {}", record.workspace_identity));
        }
        if let Some(id) = &self.provider_id {
            stores.push(format!("provider log {id}"));
        }
        if stores.is_empty() {
            return self.display_id().to_string();
        }
        format!("{} ({})", self.display_id(), stores.join("; "))
    }
}

/// Lists durable sessions across every workspace and provider log.
pub(crate) fn list(args: &AgentSessionsListArgs) -> io::Result<()> {
    list_at(&archive_root()?, args)
}

pub(crate) fn list_at(root: &Path, args: &AgentSessionsListArgs) -> io::Result<()> {
    let listing = session_listing(root, args.filter.as_deref())?;
    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&listing)
                .map_err(|error| io::Error::other(error.to_string()))?
        );
        return Ok(());
    }
    let records = listing["sessions"].as_array().cloned().unwrap_or_default();
    let provider_logs = listing["provider_logs"].as_array().cloned().unwrap_or_default();
    if records.is_empty() && provider_logs.is_empty() {
        println!("no durable agent sessions");
        return Ok(());
    }
    if !records.is_empty() {
        println!("archived sessions:");
        for record in records {
            println!(
                "{} agent={} workspace={} name={} items={} updated={}",
                record["session_id"].as_str().unwrap_or("-"),
                record["agent_id"].as_str().unwrap_or("-"),
                record["workspace_identity"].as_str().unwrap_or("-"),
                record["session_name"].as_str().unwrap_or("-"),
                record["items"].as_u64().unwrap_or(0),
                record["updated_at"].as_u64().unwrap_or(0)
            );
        }
    }
    if !provider_logs.is_empty() {
        println!("provider session logs:");
        for summary in provider_logs {
            let id = summary["session_id"].as_str().unwrap_or("-");
            match summary.get("error").and_then(serde_json::Value::as_str) {
                Some(error) => println!("{id} source=provider-log error={error}"),
                None => println!(
                    "{id} source=provider-log records={} updated={}",
                    summary["records"].as_u64().unwrap_or(0),
                    summary["updated_at"].as_u64().unwrap_or(0)
                ),
            }
        }
    }
    Ok(())
}

/// Builds the list payload used by both the CLI and regression tests.
///
/// Provider logs paired with an archive record are represented by the archive
/// row (deduplicated through the unified candidate table). A corrupt provider
/// log degrades to an error row instead of aborting the whole listing.
pub(crate) fn session_listing(root: &Path, filter: Option<&str>) -> io::Result<serde_json::Value> {
    let filter = filter.map(str::to_ascii_lowercase);
    let candidates = session_candidates(root)?;
    let mut records = candidates
        .iter()
        .flat_map(|candidate| candidate.archives.iter().cloned())
        .collect::<Vec<_>>();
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
    records.sort_by_key(|record| std::cmp::Reverse(record.updated_at));

    let mut provider_logs = Vec::new();
    for candidate in &candidates {
        let Some(id) = candidate.provider_id.as_deref() else {
            continue;
        };
        if !candidate.archives.is_empty() {
            continue;
        }
        if filter.as_ref().is_some_and(|filter| !id.to_ascii_lowercase().contains(filter)) {
            continue;
        }
        provider_logs.push(provider_summary_lenient(root, id));
    }
    provider_logs.sort_by_key(|summary| summary["session_id"].as_str().unwrap_or("").to_string());
    Ok(serde_json::json!({
        "sessions": records,
        "provider_logs": provider_logs,
    }))
}

/// Prints one session's metadata and transcript/log size.
pub(crate) fn inspect(args: &AgentSessionsTargetArgs) -> io::Result<()> {
    inspect_at(&archive_root()?, args)
}

pub(crate) fn inspect_at(root: &Path, args: &AgentSessionsTargetArgs) -> io::Result<()> {
    let Some(resolved) = resolve_session(root, &args.session)? else {
        return Err(unknown_session(&args.session));
    };
    if args.json {
        let value = serde_json::json!({
            "archived": resolved.archives,
            "provider_log": resolved
                .provider_id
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
    for record in &resolved.archives {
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
    if let Some(id) = resolved.provider_id {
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
    let Some(resolved) = resolve_session(root, &args.session)? else {
        return Err(unknown_session(&args.session));
    };
    let mut exports = Vec::with_capacity(resolved.archives.len());
    for record in &resolved.archives {
        let transcript = load_transcript_at(root, &record.workspace_identity, &record.session_id)
            .map_err(|error| {
            io::Error::other(format!("agent session export failed: {error}"))
        })?;
        exports.push(serde_json::json!({
            "session": record,
            "transcript": transcript,
        }));
    }
    let provider_log = match &resolved.provider_id {
        Some(id) => Some(provider_export(root, id)?),
        None => None,
    };
    // A missing archived transcript is recoverable when the provider log
    // exists; fail closed only when neither store has any content.
    if provider_log.is_none() && exports.iter().all(|entry| entry["transcript"].is_null()) {
        return Err(io::Error::new(io::ErrorKind::NotFound, "session transcript is missing"));
    }
    let value = serde_json::json!({
        "session": resolved.archives.first(),
        "transcript": exports.first().map(|entry| entry["transcript"].clone()),
        "additional_sessions": exports.iter().skip(1).cloned().collect::<Vec<_>>(),
        "provider_session": resolved.provider_id,
        "provider_log": provider_log,
    });
    let text = serde_json::to_string_pretty(&value)
        .map_err(|error| io::Error::other(error.to_string()))?;
    match &args.output {
        Some(path) => {
            write_export(path, text.as_bytes())?;
            println!("exported {} to {}", resolved.display_id(), path.display());
        }
        None => println!("{text}"),
    }
    Ok(())
}

/// Deletes every archived copy and the provider log for one resolved session
/// after an explicit `--yes` or interactive confirmation.
pub(crate) fn delete(args: &AgentSessionsDeleteArgs) -> io::Result<()> {
    delete_at(&archive_root()?, args)
}

pub(crate) fn delete_at(root: &Path, args: &AgentSessionsDeleteArgs) -> io::Result<()> {
    let Some(resolved) = resolve_session(root, &args.session)? else {
        return Err(unknown_session(&args.session));
    };
    if !crate::setup_prompt::destructive_confirmed(
        args.yes,
        &format!("Delete durable session {}? [y/N]: ", resolved.describe()),
    )
    .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?
    {
        println!("cancelled");
        return Ok(());
    }
    let mut removed = Vec::new();
    for record in &resolved.archives {
        let existed = delete_session_at(root, &record.workspace_identity, &record.session_id)
            .map_err(|error| io::Error::other(format!("agent session delete failed: {error}")))?;
        if existed {
            removed.push(format!(
                "{} (archive workspace {})",
                record.session_id, record.workspace_identity
            ));
        }
    }
    if let Some(id) = &resolved.provider_id
        && delete_provider_log(root, id)?
    {
        removed.push(format!("{id} (provider log)"));
    }
    if removed.is_empty() {
        println!("session {} was already absent", resolved.display_id());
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

/// Builds the unified archive/provider candidate table.
fn session_candidates(root: &Path) -> io::Result<Vec<ResolvedSession>> {
    let records = list_all_sessions(root)
        .map_err(|error| io::Error::other(format!("agent session lookup failed: {error}")))?;
    let provider_ids = provider_session_ids(root)?;
    let provider_set: BTreeSet<&str> = provider_ids.iter().map(String::as_str).collect();
    let mut grouped: HashMap<String, ResolvedSession> = HashMap::new();
    let mut claimed: BTreeSet<String> = BTreeSet::new();
    for record in records {
        let provider = sanitize_component(&record.session_id);
        let provider_id = provider_set.contains(provider.as_str()).then(|| {
            claimed.insert(provider.clone());
            provider.clone()
        });
        let entry = grouped
            .entry(record.session_id.clone())
            .or_insert_with(|| ResolvedSession { archives: Vec::new(), provider_id: None });
        entry.archives.push(record);
        if entry.provider_id.is_none() {
            entry.provider_id = provider_id;
        }
    }
    for id in provider_ids {
        if claimed.contains(&id) {
            continue;
        }
        grouped
            .entry(id.clone())
            .or_insert_with(|| ResolvedSession { archives: Vec::new(), provider_id: Some(id) });
    }
    let mut candidates = grouped.into_values().collect::<Vec<_>>();
    candidates.sort_by(|left, right| left.display_id().cmp(right.display_id()));
    Ok(candidates)
}

/// Resolves a query against one merged candidate table.
///
/// Exact matches win; otherwise a unique prefix resolves. Prefixes that span
/// unrelated archive and provider sessions fail with the candidate list so a
/// delete can never splice two sessions together.
pub(crate) fn resolve_session(root: &Path, query: &str) -> io::Result<Option<ResolvedSession>> {
    let candidates = session_candidates(root)?;
    let exact = candidates
        .iter()
        .filter(|candidate| candidate.match_keys().iter().any(|key| key.as_ref() == query))
        .collect::<Vec<_>>();
    if exact.len() == 1 {
        return Ok(Some(exact[0].clone()));
    }
    if exact.len() > 1 {
        return Err(ambiguous_session(query, &exact));
    }
    let prefixed = candidates
        .iter()
        .filter(|candidate| candidate.match_keys().iter().any(|key| key.starts_with(query)))
        .collect::<Vec<_>>();
    match prefixed.as_slice() {
        [] => Ok(None),
        [only] => Ok(Some((*only).clone())),
        _ => Err(ambiguous_session(query, &prefixed)),
    }
}

fn ambiguous_session(query: &str, candidates: &[&ResolvedSession]) -> io::Error {
    let list =
        candidates.iter().map(|candidate| candidate.describe()).collect::<Vec<_>>().join(", ");
    io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("session prefix {query:?} is ambiguous; candidates: {list}; use a longer id"),
    )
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
    let mut ids = store.session_ids().into_iter().filter(|id| !id.is_empty()).collect::<Vec<_>>();
    ids.sort();
    Ok(ids)
}

fn provider_summary(root: &Path, session_id: &str) -> io::Result<serde_json::Value> {
    let store = provider_store(root)
        .ok_or_else(|| io::Error::other("provider session log store is unavailable"))?;
    let records = store
        .records(session_id)
        .map_err(|error| io::Error::other(format!("provider session read failed: {error}")))?;
    // `session_id` is already the exact on-disk directory name; never
    // re-sanitize it.
    let path = provider_log_root(root).join(session_id);
    Ok(serde_json::json!({
        "session_id": session_id,
        "source": "provider-log",
        "records": records.len(),
        "updated_at": modified_secs(&path),
        "path": path.display().to_string(),
    }))
}

fn provider_summary_lenient(root: &Path, session_id: &str) -> serde_json::Value {
    match provider_summary(root, session_id) {
        Ok(summary) => summary,
        Err(error) => {
            let path = provider_log_root(root).join(session_id);
            serde_json::json!({
                "session_id": session_id,
                "source": "provider-log",
                "records": 0,
                "updated_at": modified_secs(&path),
                "path": path.display().to_string(),
                "error": error.to_string(),
            })
        }
    }
}

fn provider_export(root: &Path, session_id: &str) -> io::Result<String> {
    let store = provider_store(root)
        .ok_or_else(|| io::Error::other("provider session log store is unavailable"))?;
    store
        .log_for(session_id)
        .export_redacted_jsonl()
        .map_err(|error| io::Error::other(format!("provider session export failed: {error}")))
}

pub(crate) fn delete_provider_log(root: &Path, session_id: &str) -> io::Result<bool> {
    // The candidate table already carries the exact on-disk provider
    // directory name; recomputing it would risk targeting a different log.
    let path = provider_log_root(root).join(session_id);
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

/// Writes an export file owner-only on Unix, tightening an existing file.
fn write_export(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path).map_err(|error| {
        io::Error::new(error.kind(), format!("cannot write {}: {error}", path.display()))
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(bytes).map_err(|error| {
        io::Error::new(error.kind(), format!("cannot write {}: {error}", path.display()))
    })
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

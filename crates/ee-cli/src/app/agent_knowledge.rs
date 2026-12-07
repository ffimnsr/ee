use std::collections::BTreeMap;
use std::io::{ErrorKind, Write as _};
use std::path::{Path, PathBuf};

use ee_agent_host::AgentError;

const CONFIG_BYTES: usize = 8 * 1024;
const NOTE_BYTES: usize = 16 * 1024;
const NOTES_PER_SCOPE: usize = 50;
const NOTES_TOTAL_BYTES: usize = 128 * 1024;
const NOTES_READ_LIMIT: usize = 50;

/// Resolves the optional notes persistence path when `persist_notes` is
/// enabled. Returns `None` when the platform state directory is unavailable.
pub(crate) fn notes_persist_path(persist_notes: bool) -> Option<PathBuf> {
    if !persist_notes {
        return None;
    }
    match dirs::state_dir() {
        Some(state) => Some(state.join("ee").join("agent-notes.json")),
        None => {
            eprintln!(
                "ee: warning: agents.workspace_memory.persist_notes enabled but state directory is unavailable; notes stay in-memory"
            );
            None
        }
    }
}

/// Bounded session-note inventory for the unified `/memory status` view.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct NotesStatus {
    pub(crate) scopes: usize,
    pub(crate) notes: usize,
    pub(crate) bytes: usize,
    pub(crate) persisted: bool,
}

#[derive(Debug, Default)]
pub(crate) struct ProjectKnowledge {
    notes: BTreeMap<String, BTreeMap<String, String>>,
    /// Optional durable notes file; `None` keeps notes in-memory only.
    persist_path: Option<PathBuf>,
}

impl ProjectKnowledge {
    /// Creates knowledge with optional durable note persistence. Existing
    /// persisted notes are loaded; a corrupt file is ignored and overwritten
    /// on the next save.
    pub(crate) fn new(persist_path: Option<PathBuf>) -> Self {
        let mut knowledge = Self { notes: BTreeMap::new(), persist_path };
        if let Some(path) = &knowledge.persist_path
            && let Ok(contents) = std::fs::read_to_string(path)
        {
            match serde_json::from_str::<BTreeMap<String, BTreeMap<String, String>>>(&contents) {
                Ok(notes) => knowledge.notes = notes,
                Err(error) => eprintln!(
                    "ee: warning: ignoring corrupt agent-notes file {}: {error}",
                    path.display()
                ),
            }
        }
        knowledge
    }

    /// Replaces the optional durable notes path while keeping the current
    /// in-memory notes. Used by `/reload` when `persist_notes` changes.
    ///
    /// Enabling persistence loads existing notes from the new file and merges
    /// any live rows that are not already present; disabling flushes the live
    /// notes to the old file first so a config edit never loses them.
    pub(crate) fn set_persist_path(&mut self, persist_path: Option<PathBuf>) {
        if self.persist_path == persist_path {
            return;
        }
        if persist_path.is_none() {
            self.persist_notes();
        }
        if let Some(path) = &persist_path
            && let Ok(contents) = std::fs::read_to_string(path)
            && let Ok(persisted) =
                serde_json::from_str::<BTreeMap<String, BTreeMap<String, String>>>(&contents)
        {
            for (scope, notes) in persisted {
                let entry = self.notes.entry(scope).or_default();
                for (key, value) in notes {
                    entry.entry(key).or_insert(value);
                }
            }
        }
        self.persist_path = persist_path;
        self.persist_notes();
    }

    /// Best-effort durable snapshot of all scoped notes. Failures never fail
    /// the caller; they degrade to in-memory behavior with a warning.
    fn persist_notes(&self) {
        let Some(path) = &self.persist_path else { return };
        let contents = match serde_json::to_vec(&self.notes) {
            Ok(contents) => contents,
            Err(error) => {
                eprintln!("ee: warning: cannot serialize agent notes: {error}");
                return;
            }
        };
        let parent = path.parent().unwrap_or_else(|| Path::new("."));
        if let Err(error) = std::fs::create_dir_all(parent) {
            eprintln!("ee: warning: cannot create {}: {error}", parent.display());
            return;
        }
        let mut temporary = None;
        for attempt in 0..100_u32 {
            let candidate =
                parent.join(format!(".agent-notes.{}.{}.tmp", std::process::id(), attempt));
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt as _;
                options.mode(0o600);
            }
            match options.open(&candidate) {
                Ok(file) => {
                    temporary = Some((candidate, file));
                    break;
                }
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                Err(error) => {
                    eprintln!("ee: warning: cannot create temporary notes file: {error}");
                    return;
                }
            }
        }
        let (temporary_path, mut file) = match temporary {
            Some(temporary) => temporary,
            None => {
                eprintln!("ee: warning: cannot allocate temporary notes file");
                return;
            }
        };
        let result = (|| -> Result<(), String> {
            file.write_all(&contents)
                .map_err(|error| format!("cannot write {}: {error}", temporary_path.display()))?;
            file.sync_all()
                .map_err(|error| format!("cannot sync {}: {error}", temporary_path.display()))?;
            std::fs::rename(&temporary_path, path)
                .map_err(|error| format!("cannot replace {}: {error}", path.display()))
        })();
        if let Err(error) = result {
            let _ = std::fs::remove_file(&temporary_path);
            eprintln!("ee: warning: agent notes persistence failed: {error}");
        }
    }

    pub(crate) fn save_note(
        &mut self,
        scope: &str,
        key: &str,
        content: &str,
    ) -> Result<ee_mcp::SessionNoteResult, AgentError> {
        validate_note_key(key)?;
        validate_note_content(content)?;
        let notes = self.notes.entry(scope.to_owned()).or_default();
        let replacing = notes.get(key).map_or(0, String::len);
        if !notes.contains_key(key) && notes.len() >= NOTES_PER_SCOPE {
            return Err(AgentError::invalid_params("session note limit reached"));
        }
        let total = notes.values().map(String::len).sum::<usize>();
        if total.saturating_sub(replacing).saturating_add(content.len()) > NOTES_TOTAL_BYTES {
            return Err(AgentError::invalid_params("session note byte limit reached"));
        }
        notes.insert(key.to_owned(), content.to_owned());
        self.persist_notes();
        Ok(note_result(key, content))
    }

    /// Scope labels that currently hold at least one note.
    pub(crate) fn scopes(&self) -> Vec<String> {
        self.notes.keys().cloned().collect()
    }

    /// Bounded note counts for inspection without exposing note content.
    pub(crate) fn status(&self) -> NotesStatus {
        NotesStatus {
            scopes: self.notes.len(),
            notes: self.notes.values().map(BTreeMap::len).sum(),
            bytes: self.notes.values().flat_map(|notes| notes.values()).map(String::len).sum(),
            persisted: self.persist_path.is_some(),
        }
    }

    pub(crate) fn read_notes(&self, scope: &str) -> Result<ee_mcp::SessionNotesResult, AgentError> {
        let notes = self.notes.get(scope);
        let total = notes.map_or(0, BTreeMap::len);
        let mut entries = Vec::new();
        if let Some(notes) = notes {
            for (key, content) in notes.iter().take(NOTES_READ_LIMIT) {
                validate_note_content(content)?;
                entries.push(note_result(key, content));
            }
        }
        Ok(ee_mcp::SessionNotesResult {
            notes: entries,
            note_limit: NOTES_READ_LIMIT as u32,
            total_note_count: total as u32,
            omitted_note_count: total.saturating_sub(NOTES_READ_LIMIT) as u32,
            truncated: total > NOTES_READ_LIMIT,
        })
    }

    pub(crate) fn read_note(
        &self,
        scope: &str,
        key: &str,
    ) -> Result<ee_mcp::SessionNoteResult, AgentError> {
        validate_note_key(key)?;
        let content = self
            .notes
            .get(scope)
            .and_then(|notes| notes.get(key))
            .ok_or_else(|| AgentError::invalid_params("session note not found"))?;
        validate_note_content(content)?;
        Ok(note_result(key, content))
    }

    /// Replaces the content of an existing note. Missing keys fail closed so a
    /// typo never silently creates a new scratch artifact; use [`Self::save_note`]
    /// to create one.
    pub(crate) fn update_note(
        &mut self,
        scope: &str,
        key: &str,
        content: &str,
    ) -> Result<ee_mcp::SessionNoteResult, AgentError> {
        validate_note_key(key)?;
        validate_note_content(content)?;
        let Some(notes) = self.notes.get(scope) else {
            return Err(AgentError::invalid_params("session note not found"));
        };
        let Some(existing) = notes.get(key) else {
            return Err(AgentError::invalid_params("session note not found"));
        };
        let total = notes.values().map(String::len).sum::<usize>();
        if total.saturating_sub(existing.len()).saturating_add(content.len()) > NOTES_TOTAL_BYTES {
            return Err(AgentError::invalid_params("session note byte limit reached"));
        }
        self.notes
            .get_mut(scope)
            .expect("scope checked above")
            .insert(key.to_owned(), content.to_owned());
        self.persist_notes();
        Ok(note_result(key, content))
    }

    /// Deletes one existing note. Missing keys fail closed.
    pub(crate) fn delete_note(
        &mut self,
        scope: &str,
        key: &str,
    ) -> Result<ee_mcp::SessionNoteDeletion, AgentError> {
        validate_note_key(key)?;
        let removed = self.notes.get_mut(scope).and_then(|notes| notes.remove(key));
        if removed.is_none() {
            return Err(AgentError::invalid_params("session note not found"));
        }
        if self.notes.get(scope).is_some_and(BTreeMap::is_empty) {
            self.notes.remove(scope);
        }
        self.persist_notes();
        Ok(ee_mcp::SessionNoteDeletion { key: key.to_owned(), deleted: true })
    }
}

pub(crate) fn project_instructions(
    root: &Path,
) -> Result<ee_mcp::ProjectInstructionsResult, AgentError> {
    let root = std::fs::canonicalize(root)
        .map_err(|error| AgentError::Io(format!("cannot resolve workspace root: {error}")))?;
    let mut sources = Vec::new();
    let mut remaining = ee_agent_protocol::INSTRUCTION_TOTAL_BYTES;
    let mut any_truncated = false;
    for source in
        ee_agent_protocol::discover_instruction_sources(&root, std::slice::from_ref(&root))
    {
        let Some(name) = source.canonical_path.file_name().and_then(std::ffi::OsStr::to_str) else {
            continue;
        };
        let Some((kind, precedence)) = instruction_metadata(name) else { continue };
        let cap = if kind == "workspace_config" { CONFIG_BYTES.min(remaining) } else { remaining };
        let mut text = source.content;
        let mut truncated = source.source_truncated;
        if text.len() > cap {
            truncate_utf8(&mut text, cap);
            truncated = true;
        }
        let content = if kind == "workspace_config" { safe_config_summary(&text) } else { text };
        remaining = remaining.saturating_sub(content.len());
        any_truncated |= truncated;
        sources.push(ee_mcp::ProjectInstructionSource {
            path: source.canonical_path.display().to_string(),
            kind: kind.to_owned(),
            precedence,
            content,
            truncated,
        });
        if remaining == 0 {
            break;
        }
    }
    Ok(ee_mcp::ProjectInstructionsResult {
        root: root.display().to_string(),
        sources,
        tool_constraints: vec![
            String::from("paths must be absolute and inside configured workspace roots"),
            String::from("tool results are bounded"),
            String::from(
                "session notes are runtime-scoped, persist only when agents.workspace_memory.persist_notes is enabled, and reject secret-like content",
            ),
            String::from(
                "file dependency data is editor-index owned and may be unavailable or stale",
            ),
        ],
        truncated: any_truncated,
    })
}

pub(crate) fn unavailable_dependency_map(path: PathBuf) -> ee_mcp::FileDependencyMapResult {
    ee_mcp::FileDependencyMapResult {
        path: path.display().to_string(),
        available: false,
        reason: Some(String::from("editor dependency index is unavailable")),
        freshness: String::from("unavailable"),
        indexed_at: None,
        outgoing: Vec::new(),
        incoming: Vec::new(),
        truncated: false,
    }
}

fn instruction_metadata(name: &str) -> Option<(&'static str, u32)> {
    match name {
        "AGENTS.md" => Some(("agent_instructions", 10)),
        "CLAUDE.md" => Some(("agent_instructions", 11)),
        "AGENTS.local.md" => Some(("agent_instructions", 12)),
        "CLAUDE.local.md" => Some(("agent_instructions", 13)),
        "RULE.md" => Some(("rule", 20)),
        ".ee.toml" => Some(("workspace_config", 30)),
        _ => None,
    }
}

fn truncate_utf8(text: &mut String, max_bytes: usize) {
    let mut cut = max_bytes.min(text.len());
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    text.truncate(cut);
}

fn note_result(key: &str, content: &str) -> ee_mcp::SessionNoteResult {
    ee_mcp::SessionNoteResult {
        key: key.to_owned(),
        content: content.to_owned(),
        bytes: content.len() as u32,
        truncated: false,
    }
}

fn validate_note_key(key: &str) -> Result<(), AgentError> {
    let valid = !key.is_empty()
        && key.len() <= 64
        && key.as_bytes()[0].is_ascii_alphanumeric()
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'));
    if valid {
        Ok(())
    } else {
        Err(AgentError::invalid_params("note key must match [A-Za-z0-9][A-Za-z0-9._-]{0,63}"))
    }
}

fn validate_note_content(content: &str) -> Result<(), AgentError> {
    if content.is_empty() || content.len() > NOTE_BYTES {
        return Err(AgentError::invalid_params("note content must be 1..=16384 bytes"));
    }
    let lowered = content.to_ascii_lowercase();
    let secret_assignment = content.lines().any(|line| {
        let Some((key, _)) = line.split_once(['=', ':']) else { return false };
        ee_agent_host::redact::is_secret_key(key.trim())
    });
    let token_like = ["-----begin ", "bearer ", "api_key", "access_token", "secret_key"]
        .iter()
        .any(|needle| lowered.contains(needle));
    if secret_assignment || token_like {
        Err(AgentError::invalid_params("note content appears to contain a secret"))
    } else {
        Ok(())
    }
}

fn safe_config_summary(content: &str) -> String {
    content
        .lines()
        .filter(|line| {
            let key = line.split_once('=').map_or("", |(key, _)| key.trim());
            !ee_agent_host::redact::is_secret_key(key)
                && !matches!(key, "command" | "args" | "env" | "headers" | "url")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_instructions_include_local_overlays_in_precedence_order() {
        let temp = tempfile::tempdir().expect("tempdir");
        for name in ["AGENTS.md", "CLAUDE.md", "AGENTS.local.md", "CLAUDE.local.md"] {
            std::fs::write(temp.path().join(name), format!("{name} content")).expect("write");
        }
        std::fs::write(temp.path().join("RULE.md"), "rule content").expect("write rule");
        let result = project_instructions(temp.path()).expect("instructions");
        let names = result
            .sources
            .iter()
            .filter_map(|source| {
                std::path::Path::new(&source.path).file_name().map(|name| name.to_string_lossy())
            })
            .collect::<Vec<_>>();
        assert_eq!(
            names,
            vec!["AGENTS.md", "CLAUDE.md", "AGENTS.local.md", "CLAUDE.local.md", "RULE.md"]
        );
        assert_eq!(result.sources[0].precedence, 10);
        assert_eq!(result.sources[1].precedence, 11);
        assert_eq!(result.sources[3].precedence, 13);
    }

    #[test]
    fn notes_reject_secret_assignments_and_stay_scoped() {
        let mut knowledge = ProjectKnowledge::default();
        assert!(knowledge.save_note("one", "plan", "ship it").is_ok());
        assert!(knowledge.save_note("one", "token", "TOKEN=secret").is_err());
        assert!(knowledge.read_note("two", "plan").is_err());
        assert_eq!(knowledge.read_note("one", "plan").expect("note").content, "ship it");
    }

    #[test]
    fn notes_persist_opt_in_roundtrips_through_disk() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("agent-notes.json");
        {
            let mut knowledge = ProjectKnowledge::new(Some(path.clone()));
            knowledge.save_note("scope-a", "plan", "ship it").expect("save plan");
            knowledge
                .save_note("scope-a", "decision", "adopt bounded memory")
                .expect("save decision");
        }
        let reloaded = ProjectKnowledge::new(Some(path.clone()));
        assert_eq!(reloaded.read_note("scope-a", "plan").expect("plan").content, "ship it");
        assert_eq!(
            reloaded.read_note("scope-a", "decision").expect("decision").content,
            "adopt bounded memory"
        );
        // Note writes are durable: replacing overwrites and persists.
        let mut updated = ProjectKnowledge::new(Some(path.clone()));
        updated
            .save_note("scope-a", "decision", "reconsider bounded memory")
            .expect("replace note");
        let reloaded_again = ProjectKnowledge::new(Some(path));
        assert_eq!(
            reloaded_again.read_note("scope-a", "decision").expect("decision").content,
            "reconsider bounded memory"
        );
    }

    #[test]
    fn notes_persist_path_reloads_existing_and_flushes_on_disable() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("agent-notes.json");
        {
            let mut disk = ProjectKnowledge::new(Some(path.clone()));
            disk.save_note("disk", "plan", "from disk").expect("save disk note");
        }
        let mut live = ProjectKnowledge::default();
        live.save_note("live", "plan", "from memory").expect("save live note");
        live.set_persist_path(Some(path.clone()));
        assert_eq!(live.read_note("disk", "plan").expect("loaded").content, "from disk");
        assert_eq!(live.read_note("live", "plan").expect("kept").content, "from memory");
        live.set_persist_path(None);
        let reloaded = ProjectKnowledge::new(Some(path));
        assert_eq!(reloaded.read_note("disk", "plan").expect("disk").content, "from disk");
        assert_eq!(reloaded.read_note("live", "plan").expect("live").content, "from memory");
    }

    #[test]
    fn notes_update_and_delete_require_existing_keys_and_persist() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("agent-notes.json");
        {
            let mut knowledge = ProjectKnowledge::new(Some(path.clone()));
            assert!(knowledge.update_note("scope-a", "missing", "x").is_err());
            assert!(knowledge.delete_note("scope-a", "missing").is_err());
            knowledge.save_note("scope-a", "plan", "first").expect("save");
            assert_eq!(
                knowledge.update_note("scope-a", "plan", "second").expect("update").content,
                "second"
            );
            assert!(knowledge.update_note("scope-a", "plan", "TOKEN=secret").is_err());
        }
        let reloaded = ProjectKnowledge::new(Some(path.clone()));
        assert_eq!(reloaded.read_note("scope-a", "plan").expect("plan").content, "second");

        let mut deleting = ProjectKnowledge::new(Some(path));
        assert!(deleting.delete_note("scope-a", "plan").expect("delete").deleted);
        assert!(deleting.read_note("scope-a", "plan").is_err());
    }

    #[test]
    fn notes_remain_memory_only_without_opt_in() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("agent-notes.json");
        let mut knowledge = ProjectKnowledge::new(None);
        knowledge.save_note("scope-a", "plan", "volatile").expect("save");
        assert!(!path.exists(), "default notes never touch disk");
        let reloaded = ProjectKnowledge::new(Some(path.clone()));
        assert!(reloaded.read_note("scope-a", "plan").is_err(), "in-memory notes not persisted");
    }
}

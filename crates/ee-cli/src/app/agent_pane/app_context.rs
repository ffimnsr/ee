//! `impl App`: context-file and workspace-memory commands.

use std::io::Read;
use std::path::{Path, PathBuf};

use super::super::*;

use super::constants::{
    AGENT_ADDITIONAL_ROOT_MAX, AGENT_CONTEXT_MAX_FILE_BYTES, AGENT_CONTEXT_MAX_FILES,
    AGENT_CONTEXT_MAX_TOTAL_BYTES,
};
use super::format::{sanitize_session_name, thread_display_name};
use super::state::{AdditionalDirectoryConfirmation, PendingSession};
use super::thread_ui::AgentContextFile;
impl App {
    pub(super) fn agents_rename_session(&mut self, raw_name: &str) {
        let Some(name) = sanitize_session_name(raw_name) else {
            self.backend.status_message =
                Some(String::from("session name must contain visible text"));
            return;
        };
        let Some(active) = self.agents.active_thread_index() else {
            self.backend.status_message = Some(String::from("no active agent session"));
            return;
        };
        let thread = &mut self.agents.threads[active];
        thread.session_name = Some(name.clone());
        thread.display_name = thread_display_name(
            thread.index,
            thread.session_name.as_deref(),
            thread.session_title.as_deref(),
        );
        thread.push_system(format!("session renamed: {name}"));
        self.persist_agent_workspace();
        self.backend.status_message = Some(format!("session renamed: {name}"));
    }

    fn agents_list_context_files(&mut self) {
        let Some(active) = self.agents.active_thread_index() else {
            self.backend.status_message = Some(String::from("no active agent session"));
            return;
        };
        let files = &self.agents.threads[active].context_files;
        self.backend.status_message = Some(if files.is_empty() {
            String::from("context files: none")
        } else {
            format!(
                "context files: {}",
                files
                    .iter()
                    .map(|file| format!("{} ({} bytes)", file.relative_path, file.content.len()))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        });
    }

    fn agents_add_context_file(&mut self, path: &str) {
        let Some(active) = self.agents.active_thread_index() else {
            self.backend.status_message = Some(String::from("no active agent session"));
            return;
        };
        let (canonical, relative_path, content) =
            match self.agent_context_file_snapshot(Path::new(path), AGENT_CONTEXT_MAX_FILE_BYTES) {
                Ok(snapshot) => snapshot,
                Err(error) => {
                    self.backend.status_message = Some(error);
                    return;
                }
            };
        let content_len = content.len();
        let thread = &mut self.agents.threads[active];
        let existing = thread.context_files.iter().position(|file| file.path == canonical);
        let total = thread
            .context_files
            .iter()
            .enumerate()
            .filter(|(index, _)| Some(*index) != existing)
            .map(|(_, file)| file.content.len())
            .sum::<usize>();
        if total.saturating_add(content_len) > AGENT_CONTEXT_MAX_TOTAL_BYTES {
            self.backend.status_message = Some(format!(
                "context files exceed {AGENT_CONTEXT_MAX_TOTAL_BYTES} byte total limit"
            ));
            return;
        }
        let attached_path = relative_path.clone();
        let context_file = AgentContextFile { path: canonical, relative_path, content };
        if let Some(existing) = existing {
            thread.context_files[existing] = context_file;
        } else {
            if thread.context_files.len() >= AGENT_CONTEXT_MAX_FILES {
                self.backend.status_message =
                    Some(format!("context file limit reached ({AGENT_CONTEXT_MAX_FILES})"));
                return;
            }
            thread.context_files.push(context_file);
        }
        let notice = format!("context attached: {attached_path} ({content_len} bytes)");
        thread.push_system(notice.clone());
        self.backend.status_message = Some(notice);
    }

    fn agents_remove_context_file(&mut self, path: &str) {
        let Some(active) = self.agents.active_thread_index() else {
            self.backend.status_message = Some(String::from("no active agent session"));
            return;
        };
        let thread = &mut self.agents.threads[active];
        let Some(index) = thread.context_files.iter().position(|file| file.relative_path == path)
        else {
            self.backend.status_message = Some(format!("context file not attached: {path}"));
            return;
        };
        let removed = thread.context_files.remove(index);
        let notice = format!("context removed: {}", removed.relative_path);
        thread.push_system(notice.clone());
        self.backend.status_message = Some(notice);
    }

    fn agents_clear_context_files(&mut self) {
        let Some(active) = self.agents.active_thread_index() else {
            self.backend.status_message = Some(String::from("no active agent session"));
            return;
        };
        let thread = &mut self.agents.threads[active];
        let count = thread.context_files.len();
        thread.context_files.clear();
        let notice = format!("context files cleared ({count})");
        thread.push_system(notice.clone());
        self.backend.status_message = Some(notice);
    }

    fn agents_context_status(&mut self) {
        let Some(active) = self.agents.active_thread_index() else {
            self.backend.status_message = Some(String::from("no active agent session"));
            return;
        };
        let thread = &self.agents.threads[active];
        let session_bytes =
            thread.context_files.iter().map(|file| file.content.len()).sum::<usize>();
        let mention_bytes =
            thread.next_prompt_context_files.iter().map(|file| file.content.len()).sum::<usize>();
        let paths = thread
            .context_files
            .iter()
            .map(|file| format!("{} ({} bytes)", file.relative_path, file.content.len()))
            .collect::<Vec<_>>();
        let mentions = thread
            .next_prompt_context_files
            .iter()
            .map(|file| format!("{} ({} bytes)", file.relative_path, file.content.len()))
            .collect::<Vec<_>>();
        let summary = format!(
            "context scope=session-only; selected:[{}]; one-turn mentions:[{}]; totals:{} session + {} one-turn / {} bytes; caps:{} files, {} bytes/file, {} bytes total",
            if paths.is_empty() { String::from("none") } else { paths.join(", ") },
            if mentions.is_empty() { String::from("none") } else { mentions.join(", ") },
            session_bytes,
            mention_bytes,
            AGENT_CONTEXT_MAX_TOTAL_BYTES,
            AGENT_CONTEXT_MAX_FILES,
            AGENT_CONTEXT_MAX_FILE_BYTES,
            AGENT_CONTEXT_MAX_TOTAL_BYTES,
        );
        self.agents.threads[active].push_system(summary.clone());
        self.backend.status_message = Some(summary);
    }

    /// Adds a bounded, redacted snapshot to exactly the next submitted prompt.
    pub(super) fn agents_mention_context_file(&mut self, path: &str) {
        let Some(active) = self.agents.active_thread_index() else {
            self.backend.status_message = Some(String::from("no active agent session"));
            return;
        };
        let (canonical, relative_path, content) =
            match self.agent_context_file_snapshot(Path::new(path), AGENT_CONTEXT_MAX_FILE_BYTES) {
                Ok(snapshot) => snapshot,
                Err(error) => {
                    self.backend.status_message = Some(error);
                    return;
                }
            };
        let content_len = content.len();
        let thread = &mut self.agents.threads[active];
        let existing =
            thread.next_prompt_context_files.iter().position(|file| file.path == canonical);
        let total = thread
            .context_files
            .iter()
            .chain(thread.next_prompt_context_files.iter())
            .enumerate()
            .filter(|(index, _)| {
                *index < thread.context_files.len()
                    || Some(*index - thread.context_files.len()) != existing
            })
            .map(|(_, file)| file.content.len())
            .sum::<usize>();
        if total.saturating_add(content_len) > AGENT_CONTEXT_MAX_TOTAL_BYTES {
            self.backend.status_message = Some(format!(
                "context snapshots exceed {AGENT_CONTEXT_MAX_TOTAL_BYTES} byte total limit"
            ));
            return;
        }
        if existing.is_none()
            && thread.context_files.len() + thread.next_prompt_context_files.len()
                >= AGENT_CONTEXT_MAX_FILES
        {
            self.backend.status_message =
                Some(format!("context file limit reached ({AGENT_CONTEXT_MAX_FILES})"));
            return;
        }
        let mention =
            AgentContextFile { path: canonical, relative_path: relative_path.clone(), content };
        if let Some(existing) = existing {
            thread.next_prompt_context_files[existing] = mention;
        } else {
            thread.next_prompt_context_files.push(mention);
        }
        let notice =
            format!("mention attached for next prompt only: {relative_path} ({content_len} bytes)");
        thread.push_system(notice.clone());
        self.backend.status_message = Some(notice);
    }

    pub(super) fn request_additional_workspace_directory(&mut self, raw_path: &str) {
        let Some(active) = self.agents.active_thread_index() else {
            self.backend.status_message = Some(String::from("no active agent session"));
            return;
        };
        if !self.agents.threads[active].host.supports_additional_directories() {
            self.backend.status_message =
                Some(String::from("agent does not advertise additional-directory capability"));
            return;
        }
        let path = Path::new(raw_path);
        let candidate =
            if path.is_absolute() { path.to_path_buf() } else { self.working_dir.join(path) };
        let canonical = match std::fs::canonicalize(&candidate) {
            Ok(path) => path,
            Err(error) => {
                self.backend.status_message = Some(format!(
                    "cannot access additional directory {}: {error}",
                    candidate.display()
                ));
                return;
            }
        };
        if !canonical.is_dir() {
            self.backend.status_message =
                Some(format!("additional root is not a directory: {}", canonical.display()));
            return;
        }
        if self.is_secret_store_path(&canonical) {
            self.backend.status_message = Some(String::from("additional root is protected"));
            return;
        }
        if canonical
            == std::fs::canonicalize(&self.working_dir).unwrap_or_else(|_| self.working_dir.clone())
        {
            self.backend.status_message =
                Some(String::from("directory is already primary workspace root"));
            return;
        }
        if self.agents.additional_workspace_roots.contains(&canonical) {
            self.backend.status_message = Some(format!(
                "additional root already trusted for this session: {}",
                canonical.display()
            ));
            return;
        }
        if self.agents.additional_workspace_roots.len() >= AGENT_ADDITIONAL_ROOT_MAX {
            self.backend.status_message =
                Some(format!("additional root limit reached ({AGENT_ADDITIONAL_ROOT_MAX})"));
            return;
        }
        self.agents.additional_directory_confirmation =
            Some(AdditionalDirectoryConfirmation { path: canonical.clone() });
        self.backend.status_message =
            Some(format!("confirm additional workspace root: {}", canonical.display()));
    }

    pub(super) fn confirm_additional_workspace_directory(&mut self) {
        let Some(confirmation) = self.agents.additional_directory_confirmation.take() else {
            return;
        };
        let path = confirmation.path.clone();
        self.agents.additional_workspace_roots.insert(path.clone());
        let Some(active) = self.agents.active_thread_index() else {
            self.backend.status_message = Some(format!(
                "additional root trusted for this Agents TUI session: {}; /new uses it when supported",
                path.display()
            ));
            return;
        };
        if !self.agents.threads[active].host.supports_additional_directories() {
            self.backend.status_message = Some(format!(
                "additional root trusted for new sessions: {}; this agent cannot add it to an active session",
                path.display()
            ));
            return;
        }
        let agent_id = self.agents.threads[active].agent_id.clone();
        let session_id = self.agents.threads[active].session_id.clone();
        let key = self.agents.next_lifecycle_key(agent_id.clone(), Some(session_id.clone()));
        if self.agents.pending_sessions.contains_key(&key) {
            self.backend.status_message = Some(String::from("session reload already in progress"));
            return;
        }
        self.ensure_agents_host();
        let roots = self.agents_workspace_roots();
        let cwd = roots.first().cloned().unwrap_or_else(|| self.working_dir.clone());
        let additional_directories = roots.iter().skip(1).cloned().collect();
        let mcp_servers = self.mcp_forward_entries(&agent_id);
        let ee_proxy_stdio_fallback =
            self.agents.mcp.proxy.as_ref().map(crate::app::agents_mcp::proxy_stdio_fallback_entry);
        let Some(host) = &self.agents.host else {
            self.backend.status_message = Some(String::from("agent host unavailable"));
            return;
        };
        self.agents.pending_replay.insert(session_id.clone(), Vec::new());
        let reply = host.request_reconnect(
            agent_id,
            session_id,
            cwd,
            additional_directories,
            mcp_servers,
            ee_proxy_stdio_fallback,
        );
        self.agents.pending_sessions.insert(key, PendingSession { reply, fork: None });
        self.backend.status_message =
            Some(format!("additional root trusted; reloading session with {}", path.display()));
    }

    fn push_workspace_memory_system(&mut self, mut text: String) {
        const MAX_MESSAGE_BYTES: usize = 32 * 1024;
        if text.len() > MAX_MESSAGE_BYTES {
            let mut end = MAX_MESSAGE_BYTES;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            text.truncate(end);
            text.push_str("\n[workspace memory output truncated]");
        }
        if let Some(index) = self.agents.active_thread_index() {
            self.agents.threads[index].push_system(text);
        } else {
            self.backend.status_message = Some(text);
        }
    }

    fn render_workspace_fact(fact: &ee_mcp::WorkspaceFact) -> String {
        const MAX_VALUE_BYTES: usize = 2 * 1024;
        let mut value = fact.value.clone();
        if value.len() > MAX_VALUE_BYTES {
            let mut end = MAX_VALUE_BYTES;
            while !value.is_char_boundary(end) {
                end -= 1;
            }
            value.truncate(end);
            value.push('…');
        }
        format!(
            "key: {}\nvalue: {}\nauthority: {} · freshness: {} · state: {}\nsource: {}:{} · verified: {} · selection: {}",
            fact.key,
            value,
            fact.authority,
            fact.freshness,
            fact.state,
            fact.provenance.source_kind,
            fact.provenance.source_id,
            fact.provenance.verified_at.as_deref().unwrap_or("unverified"),
            fact.selection_reason.as_deref().unwrap_or("exact read")
        )
    }

    fn render_workspace_facts(result: &ee_mcp::WorkspaceFactsResult) -> String {
        let mut text = format!(
            "workspace memory: {} shown · {} total · {} omitted · truncated: {}",
            result.facts.len(),
            result.total,
            result.omitted,
            result.truncated
        );
        for fact in &result.facts {
            text.push_str("\n\n");
            text.push_str(&Self::render_workspace_fact(fact));
        }
        text
    }

    fn read_workspace_memory_import(
        &self,
        argument: &str,
    ) -> Result<(PathBuf, ee_agent_host::WorkspaceMemoryExportDto), String> {
        const MAX_IMPORT_BYTES: u64 = 16 * 1024 * 1024;
        let requested = PathBuf::from(argument);
        let path =
            if requested.is_absolute() { requested } else { self.working_dir.join(requested) };
        let metadata = std::fs::symlink_metadata(&path)
            .map_err(|error| format!("cannot inspect {}: {error}", path.display()))?;
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(format!(
                "import path must be a regular non-symlink file: {}",
                path.display()
            ));
        }
        if metadata.len() > MAX_IMPORT_BYTES {
            return Err(format!(
                "workspace memory import exceeds {MAX_IMPORT_BYTES} bytes: {}",
                path.display()
            ));
        }
        let file = std::fs::File::open(&path)
            .map_err(|error| format!("cannot open {}: {error}", path.display()))?;
        let mut bytes = Vec::with_capacity(metadata.len() as usize);
        file.take(MAX_IMPORT_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
        if bytes.len() as u64 > MAX_IMPORT_BYTES {
            return Err(format!(
                "workspace memory import exceeds {MAX_IMPORT_BYTES} bytes: {}",
                path.display()
            ));
        }
        let export = serde_json::from_slice(&bytes).map_err(|error| {
            format!("invalid workspace memory export {}: {error}", path.display())
        })?;
        Ok((path, export))
    }

    fn workspace_memory_config_path(&self) -> PathBuf {
        self.current_workspace_root().join(".ee.toml")
    }

    fn persist_workspace_memory_switch(
        &mut self,
        enabled: bool,
        scope: crate::config::ConfigScope,
    ) {
        let path = match scope {
            crate::config::ConfigScope::Local => self.workspace_memory_config_path(),
            crate::config::ConfigScope::Global => {
                match crate::config::user_workspace_memory_config_path() {
                    Ok(path) => path,
                    Err(error) => {
                        self.backend.status_message =
                            Some(format!("workspace memory config update failed: {error}"));
                        return;
                    }
                }
            }
        };
        if let Err(error) = crate::config::persist_workspace_memory_enabled(&path, enabled) {
            self.backend.status_message =
                Some(format!("workspace memory config update failed: {error}"));
            return;
        }
        let previous = self.config.agents.workspace_memory.enabled;
        self.config.agents.workspace_memory.enabled = enabled;
        if let Err(error) = self.apply_workspace_memory_config() {
            self.config.agents.workspace_memory.enabled = previous;
            let _ = crate::config::persist_workspace_memory_enabled(&path, previous);
            self.backend.status_message = Some(error);
            return;
        }
        let scope_name = match scope {
            crate::config::ConfigScope::Local => "workspace",
            crate::config::ConfigScope::Global => "user",
        };
        let state = if enabled { "enabled" } else { "disabled" };
        let data = if enabled {
            "Existing local facts are available now."
        } else {
            "Local database and facts were kept. Use `/memory disable --delete` while memory is active to clear this canonical workspace first."
        };
        let activation = if self.agents.host.is_some() {
            " Applied live to the running agent host."
        } else {
            " Applies when the agent host starts."
        };
        self.push_workspace_memory_system(format!(
            "workspace memory {state}: persisted explicit `enabled = {enabled}` in {scope_name} config {}. {data}{activation}",
            path.display()
        ));
    }

    pub(super) fn agents_memory_command(&mut self, args: &str) {
        let mut parts = args.splitn(2, char::is_whitespace);
        let operation = parts.next().unwrap_or_default();
        let argument = parts.next().unwrap_or_default().trim();
        match (operation, argument) {
            ("enable", "") => {
                self.persist_workspace_memory_switch(true, crate::config::ConfigScope::Local);
                return;
            }
            ("enable", "--user") => {
                self.persist_workspace_memory_switch(true, crate::config::ConfigScope::Global);
                return;
            }
            ("disable", "") => {
                self.persist_workspace_memory_switch(false, crate::config::ConfigScope::Local);
                return;
            }
            ("disable", "--user") => {
                self.persist_workspace_memory_switch(false, crate::config::ConfigScope::Global);
                return;
            }
            ("disable", "--delete") => {
                self.ensure_agents_host();
                let Some(host) = self.agents.host.as_ref() else {
                    self.backend.status_message =
                        Some(String::from("workspace memory host unavailable; nothing changed"));
                    return;
                };
                if !host.manager.workspace_memory_status().enabled {
                    self.backend.status_message = Some(String::from(
                        "workspace memory backend is not active; enable it before disabling with deletion",
                    ));
                    return;
                }
                self.queue_workspace_memory_disable_delete(self.workspace_memory_config_path());
                return;
            }
            ("disable", "--user --delete" | "--delete --user") => {
                self.ensure_agents_host();
                let Some(host) = self.agents.host.as_ref() else {
                    self.backend.status_message =
                        Some(String::from("workspace memory host unavailable; nothing changed"));
                    return;
                };
                if !host.manager.workspace_memory_status().enabled {
                    self.backend.status_message = Some(String::from(
                        "workspace memory backend is not active; enable it before disabling with deletion",
                    ));
                    return;
                }
                let path = match crate::config::user_workspace_memory_config_path() {
                    Ok(path) => path,
                    Err(error) => {
                        self.backend.status_message = Some(error);
                        return;
                    }
                };
                self.queue_workspace_memory_disable_delete(path);
                return;
            }
            _ => {}
        }
        if operation == "status" && argument.is_empty() {
            self.ensure_agents_host();
            let Some(host) = self.agents.host.as_ref() else {
                self.backend.status_message =
                    Some(String::from("workspace memory host unavailable"));
                return;
            };
            let status = host.manager.workspace_memory_status();
            let notes = self.project_knowledge.status();
            let roots = self.agents_workspace_roots();
            let config_root = crate::config::xi_core_config_dir();
            let memories = ee_agent_orchestrator::user_memories::UserMemoryRegistry::discover(
                &self.working_dir,
                &roots,
                config_root.as_deref(),
            );
            let mut user_memories = 0usize;
            let mut workspace_memories = 0usize;
            for entry in memories.iter() {
                match entry.scope {
                    ee_agent_orchestrator::user_memories::UserMemoryScope::User => {
                        user_memories += 1
                    }
                    ee_agent_orchestrator::user_memories::UserMemoryScope::Workspace => {
                        workspace_memories += 1;
                    }
                }
            }
            let experience = ee_agent_orchestrator::user_experience::ExperienceRegistry::discover(
                &self.working_dir,
                &roots,
                config_root.as_deref(),
            );
            self.push_workspace_memory_system(format!(
                "workspace memory: enabled={} · availability={:?}\nactive: {} facts / {} bytes · trusted canonical roots: {} · workspace id: {}\nquotas: value={} bytes · active facts={} · active bytes={} · total facts={} · total bytes={} · recall={}\nretention: default expiry={} days · candidates={} days · stale/retracted={} days · superseded={} days\nstores: session notes: {} notes / {} scopes (persistence={}); curated markdown: {} user + {} workspace; experience: {} entries\npersistence: local ee state directory, shared only by threads, sessions, agents, and ee processes using this canonical workspace identity; no repository storage or remote sync. Transcripts are never stored. Plain disable persists `enabled = false`, keeps the database, and applies live. `disable --delete` requires one-time confirmation, clears this workspace in backend first, then persists disable; clear failure leaves config enabled. Trust rules, autopilot, and bypass cannot skip confirmation. `forget` deletes every stored version; `retract` preserves retained history.",
                status.enabled,
                status.availability,
                status.active_facts,
                status.active_bytes,
                status.trusted_root_count,
                status.primary_workspace_id.as_deref().unwrap_or("unavailable"),
                status.quotas.max_value_bytes,
                status.quotas.max_active_facts,
                status.quotas.max_active_bytes,
                status.quotas.max_total_facts,
                status.quotas.max_total_bytes,
                status.quotas.max_recall_results,
                self.config.agents.workspace_memory.default_expiry_days,
                self.config.agents.workspace_memory.candidate_retention_days,
                self.config.agents.workspace_memory.stale_retention_days,
                self.config.agents.workspace_memory.superseded_retention_days,
                notes.notes,
                notes.scopes,
                if notes.persisted { "enabled" } else { "off" },
                user_memories,
                workspace_memories,
                experience.len(),
            ));
            return;
        }
        if self.agents_memory_store_command(operation, argument) {
            return;
        }
        if !self.config.agents.workspace_memory.enabled {
            self.backend.status_message = Some(String::from(
                "workspace memory disabled; explicitly set [agents.workspace_memory] enabled = true",
            ));
            return;
        }
        self.ensure_agents_host();
        let Some(host) = self.agents.host.as_ref() else {
            self.backend.status_message = Some(String::from("workspace memory host unavailable"));
            return;
        };
        let limit = self.config.agents.workspace_memory.max_recall_results;
        match (operation, argument) {
            ("list", "") => match host.manager.workspace_memory_list(limit) {
                Ok(result) => {
                    self.push_workspace_memory_system(Self::render_workspace_facts(&result))
                }
                Err(error) => {
                    self.backend.status_message =
                        Some(format!("workspace memory list failed: {error}"))
                }
            },
            ("search", query) if !query.is_empty() => {
                match host.manager.workspace_memory_recall(query, limit) {
                    Ok(result) => {
                        self.push_workspace_memory_system(Self::render_workspace_facts(&result))
                    }
                    Err(error) => {
                        self.backend.status_message =
                            Some(format!("workspace memory search failed: {error}"))
                    }
                }
            }
            ("show", key) if !key.is_empty() => match host.manager.workspace_memory_read(key) {
                Ok(fact) => self.push_workspace_memory_system(Self::render_workspace_fact(&fact)),
                Err(error) => {
                    self.backend.status_message =
                        Some(format!("workspace memory read failed: {error}"))
                }
            },
            ("forget", key) if !key.is_empty() => {
                self.queue_workspace_memory_forget(key.to_string())
            }
            ("retract", key) if !key.is_empty() => {
                self.queue_workspace_memory_retract(key.to_string())
            }
            ("clear", "") => self.queue_workspace_memory_clear(),
            ("export", "") => self.queue_workspace_memory_export(false),
            ("export", "--with-values") => self.queue_workspace_memory_export(true),
            ("import", path) if !path.is_empty() => match self.read_workspace_memory_import(path) {
                Ok((path, export)) => self.queue_workspace_memory_import(&path, export),
                Err(error) => {
                    self.backend.status_message =
                        Some(format!("workspace memory import failed: {error}"))
                }
            },
            _ => {
                self.backend.status_message = Some(String::from(
                    "usage: /memory enable|disable [--user] [--delete]|status|list|search <query>|show <key>|forget <key>|retract <key>|clear|export [--with-values]|import <path>|notes [show|delete]|curated [delete]|experience [delete]",
                ))
            }
        }
    }

    /// Handles `/memory notes|curated|experience` without requiring the sqlite
    /// workspace store to be enabled: these are file-backed stores the same
    /// unified memory view reports.
    fn agents_memory_store_command(&mut self, operation: &str, argument: &str) -> bool {
        match operation {
            "notes" => {
                self.agents_memory_notes_command(argument);
                true
            }
            "curated" => {
                self.agents_memory_curated_command(argument);
                true
            }
            "experience" => {
                self.agents_memory_experience_command(argument);
                true
            }
            _ => false,
        }
    }

    fn agents_memory_notes_command(&mut self, argument: &str) {
        let mut parts = argument.split_whitespace();
        match (parts.next(), parts.next(), parts.next()) {
            (None, _, _) => {
                let mut text = String::new();
                for scope in self.project_knowledge.scopes() {
                    match self.project_knowledge.read_notes(&scope) {
                        Ok(result) => {
                            for note in &result.notes {
                                text.push_str(&format!(
                                    "{scope}/{}\t{} byte(s)\t{}\n",
                                    note.key,
                                    note.bytes,
                                    note.content.replace(['\n', '\r'], " ")
                                ));
                            }
                        }
                        Err(error) => text.push_str(&format!("{scope}\t<error: {error}>\n")),
                    }
                }
                if text.is_empty() {
                    text.push_str("no session notes are persisted\n");
                }
                text.push_str(
                    "usage: /memory notes|notes show <scope> <key>|notes delete <scope> <key>",
                );
                self.push_workspace_memory_system(text);
            }
            (Some("show"), Some(scope), Some(key)) => {
                match self.project_knowledge.read_note(scope, key) {
                    Ok(note) => self.push_workspace_memory_system(format!(
                        "note {scope}/{}\n{}",
                        note.key, note.content
                    )),
                    Err(error) => {
                        self.backend.status_message = Some(format!("note read failed: {error}"));
                    }
                }
            }
            (Some("delete"), Some(scope), Some(key)) => {
                match self.project_knowledge.delete_note(scope, key) {
                    Ok(_) => {
                        self.backend.status_message = Some(format!("deleted note {scope}/{key}"))
                    }
                    Err(error) => {
                        self.backend.status_message = Some(format!("note delete failed: {error}"))
                    }
                }
            }
            _ => {
                self.backend.status_message = Some(String::from(
                    "usage: /memory notes|notes show <scope> <key>|notes delete <scope> <key>",
                ));
            }
        }
    }

    fn agents_memory_curated_command(&mut self, argument: &str) {
        let (cwd, roots, config_root) = self.memory_store_context();
        match argument.split_once(' ') {
            None if argument.trim().is_empty() => {
                let registry = ee_agent_orchestrator::user_memories::UserMemoryRegistry::discover(
                    &cwd,
                    &roots,
                    config_root.as_deref(),
                );
                let mut entries: Vec<_> = registry.iter().collect();
                entries.sort_by(|left, right| left.name.cmp(&right.name));
                let mut text = String::new();
                for entry in &entries {
                    text.push_str(&format!(
                        "{}\t{}\t{}\t{}\n",
                        entry.name,
                        entry.scope.as_str(),
                        entry.importance.as_str(),
                        entry.description
                    ));
                }
                if text.is_empty() {
                    text.push_str("no curated memory entries\n");
                }
                text.push_str("usage: /memory curated|curated delete <name>");
                self.push_workspace_memory_system(text);
            }
            Some((operation, name)) if operation == "delete" && !name.trim().is_empty() => {
                match ee_agent_orchestrator::user_memory_write::delete_any(
                    &cwd,
                    &roots,
                    config_root.as_deref(),
                    name.trim(),
                    None,
                ) {
                    Ok(entry) => {
                        self.backend.status_message = Some(format!(
                            "deleted curated memory {} ({})",
                            entry.name,
                            entry.scope.as_str()
                        ));
                    }
                    Err(error) => {
                        self.backend.status_message =
                            Some(format!("curated memory delete failed: {error}"));
                    }
                }
            }
            _ => {
                self.backend.status_message =
                    Some(String::from("usage: /memory curated|curated delete <name>"));
            }
        }
    }

    fn agents_memory_experience_command(&mut self, argument: &str) {
        let (cwd, roots, config_root) = self.memory_store_context();
        let mut parts = argument.split_whitespace();
        match (parts.next(), parts.next()) {
            (None, _) => {
                let registry = ee_agent_orchestrator::user_experience::ExperienceRegistry::discover(
                    &cwd,
                    &roots,
                    config_root.as_deref(),
                );
                let mut entries: Vec<_> = registry.iter().collect();
                entries.sort_by(|left, right| {
                    left.domain.cmp(&right.domain).then_with(|| left.seq.cmp(&right.seq))
                });
                let mut text = String::new();
                for entry in &entries {
                    text.push_str(&format!(
                        "{}/{}\t{}\t{}\t{}\n",
                        entry.domain,
                        entry.seq,
                        entry.scope.as_str(),
                        entry.confidence.as_str(),
                        entry.task
                    ));
                }
                if text.is_empty() {
                    text.push_str("no harness experience entries\n");
                }
                text.push_str("usage: /memory experience|experience delete <domain> <seq>");
                self.push_workspace_memory_system(text);
            }
            (Some("delete"), Some(rest)) => {
                let domain = rest.to_string();
                let Some(seq) = parts.next().and_then(|value| value.parse::<u64>().ok()) else {
                    self.backend.status_message =
                        Some(String::from("usage: /memory experience delete <domain> <seq>"));
                    return;
                };
                match ee_agent_orchestrator::user_experience::delete_entry(
                    &cwd,
                    &roots,
                    config_root.as_deref(),
                    &domain,
                    seq,
                ) {
                    Ok(entry) => {
                        self.backend.status_message = Some(format!(
                            "deleted experience entry {}/{} ({})",
                            entry.domain,
                            entry.seq,
                            entry.scope.as_str()
                        ));
                    }
                    Err(error) => {
                        self.backend.status_message =
                            Some(format!("experience delete failed: {error}"));
                    }
                }
            }
            _ => {
                self.backend.status_message = Some(String::from(
                    "usage: /memory experience|experience delete <domain> <seq>",
                ));
            }
        }
    }

    fn memory_store_context(
        &self,
    ) -> (std::path::PathBuf, Vec<std::path::PathBuf>, Option<std::path::PathBuf>) {
        (
            self.working_dir.clone(),
            self.agents_workspace_roots(),
            crate::config::xi_core_config_dir(),
        )
    }

    pub(super) fn agents_context_command(&mut self, args: &str) {
        let mut parts = args.splitn(2, char::is_whitespace);
        match (parts.next().unwrap_or_default(), parts.next().unwrap_or_default().trim()) {
            ("", _) => self.agents_list_context_files(),
            ("status", "") => self.agents_context_status(),
            ("add", path) if !path.is_empty() => self.agents_add_context_file(path),
            ("remove", path) if !path.is_empty() => self.agents_remove_context_file(path),
            ("clear", "") => self.agents_clear_context_files(),
            _ => {
                self.backend.status_message =
                    Some(String::from("usage: /context [status|add <path>|remove <path>|clear]"));
            }
        }
    }
}

#[cfg(test)]
use super::format::{LOCAL_AGENT_SLASH_COMMANDS, LOCAL_AGENT_SLASH_HELP};

#[cfg(test)]
mod tests {
    use super::*;

    fn app_with_workspace_memory(temp: &tempfile::TempDir, enabled: bool) -> App {
        std::fs::write(
            temp.path().join(".ee.toml"),
            format!(
                "# preserve me\n[agents]\nenabled = true\n\n[agents.workspace_memory]\nenabled = {enabled}\ncandidate_retention_days = 11\n"
            ),
        )
        .unwrap();
        let _cwd_lock = crate::config::test_cwd_lock().lock().unwrap();
        let original = std::env::current_dir().unwrap();
        std::env::set_current_dir(temp.path()).unwrap();
        let app = App::from_path(None).unwrap();
        std::env::set_current_dir(original).unwrap();
        drop(_cwd_lock);
        app
    }

    #[test]
    fn memory_store_commands_delete_notes_curated_and_experience() {
        let temp = tempfile::tempdir().unwrap();
        let mut app = app_with_workspace_memory(&temp, true);
        app.project_knowledge = crate::app::agent_knowledge::ProjectKnowledge::new(Some(
            temp.path().join("notes.json"),
        ));
        app.project_knowledge.save_note("scope", "note", "note body").unwrap();
        app.agents_memory_notes_command("delete scope note");
        assert!(app.project_knowledge.read_note("scope", "note").is_err());

        let curated = temp.path().join(".agents/memories/curated.md");
        std::fs::create_dir_all(curated.parent().unwrap()).unwrap();
        std::fs::write(
            &curated,
            "---\nname: curated\ndescription: Curated\nimportance: normal\n---\n\nBody.\n",
        )
        .unwrap();
        app.agents_memory_curated_command("delete curated");
        assert!(!curated.exists(), "curated delete removes the workspace entry");

        let entry = ee_agent_orchestrator::user_experience::ExperienceEntry {
            seq: 1,
            domain: String::from("rust"),
            task: String::from("store cleanup"),
            confidence: ee_agent_orchestrator::user_experience::ExperienceConfidence::Medium,
            edits: vec![ee_agent_orchestrator::user_experience::EditRow {
                component: String::from("tool_guidance.md"),
                candidates: Vec::new(),
                change: String::from("change"),
                observed: String::from("observed"),
                verdict: ee_agent_orchestrator::user_experience::EditVerdict::Helped,
            }],
            cue: None,
            lesson: Some(String::from("lesson")),
            evidence: None,
            content: String::new(),
            scope: ee_agent_orchestrator::user_experience::ExperienceScope::Workspace,
            path: PathBuf::new(),
            display_path: String::new(),
        };
        let entry_dir = ee_agent_orchestrator::user_experience::save_entry_at(
            &temp.path().join(".agents/experience"),
            &entry,
            None,
        )
        .expect("experience entry");
        app.agents_memory_experience_command("delete rust 1");
        assert!(!entry_dir.exists(), "experience delete removes the entry directory");
    }

    #[test]
    fn workspace_memory_enable_and_plain_disable_persist_without_deletion() {
        let temp = tempfile::tempdir().unwrap();
        let mut app = app_with_workspace_memory(&temp, false);

        app.agents_memory_command("enable");
        assert!(app.config.agents.workspace_memory.enabled);
        let enabled = std::fs::read_to_string(temp.path().join(".ee.toml")).unwrap();
        assert!(enabled.contains("# preserve me"));
        assert!(enabled.contains("enabled = true\ncandidate_retention_days = 11"));

        app.agents_memory_command("disable");
        assert!(!app.config.agents.workspace_memory.enabled);
        let disabled = std::fs::read_to_string(temp.path().join(".ee.toml")).unwrap();
        assert!(disabled.contains("enabled = false\ncandidate_retention_days = 11"));
        assert!(app.agents.approvals.is_empty());
        assert!(
            app.backend.status_message.as_deref().is_some_and(|message| message.contains("kept"))
        );
    }

    #[test]
    fn workspace_memory_switch_applies_live_to_running_host() {
        let _cwd_lock = crate::config::test_cwd_lock().lock().unwrap();
        let temp = tempfile::tempdir().unwrap();
        let _state_guard =
            crate::config::TestEnvVarGuard::set("XDG_STATE_HOME", temp.path().join("state-home"));
        let mut app = app_with_workspace_memory(&temp, true);
        app.ensure_agents_host();
        assert!(
            app.agents.host.as_ref().unwrap().manager.workspace_memory_status().enabled,
            "enabled config starts an active memory host"
        );

        app.agents_memory_command("disable");
        assert!(
            !app.agents.host.as_ref().unwrap().manager.workspace_memory_status().enabled,
            "disable reaches the live host without restart"
        );
        assert!(
            app.backend
                .status_message
                .as_deref()
                .is_some_and(|message| message.contains("Applied live")),
            "status must not claim a restart is required"
        );

        app.agents_memory_command("enable");
        assert!(
            app.agents.host.as_ref().unwrap().manager.workspace_memory_status().enabled,
            "enable reaches the live host without restart"
        );
    }

    #[test]
    fn workspace_memory_disable_delete_queues_one_time_confirmation_before_config_change() {
        let temp = tempfile::tempdir().unwrap();
        let mut app = app_with_workspace_memory(&temp, true);

        app.queue_workspace_memory_disable_delete(temp.path().join(".ee.toml"));

        assert_eq!(app.agents.approvals.len(), 1);
        let prompt = app.agents.approvals.front().unwrap();
        assert!(prompt.detail.contains("operation: disable --delete"));
        assert_eq!(
            prompt.options,
            vec![
                (String::from("Allow once"), super::super::agent_bridge::ApprovalChoice::AllowOnce),
                (String::from("Deny"), super::super::agent_bridge::ApprovalChoice::DenyOnce),
            ]
        );
        let contents = std::fs::read_to_string(temp.path().join(".ee.toml")).unwrap();
        assert!(contents.contains("enabled = true\ncandidate_retention_days = 11"));
    }

    #[test]
    fn workspace_memory_slash_registry_and_rendering_include_metadata() {
        assert!(LOCAL_AGENT_SLASH_COMMANDS.contains(&"memory"));
        assert!(
            LOCAL_AGENT_SLASH_HELP
                .iter()
                .any(|(command, _)| { command.starts_with("/memory enable|disable") })
        );
        let fact = ee_mcp::WorkspaceFact {
            id: 1,
            namespace: String::from("default"),
            key: String::from("build.command"),
            value: String::from("cargo test --quiet"),
            kind: String::from("command"),
            authority: String::from("user_asserted"),
            freshness: String::from("current"),
            state: String::from("active"),
            provenance: ee_mcp::WorkspaceFactProvenance {
                source_kind: String::from("user"),
                source_id: String::from("approval"),
                revision: None,
                fingerprint: None,
                verified_at: Some(String::from("2026-09-01T00:00:00Z")),
            },
            selection_reason: Some(String::from("exact_key")),
            created_at: String::from("2026-09-01T00:00:00Z"),
            updated_at: String::from("2026-09-01T00:00:00Z"),
            expires_at: None,
            content_hash: String::from("hash"),
            schema_version: 1,
        };
        let rendered = App::render_workspace_fact(&fact);
        for metadata in [
            "authority: user_asserted",
            "freshness: current",
            "state: active",
            "source: user:approval",
            "verified: 2026-09-01T00:00:00Z",
            "selection: exact_key",
        ] {
            assert!(rendered.contains(metadata), "missing {metadata}: {rendered}");
        }
    }
}

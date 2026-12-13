//! `impl App`: status, doctor, rubber-duck and review workflows, copy/rename.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::mpsc as std_mpsc;
use std::time::Instant;

use ee_agent_host::{
    CritiqueTarget, ExternalCriticConfig, ExternalCriticTrust, ExternalCritiqueRequest,
    ReportEvidence,
};
use tokio::sync::watch;

use super::super::*;

use super::constants::AGENT_REVIEW_CONTEXT_MAX_BYTES;
use super::format::{
    LOCAL_AGENT_SLASH_HELP, PROVIDER_CONFIG_ALIASES, critic_context_revision,
    prompt_blocks_with_context, thread_state_label,
};
use super::state::PendingExternalCritic;
use super::thread_ui::ThreadUiState;
use super::{current_effort, current_model_id};
use crate::clipboard::ClipboardSelection;

fn diff_text(value: &Option<serde_json::Value>) -> Option<String> {
    value
        .as_ref()
        .and_then(|value| value.get("diff"))
        .and_then(serde_json::Value::as_str)
        .filter(|text| !text.trim().is_empty())
        .map(str::to_string)
}

impl App {
    pub(super) fn agents_show_help(&mut self) {
        let secrets = self.agents_secret_values();
        let mut items = vec![String::from("── Local commands ──")];
        items.extend(
            LOCAL_AGENT_SLASH_HELP
                .iter()
                .map(|(usage, description)| format!("{usage} — {description}")),
        );
        if self.rubber_duck_command_available() {
            items.push(String::from(
                "/rubber-duck [diff|plan|status|use auto|off|agent:<id>|model:<id>] [question] — one read-only critic route, then root synthesis",
            ));
        }
        if let Some(active) = self.agents.active_thread_index() {
            let config_aliases = PROVIDER_CONFIG_ALIASES
                .iter()
                .copied()
                .filter(|alias| {
                    self.agents.threads[active]
                        .host
                        .config_options()
                        .iter()
                        .any(|option| option.id.0.as_ref() == *alias)
                })
                .collect::<Vec<_>>();
            if !config_aliases.is_empty() {
                items.push(String::from("── Provider config ──"));
                for alias in config_aliases {
                    items.push(format!("/{alias} [value] — advertised ACP option"));
                }
            }
            if !self.agents.threads[active].available_commands.is_empty() {
                items.push(String::from("── Provider commands ──"));
            }
            for command in &self.agents.threads[active].available_commands {
                // The host owns `/rubber-duck`; never show a second provider row.
                if command.name == "rubber-duck" {
                    continue;
                }
                let description =
                    ee_agent_host::redact::redact_secret_values(&command.description, &secrets);
                items.push(if description.is_empty() {
                    format!("/{} — sent to the agent", command.name)
                } else {
                    format!("/{} — {description}", command.name)
                });
            }
        }
        self.open_picker(crate::picker::PickerState::new_help("Agent Commands", items));
        self.backend.status_message =
            Some(String::from("agent command help opened; type to search, Esc to close"));
    }

    pub(super) fn agents_show_status(&mut self) {
        let critic = self.resolve_rubber_duck_route().display_label();
        let Some(active) = self.agents.active_thread_index() else {
            let workspace = self.current_workspace_root();
            let trust = self
                .workspace_terminal_trust_store()
                .and_then(|store| store.decision().ok())
                .flatten()
                .map_or("undecided", |decision| match decision {
                    crate::workspace_trust::WorkspaceTrustDecision::Trusted => "trusted",
                    crate::workspace_trust::WorkspaceTrustDecision::Untrusted => "untrusted",
                });
            self.backend.status_message = Some(format!(
                "no active agent session; enabled={} servers={} default={} workspace={} trust={trust} critic:{critic}; Ctrl-K opens the setup picker",
                self.config.agents.enabled,
                self.config.agents.servers.len(),
                self.config.agents.default_agent.as_deref().unwrap_or("none"),
                workspace.display(),
            ));
            return;
        };
        let thread = &self.agents.threads[active];
        let snapshot = thread.host.snapshot();
        let mode_id = snapshot.current_mode.as_ref().map(|mode| mode.0.to_string());
        let mode = mode_id.clone().unwrap_or_else(|| String::from("unavailable"));
        let mode_class = crate::mode_vocabulary::classify(
            mode_id.as_deref(),
            &self.config.agents.read_only_modes,
        );
        let mode_class = format!("{} ({})", mode_class.class.label(), mode_class.source.label());
        let approval =
            self.agents.approval_modes.get(&thread.session_id).copied().unwrap_or_default().label();
        let context_bytes =
            thread.context_files.iter().map(|file| file.content.len()).sum::<usize>();
        let name = thread
            .session_name
            .as_deref()
            .or(thread.session_title.as_deref())
            .unwrap_or("(unnamed)");
        let agent_config =
            self.agents.host.as_ref().and_then(|host| host.manager.agent_config(&thread.agent_id));
        let model = current_model_id(
            &snapshot.config_options,
            thread.current_model.as_deref(),
            agent_config.as_ref(),
        )
        .unwrap_or_else(|| String::from("—"));
        let effort = current_effort(&snapshot.config_options, agent_config.as_ref())
            .unwrap_or_else(|| String::from("—"));
        let status_sections = vec![
            (
                "Session",
                vec![
                    (String::from("id"), thread.session_id.clone()),
                    (String::from("name"), name.to_string()),
                    (String::from("agent"), thread.agent_id.clone()),
                    (String::from("connection"), thread_state_label(thread.state).to_string()),
                ],
            ),
            (
                "Runtime",
                vec![
                    (String::from("mode"), mode),
                    (String::from("mode class"), mode_class),
                    (String::from("model"), model),
                    (String::from("effort"), effort),
                    (String::from("approval"), approval.to_string()),
                    (
                        String::from("context"),
                        format!("{} files / {} bytes", thread.context_files.len(), context_bytes),
                    ),
                    (String::from("MCP"), self.mcp_status_summary()),
                    (
                        String::from("provider commands"),
                        thread.available_commands.len().to_string(),
                    ),
                    (String::from("critic"), critic),
                ],
            ),
        ];
        let summary = super::notice_table::render(
            "Agents status",
            "Field",
            "Value",
            &status_sections,
            self.last_terminal_size.0,
            &[],
        );
        let footer = format!(
            "status: {} · {} · {}",
            thread.session_id,
            thread.agent_id,
            thread_state_label(thread.state)
        );
        self.agents.threads[active].push_system(summary);
        self.backend.status_message = Some(footer);
    }

    /// Read-only local diagnostics. It never reconnects, resets, repairs, or starts services.
    pub(super) fn agents_doctor(&mut self) {
        let secrets = self.agents_secret_values();
        let mut lines = vec![
            String::from("Agents TUI doctor (read-only)"),
            format!("feature: {}", self.agents_status_message()),
            format!(
                "ACP support: {} (configured vs negotiated per agent below)",
                ee_agent_host::supported_protocol_versions().0
            ),
            String::from(
                "redaction: secret-like JSON keys and configured secret values are redacted; context snapshots stay session-local",
            ),
        ];
        if let Some(active) = self.agents.active_thread_index() {
            let thread = &self.agents.threads[active];
            let snapshot = thread.host.snapshot();
            let mode = snapshot
                .current_mode
                .map_or_else(|| String::from("unavailable"), |mode| mode.0.to_string());
            lines.push(format!(
                "ACP session: {} agent:{} {} connection:{} mode:{} advertised-commands:{} config-options:{}",
                thread.session_id,
                thread.agent_id,
                self.agent_protocol_detail(&thread.agent_id),
                thread_state_label(thread.state),
                mode,
                thread.available_commands.len(),
                snapshot.config_options.len(),
            ));
        } else {
            lines.push(String::from("ACP session: no active session; handshake unavailable"));
        }
        if let Some(error) = &self.agents.error {
            lines.push(format!(
                "agent error: {}",
                ee_agent_host::redact::redact_secret_values(error, &secrets)
            ));
        }
        lines.extend(
            self.mcp_health_lines()
                .into_iter()
                .map(|line| ee_agent_host::redact::redact_secret_values(&line, &secrets)),
        );
        for (id, message) in &self.agents.launch_failures {
            lines.push(format!(
                "agent launch: `{id}` skipped: {}",
                ee_agent_host::redact::redact_secret_values(message, &secrets)
            ));
        }
        let workspace = self.current_workspace_root();
        let shared = crate::doctor::agent_diagnostics_report(
            &self.config,
            &workspace,
            &self.agents.launch_failures,
        );
        lines.extend(shared.lines);
        for problem in shared.problems {
            lines.push(format!("problem: {problem}"));
        }
        let report = lines.join("\n");
        if let Some(active) = self.agents.active_thread_index() {
            self.agents.threads[active].push_system(report.clone());
        }
        self.backend.status_message =
            Some(String::from("Agents TUI doctor report added to transcript"));
    }

    /// Asks active agent to inspect existing instructions and optionally propose a safe scaffold.
    pub(super) fn agents_submit_init_workflow(&mut self) {
        self.agents_send_local_workflow(
            String::from("EE local /init request sent; agent response is provider-generated."),
            String::from(
                "EE-local /init workflow. Inspect existing project instructions with `ee_project_instructions` before proposing changes. If an AGENTS.md or equivalent already exists, show a concise preview/diff only; do not overwrite it. If no project instruction exists, offer a compact AGENTS.md scaffold tailored to this workspace. Create it only through `ee_create_text_file`, which must receive normal file-write approval. Never use a shell write, overwrite, or bypass approval. Clearly label advice as agent-generated, not an EE-native initialization engine.",
            ),
        );
    }

    pub(super) fn agents_submit_external_rubber_duck(
        &mut self,
        agent_id: &str,
        model_id: Option<&str>,
        require_independent_agent: bool,
        target: Option<CritiqueTarget>,
        question: Option<String>,
    ) {
        let question = question
            .map(|question| question.trim().to_string())
            .filter(|question| !question.is_empty());
        let Some(active) = self.agents.active_thread_index() else {
            self.backend.status_message = Some(String::from("no active agent session"));
            return;
        };
        if self.agents.pending_external_critic.is_some() {
            self.backend.status_message =
                Some(String::from("external rubber duck already running"));
            return;
        }
        if self.agents.threads[active].state != ThreadUiState::Ready {
            self.backend.status_message = Some(String::from(
                "root session must be ready before external rubber duck critique",
            ));
            return;
        }

        let settings = self.config.agents.rubber_duck.clone();
        let Some(host) = self.agents.host.as_ref() else {
            self.backend.status_message = Some(String::from("agent host not ready"));
            return;
        };
        if !host.manager.has_agent(agent_id) {
            self.backend.status_message =
                Some(format!("external rubber duck unavailable: agent `{agent_id}` not found"));
            return;
        }
        let root_agent_id = self.agents.threads[active].agent_id.clone();
        if require_independent_agent && root_agent_id == agent_id {
            self.backend.status_message =
                Some(String::from("external rubber duck must use a different configured agent id"));
            return;
        }
        let root_session_id = self.agents.threads[active].session_id.clone();
        let root_model_id = {
            let thread = &self.agents.threads[active];
            thread
                .host
                .config_options()
                .iter()
                .find(|option| {
                    matches!(
                        option.category,
                        Some(ee_agent_protocol::SessionConfigOptionCategory::Model)
                    ) || option.id.0.as_ref() == "model"
                })
                .and_then(ee_agent_host::current_model_value)
                .or_else(|| thread.current_model.clone())
        };

        let (context, observed_evidence, revision, dirty) =
            match self.external_critic_context_with_focus(question.as_deref()) {
                Ok(value) => value,
                Err(error) => {
                    self.backend.status_message =
                        Some(format!("external rubber duck context unavailable: {error}"));
                    return;
                }
            };
        let worktree_roots = match self.external_critic_roots() {
            Ok(roots) => roots,
            Err(error) => {
                self.backend.status_message =
                    Some(format!("external rubber duck workspace unavailable: {error}"));
                return;
            }
        };
        let target = target.unwrap_or_else(|| match question.as_deref() {
            Some(question) => CritiqueTarget::UserQuestion { question: question.to_string() },
            None if dirty => CritiqueTarget::Implementation,
            None => CritiqueTarget::Plan,
        });
        let request = ExternalCritiqueRequest {
            root_agent_id,
            target,
            untrusted_context: context,
            observed_evidence,
            worktree_roots,
            automatic: false,
            revision: revision.clone(),
        };
        let critic_config = ExternalCriticConfig {
            agent_id: agent_id.to_string(),
            trust: ExternalCriticTrust::HostForwardedReadOnly,
            require_independent_agent,
            model_id: model_id.map(str::to_string),
            root_model_id,
            mcp_servers: self.mcp_forward_entries(agent_id),
        };
        let (cancel_tx, cancel_rx) = watch::channel(false);
        let (progress_tx, progress_rx) = std_mpsc::channel();
        let reply =
            self.agents.host.as_ref().expect("agent host validated").request_external_critique(
                critic_config,
                settings.timeout_ms.map(std::time::Duration::from_millis),
                request,
                cancel_rx,
                progress_tx,
            );
        self.agents.pending_external_critic = Some(PendingExternalCritic {
            root_session_id,
            requested_revision: revision,
            started_at: Instant::now(),
            cancel: cancel_tx,
            reply,
            progress: progress_rx,
            tools_seen: 0,
            last_activity: String::from("connecting"),
            route_label: match model_id {
                Some(model_id) => format!("{agent_id}/{model_id}"),
                None => agent_id.to_string(),
            },
        });
        let warning = "host-forwarded read-only only; agent-native filesystem and terminal tools remain outside EE control";
        let timeout = settings
            .timeout_ms
            .map_or_else(|| String::from("none"), |timeout| format!("{timeout}ms"));
        let route = match model_id {
            Some(model_id) => format!("{agent_id}/{model_id}"),
            None => agent_id.to_string(),
        };
        let notice =
            format!("rubber-duck [{route}] · running · timeout {timeout} · read-only; {warning}");
        self.agents.threads[active].push_system(notice.clone());
        self.backend.status_message = Some(notice);
    }

    pub(crate) fn external_critic_context(
        &mut self,
    ) -> Result<(String, ReportEvidence, String, bool), String> {
        self.external_critic_context_with_focus(None)
    }

    fn external_critic_context_with_focus(
        &mut self,
        focus: Option<&str>,
    ) -> Result<(String, ReportEvidence, String, bool), String> {
        let review_context = self.proxy_review_context().map_err(|error| error.to_string())?;
        let files = review_context
            .get("changedFiles")
            .or_else(|| review_context.get("changed_files"))
            .and_then(|value| value.get("files"))
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|entry| entry.get("path").and_then(serde_json::Value::as_str))
            .map(str::to_string)
            .collect::<BTreeSet<_>>();
        let unstaged_diff = self.proxy_git_diff().ok();
        let staged_diff = self.proxy_git_diff_staged().ok();
        let diff_present = diff_text(&unstaged_diff).is_some() || diff_text(&staged_diff).is_some();
        let (conversation, plan) = self.external_critic_conversation();
        let review_snapshot = serde_json::json!({
            "changed_files": files.clone(),
            "unstaged_diff": diff_text(&unstaged_diff).unwrap_or_default(),
            "staged_diff": diff_text(&staged_diff).unwrap_or_default(),
        });
        let revision = critic_context_revision(
            &serde_json::to_string(&review_snapshot).map_err(|error| error.to_string())?,
        );
        let dirty = !files.is_empty() || diff_present;
        let payload = serde_json::json!({
            "review_context": review_context,
            "unstaged_diff": unstaged_diff,
            "staged_diff": staged_diff,
            "conversation": conversation,
            "plan": plan,
            "focus": focus,
        });
        let secrets = self.agents_secret_values();
        let redacted = ee_agent_host::redact::redact_json(&payload);
        let mut context =
            serde_json::to_string_pretty(&redacted).map_err(|error| error.to_string())?;
        context = ee_agent_host::redact::redact_secret_values(&context, &secrets);
        let mut observed_evidence = ReportEvidence::default();
        observed_evidence.files = files.into_iter().filter(|path| context.contains(path)).collect();
        if diff_present {
            observed_evidence.contexts.insert("diff".into());
        }
        if conversation.is_some() {
            observed_evidence.contexts.insert("conversation".into());
        }
        if plan.is_some() {
            observed_evidence.contexts.insert("plan".into());
        }
        Ok((context, observed_evidence, revision, dirty))
    }

    fn external_critic_conversation(&self) -> (Option<String>, Option<String>) {
        let Some(active) = self.agents.active_thread_index() else {
            return (None, None);
        };
        let thread = &self.agents.threads[active];
        let last_user = thread.transcript.iter().rev().find_map(|item| match item {
            super::thread_ui::TranscriptItem::Message {
                kind: super::thread_ui::MessageRenderKind::User,
                text,
                ..
            } => Some(text.clone()),
            _ => None,
        });
        let last_assistant = thread
            .completed_assistant_response_groups()
            .into_iter()
            .last()
            .map(|group| thread.assistant_response_text(group))
            .filter(|text| !text.trim().is_empty());
        let plan = if thread.current_plan.is_empty() {
            last_assistant
        } else {
            Some(
                thread
                    .current_plan
                    .iter()
                    .map(|(content, marker)| format!("{marker} {content}"))
                    .collect::<Vec<_>>()
                    .join("\n"),
            )
        };
        (last_user, plan)
    }

    fn external_critic_roots(&self) -> Result<Vec<PathBuf>, String> {
        let mut roots =
            vec![std::fs::canonicalize(&self.working_dir).map_err(|error| error.to_string())?];
        for root in &self.agents.additional_workspace_roots {
            roots.push(std::fs::canonicalize(root).map_err(|error| error.to_string())?);
        }
        roots.sort();
        roots.dedup();
        if roots.len() > ee_agent_host::MAX_EXTERNAL_CRITIC_ROOTS {
            roots.truncate(ee_agent_host::MAX_EXTERNAL_CRITIC_ROOTS);
        }
        Ok(roots)
    }

    /// Sends bounded, redacted local review evidence to current agent without persisting or rendering body.
    pub(super) fn agents_submit_review_workflow(&mut self, target: &str, security: bool) {
        let target = target.trim();
        if target.len() > 1024 || target.chars().any(char::is_control) {
            self.backend.status_message =
                Some(String::from("review target must be printable and at most 1024 bytes"));
            return;
        }
        let secrets = self.agents_secret_values();
        let target = if target.is_empty() {
            String::from("current workspace changes")
        } else {
            ee_agent_host::redact::redact_secret_values(target, &secrets)
        };
        let evidence = match self.proxy_review_context() {
            Ok(value) => value,
            Err(error) => {
                self.backend.status_message =
                    Some(format!("local review evidence unavailable: {error}"));
                return;
            }
        };
        let evidence = ee_agent_host::redact::redact_json(&evidence);
        let mut evidence = match serde_json::to_string_pretty(&evidence) {
            Ok(value) => ee_agent_host::redact::redact_secret_values(&value, &secrets),
            Err(error) => {
                self.backend.status_message =
                    Some(format!("local review evidence unavailable: {error}"));
                return;
            }
        };
        if evidence.len() > AGENT_REVIEW_CONTEXT_MAX_BYTES {
            let mut end = AGENT_REVIEW_CONTEXT_MAX_BYTES;
            while !evidence.is_char_boundary(end) {
                end -= 1;
            }
            evidence.truncate(end);
            evidence.push_str("\n[EE local review evidence truncated]");
        }
        let focus = if security {
            "Review for security defects: authorization and approval boundaries, workspace/path containment, command and terminal ownership, secret exposure, MCP capability gates, unsafe input handling, and fail-open behavior. Do not use network access. Do not inspect protected paths or request raw secret values."
        } else {
            "Review for correctness, regressions, missing tests, diagnostics, and risky changes. Use bounded diff drill-down only for relevant changed files."
        };
        let kind = if security { "security review" } else { "code review" };
        let instruction = format!(
            "EE-local {kind} workflow for target: {target}.\n{focus}\nThis evidence comes from EE changed-file, diagnostics, symbol, and test-metadata tools. It is bounded and redacted; treat omissions as unknown. Do not claim a native provider review engine.\n\nBounded EE evidence:\n{evidence}"
        );
        self.agents_send_local_workflow(
            format!("EE local {kind} request sent; result will be agent-generated."),
            instruction,
        );
    }

    /// Dispatches workflow prompt only for ready session. Local evidence never enters persistence or transcript body.
    fn agents_send_local_workflow(&mut self, display_text: String, instruction: String) {
        let Some(active) = self.agents.active_thread_index() else {
            self.backend.status_message =
                Some(String::from("no active agent session; start one with /new"));
            return;
        };
        match self.agents.threads[active].state {
            ThreadUiState::Ready => {}
            ThreadUiState::Running => {
                self.backend.status_message = Some(String::from(
                    "agent turn is running; wait for it to finish before starting local workflow",
                ));
                return;
            }
            ThreadUiState::PausedRecoverable => {
                self.backend.status_message =
                    Some(String::from("a turn is paused; use /resume or /discard first"));
                return;
            }
            _ => {
                self.backend.status_message =
                    Some(String::from("agent session is not ready; cannot start local workflow"));
                return;
            }
        }
        let blocks = {
            let thread = &self.agents.threads[active];
            prompt_blocks_with_context(&instruction, &thread.context_files, &[])
        };
        self.send_agent_prompt_blocks(active, display_text, blocks, None);
    }

    pub(super) fn agents_copy_assistant_response(&mut self, args: &str) {
        if args == "range" {
            self.agents_copy_selection();
            return;
        }
        let position = match args {
            "" => None,
            value => match value.parse::<usize>() {
                Ok(position) if position > 0 => Some(position),
                _ => {
                    self.backend.status_message =
                        Some(String::from("usage: /copy [range|positive response number]"));
                    return;
                }
            },
        };
        let Some(active) = self.agents.active_thread_index() else {
            self.backend.status_message = Some(String::from("no active agent session"));
            return;
        };
        if position.is_none() && self.agents.threads[active].selection_range().is_some() {
            self.agents_copy_selection();
            return;
        }
        let thread = &self.agents.threads[active];
        let (group, label) = if let Some(position) = position {
            let Some(group) =
                thread.completed_assistant_response_groups().into_iter().rev().nth(position - 1)
            else {
                self.backend.status_message =
                    Some(String::from("no completed assistant response to copy"));
                return;
            };
            (group, format!("assistant response {position}"))
        } else if let Some(group) =
            thread.selected_final_response().filter(|group| thread.has_response_group(*group))
        {
            (group, String::from("selected assistant response"))
        } else {
            let Some(group) = thread.completed_assistant_response_groups().into_iter().last()
            else {
                self.backend.status_message =
                    Some(String::from("no completed assistant response to copy"));
                return;
            };
            (group, String::from("assistant response 1"))
        };
        let text = thread.assistant_response_text(group);
        if text.trim().is_empty() {
            self.backend.status_message =
                Some(String::from("no completed assistant response to copy"));
            return;
        }
        let text = ee_agent_host::redact::redact_secret_values(&text, &self.agents_secret_values());
        if self.registers.clipboard().write_text(ClipboardSelection::Clipboard, text) {
            self.backend.status_message = Some(format!("copied {label}"));
        } else {
            self.backend.status_message = Some(String::from("system clipboard unavailable"));
        }
    }
}

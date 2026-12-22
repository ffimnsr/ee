//! Display formatting, slash-command parsing, and local command tables.

use std::time::Duration;

use ee_agent_host::events::{AgentConnectionState, TurnMetrics};
use ee_agent_protocol::{
    AvailableCommand, ContentBlock, PlanEntryPriority, PlanEntryStatus, SessionConfigKind,
    SessionConfigOption, SessionConfigOptionValue, SessionConfigSelectOptions,
    SessionConfigValueId, TextContent, ToolCallStatus,
};

use super::thread_ui::{
    AgentContextFile, AgentThreadUi, MessageRenderKind, ResponseGroupId, ThreadUiState,
    TranscriptItem,
};

// ── Rendering helpers ────────────────────────────────────────────────────────

/// Extracts display text from a content block (non-text blocks get markers).
pub(super) fn content_block_text(block: &ContentBlock) -> String {
    match block {
        ContentBlock::Text(text) => text.text.clone(),
        ContentBlock::Image(_) => String::from("[image]"),
        ContentBlock::Audio(_) => String::from("[audio]"),
        ContentBlock::ResourceLink(link) => format!("[resource: {}]", link.uri),
        ContentBlock::Resource(resource) => {
            let uri = match &resource.resource {
                ee_agent_protocol::EmbeddedResourceResource::TextResourceContents(contents) => {
                    contents.uri.clone()
                }
                ee_agent_protocol::EmbeddedResourceResource::BlobResourceContents(contents) => {
                    contents.uri.clone()
                }
                // Non-exhaustive upstream.
                _ => String::from("(unknown)"),
            };
            format!("[resource: {uri}]")
        }
        // Non-exhaustive upstream; unknown blocks render as a marker.
        _ => String::from("[content]"),
    }
}

pub(super) fn tool_call_status_label(status: ToolCallStatus) -> String {
    match status {
        ToolCallStatus::Pending => String::from("pending"),
        ToolCallStatus::InProgress => String::from("in_progress"),
        ToolCallStatus::Completed => String::from("completed"),
        ToolCallStatus::Failed => String::from("failed"),
        // Non-exhaustive upstream.
        _ => String::from("?"),
    }
}

/// Friendly label for an agent-to-client (fs/terminal/editor proxy) request
/// method, so chat system lines read like the action the agent took ("Read
/// file") instead of the wire method ("fs/read_text_file"). `target` is the
/// bounded request target (file path, search glob); unknown methods fall back
/// to their raw wire name.
#[must_use]
pub(super) fn client_request_label(method: &str, target: Option<&str>) -> String {
    let label = match method {
        "fs/read_text_file" => String::from("Read file"),
        "fs/write_text_file" => String::from("Write file"),
        "terminal/create" => String::from("Create terminal"),
        "terminal/output" => String::from("Read terminal output"),
        "terminal/wait_for_exit" => String::from("Wait for terminal exit"),
        "terminal/kill" => String::from("Kill terminal"),
        "terminal/release" => String::from("Release terminal"),
        "elicitation/create" => String::from("Request information"),
        "_ee/fetch_url" => String::from("Fetch URL"),
        "_ee/web_search" => String::from("Web search"),
        "_ee/browser_run" => String::from("Run browser"),
        "_ee/list_directory_all" => String::from("List all directories"),
        "_ee/search_files" => String::from("Search files"),
        "_ee/search_files_all" => String::from("Search all files"),
        "_ee/search_text_regex" => String::from("Search text (regex)"),
        "_ee/open_buffers" => String::from("List open buffers"),
        "_ee/workspace_roots" => String::from("List workspace roots"),
        "_ee/document_symbols" => String::from("List document symbols"),
        "_ee/preview_rename_symbol" => String::from("Preview symbol rename"),
        _ => {
            if let Some(rest) = method.strip_prefix("_ee/") {
                let mut words = rest.replace('_', " ");
                if let Some(first) = words.chars().next() {
                    words.replace_range(0..first.len_utf8(), &first.to_uppercase().to_string());
                }
                words
            } else {
                method.to_string()
            }
        }
    };
    match target {
        Some(target) if !target.trim().is_empty() => format!("{label} {target}"),
        _ => label,
    }
}

pub(super) fn plan_entry_marker(status: PlanEntryStatus) -> char {
    match status {
        PlanEntryStatus::Pending => '-',
        PlanEntryStatus::InProgress => '>',
        PlanEntryStatus::Completed => 'x',
        // Non-exhaustive upstream.
        _ => '!',
    }
}

pub(super) fn plan_entry_priority_label(priority: PlanEntryPriority) -> &'static str {
    match priority {
        PlanEntryPriority::High => "high",
        PlanEntryPriority::Medium => "medium",
        PlanEntryPriority::Low => "low",
        _ => "?",
    }
}

pub(super) fn thread_display_name(
    index: usize,
    session_name: Option<&str>,
    session_title: Option<&str>,
) -> String {
    let label = session_name
        .or(session_title)
        .filter(|title| !title.trim().is_empty())
        .unwrap_or(super::constants::AGENT_DISPLAY_NAME);
    format!("{}.{}", index + 1, label)
}

/// Formats a duration compactly: `1.2s`, `45s`, or `3m 12s`.
pub(crate) fn format_duration(duration: Duration) -> String {
    let total = duration.as_secs_f64();
    if total < 60.0 {
        return format!("{total:.1}s");
    }
    let minutes = total as u64 / 60;
    let seconds = total as u64 % 60;
    format!("{minutes}m {seconds}s")
}

/// Formats a token count compactly for the status bar (`0`, `512`, `10k`,
/// `200k`, `1M`, `1.5M`).
pub(crate) fn format_compact_tokens(tokens: u64) -> String {
    if tokens >= 1_000_000 {
        let millions = tokens / 1_000_000;
        let tenths = (tokens % 1_000_000) / 100_000;
        if tenths == 0 { format!("{millions}M") } else { format!("{millions}.{tenths}M") }
    } else if tokens >= 1_000 {
        format!("{}k", tokens / 1_000)
    } else {
        tokens.to_string()
    }
}

/// Formats ACP context usage for the agent status bar (`0/200k tokens`,
/// `10k/100k tokens`, `12k/1M tokens · cost: 0.0125 USD`).
pub(crate) fn format_usage_info(
    used: u64,
    size: u64,
    cost: Option<&ee_agent_protocol::Cost>,
) -> String {
    let mut text = if size > 0 {
        format!("{}/{} tokens", format_compact_tokens(used), format_compact_tokens(size))
    } else {
        format!("{} tokens", format_compact_tokens(used))
    };
    if let Some(cost) = cost {
        text.push_str(&format!(" · cost: {:.4} {}", cost.amount, cost.currency));
    }
    text
}

/// Fallback usage label derived from `PromptResponse.usage` for external ACP
/// agents that report turn tokens without emitting `usage_update`.
pub(super) fn format_turn_usage_fallback(metrics: &TurnMetrics) -> Option<String> {
    let usage = metrics.tokens.as_ref()?;
    let tokens = if usage.input_tokens > 0 { usage.input_tokens } else { usage.total_tokens };
    (tokens > 0).then(|| format!("{} tokens", format_compact_tokens(tokens)))
}

/// Formats a token count with thousands separators (`8,431`).
pub(crate) fn format_tokens(tokens: u64) -> String {
    let digits = tokens.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, ch) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// Renders one completed turn's metrics: `12.4s` or
/// `12.4s · 8,431 tokens (6,120 in / 2,311 out)`; unknown token usage is
/// never shown as zero.
pub(crate) fn turn_metrics_label(metrics: &TurnMetrics) -> String {
    let mut label = format_duration(metrics.elapsed);
    if let Some(usage) = &metrics.tokens {
        label.push_str(&format!(
            " · {} tokens ({} in / {} out)",
            format_tokens(usage.total_tokens),
            format_tokens(usage.input_tokens),
            format_tokens(usage.output_tokens),
        ));
    }
    label
}

pub(super) fn is_mode_config_option(option: &SessionConfigOption) -> bool {
    matches!(option.category, Some(ee_agent_protocol::SessionConfigOptionCategory::Mode))
}

pub(super) fn select_option_values(
    options: &SessionConfigSelectOptions,
) -> Vec<SessionConfigValueId> {
    match options {
        SessionConfigSelectOptions::Ungrouped(options) => {
            options.iter().map(|option| option.value.clone()).collect()
        }
        SessionConfigSelectOptions::Grouped(groups) => groups
            .iter()
            .flat_map(|group| group.options.iter().map(|option| option.value.clone()))
            .collect(),
        _ => Vec::new(),
    }
}

pub(super) fn config_option_summary(option: &SessionConfigOption) -> String {
    match &option.kind {
        SessionConfigKind::Select(select) => format!("{}={}", option.id.0, select.current_value.0),
        SessionConfigKind::Boolean(current) => {
            format!("{}={}", option.id.0, if current.current_value { "on" } else { "off" })
        }
        _ => format!("{}=?", option.id.0),
    }
}

pub(super) fn parse_config_option_value(
    option: &SessionConfigOption,
    raw_value: &str,
) -> Result<SessionConfigOptionValue, String> {
    match &option.kind {
        SessionConfigKind::Select(select) => {
            let value = SessionConfigValueId::new(raw_value);
            let exists = match &select.options {
                SessionConfigSelectOptions::Ungrouped(options) => {
                    options.iter().any(|option| option.value == value)
                }
                SessionConfigSelectOptions::Grouped(groups) => groups
                    .iter()
                    .flat_map(|group| group.options.iter())
                    .any(|option| option.value == value),
                _ => false,
            };
            if exists {
                Ok(SessionConfigOptionValue::value_id(value))
            } else {
                Err(format!("invalid value for {}: {raw_value}", option.id.0))
            }
        }
        SessionConfigKind::Boolean(_) => parse_bool(raw_value)
            .map(SessionConfigOptionValue::boolean)
            .ok_or_else(|| format!("invalid boolean for {}: {raw_value}", option.id.0)),
        _ => Err(format!("unsupported config option kind: {}", option.id.0)),
    }
}

pub(super) fn parse_bool(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

pub(super) fn split_slash_command(draft: &str) -> (Option<String>, String) {
    let trimmed = draft.trim_start();
    if !trimmed.starts_with('/') {
        return (None, String::new());
    }
    let without_slash = &trimmed[1..];
    let mut parts = without_slash.splitn(2, char::is_whitespace);
    let name = parts.next().filter(|part| !part.is_empty()).map(str::to_string);
    let rest = parts.next().unwrap_or_default().to_string();
    (name, rest)
}

pub(super) fn queue_command_is_management(args: &str) -> bool {
    matches!(
        args.split_whitespace().next(),
        None | Some("list" | "edit" | "move" | "remove" | "clear")
    )
}

pub(super) fn prompt_blocks_with_context(
    prompt_text: &str,
    context_files: &[AgentContextFile],
    next_prompt_context_files: &[AgentContextFile],
) -> Vec<ContentBlock> {
    let mut blocks = vec![ContentBlock::Text(TextContent::new(prompt_text))];
    let mut seen = std::collections::BTreeSet::new();
    for (scope, files) in [
        ("User-selected context file", context_files),
        ("One-turn user mention", next_prompt_context_files),
    ] {
        for file in files {
            if !seen.insert(file.path.clone()) {
                continue;
            }
            blocks.push(ContentBlock::Text(TextContent::new(format!(
                "{scope}: `{}`\n--- file snapshot ---\n{}\n--- end file snapshot ---",
                file.relative_path, file.content
            ))));
        }
    }
    blocks
}

pub(super) fn agent_mode_ids(thread: &AgentThreadUi) -> Vec<String> {
    let config_options = thread.host.config_options();
    if let Some(mode_option) = config_options.iter().find(|option| is_mode_config_option(option))
        && let SessionConfigKind::Select(select) = &mode_option.kind
    {
        return select_option_values(&select.options)
            .into_iter()
            .map(|value| value.0.to_string())
            .collect();
    }
    thread
        .host
        .advertised_modes()
        .map(|modes| modes.available_modes.into_iter().map(|mode| mode.id.0.to_string()).collect())
        .unwrap_or_default()
}

pub(super) const LOCAL_AGENT_SLASH_COMMANDS: &[&str] = ee_agent_protocol::TUI_LOCAL_COMMAND_NAMES;

/// Compatibility aliases still accepted by the parser but hidden from help and
/// tab completion; their canonical forms are `/new`, `/transcript`, and
/// `/trust`.
const HIDDEN_LOCAL_SLASH_ALIASES: &[&str] =
    &["new_thread", "export", "details", "approval", "permissions"];

/// Provider-owned configuration aliases accepted only when the active session
/// explicitly advertises an ACP option with the matching id.
pub(super) const PROVIDER_CONFIG_ALIASES: &[&str] = &["model", "effort", "fast", "personality"];

/// Provider-owned workflow commands. EE does not emulate these; an unadvertised
/// command stops locally with guidance instead of becoming an ordinary prompt.
pub(super) const PROVIDER_OWNED_SLASH_COMMANDS: &[&str] = &[
    "compact",
    "subtask",
    "background",
    "side",
    "btw",
    "skills",
    "plugins",
    "hooks",
    "usage",
    "billing",
    "cloud",
    "remote-control",
    "web-search",
    "app",
    "branch",
    "turn-diff",
];

pub(super) const LOCAL_AGENT_SLASH_HELP: &[(&str, &str)] = &[
    ("/help", "show local commands and provider commands"),
    ("/status", "show local session state"),
    ("/doctor", "read-only Agents TUI health report"),
    ("/init", "ask agent to preview safe AGENTS.md scaffold"),
    ("/review [target]", "send bounded EE evidence for agent-generated review"),
    ("/security-review [target]", "send bounded EE evidence for security review"),
    ("/diff", "open bounded workspace diff"),
    ("/changes", "show files changed by the latest settled turn"),
    (
        "/copy [range|N]",
        "copy the mouse selection, selected/latest, or Nth completed assistant response",
    ),
    ("/rename <name>", "set persisted local session name"),
    ("/new", "start a fresh provider session"),
    ("/clear", "clear visible local scrollback; provider context stays"),
    (
        "/archive",
        "browse sessions; /archive save archives current; restore|export|delete <N> by number",
    ),
    ("/delete", "confirm local transcript deletion; provider session stays"),
    (
        "/fork [agent_id] [N]",
        "create non-active seeded session; N limits seed to the Nth-last response",
    ),
    ("/sessions", "switch session"),
    ("/stop [terminal-id|all]", "cancel turn or stop owned direct-child terminal"),
    ("/model [model-id]", "pick or switch the session model between turns"),
    ("/agent [agent-id]", "pick a configured agent server or start a new session with one"),
    ("/steer <message>", "inject a message into the running turn"),
    ("/resume | /discard", "resolve paused turn"),
    ("/reconnect", "reconnect persisted session"),
    ("/login [method-id]", "authenticate through an advertised ACP auth method"),
    ("/logout", "clear the agent's current ACP authentication"),
    ("/next | /prev", "cycle active sessions"),
    ("/layout", "right|bottom|full"),
    ("/thoughts", "on|off|toggle"),
    ("/reload", "reload config layers, agent launch settings, and MCP servers live"),
    ("/config", "show or change advertised options"),
    (
        "/mcp",
        "tools|prompts|resources|reload|inspect <server>|trust <server> [pinned|unrestricted]|diff <server>|prompt <server>/<name> [key=value ...]|close",
    ),
    (
        "/memory enable|disable [--user] [--delete]|status|list|search <query>|show <key>|forget <key>|retract <key>|clear|export [--with-values]|import <path>|notes [show|delete]|curated [delete]|experience [delete]",
        "persist local canonical-workspace memory policy; deletion and mutations confirm once",
    ),
    (
        "/trust",
        "workspace [status|grant|revoke]|terminal [status|grant|grant --unrestricted|revoke]|rules [...]|approval [default|autopilot|bypass] — one trust surface",
    ),
    ("/context", "list|status|add|remove|clear session snapshots"),
    ("/mention <path>", "attach redacted file snapshot to next prompt only"),
    ("/add-dir <path>", "trust an extra root and reload the active capable session with it"),
    ("/ps, /tasks, /terminals", "list owned background terminals"),
    (
        "/terminal <id>|attach <id> [edit]|edit <id>|list|detach",
        "live PTY screen attach; read-only by default, editable with edit/Ctrl+]",
    ),
    (
        "/mode",
        "select agent-advertised mode; ask and plan share the read-only tool policy (plan only adds planning), write allows writes/execute/delegates, unclassified custom ids fail closed for trusted writes",
    ),
    ("/queue <message>", "queue after current turn; /queue or F8 opens the prompt-queue picker"),
    ("/transcript", "raw|grouped|toggle|details on|off|toggle|open|export local transcript"),
    ("/draft", "restore|clear long prompt draft; Ctrl-S/F5 stash, Ctrl-Shift-E/F3 edit"),
    ("/keys", "show Agents TUI keyboard shortcuts"),
    ("/quit, /q", "close Agents pane"),
    ("/quit_full, /qf", "exit EE"),
];

pub(super) fn owned_terminal_summary_line(
    summary: &crate::app::agent_bridge::OwnedTerminalSummary,
    secrets: &[String],
) -> String {
    let command = sanitize_terminal_summary_text(&ee_agent_host::redact::redact_secret_values(
        &if summary.args.is_empty() {
            summary.command.clone()
        } else {
            format!("{} {}", summary.command, summary.args.join(" "))
        },
        secrets,
    ));
    let name = sanitize_terminal_summary_text(&ee_agent_host::redact::redact_secret_values(
        &terminal_name_label(summary.name.as_deref()),
        secrets,
    ));
    let state = if summary.running {
        String::from("running")
    } else {
        match &summary.exit_status {
            Some(status) => match (status.exit_code, status.signal.as_deref()) {
                (Some(code), _) => format!("exited (code {code})"),
                (_, Some(signal)) => format!("exited (signal {signal})"),
                _ => String::from("exited"),
            },
            None => String::from("exited"),
        }
    };
    let cwd = sanitize_terminal_summary_text(&ee_agent_host::redact::redact_secret_values(
        &summary
            .cwd
            .as_ref()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| String::from("(default)")),
        secrets,
    ));
    let elapsed = format_duration(Duration::from_millis(summary.elapsed_ms));
    let tail = sanitize_terminal_summary_text(&ee_agent_host::redact::redact_secret_values(
        &summary.output_tail,
        secrets,
    ));
    let truncation = if summary.output_truncated { " truncated" } else { "" };
    format!(
        "{} [{}] name:{} {state} · {}x{} · {} · cwd:{} · elapsed:{} · output:{} bytes{truncation}{}",
        summary.terminal_id,
        summary.kind.as_str(),
        name,
        summary.cols,
        summary.rows,
        command,
        cwd,
        elapsed,
        summary.output_total_bytes,
        if tail.trim().is_empty() { String::new() } else { format!("\n  tail: {tail}") },
    )
}

fn sanitize_terminal_summary_text(text: &str) -> String {
    text.chars().map(|ch| if ch.is_control() && ch != '\n' { ' ' } else { ch }).collect()
}

/// Bounded one-line terminal name with control characters neutralized.
pub(super) fn terminal_name_label(name: Option<&str>) -> String {
    name.map(|name| {
        name.trim().chars().map(|ch| if ch.is_control() { ' ' } else { ch }).collect::<String>()
    })
    .filter(|name| !name.is_empty())
    .unwrap_or_else(|| String::from("(unnamed)"))
}

pub(super) fn agent_connection_state_label(state: AgentConnectionState) -> &'static str {
    match state {
        AgentConnectionState::Starting => "starting",
        AgentConnectionState::Initializing => "initializing",
        AgentConnectionState::Ready { .. } => "connected",
        AgentConnectionState::Failed(_) => "failed",
        AgentConnectionState::Closed(_) => "closed",
    }
}

pub(super) fn thread_state_label(state: ThreadUiState) -> &'static str {
    match state {
        ThreadUiState::Starting => "starting",
        ThreadUiState::Ready => "ready",
        ThreadUiState::Queued => "queued",
        ThreadUiState::Running => "running",
        ThreadUiState::AwaitingPermission => "awaiting permission",
        ThreadUiState::AwaitingElicitation => "awaiting elicitation",
        ThreadUiState::Cancelling => "cancelling",
        ThreadUiState::PausedRecoverable => "paused",
        ThreadUiState::Closed => "closed",
        ThreadUiState::Failed => "failed",
    }
}

/// Response group a transcript item belongs to, if any. User messages and
/// lifecycle notices carry no group; assistant/thought messages, tool calls,
/// and turn notices do.
fn transcript_item_response_group(item: &TranscriptItem) -> Option<ResponseGroupId> {
    match item {
        TranscriptItem::Message { response_group, .. } => *response_group,
        TranscriptItem::ToolCall { response_group, .. } => Some(*response_group),
        TranscriptItem::System { response_group, .. } => *response_group,
        _ => None,
    }
}

pub(super) fn fork_seed(
    thread: &AgentThreadUi,
    secrets: &[String],
    cutoff_group: Option<ResponseGroupId>,
) -> Vec<ContentBlock> {
    const FORK_SEED_MAX_BYTES: usize = 48 * 1024;
    let mut transcript = String::from(
        "This is a locally seeded fork. Treat following redacted visible messages as prior context; it is not provider-side session cloning.\n\n",
    );
    // A cutoff group bounds the seed at that response's last transcript item
    // (inclusive), so forking from response N drops everything said after it.
    // An unknown group keeps the whole-transcript behavior.
    let cutoff_bound = cutoff_group
        .and_then(|group| {
            thread
                .transcript
                .iter()
                .rposition(|item| transcript_item_response_group(item) == Some(group))
        })
        .map_or(thread.transcript.len(), |index| index + 1);
    for item in thread.transcript.iter().take(cutoff_bound) {
        let TranscriptItem::Message { nick, text, kind, .. } = item else { continue };
        let role = match kind {
            MessageRenderKind::User => "User",
            MessageRenderKind::Assistant => "Assistant",
            MessageRenderKind::Thought => continue,
        };
        transcript.push_str(&format!("## {role} ({nick})\n{text}\n\n"));
    }
    let mut transcript = ee_agent_host::redact::redact_secret_values(&transcript, secrets);
    if transcript.len() > FORK_SEED_MAX_BYTES {
        let mut end = FORK_SEED_MAX_BYTES;
        while !transcript.is_char_boundary(end) {
            end -= 1;
        }
        transcript.truncate(end);
        transcript.push_str("\n\n[local fork seed truncated]\n");
    }
    vec![ContentBlock::Text(TextContent::new(transcript))]
}

/// Parses `/fork`/`/branch` arguments: an optional agent id followed by an
/// optional 1-based response position counted most-recent-first (the same
/// numbering `/copy [N]` uses). A lone numeric token is a position, so
/// `/fork 2` works without restating the parent's agent id.
pub(super) fn parse_fork_args(args: &str) -> Result<(String, Option<usize>), ()> {
    let mut tokens = args.split_whitespace();
    let (agent_id, position) = match (tokens.next(), tokens.next(), tokens.next()) {
        (None, None, _) => (String::new(), None),
        (Some(token), None, _) => match token.parse::<usize>() {
            Ok(position) if position > 0 => (String::new(), Some(position)),
            Ok(_) => return Err(()),
            Err(_) => (token.to_owned(), None),
        },
        (Some(agent_id), Some(position), None) => match position.parse::<usize>() {
            Ok(position) if position > 0 => (agent_id.to_owned(), Some(position)),
            _ => return Err(()),
        },
        _ => return Err(()),
    };
    Ok((agent_id, position))
}

pub(super) fn sanitize_session_name(raw: &str) -> Option<String> {
    const MAX_SESSION_NAME_CHARS: usize = 80;
    let mut name = raw
        .chars()
        .filter(|character| {
            !character.is_control()
                && !matches!(
                    character,
                    '\u{00AD}'
                        | '\u{034F}'
                        | '\u{061C}'
                        | '\u{115F}'..='\u{1160}'
                        | '\u{17B4}'..='\u{17B5}'
                        | '\u{180E}'
                        | '\u{200B}'..='\u{200F}'
                        | '\u{202A}'..='\u{202E}'
                        | '\u{2060}'..='\u{206F}'
                        | '\u{3164}'
                        | '\u{FE00}'..='\u{FE0F}'
                        | '\u{FEFF}'
                        | '\u{FFA0}'
                )
        })
        .collect::<String>();
    name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    (!name.is_empty()).then(|| name.chars().take(MAX_SESSION_NAME_CHARS).collect())
}

/// Lists local and agent-advertised slash commands without duplicate names.
pub(crate) fn agent_slash_command_names<'a>(
    commands: &'a [AvailableCommand],
    config_options: &'a [SessionConfigOption],
    external_rubber_duck: bool,
) -> Vec<&'a str> {
    let mut names = LOCAL_AGENT_SLASH_COMMANDS
        .iter()
        .copied()
        .filter(|name| !HIDDEN_LOCAL_SLASH_ALIASES.contains(name))
        .collect::<Vec<_>>();
    if external_rubber_duck {
        names.push("rubber-duck");
    }
    // Provider config aliases are not ACP commands. Add only the aliases the
    // active session can actually apply, so completion never offers a dead
    // `/effort` or `/personality`.
    for alias in PROVIDER_CONFIG_ALIASES {
        if config_options.iter().any(|option| option.id.0.as_ref() == *alias)
            && !names.contains(alias)
        {
            names.push(alias);
        }
    }
    for command in commands {
        let name = command.name.as_str();
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

/// Draft text for a cycled command, preserving any trailing user text.
pub(super) fn critic_context_revision(context: &str) -> String {
    use sha2::Digest as _;

    let digest = sha2::Sha256::digest(context.as_bytes());
    let mut hex = String::with_capacity(digest.len() * 2 + 7);
    hex.push_str("sha256:");
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

pub(super) fn slash_command_draft(command_name: &str, rest: &str) -> String {
    if rest.trim().is_empty() {
        format!("/{command_name}")
    } else {
        format!("/{command_name} {}", rest.trim_start())
    }
}

pub(super) fn is_agents_quit_slash_command(draft: &str) -> bool {
    let (name, rest) = split_slash_command(draft);
    matches!(name.as_deref(), Some("q" | "quit")) && rest.trim().is_empty()
}

pub(super) fn is_agents_quit_full_slash_command(draft: &str) -> bool {
    let (name, rest) = split_slash_command(draft);
    matches!(name.as_deref(), Some("qf" | "quit_full")) && rest.trim().is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_name_label_neutralizes_controls() {
        assert_eq!(terminal_name_label(None), "(unnamed)");
        assert_eq!(terminal_name_label(Some("  ")), "(unnamed)");
        assert_eq!(terminal_name_label(Some(" a\nb\tc ")), "a b c");
        assert_eq!(terminal_name_label(Some(" shell ")), "shell");
    }

    #[test]
    fn owned_terminal_summary_redacts_known_secret_values() {
        let summary = crate::app::agent_bridge::OwnedTerminalSummary {
            terminal_id: String::from("term-1"),
            kind: crate::app::agent_bridge::TerminalKind::Pty,
            name: Some(String::from("name-TOKEN123")),
            command: String::from("echo \u{1b}[31m"),
            args: vec![String::from("TOKEN123")],
            cwd: Some(std::path::PathBuf::from("/work/TOKEN123")),
            cols: 80,
            rows: 24,
            running: true,
            exit_status: None,
            elapsed_ms: 1_000,
            last_activity_ms: 0,
            output_revision: 0,
            screen_revision: 0,
            output_tail: String::from("TOKEN123\u{1b}[0m"),
            output_total_bytes: 8,
            output_truncated: false,
        };
        let line = owned_terminal_summary_line(&summary, &[String::from("TOKEN123")]);
        assert!(!line.contains("TOKEN123"), "{line}");
        assert!(!line.contains('\u{1b}'), "{line}");
        assert!(line.contains("term-1"), "{line}");
    }

    #[test]
    fn plan_markers_match_issue_contract() {
        assert_eq!(plan_entry_marker(PlanEntryStatus::Pending), '-');
        assert_eq!(plan_entry_marker(PlanEntryStatus::InProgress), '>');
        assert_eq!(plan_entry_marker(PlanEntryStatus::Completed), 'x');
    }

    #[test]
    fn client_request_labels_are_friendly() {
        assert_eq!(client_request_label("fs/read_text_file", None), "Read file");
        assert_eq!(client_request_label("fs/write_text_file", None), "Write file");
        assert_eq!(client_request_label("terminal/create", None), "Create terminal");
        assert_eq!(client_request_label("terminal/output", None), "Read terminal output");
        assert_eq!(client_request_label("terminal/wait_for_exit", None), "Wait for terminal exit");
        assert_eq!(client_request_label("terminal/kill", None), "Kill terminal");
        assert_eq!(client_request_label("terminal/release", None), "Release terminal");
        assert_eq!(client_request_label("elicitation/create", None), "Request information");
        assert_eq!(client_request_label("_ee/fetch_url", None), "Fetch URL");
        assert_eq!(client_request_label("_ee/get_diagnostics", None), "Get diagnostics");
        assert_eq!(client_request_label("_ee/apply_patch", None), "Apply patch");
        assert_eq!(client_request_label("_ee/changed_files", None), "Changed files");
        assert_eq!(client_request_label("_ee/read_buffer_lines", None), "Read buffer lines");
        assert_eq!(client_request_label("_ee/list_directory_all", None), "List all directories");
        assert_eq!(client_request_label("_ee/search_text_regex", None), "Search text (regex)");
        assert_eq!(client_request_label("unknown/method", None), "unknown/method");
    }

    #[test]
    fn client_request_labels_append_target_when_present() {
        assert_eq!(
            client_request_label("fs/read_text_file", Some("src/main.rs")),
            "Read file src/main.rs"
        );
        assert_eq!(
            client_request_label("_ee/search_files", Some("src/**/*.rs")),
            "Search files src/**/*.rs"
        );
        assert_eq!(client_request_label("fs/read_text_file", Some("")), "Read file");
        assert_eq!(
            client_request_label(
                "fs/read_text_file",
                Some("/work/a/long/path".repeat(40).as_str())
            ),
            format!("Read file {}", "/work/a/long/path".repeat(40))
        );
    }

    #[test]
    fn queue_management_forms_do_not_consume_prompt_messages() {
        assert!(queue_command_is_management(""));
        assert!(queue_command_is_management("list"));
        assert!(queue_command_is_management("edit 1 revised prompt"));
        assert!(queue_command_is_management("move 2 1"));
        assert!(queue_command_is_management("remove 1"));
        assert!(queue_command_is_management("clear"));
        assert!(!queue_command_is_management("review changed files"));
    }

    fn compact_command() -> AvailableCommand {
        AvailableCommand::new("compact", "Summarize the session history").input(
            ee_agent_protocol::AvailableCommandInput::Unstructured(
                ee_agent_protocol::UnstructuredCommandInput::new("optional instructions"),
            ),
        )
    }

    #[test]
    fn split_slash_command_parses_only_leading_slashes() {
        assert_eq!(split_slash_command("hello world"), (None, String::new()));
        assert_eq!(split_slash_command(""), (None, String::new()));
        assert_eq!(split_slash_command("/compact"), (Some(String::from("compact")), String::new()));
        assert_eq!(
            split_slash_command("/compact focus on auth"),
            (Some(String::from("compact")), String::from("focus on auth"))
        );
        assert_eq!(
            split_slash_command("/compactness"),
            (Some(String::from("compactness")), String::new())
        );
    }

    #[test]
    fn slash_command_draft_inserts_only_the_command_name() {
        assert_eq!(slash_command_draft("compact", ""), "/compact");
        assert_eq!(slash_command_draft("compact", "  keep API v2 "), "/compact keep API v2 ");
    }

    #[test]
    fn agent_slash_command_names_include_local_and_advertised_commands() {
        let commands = [compact_command(), AvailableCommand::new("quit", "")];
        let names = agent_slash_command_names(&commands, &[], false);
        for expected in ["help", "new", "trust", "transcript", "mcp", "compact"] {
            assert!(names.contains(&expected), "{expected} missing from {names:?}");
        }
        for hidden in HIDDEN_LOCAL_SLASH_ALIASES {
            assert!(!names.contains(hidden), "hidden alias {hidden} leaked into {names:?}");
        }
    }

    #[test]
    fn every_help_command_is_tab_completable() {
        let names = agent_slash_command_names(&[], &[], false);
        for (usage, _) in LOCAL_AGENT_SLASH_HELP {
            for command in usage.split([' ', ',', '|']).filter(|token| token.starts_with('/')) {
                let name = command.trim_start_matches('/');
                assert!(
                    names.contains(&name),
                    "help lists /{name} but tab completion does not: {usage:?}"
                );
            }
        }
    }

    #[test]
    fn advertised_config_aliases_are_tab_completable() {
        let option = |id: &str| {
            serde_json::from_value(serde_json::json!({
                "id": id,
                "name": id,
                "type": "select",
                "currentValue": "off",
                "options": [{ "value": "off", "name": "Off" }]
            }))
            .expect("config option")
        };
        let options = [option("effort"), option("personality")];
        let names = agent_slash_command_names(&[], &options, false);
        assert!(names.contains(&"effort"));
        assert!(names.contains(&"personality"));
        assert!(!names.contains(&"fast"), "unadvertised alias must stay hidden");
    }

    #[test]
    fn local_slash_command_aliases_are_recognized() {
        assert!(is_agents_quit_slash_command("/q"));
        assert!(is_agents_quit_slash_command("/quit"));
        assert!(is_agents_quit_full_slash_command("/qf"));
        assert!(is_agents_quit_full_slash_command("/quit_full"));
        assert!(!is_agents_quit_full_slash_command("/qf now"));
    }
}

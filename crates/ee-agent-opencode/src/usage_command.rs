//! OpenCode `/usage` slash command: ACP advertisement and prompt handling.
//!
//! ACP transports slash commands as ordinary `session/prompt` text, so this
//! provider wrapper intercepts the exact `/usage` command before the
//! orchestrator sees it and answers with a bounded text report. Only
//! `ee-agent-opencode` installs the wrapper, so other orchestrator-backed
//! agents never advertise the command.
//!
//! The orchestrator keeps the advertisement stable across its command-list
//! refreshes through `OrchestratorProviderConfig::additional_commands`; this
//! module owns command execution and formatting. The usage probe itself stays
//! explicit: no session startup path contacts the usage endpoints.

use std::collections::BTreeMap;
use std::sync::Arc;

use ee_agent_acp_server::{AgentCommand, ProviderFuture, env_or_dotenv};
use ee_agent_protocol::AvailableCommand;

use crate::usage::{self, Budget, Meter, UsageProbe, UsageReport};

/// Advertised command name.
pub const USAGE_COMMAND_NAME: &str = "usage";
/// Hard cap for the rendered report so one response cannot flood a transcript.
const MAX_USAGE_TEXT_BYTES: usize = 8 * 1024;
/// Cap for one provider-supplied field (ids, timestamps, notices).
const MAX_FIELD_CHARS: usize = 160;

/// The `/usage` command advertised to ACP clients.
#[must_use]
pub fn usage_available_command() -> AvailableCommand {
    AvailableCommand::new(
        USAGE_COMMAND_NAME,
        "Show OpenCode workspace budgets and Go rolling, weekly, and monthly usage.",
    )
}

/// Produces one usage report on demand.
///
/// Kept as a trait so tests can inject deterministic reports without network
/// access; the production implementation resolves the same environment,
/// `.env`, and config inputs as `--usage`.
pub trait UsageReporter: Send + Sync + 'static {
    /// Fetches the current usage report.
    fn report(&self) -> ProviderFuture<Result<UsageReport, String>>;
}

/// Production reporter backed by the resolved environment, `.env`, and agent
/// configuration file.
///
/// Constructing this reporter performs no network I/O; resolution happens once
/// when the provider is built.
#[derive(Clone)]
pub struct ConfigUsageReporter {
    probe: UsageProbe,
}

impl ConfigUsageReporter {
    /// Resolves the reporter with the same lookup order as `--usage`.
    ///
    /// # Errors
    ///
    /// Returns a diagnostic for a malformed agent configuration file.
    pub fn resolve(dotenv: &BTreeMap<String, String>) -> Result<Self, String> {
        let probe = UsageProbe::resolve(&mut |name| env_or_dotenv(name, dotenv))?;
        Ok(Self { probe })
    }
}

impl UsageReporter for ConfigUsageReporter {
    fn report(&self) -> ProviderFuture<Result<UsageReport, String>> {
        let probe = self.probe.clone();
        Box::pin(async move { usage::fetch_usage(&probe).await })
    }
}

/// The OpenCode `/usage` command implementation.
///
/// Wrapped by [`ee_agent_acp_server::CommandProvider`]; advertising and prompt
/// interception live in the shared wrapper so every first-party provider uses
/// one command path.
pub struct UsageCommand {
    reporter: Arc<dyn UsageReporter>,
}

impl UsageCommand {
    /// Wraps the shared usage reporter.
    #[must_use]
    pub fn new(reporter: Arc<dyn UsageReporter>) -> Self {
        Self { reporter }
    }
}

impl AgentCommand for UsageCommand {
    fn name(&self) -> &'static str {
        USAGE_COMMAND_NAME
    }

    fn description(&self) -> &'static str {
        "Show OpenCode workspace budgets and Go rolling, weekly, and monthly usage."
    }

    fn execute(&self) -> ProviderFuture<Result<String, String>> {
        let reporter = Arc::clone(&self.reporter);
        Box::pin(async move {
            Ok(reporter
                .report()
                .await
                .map(|report| format_usage_report(&report))
                .unwrap_or_else(|error| format_usage_error(&error)))
        })
    }
}

/// Renders one usage report as bounded, terminal-safe text.
#[must_use]
pub fn format_usage_report(report: &UsageReport) -> String {
    let mut out = BoundedLines::new(MAX_USAGE_TEXT_BYTES);
    out.push("OpenCode usage");
    if let Some(workspace) = report.workspace_id.as_deref() {
        out.push(&format!("workspace: {}", sanitize_field(workspace)));
    }
    out.push("");
    match &report.go {
        Some(go) => {
            out.push("Go allowance:");
            push_meter(&mut out, "rolling", &go.rolling);
            push_meter(&mut out, "weekly", &go.weekly);
            push_meter(&mut out, "monthly", &go.monthly);
        }
        None => out.push("Go allowance: not available"),
    }
    out.push("");
    if report.budgets.is_empty() {
        out.push("Budgets: none reported");
    } else {
        out.push("Budgets:");
        for budget in &report.budgets {
            out.push(&budget_line(budget));
            if out.truncated {
                break;
            }
        }
    }
    if report.go.is_none() && report.budgets.is_empty() {
        out.push("");
        out.push("No workspace budgets or Go allowance were reported.");
    }
    if !report.notices.is_empty() {
        out.push("");
        out.push("Notices:");
        for notice in &report.notices {
            out.push(&format!("- {}", sanitize_field(notice)));
            if out.truncated {
                break;
            }
        }
    }
    out.finish()
}

/// Renders one usage-probe diagnostic as bounded, terminal-safe text.
#[must_use]
pub fn format_usage_error(error: &str) -> String {
    format!("OpenCode usage unavailable: {}", sanitize_field(error))
}

fn push_meter(out: &mut BoundedLines, label: &str, meter: &Meter) {
    let mut line = format!("  {label}: {:.1}%", meter.percent);
    if meter.limited {
        line.push_str(" (rate-limited)");
    }
    if let Some(resets) = meter.resets_at.as_deref() {
        line.push_str(" resets ");
        line.push_str(&sanitize_field(resets));
    }
    out.push(&line);
}

fn budget_line(budget: &Budget) -> String {
    let mut line = format!("  {}", sanitize_field(&budget.id));
    if let Some(window) = budget.per.as_deref().or(budget.scope.as_deref()) {
        line.push_str(" [");
        line.push_str(&sanitize_field(window));
        line.push(']');
    }
    let mut flags = Vec::new();
    if budget.picked {
        flags.push("picked");
    }
    if budget.shared {
        flags.push("shared");
    }
    if !flags.is_empty() {
        line.push_str(" (");
        line.push_str(&flags.join(", "));
        line.push(')');
    }
    line.push_str(&format!(" ${:.2} of ${:.2}", budget.spent_usd, budget.limit_usd));
    if let Some(resets) = budget.resets_at.as_deref() {
        line.push_str(" resets ");
        line.push_str(&sanitize_field(resets));
    }
    line
}

/// Single-line, control-character-free provider data with a hard char cap.
fn sanitize_field(raw: &str) -> String {
    let mut out = String::new();
    let mut chars = raw.chars();
    for _ in 0..MAX_FIELD_CHARS {
        match chars.next() {
            Some(character) if character.is_control() => out.push(' '),
            Some(character) => out.push(character),
            None => return out,
        }
    }
    if chars.next().is_some() {
        out.push_str("...");
    }
    out
}

/// Line accumulator that never exceeds its byte budget.
struct BoundedLines {
    text: String,
    limit: usize,
    truncated: bool,
}

impl BoundedLines {
    fn new(limit: usize) -> Self {
        Self { text: String::new(), limit, truncated: false }
    }

    fn push(&mut self, line: &str) {
        if self.truncated {
            return;
        }
        let separator = if self.text.is_empty() { 0 } else { 1 };
        let required = self.text.len().saturating_add(separator).saturating_add(line.len());
        if required > self.limit.saturating_sub(32) {
            self.truncated = true;
            return;
        }
        if !self.text.is_empty() {
            self.text.push('\n');
        }
        self.text.push_str(line);
    }

    fn finish(mut self) -> String {
        if self.truncated {
            if !self.text.is_empty() {
                self.text.push('\n');
            }
            self.text.push_str("... (truncated)");
        }
        self.text
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use ee_agent_acp_server::server::OutboundEvent;
    use ee_agent_acp_server::{
        AgentProvider, ClientBridge, CommandProvider, LoadSessionContext, NewSessionContext,
        PromptContext, PromptResult, ProviderError, ProviderFuture, SessionInit, UpdateSink,
    };
    use ee_agent_protocol::{
        AgentCapabilities, ContentBlock, Implementation, PromptResponse, SessionId, SessionUpdate,
        StopReason, TextContent,
    };
    use tokio::sync::{mpsc, watch};

    use super::*;
    use crate::usage::GoUsage;

    struct StubProvider {
        prompts: Arc<AtomicUsize>,
    }

    impl StubProvider {
        fn new() -> Self {
            Self { prompts: Arc::new(AtomicUsize::new(0)) }
        }
    }

    impl AgentProvider for StubProvider {
        fn info(&self) -> Implementation {
            Implementation::new("stub", "0.0.0")
        }

        fn capabilities(&self) -> AgentCapabilities {
            AgentCapabilities::default()
        }

        fn new_session(
            &self,
            _ctx: NewSessionContext,
        ) -> ProviderFuture<Result<SessionInit, ProviderError>> {
            Box::pin(async { Ok(SessionInit::new("session-1")) })
        }

        fn load_session(
            &self,
            _ctx: LoadSessionContext,
        ) -> ProviderFuture<Result<SessionInit, ProviderError>> {
            Box::pin(async { Ok(SessionInit::new("session-1")) })
        }

        fn prompt(
            &self,
            _ctx: PromptContext,
            _sink: UpdateSink,
            _client: ClientBridge,
            _cancel: watch::Receiver<bool>,
        ) -> ProviderFuture<Result<PromptResult, ProviderError>> {
            self.prompts.fetch_add(1, Ordering::Relaxed);
            Box::pin(async { Ok(PromptResponse::new(StopReason::EndTurn)) })
        }

        fn cancel_session(
            &self,
            _session_id: SessionId,
        ) -> ProviderFuture<Result<(), ProviderError>> {
            Box::pin(async { Ok(()) })
        }

        fn close_session(
            &self,
            _session_id: SessionId,
        ) -> ProviderFuture<Result<(), ProviderError>> {
            Box::pin(async { Ok(()) })
        }
    }

    struct FixedReporter {
        result: Result<UsageReport, String>,
    }

    impl UsageReporter for FixedReporter {
        fn report(&self) -> ProviderFuture<Result<UsageReport, String>> {
            let result = self.result.clone();
            Box::pin(async move { result })
        }
    }

    struct PendingReporter;

    impl UsageReporter for PendingReporter {
        fn report(&self) -> ProviderFuture<Result<UsageReport, String>> {
            Box::pin(std::future::pending::<Result<UsageReport, String>>())
        }
    }

    fn plumbing(
        session_id: &str,
    ) -> (UpdateSink, ClientBridge, mpsc::UnboundedReceiver<OutboundEvent>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let session_id = SessionId::new(session_id);
        (
            UpdateSink::new_for_test(session_id.clone(), tx.clone()),
            ClientBridge::new_for_test(Duration::from_secs(5), tx),
            rx,
        )
    }

    fn wrapped(reporter: Arc<dyn UsageReporter>) -> CommandProvider<StubProvider> {
        CommandProvider::new(StubProvider::new(), Arc::new(UsageCommand::new(reporter)))
    }

    fn prompt_context(text: &str) -> PromptContext {
        PromptContext::new(
            SessionId::new("session-1"),
            vec![ContentBlock::Text(TextContent::new(text))],
        )
    }

    fn sample_report() -> UsageReport {
        UsageReport {
            workspace_id: Some(String::from("org-1")),
            budgets: vec![Budget {
                id: String::from("rule-a"),
                scope: Some(String::from("workspace")),
                per: Some(String::from("week")),
                limit_usd: 10.0,
                spent_usd: 1.25,
                resets_at: Some(String::from("2026-12-01T00:00:00Z")),
                picked: true,
                shared: false,
                vendors: Vec::new(),
                models: Vec::new(),
            }],
            go: Some(GoUsage {
                rolling: Meter {
                    percent: 42.5,
                    limited: false,
                    resets_at: Some(String::from("2026-11-26T12:00:00Z")),
                },
                weekly: Meter {
                    percent: 100.0,
                    limited: true,
                    resets_at: Some(String::from("2026-11-28T00:00:00Z")),
                },
                monthly: Meter { percent: 0.0, limited: false, resets_at: None },
            }),
            notices: Vec::new(),
        }
    }

    fn reply_text(rx: &mut mpsc::UnboundedReceiver<OutboundEvent>) -> String {
        let mut text = String::new();
        while let Ok(event) = rx.try_recv() {
            if let OutboundEvent::Update { update, .. } = event
                && let SessionUpdate::AgentMessageChunk(chunk) = *update
                && let ContentBlock::Text(content) = chunk.content
            {
                text.push_str(&content.text);
            }
        }
        text
    }

    #[test]
    fn command_carries_name_and_description() {
        let command = usage_available_command();
        assert_eq!(command.name, USAGE_COMMAND_NAME);
        assert!(!command.description.is_empty());
        assert!(command.input.is_none());
    }

    #[tokio::test]
    async fn new_load_and_resume_sessions_advertise_usage() {
        let provider = wrapped(Arc::new(FixedReporter { result: Ok(sample_report()) }));
        let cwd = std::env::temp_dir();

        let created =
            provider.new_session(NewSessionContext::new(cwd.clone())).await.expect("new session");
        let loaded = provider
            .load_session(LoadSessionContext::new("session-1", cwd.clone()))
            .await
            .expect("load session");
        let resumed = provider
            .resume_session(LoadSessionContext::new("session-1", cwd))
            .await
            .expect("resume session");

        for init in [created, loaded, resumed] {
            assert_eq!(
                init.commands.iter().filter(|command| command.name == USAGE_COMMAND_NAME).count(),
                1,
                "usage advertised exactly once"
            );
        }
    }

    #[tokio::test]
    async fn usage_prompt_is_answered_without_reaching_the_inner_provider() {
        let provider = wrapped(Arc::new(FixedReporter { result: Ok(sample_report()) }));
        let (sink, client, mut rx) = plumbing("session-1");
        let (_cancel_tx, cancel_rx) = watch::channel(false);

        let result = provider
            .prompt(prompt_context("/usage"), sink, client, cancel_rx)
            .await
            .expect("usage prompt");

        assert_eq!(result.stop_reason, StopReason::EndTurn);
        assert_eq!(provider.inner().prompts.load(Ordering::Relaxed), 0);
        let text = reply_text(&mut rx);
        assert!(text.contains("rolling: 42.5%"), "{text}");
        assert!(text.contains("weekly: 100.0% (rate-limited)"), "{text}");
        assert!(text.contains("monthly: 0.0%"), "{text}");
    }

    #[tokio::test]
    async fn usage_prompt_reports_a_bounded_error() {
        let provider = wrapped(Arc::new(FixedReporter {
            result: Err(String::from("probe failed\u{1b}[31m")),
        }));
        let (sink, client, mut rx) = plumbing("session-1");
        let (_cancel_tx, cancel_rx) = watch::channel(false);

        let result = provider
            .prompt(prompt_context("/usage"), sink, client, cancel_rx)
            .await
            .expect("usage prompt");

        assert_eq!(result.stop_reason, StopReason::EndTurn);
        let text = reply_text(&mut rx);
        assert!(text.starts_with("OpenCode usage unavailable: "), "{text}");
        assert!(!text.contains('\u{1b}'), "{text}");
    }

    #[tokio::test]
    async fn usage_prompt_honors_cancellation() {
        let provider = wrapped(Arc::new(PendingReporter));
        let (sink, client, _rx) = plumbing("session-1");
        let (_cancel_tx, cancel_rx) = watch::channel(true);

        let result = provider
            .prompt(prompt_context("/usage"), sink, client, cancel_rx)
            .await
            .expect("cancelled prompt");

        assert_eq!(result.stop_reason, StopReason::Cancelled);
        assert_eq!(provider.inner().prompts.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn ordinary_prompts_reach_the_inner_provider() {
        let provider = wrapped(Arc::new(FixedReporter { result: Ok(sample_report()) }));
        let (sink, client, _rx) = plumbing("session-1");
        let (_cancel_tx, cancel_rx) = watch::channel(false);

        let result = provider
            .prompt(prompt_context("show me the usage"), sink, client, cancel_rx)
            .await
            .expect("ordinary prompt");

        assert_eq!(result.stop_reason, StopReason::EndTurn);
        assert_eq!(provider.inner().prompts.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn report_formats_meters_and_budgets() {
        let text = format_usage_report(&sample_report());
        assert!(text.contains("workspace: org-1"), "{text}");
        assert!(text.contains("rolling: 42.5%"), "{text}");
        assert!(text.contains("weekly: 100.0% (rate-limited)"), "{text}");
        assert!(text.contains("monthly: 0.0%"), "{text}");
        assert!(text.contains("rule-a [week] (picked) $1.25 of $10.00"), "{text}");
        assert!(text.contains("resets 2026-12-01T00:00:00Z"), "{text}");
    }

    #[test]
    fn report_marks_absent_go_allowance() {
        let mut report = sample_report();
        report.go = None;
        report.budgets.clear();
        let text = format_usage_report(&report);
        assert!(text.contains("Go allowance: not available"), "{text}");
        assert!(text.contains("No workspace budgets or Go allowance were reported."), "{text}");
    }

    #[test]
    fn report_sanitizes_control_characters() {
        let mut report = sample_report();
        report.budgets[0].id = String::from("bad\u{1b}[31m");
        report.notices = vec![String::from("notice\u{7}")];
        let text = format_usage_report(&report);
        assert!(!text.contains('\u{1b}'), "{text}");
        assert!(!text.contains('\u{7}'), "{text}");
        assert!(text.contains("bad [31m"), "{text}");
    }

    #[test]
    fn report_stays_within_its_byte_budget() {
        let mut report = sample_report();
        report.budgets = (0..500)
            .map(|index| Budget {
                id: format!("rule-{index}-{}", "x".repeat(MAX_FIELD_CHARS)),
                scope: None,
                per: Some(String::from("week")),
                limit_usd: 1.0,
                spent_usd: 0.5,
                resets_at: None,
                picked: false,
                shared: true,
                vendors: Vec::new(),
                models: Vec::new(),
            })
            .collect();
        let text = format_usage_report(&report);
        assert!(text.len() <= MAX_USAGE_TEXT_BYTES, "{} bytes", text.len());
        assert!(text.ends_with("(truncated)"), "report should be truncated");
    }
}

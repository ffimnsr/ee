//! One-shot headless agent runtime used by `ee ask` and `ee agent test`.
//!
//! Builds the same resolved launch configuration the editor host uses (trust
//! gate, secret references, runtime overrides, sandbox), then runs exactly one
//! ACP session with a fail-closed client handler. No editor UI is involved.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use ee_agent_host::{AgentManager, AgentManagerConfig, DenyAllHandler, MessageKind};
use ee_agent_protocol::{ContentBlock, TextContent};

/// Resolved runtime for one configured agent.
pub(crate) struct HeadlessAgent {
    pub(crate) manager: AgentManager,
    pub(crate) agent_id: String,
    pub(crate) root: PathBuf,
    /// Secret-like resolved env values used to redact one-shot output.
    pub(crate) secret_values: Vec<String>,
}

/// Result of one completed prompt turn.
pub(crate) struct OneShotResult {
    pub(crate) agent_id: String,
    pub(crate) session_id: String,
    pub(crate) text: String,
}

/// Result of one connection/handshake check.
pub(crate) struct AgentTestResult {
    pub(crate) agent_id: String,
    pub(crate) session_id: String,
    pub(crate) protocol: Option<u16>,
    pub(crate) capabilities: Option<serde_json::Value>,
}

/// Resolves the configured launches and selects the requested or default
/// agent. Errors include the per-agent launch failure when one exists.
pub(crate) fn resolve(agent_id: Option<&str>) -> Result<HeadlessAgent, String> {
    let settings = crate::config::load_config(None);
    if settings.agents.servers.is_empty() {
        return Err(String::from(
            "no agent configured; run `ee agent setup` or `ee agent add <id> --command <bin>`",
        ));
    }
    let workspace = crate::workspace_trust::workspace_root_for_cli()
        .map_err(|error| format!("cannot resolve the workspace root for the agent: {error}"))?;
    let store = crate::workspace_trust::WorkspaceTrustStore::default_for(&workspace).ok();
    let decision = store.as_ref().and_then(|store| store.decision().ok()).flatten();
    let trusted = decision == Some(crate::workspace_trust::WorkspaceTrustDecision::Trusted);
    let policy = store
        .as_ref()
        .map(crate::workspace_trust::store_policy)
        .unwrap_or(crate::secrets::resolve::WorkspaceRefPolicy::Deny);
    let secret_store = if settings.agents.servers.values().any(|server| {
        server.env.values().any(|value| crate::secrets::is_secret_reference_text(&value.raw))
    }) {
        crate::secrets::SecretStore::default().ok()
    } else {
        None
    };
    let sandbox = crate::agent_launch::AgentSandboxResolution::from_settings(
        Some(&workspace),
        &settings.agents.sandbox.agent_process,
    );
    let mut launches = crate::agent_launch::resolve_agent_launches(
        &settings.agents.servers,
        &settings.agents.workspace_servers,
        trusted,
        secret_store.as_ref(),
        policy,
        &sandbox,
    );
    crate::agent_launch::apply_provider_runtime_settings(
        &mut launches,
        &settings.agents.servers,
        settings.agents.worktree_isolation,
        settings.agents.keep_worktrees,
    );
    let selected = if let Some(agent_id) = agent_id {
        agent_id.to_owned()
    } else if let Some(default) = settings.agents.default_agent.clone() {
        // An explicitly configured default is a contract: a failed launch or a
        // missing entry must fail loudly instead of silently running another
        // agent the user did not select.
        if let Some(failure) = launches.failures.get(&default) {
            return Err(format!("default agent `{default}` cannot launch: {failure}"));
        }
        if !launches.agents.contains_key(&default) {
            return Err(format!(
                "default agent `{default}` is not configured; configured: {}",
                launches.agents.keys().cloned().collect::<Vec<_>>().join(", ")
            ));
        }
        default
    } else if launches.agents.len() == 1 {
        launches.agents.keys().next().cloned().expect("one agent")
    } else {
        return Err(String::from(
            "no default agent configured and several agents are available; pass --agent <id>",
        ));
    };
    if let Some(failure) = launches.failures.get(&selected) {
        return Err(format!("agent `{selected}` cannot launch: {failure}"));
    }
    if !launches.agents.contains_key(&selected) {
        return Err(format!(
            "agent `{selected}` is not configured; configured: {}",
            launches.agents.keys().cloned().collect::<Vec<_>>().join(", ")
        ));
    }
    let protocols = settings
        .agents
        .servers
        .iter()
        .map(|(id, server)| (id.clone(), server.protocol.preference()))
        .collect();
    let secret_values = std::mem::take(&mut launches.secret_values);
    let config = AgentManagerConfig {
        agents: launches.agents,
        protocols,
        // Headless one-shot/test runs have no editor MCP proxy route; keep the
        // proxy unarmed so v2 session setup does not wait for one.
        ee_proxy_enabled: false,
        ..AgentManagerConfig::default()
    };
    let (events_tx, _events_rx) = tokio::sync::mpsc::unbounded_channel();
    let manager = AgentManager::new(config, Arc::new(DenyAllHandler), events_tx);
    Ok(HeadlessAgent { manager, agent_id: selected, root: workspace, secret_values })
}

/// Runs one prompt through the selected agent and returns the assistant text
/// produced in that turn. The whole turn is bounded by `timeout`.
pub(crate) fn ask(
    agent_id: Option<&str>,
    prompt: String,
    timeout: Duration,
) -> Result<OneShotResult, String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("cannot start the agent runtime: {error}"))?;
    runtime.block_on(async {
        let HeadlessAgent { manager, agent_id, root, secret_values } = resolve(agent_id)?;
        let thread = tokio::time::timeout(
            timeout,
            manager.new_session(&agent_id, vec![root], Vec::new(), None),
        )
        .await
        .map_err(|_| format!("agent `{agent_id}` session timed out after {}s", timeout.as_secs()))?
        .map_err(|error| format!("agent `{agent_id}` session failed: {error}"))?;
        let session_id = thread.session_id().to_string();
        let blocks = vec![ContentBlock::Text(TextContent::new(prompt))];
        let response = tokio::time::timeout(timeout, thread.send_prompt(blocks))
            .await
            .map_err(|_| format!("agent `{agent_id}` turn timed out after {}s", timeout.as_secs()))?
            .map_err(|error| format!("agent `{agent_id}` turn failed: {error}"))?;
        let _ = response;
        let text =
            ee_agent_host::redact::redact_secret_values(&assistant_text(&thread), &secret_values);
        manager.close_agent(&agent_id).await;
        manager.shutdown().await;
        Ok(OneShotResult { agent_id, session_id, text })
    })
}

/// Opens one session to verify spawn, transport, and ACP negotiation.
pub(crate) fn test(agent_id: &str, timeout: Duration) -> Result<AgentTestResult, String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("cannot start the agent runtime: {error}"))?;
    runtime.block_on(async {
        let HeadlessAgent { manager, agent_id, root, secret_values: _ } = resolve(Some(agent_id))?;
        let thread = tokio::time::timeout(
            timeout,
            manager.new_session(&agent_id, vec![root], Vec::new(), None),
        )
        .await
        .map_err(|_| {
            format!("agent `{agent_id}` handshake timed out after {}s", timeout.as_secs())
        })?
        .map_err(|error| format!("agent `{agent_id}` handshake failed: {error}"))?;
        let result = AgentTestResult {
            agent_id: agent_id.clone(),
            session_id: thread.session_id().to_string(),
            protocol: manager.negotiated_protocol_version(&agent_id).map(|v| v.as_u16()),
            capabilities: manager
                .negotiated_agent_capabilities(&agent_id)
                .and_then(|caps| serde_json::to_value(caps).ok()),
        };
        manager.close_agent(&agent_id).await;
        manager.shutdown().await;
        Ok(result)
    })
}

fn assistant_text(thread: &ee_agent_host::AgentThread) -> String {
    let snapshot = thread.snapshot();
    let mut text = String::new();
    for message in snapshot.messages.iter().filter(|message| message.kind == MessageKind::Assistant)
    {
        for block in &message.blocks {
            if let ContentBlock::Text(content) = block {
                text.push_str(&content.text);
            }
        }
    }
    text
}

/// Reads piped stdin as prompt context, bounded so a huge diff cannot exhaust
/// memory. Returns `None` when stdin is a terminal or empty.
pub(crate) fn read_stdin_prompt() -> Result<Option<String>, String> {
    use std::io::{IsTerminal as _, Read as _};
    let stdin = std::io::stdin();
    if stdin.is_terminal() {
        return Ok(None);
    }
    let mut text = String::new();
    stdin
        .lock()
        .take(8 * 1024 * 1024)
        .read_to_string(&mut text)
        .map_err(|error| format!("cannot read the piped prompt: {error}"))?;
    if text.trim().is_empty() { Ok(None) } else { Ok(Some(text)) }
}

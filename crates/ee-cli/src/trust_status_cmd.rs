//! `ee do trust`: one status command across every host-local trust store.
//!
//! Bare `ee do trust` and `ee do trust status` print the same unified
//! picture: the workspace decision, terminal execution grants, safe-read
//! profile grants, built-in and external MCP server grants (with a
//! config-missing drift flag), the sandbox backend and policy, the approval
//! classifier, and the configured read-only modes, followed by the exact
//! command that changes each line. Detailed views stay where they already
//! exist: `ee do agent trust workspace status` and
//! `ee do agent trust mcp status`.

use std::fmt::Write as _;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::config::EditorSettings;
use crate::mcp_trust::McpTrustStore;
use crate::policy::{TrustRule, TrustStore};
use crate::workspace_trust::{WorkspaceTrustDecision, WorkspaceTrustStore};

/// One MCP grant line in the unified status.
struct McpGrantLine {
    server: String,
    origin: &'static str,
    transport: String,
    tools: usize,
    execute: bool,
    unrestricted: bool,
    /// External grant whose server id has no `[mcp.servers]` entry in the
    /// merged effective config, so its pins can never match a session.
    stale: bool,
}

/// Everything the unified status prints, collected up front so rendering
/// stays pure and testable without touching real user state.
struct TrustOverview {
    workspace: String,
    decision: &'static str,
    trusted: bool,
    terminal: bool,
    terminal_unrestricted: bool,
    /// Explicit profile rules in the rules store (legacy pre-unification
    /// grants); the safe-read profiles themselves now auto-follow the
    /// trusted decision.
    explicit_profiles: Vec<String>,
    mcp_grants: Vec<McpGrantLine>,
    sandbox_backend: String,
    terminal_sandbox: String,
    process_sandbox: String,
    classifier: &'static str,
    read_only_modes: String,
    decision_path: PathBuf,
    rules_path: PathBuf,
    mcp_path: PathBuf,
}

/// `ee do trust` / `ee do trust status` entry point.
pub(crate) fn cmd_trust_overview() -> io::Result<()> {
    let workspace = crate::workspace_trust::workspace_root_for_cli()?;
    let state_dir = crate::logs::state_dir().ok_or_else(|| {
        io::Error::new(io::ErrorKind::NotFound, "cannot resolve the user state directory")
    })?;
    let settings = crate::config::load_config(None);
    let backend = ee_sandbox::cached_probe().summary();
    let overview = collect_at(&state_dir, &workspace, &settings, &backend)?;
    print!("{}", render(&overview));
    Ok(())
}

/// Collects the whole picture from the three host-local stores under one
/// explicit state directory, so tests stay isolated from real user state.
fn collect_at(
    state_dir: &Path,
    workspace_root: &Path,
    settings: &EditorSettings,
    sandbox_backend: &str,
) -> io::Result<TrustOverview> {
    let decision_store =
        WorkspaceTrustStore::at(state_dir, workspace_root).map_err(io::Error::other)?;
    let decision = decision_store.decision().map_err(io::Error::other)?;
    let (decision_label, trusted) = match decision {
        Some(WorkspaceTrustDecision::Trusted) => ("trusted", true),
        Some(WorkspaceTrustDecision::Untrusted) => ("untrusted", false),
        None => ("undecided", false),
    };
    let terminal = decision_store.terminal_execution().unwrap_or(false);
    let terminal_unrestricted = decision_store.terminal_execution_unrestricted().unwrap_or(false);

    let rules_store = TrustStore::at(state_dir, workspace_root).map_err(io::Error::other)?;
    let document = rules_store.effective_at(SystemTime::now());
    let mut mcp_safe_read = false;
    let mut explicit_profiles = Vec::new();
    for rule in &document.rules {
        match rule {
            TrustRule::McpReadProfile(_) => mcp_safe_read = true,
            TrustRule::Profile(rule) => explicit_profiles.push(rule.profile.clone()),
            _ => {}
        }
    }
    if mcp_safe_read {
        explicit_profiles.insert(0, "mcp_safe_read".to_string());
    }

    let mcp_store = McpTrustStore::at(state_dir, workspace_root).map_err(io::Error::other)?;
    let grants = mcp_store.load().map_err(io::Error::other)?;
    let mut mcp_grants = Vec::new();
    for grant in grants.grants() {
        let origin = grant.origin.as_str();
        let stale = origin == "external" && !settings.mcp.servers.contains_key(&grant.server);
        mcp_grants.push(McpGrantLine {
            server: grant.server.clone(),
            origin,
            transport: grant.transport_identity.clone(),
            tools: grant.tool_count(),
            execute: grant.includes_execution(),
            unrestricted: grant.includes_unrestricted_execution(),
            stale,
        });
    }

    let sandbox = &settings.agents.terminal_sandbox;
    Ok(TrustOverview {
        workspace: workspace_root.display().to_string(),
        decision: decision_label,
        trusted,
        terminal,
        terminal_unrestricted,
        explicit_profiles,
        mcp_grants,
        sandbox_backend: sandbox_backend.to_string(),
        terminal_sandbox: format!(
            "mode={} read={} network={} on_unavailable={} write_paths={}",
            sandbox.mode.label(),
            sandbox.read.label(),
            sandbox.network.label(),
            sandbox.on_unavailable.label(),
            sandbox.write_paths.len()
        ),
        process_sandbox: format!("mode={}", settings.agents.sandbox.mode.label()),
        classifier: classifier_label(),
        read_only_modes: if settings.agents.read_only_modes.is_empty() {
            "(none configured)".to_string()
        } else {
            settings
                .agents
                .read_only_modes
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        },
        decision_path: decision_store.path().to_path_buf(),
        rules_path: rules_store.path().to_path_buf(),
        mcp_path: mcp_store.path().to_path_buf(),
    })
}

/// The approval classifier shortcut is visible only when explicitly armed.
fn classifier_label() -> &'static str {
    match std::env::var("EE_APPROVAL_CLASSIFIER") {
        Ok(value) if value.trim().eq_ignore_ascii_case("auto") => "auto",
        _ => "off",
    }
}

/// Renders the collected overview, including the exact commands that change
/// each line. Every command printed here must parse against the current
/// clap tree; `tests/commands.rs` pins that contract.
fn render(overview: &TrustOverview) -> String {
    let mut text = String::new();
    let _ = writeln!(text, "agent trust status for {}", overview.workspace);
    let _ = writeln!(text, "workspace: {}", overview.decision);
    let _ = writeln!(
        text,
        "terminal: simple execution {}, unrestricted {}",
        granted_label(overview.terminal),
        granted_label(overview.terminal_unrestricted)
    );
    let _ = writeln!(
        text,
        "safe-read profiles: {}",
        if overview.trusted {
            "auto (follows workspace trust)".to_string()
        } else if overview.explicit_profiles.is_empty() {
            "none".to_string()
        } else {
            format!("{} (explicit; inert until trusted)", overview.explicit_profiles.join(", "))
        }
    );
    if overview.mcp_grants.is_empty() {
        let _ = writeln!(text, "mcp server grants: (none)");
    } else {
        let _ = writeln!(text, "mcp server grants:");
        for grant in &overview.mcp_grants {
            let mut line = format!(
                "  server={} origin={} transport={} tools={}",
                grant.server, grant.origin, grant.transport, grant.tools
            );
            if grant.execute {
                line.push_str(" execute");
            }
            if grant.unrestricted {
                line.push_str(" unrestricted");
            }
            if grant.stale {
                line.push_str(" (stale: no config entry)");
            }
            let _ = writeln!(text, "{line}");
        }
    }
    let _ = writeln!(text, "terminal sandbox backend: {}", overview.sandbox_backend);
    let _ = writeln!(text, "terminal sandbox policy: {}", overview.terminal_sandbox);
    let _ = writeln!(text, "agent process sandbox: {}", overview.process_sandbox);
    let _ = writeln!(text, "approval classifier: {}", overview.classifier);
    let _ = writeln!(text, "read-only modes: {}", overview.read_only_modes);
    let _ = writeln!(text, "store: workspace decision {}", overview.decision_path.display());
    let _ = writeln!(text, "store: rules + profiles {}", overview.rules_path.display());
    let _ = writeln!(text, "store: mcp grants {}", overview.mcp_path.display());
    let _ = writeln!(text, "next:");
    for hint in guidance_lines(overview) {
        let _ = writeln!(text, "  - {hint}");
    }
    text
}

fn granted_label(granted: bool) -> &'static str {
    if granted { "granted" } else { "not granted" }
}

/// The commands that change each status line, in the order the lines print.
fn guidance_lines(overview: &TrustOverview) -> Vec<String> {
    let mut next = Vec::new();
    if !overview.trusted {
        next.push("trust the workspace first: `ee do agent trust workspace grant`".to_string());
    }
    if overview.trusted && !overview.mcp_grants.iter().any(|grant| grant.origin == "builtin") {
        next.push(
            "cover the built-in ee MCP manifest: `ee do agent trust mcp grant --server ee`"
                .to_string(),
        );
    }
    if overview.trusted && !overview.terminal {
        next.push(
            "optional prompt-free terminal: `ee do agent trust workspace grant --execute`"
                .to_string(),
        );
    }
    for grant in overview.mcp_grants.iter().filter(|grant| grant.stale) {
        next.push(format!(
            "remove the stale grant for `{}`: `ee do agent trust mcp revoke --server {}`",
            grant.server, grant.server
        ));
    }
    next.push(
        "detailed views: `ee do agent trust workspace status` and `ee do agent trust mcp status`"
            .to_string(),
    );
    next
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::McpServerSettings;
    use crate::policy::mcp_server_trust::{McpServerGrant, pinned_server_tools};
    use std::collections::BTreeMap;
    use std::fs;

    fn workspace_root(base: &Path) -> PathBuf {
        let root = base.join("repo");
        fs::create_dir_all(&root).expect("workspace dir");
        root
    }

    fn external_grant(workspace: crate::policy::WorkspaceIdentity, server: &str) -> McpServerGrant {
        let tool = crate::policy::McpServerToolGrant {
            tool: "query_graph".to_string(),
            category: crate::policy::TrustCategory::Read,
            tool_schema_version: 1,
            unrestricted: false,
            schema_digest: Some(ee_mcp::trust::tool_schema_digest(
                &serde_json::json!({"type": "object"}),
            )),
        };
        let entries = vec![ee_mcp::trust::ManifestEntry {
            name: tool.tool.as_str(),
            schema_digest: tool.schema_digest.as_deref().unwrap_or_default(),
            category: tool.category.as_str(),
        }];
        let manifest = ee_mcp::trust::manifest_digest(&entries).expect("manifest digest");
        let identity = ee_mcp::trust::stdio_transport_identity(
            std::path::Path::new("/usr/bin/atlas"),
            &["--serve".to_string()],
            Some(std::path::Path::new("/work")),
            &[],
        );
        McpServerGrant::new_external(
            "mcp_server_external".to_string(),
            workspace,
            server.to_string(),
            identity,
            "2026-12-02T00:00:00Z".to_string(),
            vec![tool],
            manifest,
        )
        .expect("external grant")
    }

    #[test]
    fn fresh_workspace_is_undecided_with_no_grants_and_guidance() {
        let temp = tempfile::tempdir().unwrap();
        let root = workspace_root(temp.path());
        let base = temp.path().join("state");

        let overview =
            collect_at(&base, &root, &EditorSettings::default(), "sandbox backend missing")
                .expect("collect");

        assert!(!overview.trusted);
        assert!(overview.explicit_profiles.is_empty());
        assert!(overview.mcp_grants.is_empty());
        let text = render(&overview);
        assert!(text.contains("workspace: undecided"), "{text}");
        assert!(text.contains("safe-read profiles: none"), "{text}");
        assert!(text.contains("mcp server grants: (none)"), "{text}");
        assert!(text.contains("terminal sandbox backend: sandbox backend missing"), "{text}");
        assert!(
            text.contains("trust the workspace first: `ee do agent trust workspace grant`"),
            "{text}"
        );
    }

    #[test]
    fn trusted_workspace_reports_profiles_terminal_and_both_grant_kinds() {
        let temp = tempfile::tempdir().unwrap();
        let root = workspace_root(temp.path());
        let base = temp.path().join("state");

        let decision_store = WorkspaceTrustStore::at(&base, &root).expect("decision store");
        decision_store.set_decision(WorkspaceTrustDecision::Trusted).expect("trusted");
        decision_store.set_terminal_execution(true).expect("terminal");

        let mcp_store = McpTrustStore::at(&base, &root).expect("mcp store");
        mcp_store
            .add_grant(
                McpServerGrant::new(
                    "mcp_server_ee".to_string(),
                    *mcp_store.workspace(),
                    "ee".to_string(),
                    "stdio:ee --mcp-proxy".to_string(),
                    "2026-12-02T00:00:00Z".to_string(),
                    pinned_server_tools(ee_mcp::ToolTransport::Stdio),
                )
                .expect("builtin grant"),
            )
            .expect("grant written");
        mcp_store
            .add_grant(external_grant(*mcp_store.workspace(), "atlas"))
            .expect("external grant written");

        let overview =
            collect_at(&base, &root, &EditorSettings::default(), "sandbox ready").expect("collect");

        assert_eq!(overview.decision, "trusted");
        assert!(overview.trusted);
        assert!(overview.terminal);
        assert!(overview.explicit_profiles.is_empty());
        assert_eq!(overview.mcp_grants.len(), 2);
        let text = render(&overview);
        assert!(text.contains("workspace: trusted"), "{text}");
        assert!(text.contains("safe-read profiles: auto (follows workspace trust)"), "{text}");
        assert!(text.contains("terminal: simple execution granted"), "{text}");
        assert!(text.contains("server=ee origin=builtin transport=stdio:ee --mcp-proxy"), "{text}");
        assert!(text.contains("server=atlas origin=external"), "{text}");
        assert!(text.contains("(stale: no config entry)"), "{text}");
        assert!(
            text.contains(
                "remove the stale grant for `atlas`: \
`ee do agent trust mcp revoke --server atlas`"
            ),
            "{text}"
        );
        assert!(!text.contains("ee do agent trust grant"), "{text}");
    }

    #[test]
    fn external_grant_with_config_entry_is_not_stale() {
        let temp = tempfile::tempdir().unwrap();
        let root = workspace_root(temp.path());
        let base = temp.path().join("state");

        let mcp_store = McpTrustStore::at(&base, &root).expect("mcp store");
        mcp_store
            .add_grant(external_grant(*mcp_store.workspace(), "atlas"))
            .expect("grant written");

        let mut settings = EditorSettings::default();
        settings.mcp.servers.insert(
            "atlas".to_string(),
            McpServerSettings::Stdio {
                command: "mcp-server-fake".to_string(),
                args: vec!["--stdio".to_string()],
                env: BTreeMap::new(),
                cwd: None,
            },
        );

        let overview = collect_at(&base, &root, &settings, "sandbox ready").expect("collect");
        assert_eq!(overview.mcp_grants.len(), 1);
        assert!(!overview.mcp_grants[0].stale, "config entry keeps the grant live");
        let text = render(&overview);
        assert!(!text.contains("stale"), "{text}");
    }

    #[test]
    fn untrusted_workspace_keeps_stored_grants_visible_but_inert() {
        let temp = tempfile::tempdir().unwrap();
        let root = workspace_root(temp.path());
        let base = temp.path().join("state");

        let decision_store = WorkspaceTrustStore::at(&base, &root).expect("decision store");
        decision_store.set_decision(WorkspaceTrustDecision::Trusted).expect("trusted");
        decision_store.set_terminal_execution(true).expect("terminal");
        let mcp_store = McpTrustStore::at(&base, &root).expect("mcp store");
        mcp_store
            .add_grant(
                McpServerGrant::new(
                    "mcp_server_ee".to_string(),
                    *decision_store.workspace(),
                    "ee".to_string(),
                    "acp:ee".to_string(),
                    "2026-12-02T00:00:00Z".to_string(),
                    pinned_server_tools(ee_mcp::ToolTransport::Acp),
                )
                .expect("builtin grant"),
            )
            .expect("grant written");
        decision_store.set_decision(WorkspaceTrustDecision::Untrusted).expect("untrusted");

        let overview =
            collect_at(&base, &root, &EditorSettings::default(), "sandbox ready").expect("collect");
        let text = render(&overview);
        assert!(text.contains("workspace: untrusted"), "{text}");
        assert!(text.contains("server=ee origin=builtin"), "{text}");
        assert!(
            text.contains("trust the workspace first: `ee do agent trust workspace grant`"),
            "{text}"
        );
    }
}

//! `ee do agent serve`: headless remote-control host.
//!
//! This entrypoint never builds the editor: it resolves the same merged config
//! layers and `secret://` references as the editor, builds the shared launch
//! configs, and serves the pinned remote JSON-RPC protocol over stdio or WebSocket.
//!
//! Headless serving has no editor buffer/LSP surface, so it cannot bind the
//! interactive `ee --mcp-proxy` listener itself. An embedding editor that runs
//! this process beside its own proxy hands the listener over through
//! `EE_SERVE_MCP_PROXY_SOCKET` / `EE_SERVE_MCP_PROXY_TOKEN`; the resulting stdio
//! fallback entry is forwarded to every remote/harness session.

use std::io;
use std::path::PathBuf;
use std::sync::Arc;

use ee_agent_host::AgentConnectionOptions;
use ee_agent_remote::{RemoteHost, RemoteHostConfig, RemotePermissionMode};

/// Parent-facing handoff for an editor-owned proxy listener.
const SERVE_PROXY_SOCKET_ENV: &str = "EE_SERVE_MCP_PROXY_SOCKET";
const SERVE_PROXY_TOKEN_ENV: &str = "EE_SERVE_MCP_PROXY_TOKEN";
/// Child-facing names read by `ee --mcp-proxy`.
const PROXY_SOCKET_ENV: &str = "EE_MCP_PROXY_SOCKET";
const PROXY_TOKEN_ENV: &str = "EE_MCP_PROXY_TOKEN";

/// Builds the stdio `ee --mcp-proxy` fallback entry from an editor-owned
/// listener.
///
/// Headless `serve` has no editor buffer/LSP surface of its own, so it cannot
/// bind this listener. When an embedding editor launches `serve` beside its
/// proxy, it hands the socket and token over through
/// [`SERVE_PROXY_SOCKET_ENV`]/[`SERVE_PROXY_TOKEN_ENV`]; every remote/harness
/// session can then advertise the same fallback an interactive editor would.
fn proxy_stdio_fallback_from(
    socket: Option<&str>,
    token: Option<&str>,
) -> Option<ee_agent_protocol::McpServerStdio> {
    let socket = socket?.trim();
    let token = token?.trim();
    if socket.is_empty() || token.is_empty() {
        return None;
    }
    let command = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("ee"));
    Some(
        ee_agent_protocol::McpServerStdio::new("ee", command)
            .args(vec![String::from("--mcp-proxy")])
            .env(vec![
                ee_agent_protocol::EnvVariable::new(PROXY_SOCKET_ENV, socket),
                ee_agent_protocol::EnvVariable::new(PROXY_TOKEN_ENV, token),
            ]),
    )
}

/// Resolves `secret://` references for the serve-time web context.
///
/// Returns the configured web context plus every resolved secret value so the
/// remote host can redact it from logs and error output.
fn resolve_web_context_secrets(
    config: &ee_agent_host::AgentWebContextConfig,
    store: Option<&crate::secrets::SecretStore>,
) -> (Option<ee_agent_host::AgentWebContextConfig>, Vec<String>) {
    if !config.enabled {
        return (None, Vec::new());
    }
    let mut config = config.clone();
    let mut secrets = Vec::new();
    let resolve = |reference: Option<String>, label: &str| {
        let Some(reference) = reference else { return Ok::<_, String>(None) };
        let reference = crate::secrets::SecretReference::parse(&reference)
            .map_err(|_| format!("invalid {label}"))?;
        let store = store.ok_or_else(|| format!("{label}: secrets store unavailable"))?;
        let secret = store
            .get(reference.name())
            .map_err(|_| format!("{label}: secret could not be resolved"))?;
        Ok(Some(secret))
    };
    match resolve(
        config.provider_secret_reference.take(),
        "agents.web_context.provider_secret_reference",
    ) {
        Ok(Some(secret)) => {
            secrets.push(secret.to_string());
            config = config.with_search_authorization(secret);
        }
        Ok(None) => {}
        Err(error) => eprintln!("ee: warning: {error}; web search disabled"),
    }
    match resolve(
        config.browser_run_api_token_reference.take(),
        "agents.web_context.browser_run_api_token_reference",
    ) {
        Ok(Some(secret)) => {
            secrets.push(secret.to_string());
            config = config.with_browser_run_api_token(secret);
        }
        Ok(None) => {}
        Err(error) => eprintln!("ee: warning: {error}; Browser Run disabled"),
    }
    (Some(config), secrets)
}

/// Merges every redaction source for the remote host, newest source last.
fn serve_secret_values(
    launches: Vec<String>,
    mcp: Vec<String>,
    web_context: Vec<String>,
    proxy_token: Option<String>,
) -> Vec<String> {
    let mut values = launches;
    values.extend(mcp);
    values.extend(web_context);
    values.extend(proxy_token.filter(|token| !token.trim().is_empty()));
    values.sort();
    values.dedup();
    values
}

/// Resolved `ee do agent serve` options.
#[derive(Debug, Clone)]
pub(crate) struct ServeOptions {
    pub(crate) stdio: bool,
    pub(crate) listen: Option<std::net::SocketAddr>,
    pub(crate) token_file: Option<PathBuf>,
    pub(crate) static_dir: Option<PathBuf>,
    pub(crate) static_file: Option<PathBuf>,
    pub(crate) allow_remote: bool,
    pub(crate) allow_roots: Vec<PathBuf>,
    pub(crate) permission_mode: Option<String>,
    pub(crate) audit_log: Option<PathBuf>,
    pub(crate) session_log_dir: Option<PathBuf>,
    pub(crate) headless_elicitation: Option<String>,
}

/// Runs the serve command until the client closes or the listener fails.
///
/// # Errors
///
/// Returns an I/O error for invalid roots, missing agents, a missing token
/// file for `--listen`, runtime creation, or a transport failure.
pub(crate) fn run(serve: ServeOptions) -> io::Result<()> {
    let static_assets = validate_transport(&serve)?;
    let (config, options) = build_host_inputs(
        serve.allow_roots,
        serve.permission_mode,
        serve.audit_log,
        serve.session_log_dir,
        serve.headless_elicitation,
        None,
    )?;
    let listen = serve.listen;
    let token_file = serve.token_file;
    let allow_remote = serve.allow_remote;
    if listen.is_some() && token_file.is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "--listen requires --token-file (0600) so the socket is never unauthenticated",
        ));
    }
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    runtime.block_on(async move {
        let (host, _handler) = RemoteHost::headless_with_options(config, options).map_err(to_io)?;
        host.start().map_err(to_io)?;
        let result = match listen {
            Some(bind) => {
                let mut ws_options = ee_agent_remote::transport::WsServeOptions::new(
                    bind,
                    token_file.expect("checked above"),
                );
                ws_options.static_assets = static_assets;
                ws_options.idle_timeout = host.config().idle_timeout;
                ws_options.allow_non_loopback = allow_remote;
                let server =
                    ee_agent_remote::transport::WsServer::bind(ws_options).await.map_err(to_io)?;
                let addr = server.local_addr().map_err(io::Error::other)?;
                eprintln!(
                    "ee: agent serve listening on ws://{addr}/ws ({} agent(s), permission mode {})",
                    host.manager().agent_ids().len(),
                    host.config().permission_mode.as_str()
                );
                server.serve(host.clone()).await.map_err(to_io)
            }
            None => {
                eprintln!(
                    "ee: agent serve ready on stdio ({} agent(s), permission mode {})",
                    host.manager().agent_ids().len(),
                    host.config().permission_mode.as_str()
                );
                ee_agent_remote::transport::serve_stdio(host.clone()).await.map_err(to_io)
            }
        };
        host.shutdown().await;
        result
    })
}

/// Builds the shared headless host inputs for every remote surface.
///
/// Reuses the editor's merged config layers, workspace trust policy, and
/// `secret://` resolution. No network access happens here: registry downloads
/// are a setup-time operation, so a headless first run fails with guidance
/// instead of silently fetching.
///
/// # Errors
///
/// Returns an I/O error for invalid roots, missing agents, or a broken config.
/// Builds the same unified ACP permission policy the editor uses, from the
/// headless settings and canonical roots. Returns `None` when the workspace
/// identity or trust store is unavailable (the host then keeps its declarative
/// ruleset and fails closed for unresolved requests).
fn build_serve_acp_decider(
    settings: &crate::config::EditorSettings,
    roots: &[PathBuf],
    trust_root: &std::path::Path,
    trusted: bool,
) -> Option<Arc<dyn ee_agent_host::AcpPermissionDecider>> {
    let primary_root = std::fs::canonicalize(roots.first()?).ok()?;
    let trust_root = std::fs::canonicalize(trust_root).ok()?;
    let store = crate::policy::TrustStore::default_for(&trust_root).ok()?;
    let document = store.effective_at(std::time::SystemTime::now());
    let mut protected_paths = vec![store.path().to_path_buf()];
    if let Ok(vault) = crate::secrets::default_vault_path() {
        protected_paths.push(vault);
    }
    let inputs = crate::app::AcpPolicyInputs {
        workspace: crate::policy::WorkspaceIdentity::from_canonical_root_bytes(
            trust_root.as_os_str().as_encoded_bytes(),
        ),
        primary_root: primary_root.clone(),
        workspace_roots: roots.to_vec(),
        protected_paths,
        home: dirs::home_dir(),
        trusted,
        document,
        configured: settings.agents.permissions.clone().unwrap_or(serde_json::Value::Null),
        session: crate::policy::SessionPolicy::default(),
        safe_read_enabled: trusted,
        trusted_write_enabled: trusted,
        workspace_execute_enabled: trusted
            && crate::workspace_trust::WorkspaceTrustStore::default_for(&trust_root)
                .ok()
                .and_then(|store| store.terminal_execution().ok())
                .unwrap_or(false),
        workspace_execute_unrestricted: trusted
            && crate::workspace_trust::WorkspaceTrustStore::default_for(&trust_root)
                .ok()
                .and_then(|store| store.terminal_execution_unrestricted().ok())
                .unwrap_or(false),
        mcp_server_trust: trusted
            .then(|| {
                crate::mcp_trust::McpTrustStore::default_for(&trust_root)
                    .ok()
                    .and_then(|store| store.load().ok())
                    .map(|trust| {
                        crate::policy::merge_builtin_auto_follow(
                            &trust,
                            crate::policy::WorkspaceIdentity::from_canonical_root_bytes(
                                trust_root.as_os_str().as_encoded_bytes(),
                            ),
                        )
                    })
            })
            .flatten(),
        approval_modes: std::collections::BTreeMap::new(),
    };
    Some(Arc::new(inputs.build()))
}

pub(crate) fn build_host_inputs(
    allow_roots: Vec<PathBuf>,
    permission_mode: Option<String>,
    audit_log: Option<PathBuf>,
    session_log_dir: Option<PathBuf>,
    headless_elicitation: Option<String>,
    config_root: Option<&std::path::Path>,
) -> io::Result<(RemoteHostConfig, AgentConnectionOptions)> {
    let roots = resolve_roots(allow_roots)?;
    // Resolve from the explicit config root (harness) or the primary
    // workspace root so `--allow-root` selects the workspace `.ee.toml`
    // layers; an explicit `--config` overrides the search process-wide before
    // this call.
    let settings = crate::config::load_config(config_root.or(Some(&roots[0])));
    // Trust-bound resources always follow the config root, never the isolated
    // run root the harness serves from.
    let trust_root = match config_root {
        Some(root) => {
            crate::workspace_root::resolve_existing_workspace_root(root).map_err(|error| {
                io::Error::new(
                    error.kind(),
                    format!("invalid config root {}: {error}", root.display()),
                )
            })?
        }
        None => roots[0].clone(),
    };
    let elicitation = match headless_elicitation.as_deref() {
        Some(value) => ee_agent_remote::HeadlessElicitationPolicy::parse(value)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?,
        None => ee_agent_remote::HeadlessElicitationPolicy::default(),
    };
    let mode = resolve_mode(
        permission_mode.as_deref().or(settings.agents.remote_permission_mode.as_deref()),
    );
    {
        // Migrate legacy saved ACP permits into the unified trust document
        // before the decider snapshot is built. No second rules engine exists.
        let saved = crate::app::agent_pane::acp_permission_store(&trust_root, None);
        if let Some(store) = saved.as_deref() {
            crate::app::agent_pane::import_legacy_acp_permissions(
                store,
                crate::config::xi_core_config_dir().as_deref(),
            );
        }
    }
    let workspace_policy = crate::workspace_trust::workspace_secret_policy(&trust_root);
    let workspace_trusted =
        workspace_policy == crate::secrets::resolve::WorkspaceRefPolicy::Resolve;
    let acp_permission_decider =
        build_serve_acp_decider(&settings, &roots, &trust_root, workspace_trusted);
    let workspace_memory = settings.agents.workspace_memory.to_host_config(roots.clone());
    let mut reference_roots = std::collections::BTreeMap::new();
    for (name, source) in &settings.agents.references {
        if settings.agents.workspace_references.contains(name) && !workspace_trusted {
            eprintln!("ee: warning: reference `{name}` skipped: workspace is not trusted");
            continue;
        }
        match source {
            crate::config::AgentReferenceSettings::Local(path) => {
                // Relative references resolve against the served root so a
                // harness run cannot read the real workspace through config.
                let path = if path.is_absolute() { path.clone() } else { roots[0].join(path) };
                match std::fs::canonicalize(&path) {
                    Ok(canonical) if canonical.is_dir() => {
                        reference_roots.insert(name.clone(), canonical);
                    }
                    Ok(_) => {
                        eprintln!(
                            "ee: warning: reference `{name}` is not a directory: {}",
                            path.display()
                        );
                    }
                    Err(error) => {
                        eprintln!("ee: warning: reference `{name}` unavailable: {error}");
                    }
                }
            }
            // Headless serving never clones remote references at request
            // time; the editor owns the bounded reference cache.
            crate::config::AgentReferenceSettings::Remote { .. } => {
                eprintln!(
                    "ee: warning: remote reference `{name}` is not available to headless serve"
                );
            }
        }
    }
    let terminal_sandbox = match settings.agents.sandbox.terminal.mode {
        crate::config::TerminalSandboxMode::Off => None,
        _ => Some(settings.agents.sandbox.terminal.policy()),
    };
    let store = match crate::secrets::SecretStore::default() {
        Ok(store) => Some(store),
        Err(error) => {
            eprintln!("ee: warning: secrets store unavailable: {error}");
            None
        }
    };
    let (web_context, web_context_secret_values) =
        resolve_web_context_secrets(&settings.agents.web_context, store.as_ref());
    // Forward configured external MCP servers to every remote/harness session.
    // Workspace-layer entries stay inert until the workspace is trusted, and
    // agents that support ACP-native MCP-over-ACP receive opaque host-mediated
    // server ids so resolved env/header values never leave this process.
    let agent_sandbox = crate::agent_launch::AgentSandboxResolution::from_settings(
        roots.first().map(PathBuf::as_path),
        &settings.agents.sandbox.agent_process,
    );
    let mcp_sandbox = agent_sandbox.mcp_process_sandbox();
    let trust_identity = crate::policy::WorkspaceIdentity::from_canonical_root_bytes(
        trust_root.as_os_str().as_encoded_bytes(),
    );
    let mcp_trust = if workspace_trusted {
        crate::mcp_trust::McpTrustStore::default_for(&trust_root)
            .ok()
            .and_then(|store| store.load().ok())
            .map(|trust| crate::policy::merge_builtin_auto_follow(&trust, trust_identity))
    } else {
        None
    };
    let mut mcp_secret_values = Vec::new();
    let mut mcp_servers = Vec::new();
    let mut mcp_pool_configs = std::collections::BTreeMap::new();
    for (id, server_settings) in &settings.mcp.servers {
        if settings.mcp.workspace_servers.contains(id) && !workspace_trusted {
            eprintln!("ee: warning: mcp server `{id}` skipped: workspace is not trusted");
            continue;
        }
        match crate::mcp_resolver::resolve_mcp_values(
            id,
            server_settings,
            store.as_ref(),
            workspace_policy,
        ) {
            Ok(server) => {
                extend_mcp_secret_values(&server, &mut mcp_secret_values);
                if let Ok(config) = crate::mcp_resolver::mcp_client_config(&server) {
                    mcp_pool_configs.insert(server.id.clone(), config);
                } else {
                    eprintln!(
                        "ee: warning: mcp server {:?} cannot join the shared pool",
                        server.id
                    );
                }
                if let Some(entry) = crate::app::agents_mcp::forward_entry(
                    &server,
                    mcp_trust.as_ref(),
                    mcp_sandbox.as_ref(),
                ) {
                    mcp_servers.push(entry);
                }
            }
            Err(error) => {
                eprintln!("ee: warning: mcp server `{id}` skipped: {error}");
            }
        }
    }
    // Share one long-lived external MCP client across every remote/harness
    // agent connection. Without this each connection spawns its own stdio
    // server child for the same configured server.
    let mcp_pool = if mcp_pool_configs.is_empty() {
        None
    } else {
        crate::agent_launch::apply_mcp_process_sandbox(
            &mut mcp_pool_configs,
            &settings.agents.sandbox.agent_process,
            Some(&trust_root),
        );
        let (events_tx, _events_rx) = tokio::sync::mpsc::unbounded_channel();
        Some(std::sync::Arc::new(ee_mcp::McpClientManager::new(mcp_pool_configs, events_tx)))
    };
    let launches = crate::agent_launch::resolve_agent_launches(
        &settings.agents.servers,
        &settings.agents.workspace_servers,
        workspace_trusted,
        store.as_ref(),
        workspace_policy,
        &agent_sandbox,
    );
    let mut launches = launches;
    crate::agent_launch::apply_approval_classifier_settings(
        &mut launches,
        &settings.agents.servers,
        &settings.agents.approval,
    );
    crate::agent_launch::apply_provider_runtime_settings(
        &mut launches,
        &settings.agents.servers,
        settings.agents.worktree_isolation,
        settings.agents.keep_worktrees,
    );
    crate::agent_launch::apply_rubber_duck_settings(
        &mut launches,
        &settings.agents.servers,
        &settings.agents.rubber_duck,
    );
    for (id, message) in &launches.failures {
        eprintln!("ee: warning: agent `{id}` launch aborted: {message}");
    }
    if launches.agents.is_empty() {
        if let Some((id, message)) = launches.failures.iter().next() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("agent `{id}` launch aborted: {message}"),
            ));
        }
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "no agents configured: add [agents.servers.<id>] to ee config or run `ee agent setup`",
        ));
    }
    let prompt_delivery_agents: std::collections::BTreeSet<String> = launches
        .agents
        .iter()
        .filter(|(_, process)| supports_prompt_delivery(&process.command))
        .map(|(id, _)| id.clone())
        .collect();

    let (ee_proxy_stdio_fallback, proxy_token_secret) = if settings.mcp.proxy.enabled {
        let socket = std::env::var(SERVE_PROXY_SOCKET_ENV).ok();
        let token = std::env::var(SERVE_PROXY_TOKEN_ENV).ok();
        let secret = token.as_deref().filter(|token| !token.trim().is_empty()).map(str::to_string);
        (proxy_stdio_fallback_from(socket.as_deref(), token.as_deref()), secret)
    } else {
        (None, None)
    };

    let config = RemoteHostConfig {
        agents: launches.agents,
        acp_permission_decider,
        read_only_modes: settings.agents.read_only_modes.clone(),
        prompt_delivery_agents,
        permission_mode: mode,
        allowed_roots: roots,
        terminal_sandbox,
        reference_roots,
        elicitation,
        workspace_memory,
        ee_proxy_enabled: settings.mcp.proxy.enabled,
        ee_proxy_stdio_fallback,
        mcp_servers,
        mcp_pool,
        mcp_server_allowlists: settings
            .agents
            .servers
            .iter()
            .filter_map(|(id, server)| {
                server
                    .mcp_servers
                    .as_ref()
                    .map(|servers| (id.clone(), servers.iter().cloned().collect()))
            })
            .collect(),
        secret_values: serve_secret_values(
            launches.secret_values,
            mcp_secret_values,
            web_context_secret_values,
            proxy_token_secret,
        ),
        default_agent: settings.agents.default_agent.clone(),
        external_critic_agent: settings.agents.rubber_duck.external_agent_id.clone(),
        web_context_enabled: settings.agents.web_context.enabled,
        web_context,
        protocols: settings
            .agents
            .servers
            .iter()
            .map(|(id, server)| (id.clone(), server.protocol.preference()))
            .collect(),
        audit_path: audit_log.or_else(default_audit_path),
        session_log_dir,
        ..RemoteHostConfig::default()
    };
    let options = AgentConnectionOptions {
        max_concurrent_prompts: settings.agents.max_concurrent_prompts,
        mcp_sandbox: mcp_sandbox.map(Arc::new),
        ..AgentConnectionOptions::default()
    };
    Ok((config, options))
}

/// WebSocket-only flags are rejected instead of silently ignored on
/// stdio, the two transports are mutually exclusive, and at most one static
/// source is selected.
fn validate_transport(
    serve: &ServeOptions,
) -> io::Result<Option<ee_agent_remote::transport::StaticAssets>> {
    if serve.stdio && serve.listen.is_some() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "choose either --stdio or --listen, not both",
        ));
    }
    if serve.listen.is_none() {
        if serve.token_file.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "--token-file requires --listen",
            ));
        }
        if serve.static_dir.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "--static-dir requires --listen",
            ));
        }
        if serve.static_file.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "--static-file requires --listen",
            ));
        }
        if serve.allow_remote {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "--allow-remote requires --listen",
            ));
        }
    }
    match (&serve.static_dir, &serve.static_file) {
        (Some(_), Some(_)) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "choose either --static-dir or --static-file, not both",
        )),
        (Some(dir), None) => {
            Ok(Some(ee_agent_remote::transport::StaticAssets::Directory(dir.clone())))
        }
        (None, Some(file)) => {
            Ok(Some(ee_agent_remote::transport::StaticAssets::File(file.clone())))
        }
        (None, None) => Ok(None),
    }
}

fn resolve_roots(allow_roots: Vec<PathBuf>) -> io::Result<Vec<PathBuf>> {
    let roots = if allow_roots.is_empty() { vec![std::env::current_dir()?] } else { allow_roots };
    let mut canonical = Vec::with_capacity(roots.len());
    for root in roots {
        let root =
            crate::workspace_root::resolve_existing_workspace_root(&root).map_err(|error| {
                io::Error::new(
                    error.kind(),
                    format!("invalid --allow-root {}: {error}", root.display()),
                )
            })?;
        if !root.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("--allow-root {} is not a directory", root.display()),
            ));
        }
        if !canonical.contains(&root) {
            canonical.push(root);
        }
    }
    Ok(canonical)
}

fn resolve_mode(value: Option<&str>) -> RemotePermissionMode {
    match value {
        Some(value) => match RemotePermissionMode::parse(value) {
            Ok(mode) => mode,
            Err(error) => {
                // Fail closed to `ask`: surface every approval rather than
                // widening authority on a typo.
                eprintln!("ee: warning: {error}; using ask");
                RemotePermissionMode::Ask
            }
        },
        None => RemotePermissionMode::default(),
    }
}

fn default_audit_path() -> Option<PathBuf> {
    dirs::state_dir().or_else(dirs::config_dir).map(|dir| dir.join("ee").join("remote-audit.jsonl"))
}

/// Built-in ee providers implement the ee prompt-delivery extension; external
/// ACP agents keep the conservative `already_active` refusal.
fn supports_prompt_delivery(command: &str) -> bool {
    let path = PathBuf::from(command);
    let stem = path.file_stem().and_then(|stem| stem.to_str()).unwrap_or(command);
    matches!(stem, "ee-agent-opencode" | "ee-agent-openrouter")
}

fn to_io(error: ee_agent_remote::RemoteError) -> io::Error {
    io::Error::other(error.to_string())
}

/// Collects values that must be redacted from headless diagnostics.
///
/// Secret-like keys contribute their resolved values, and every value stored
/// under `secret://`/`${SECRET_VAR}` resolution contributes regardless of the
/// key name (a non-secret-looking header can still carry a resolved secret).
fn extend_mcp_secret_values(
    server: &crate::mcp_resolver::ResolvedMcpServer,
    out: &mut Vec<String>,
) {
    for (name, value) in server.env.iter().chain(server.headers.iter()) {
        if ee_agent_host::redact::is_secret_key(name) {
            out.push(value.clone());
        }
    }
    out.extend(server.secrets.iter().cloned());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_secret_redaction_includes_resolved_under_non_secret_keys() {
        let server = crate::mcp_resolver::ResolvedMcpServer {
            id: String::from("atlas"),
            settings: crate::config::McpServerSettings::Stdio {
                command: String::from("atlas"),
                args: Vec::new(),
                env: Default::default(),
                cwd: None,
            },
            env: std::collections::BTreeMap::from([(
                String::from("API_TOKEN"),
                String::from("secret-value"),
            )]),
            headers: std::collections::BTreeMap::from([(
                String::from("X-Plain"),
                String::from("not-secret"),
            )]),
            secrets: vec![String::from("resolved-template-value")],
        };
        let mut values = Vec::new();
        extend_mcp_secret_values(&server, &mut values);
        assert!(values.iter().any(|value| value == "secret-value"));
        assert!(
            values.iter().any(|value| value == "resolved-template-value"),
            "resolved references must be redacted under non-secret keys"
        );
        assert!(!values.iter().any(|value| value == "not-secret"));
    }

    #[test]
    fn unknown_permission_modes_fall_back_to_ask() {
        assert_eq!(resolve_mode(Some("nonsense")), RemotePermissionMode::Ask);
        assert_eq!(resolve_mode(Some("deny")), RemotePermissionMode::Deny);
        assert_eq!(resolve_mode(None), RemotePermissionMode::Ask);
    }

    #[test]
    fn prompt_delivery_is_derived_from_builtin_provider_commands() {
        assert!(supports_prompt_delivery("ee-agent-opencode"));
        assert!(supports_prompt_delivery("/usr/local/bin/ee-agent-openrouter"));
        assert!(!supports_prompt_delivery("gemini"));
        assert!(!supports_prompt_delivery("custom-ee-agent-openrouter-wrapper"));
    }

    #[test]
    fn roots_are_canonicalized_and_missing_roots_fail() {
        let dir = tempfile::tempdir().expect("tempdir");
        let roots = resolve_roots(vec![dir.path().to_path_buf()]).expect("roots");
        assert_eq!(roots.len(), 1);
        assert!(roots[0].is_absolute());
        assert!(resolve_roots(vec![dir.path().join("missing")]).is_err());
    }

    fn options(stdio: bool, listen: Option<std::net::SocketAddr>) -> ServeOptions {
        ServeOptions {
            stdio,
            listen,
            token_file: None,
            static_dir: None,
            static_file: None,
            allow_remote: false,
            allow_roots: Vec::new(),
            permission_mode: None,
            audit_log: None,
            session_log_dir: None,
            headless_elicitation: None,
        }
    }

    #[test]
    fn transport_flags_are_validated_instead_of_ignored() {
        let addr: std::net::SocketAddr = "127.0.0.1:8787".parse().expect("addr");
        assert!(validate_transport(&options(false, None)).is_ok());
        assert!(validate_transport(&options(true, None)).is_ok());
        assert!(validate_transport(&options(true, Some(addr))).is_err());

        let mut token_only = options(false, None);
        token_only.token_file = Some(PathBuf::from("/tmp/token"));
        assert!(validate_transport(&token_only).is_err());

        let mut static_only = options(false, None);
        static_only.static_dir = Some(PathBuf::from("/tmp/dist"));
        assert!(validate_transport(&static_only).is_err());

        let mut remote_only = options(false, None);
        remote_only.allow_remote = true;
        assert!(validate_transport(&remote_only).is_err());
    }

    #[test]
    fn static_file_is_listen_only_and_excludes_static_dir() {
        let addr: std::net::SocketAddr = "127.0.0.1:8787".parse().expect("addr");

        let mut file_without_listen = options(false, None);
        file_without_listen.static_file = Some(PathBuf::from("/tmp/ee_web_bundle.html"));
        assert!(validate_transport(&file_without_listen).is_err());

        let mut file = options(false, Some(addr));
        file.static_file = Some(PathBuf::from("/tmp/ee_web_bundle.html"));
        assert!(matches!(
            validate_transport(&file),
            Ok(Some(ee_agent_remote::transport::StaticAssets::File(_)))
        ));

        let mut dir = options(false, Some(addr));
        dir.static_dir = Some(PathBuf::from("/tmp/dist"));
        assert!(matches!(
            validate_transport(&dir),
            Ok(Some(ee_agent_remote::transport::StaticAssets::Directory(_)))
        ));

        let mut both = options(false, Some(addr));
        both.static_dir = Some(PathBuf::from("/tmp/dist"));
        both.static_file = Some(PathBuf::from("/tmp/ee_web_bundle.html"));
        assert!(validate_transport(&both).is_err());
    }

    #[test]
    fn subdirectory_roots_resolve_to_the_repository_and_deduplicate() {
        let temp = tempfile::tempdir().expect("tempdir");
        let repo = temp.path().join("repo");
        let sub = repo.join("sub");
        std::fs::create_dir_all(sub.join("nested")).unwrap();
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        let root = std::fs::canonicalize(&repo).unwrap();

        let roots = resolve_roots(vec![sub.join("nested")]).expect("subdir root");
        assert_eq!(roots, vec![root.clone()], "serve from a subdir shares the git root");

        let deduped = resolve_roots(vec![sub, repo.clone()]).expect("deduped roots");
        assert_eq!(deduped, vec![root], "root and subdir are one workspace, never two");
    }

    #[test]
    fn default_serve_root_uses_the_process_directory() {
        let temp = tempfile::tempdir().expect("tempdir");
        let repo = temp.path().join("repo");
        let sub = repo.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        let root = std::fs::canonicalize(&repo).unwrap();

        let _cwd_lock = crate::config::test_cwd_lock().lock().unwrap();
        let _restore = crate::tests::helpers::CurrentDirGuard::capture();
        std::env::set_current_dir(&sub).unwrap();
        let roots = resolve_roots(Vec::new()).expect("default root");
        assert_eq!(roots, vec![root]);
    }

    #[test]
    fn web_context_references_and_proxy_token_join_the_redaction_set() {
        use crate::secrets::SecretName;
        use crate::secrets::test_support::{StoredKeychain, test_binding};

        let temp = tempfile::tempdir().expect("tempdir");
        let store = crate::secrets::SecretStore::new(
            Box::new(StoredKeychain::new()),
            test_binding(),
            temp.path().join("vault.json"),
        );
        store
            .set(
                &SecretName::new("web-provider").unwrap(),
                &zeroize::Zeroizing::new(String::from("provider-secret")),
            )
            .unwrap();
        store
            .set(
                &SecretName::new("browser-token").unwrap(),
                &zeroize::Zeroizing::new(String::from("browser-secret")),
            )
            .unwrap();
        let mut config = ee_agent_host::AgentWebContextConfig::default();
        config.enabled = true;
        config.provider_secret_reference = Some(String::from("secret://web-provider"));
        config.browser_run_api_token_reference = Some(String::from("secret://browser-token"));
        let (resolved, secrets) = resolve_web_context_secrets(&config, Some(&store));
        let resolved = resolved.expect("enabled web context");
        assert!(resolved.provider_secret_reference.is_none());
        assert!(resolved.browser_run_api_token_reference.is_none());
        assert!(secrets.contains(&String::from("provider-secret")), "{secrets:?}");
        assert!(secrets.contains(&String::from("browser-secret")), "{secrets:?}");

        let merged = serve_secret_values(
            vec![String::from("agent-env-secret")],
            vec![String::from("mcp-header-secret")],
            secrets,
            Some(String::from("proxy-token")),
        );
        for expected in [
            "agent-env-secret",
            "mcp-header-secret",
            "provider-secret",
            "browser-secret",
            "proxy-token",
        ] {
            assert!(merged.contains(&String::from(expected)), "{merged:?}");
        }
        assert_eq!(merged, {
            let mut copy = merged.clone();
            copy.sort();
            copy.dedup();
            copy
        });
    }

    #[test]
    fn proxy_fallback_handoff_requires_socket_and_token() {
        assert!(proxy_stdio_fallback_from(None, Some("token")).is_none());
        assert!(proxy_stdio_fallback_from(Some("/tmp/proxy.sock"), None).is_none());
        assert!(proxy_stdio_fallback_from(Some("  "), Some("token")).is_none());

        let server = proxy_stdio_fallback_from(Some("/tmp/proxy.sock"), Some("token"))
            .expect("fallback entry");
        assert_eq!(server.name, "ee");
        assert!(server.args.iter().any(|arg| arg == "--mcp-proxy"));
        let socket = server
            .env
            .iter()
            .find(|variable| variable.name == PROXY_SOCKET_ENV)
            .expect("socket env");
        assert_eq!(socket.value, "/tmp/proxy.sock");
        let token =
            server.env.iter().find(|variable| variable.name == PROXY_TOKEN_ENV).expect("token env");
        assert_eq!(token.value, "token");
    }
}

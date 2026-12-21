//! `impl App` methods: MCP pane state and commands.
use super::*;

impl App {
    pub(in crate::app) fn mcp_servers_configured(&self) -> bool {
        !self.config.mcp.servers.is_empty() || self.config.mcp.proxy.enabled
    }

    /// Resolves configured MCP servers, failing closed per server when
    /// references cannot resolve (missing store, denied workspace trust,
    /// malformed reference, or missing/foreign secret). Failed servers are
    /// recorded in the pane state and skipped. Resolved bare secret values
    /// feed stderr/diagnostic redaction. Literal-only servers never touch
    /// the store.
    pub(crate) fn resolve_mcp_servers(&mut self) -> Vec<ResolvedMcpServer> {
        let workspace_refs = self.workspace_secret_ref_policy();
        let servers: Vec<(String, crate::config::McpServerSettings)> = self
            .config
            .mcp
            .servers
            .iter()
            .filter(|(id, _)| {
                self.workspace_trusted() || !self.config.mcp.workspace_servers.contains(*id)
            })
            .map(|(id, settings)| (id.clone(), settings.clone()))
            .collect();
        if !self.workspace_trusted() {
            for id in &self.config.mcp.workspace_servers {
                if self.config.mcp.servers.contains_key(id) {
                    let entry = self.agents.mcp.servers.entry(id.clone()).or_default();
                    entry.state = McpServerState::Failed;
                    entry.error = Some(String::from(
                        "workspace-defined MCP server requires `ee trust workspace grant`",
                    ));
                }
            }
        }
        let needs_store = servers
            .iter()
            .any(|(_, settings)| crate::secrets::resolve::mcp_server_has_references(settings));
        let mut secrets = Vec::new();
        let mut failures = Vec::new();
        let resolved = {
            let store = if needs_store { self.agents.secret_store() } else { None };
            servers
                .into_iter()
                .filter_map(|(id, settings)| {
                    match resolve_mcp_values(&id, &settings, store, workspace_refs) {
                        Ok(server) => {
                            secrets.extend(server.secrets.iter().cloned());
                            Some(server)
                        }
                        Err(error) => {
                            failures.push((id, error));
                            None
                        }
                    }
                })
                .collect::<Vec<_>>()
        };
        for (id, error) in failures {
            eprintln!("ee: warning: mcp server `{id}` disabled: {error}");
            let entry = self.agents.mcp.servers.entry(id).or_default();
            entry.state = McpServerState::Failed;
            entry.error = Some(error);
        }
        self.agents.extend_resolved_secrets(secrets);
        resolved
    }

    /// Resolved `session/new` MCP entries for one agent.
    ///
    /// The host-local grant snapshot is reloaded for every call so a revoked
    /// grant or an untrusted workspace drops the forwarded manifest from the
    /// next session. A configured per-agent allowlist restricts external
    /// servers; the built-in `ee` proxy is attached separately.
    pub(crate) fn mcp_forward_entries(&mut self, agent_id: &str) -> Vec<McpServer> {
        self.refresh_trust_if_changed();
        let trust = self.effective_mcp_server_trust();
        let allowed =
            self.config.agents.servers.get(agent_id).and_then(|server| server.mcp_servers.clone());
        let resolved = self.resolve_mcp_servers();
        if let Some(allowed) = &allowed {
            for id in allowed {
                if !resolved.iter().any(|server| &server.id == id) {
                    eprintln!(
                        "ee: warning: agents.servers.{agent_id}.mcp_servers names `{id}`, but no effective MCP server has that id"
                    );
                }
            }
        }
        let sandbox = self.resolved_agent_process_sandbox().mcp_process_sandbox();
        resolved
            .iter()
            .filter(|server| allowed.as_ref().is_none_or(|ids| ids.contains(&server.id)))
            .filter_map(|server| forward_entry(server, trust.as_ref(), sandbox.as_ref()))
            .collect()
    }

    /// Creates the MCP host bridge on first use (lazy; starts no process
    /// until the worker's `StartAll` runs).
    pub(super) fn ensure_mcp_host(&mut self) {
        if self.agents.mcp.host.is_some() {
            return;
        }
        let resolved = self.resolve_mcp_servers();
        let raw: BTreeMap<String, ee_mcp::RawMcpServerSettings> = resolved
            .iter()
            .map(|server| (server.id.clone(), raw_server_settings(server)))
            .collect();
        let configs = match ee_mcp::config::resolve_server_configs(raw) {
            Ok(mut configs) => {
                let workspace = self.primary_workspace_root();
                crate::agent_launch::apply_mcp_process_sandbox(
                    &mut configs,
                    &self.config.agents.sandbox.agent_process,
                    workspace.as_deref(),
                );
                configs
            }
            Err(error) => {
                self.agents.mcp.error = Some(format!("invalid mcp config: {error}"));
                return;
            }
        };
        let proxy = if self.config.mcp.proxy.enabled {
            Some(ProxyInfo { socket_path: proxy_socket_path(), token: proxy_token() })
        } else {
            None
        };
        self.agents.mcp.proxy = proxy.clone();
        let (events_tx, events_rx) = tokio_mpsc::unbounded_channel();
        let manager = Arc::new(McpClientManager::new(configs, events_tx));
        self.agents.mcp.shared_manager = Some(manager.clone());
        let bridge =
            McpHostBridge::new(manager.clone(), events_rx, proxy, self.agents.bridge_tx.clone());
        #[cfg(test)]
        for (id, factory) in &self.agents.mcp.test_fake_transports {
            bridge.install_fake(id, factory.clone());
        }
        self.agents.mcp.host = Some(bridge);
        if let Some(host) = &self.agents.host {
            host.manager.set_mcp_pool(Some(manager));
        }
    }

    /// Starts the MCP host lazily when the pane opens and servers exist.
    pub(in crate::app) fn start_mcp_servers(&mut self) {
        if !self.mcp_servers_configured() {
            return;
        }
        self.ensure_mcp_host();
        if let Some(host) = &self.agents.mcp.host {
            for id in &host.server_ids {
                self.agents.mcp.servers.entry(id.clone()).or_default();
            }
            host.start_all();
        }
    }

    /// Drains MCP host events into the pane state.
    pub(in crate::app) fn pump_mcp_events(&mut self) {
        let events = {
            let Some(host) = &mut self.agents.mcp.host else {
                return;
            };
            let mut events = Vec::new();
            while let Ok(event) = host.events.try_recv() {
                events.push(event);
            }
            events
        };
        for event in events {
            self.handle_mcp_event(event);
        }
    }

    pub(super) fn handle_mcp_event(&mut self, event: McpEvent) {
        match event {
            McpEvent::ServerState { server_id, state } => {
                let server = self.agents.mcp.servers.entry(server_id).or_default();
                server.state = state;
                match state {
                    McpServerState::Failed => {
                        if server.error.is_none() {
                            server.error =
                                Some(String::from("connection failed; retrying in background"));
                        }
                    }
                    McpServerState::Ready => server.error = None,
                    _ => {}
                }
                // Non-fatal: MCP health never blocks the ACP chat.
            }
            McpEvent::Discovery { server_id, snapshot } => {
                let server = self.agents.mcp.servers.entry(server_id.clone()).or_default();
                server.apply_discovery(&snapshot);
                server.error = None;
                // Prime the tool metadata for the browse picker.
                if let Some(host) = &self.agents.mcp.host {
                    let reply = host.list_tools();
                    self.agents.mcp.pending_tools.insert(server_id, reply);
                }
            }
            McpEvent::Elicitation(handle) => {
                self.present_mcp_elicitation(handle);
            }
            McpEvent::Diagnostics { server_id, message } => {
                if let Some(server) = self.agents.mcp.servers.get_mut(&server_id) {
                    server.error = Some(message);
                }
            }
            McpEvent::ToolListChanged { server_id } => {
                if let Some(host) = &self.agents.mcp.host {
                    host.refresh_registry(&server_id);
                    let reply = host.list_tools();
                    self.agents.mcp.pending_tools.insert(server_id, reply);
                }
            }
            McpEvent::ResourceListChanged { server_id } => {
                if let Some(host) = &self.agents.mcp.host {
                    host.refresh_registry(&server_id);
                }
            }
            McpEvent::PromptListChanged { server_id } => {
                if let Some(host) = &self.agents.mcp.host {
                    host.refresh_registry(&server_id);
                }
            }
            _ => {}
        }
    }

    /// Polls pending MCP replies (browse lists, prompt fetches, tool lists).
    pub(in crate::app) fn pump_mcp_replies(&mut self) {
        // External trust inspect/re-trust results.
        if let Some((server, grant, reply)) = self.agents.mcp.pending_trust.take() {
            match reply.try_recv() {
                Ok(Ok(report)) => {
                    let lines = report.lines();
                    if let Some(active) = self.agents.active_thread_index() {
                        for line in lines {
                            self.agents.threads[active].push_system(line);
                        }
                    }
                    self.refresh_trust_if_changed();
                    if grant {
                        // A re-pin changes the forwarded manifest; a plain
                        // inspect must not restart live connections.
                        self.reload_mcp_host();
                    }
                    self.backend.status_message = Some(format!(
                        "mcp {server} {}: trusted={} mode={} pins={}",
                        if grant { "re-trusted" } else { "inspected" },
                        report.trusted,
                        report.mode.as_str(),
                        report.pinned_tools
                    ));
                }
                Ok(Err(error)) => {
                    if let Some(active) = self.agents.active_thread_index() {
                        self.agents.threads[active].push_system(format!("mcp {server}: {error}"));
                    }
                    self.backend.status_message = Some(format!("mcp {server}: {error}"));
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.backend.status_message =
                        Some(format!("mcp {server}: trust task ended without a result"));
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    self.agents.mcp.pending_trust = Some((server, grant, reply));
                }
            }
        }

        // Per-server tool metadata refreshes.
        let tools = std::mem::take(&mut self.agents.mcp.pending_tools);
        for (server_id, reply) in tools {
            match reply.try_recv() {
                Ok(Ok(keys)) => {
                    if let Some(server) = self.agents.mcp.servers.get_mut(&server_id) {
                        server.tools = keys;
                    }
                }
                Ok(Err(error)) => {
                    if let Some(server) = self.agents.mcp.servers.get_mut(&server_id) {
                        server.error = Some(error);
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    self.agents.mcp.pending_tools.insert(server_id, reply);
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    if let Some(server) = self.agents.mcp.servers.get_mut(&server_id) {
                        server.error = Some(String::from("MCP tool metadata channel closed"));
                    }
                }
            }
        }

        // Tools browse list.
        if let Some(reply) = self.agents.mcp.pending_browse_tools.take() {
            match reply.try_recv() {
                Ok(Ok(keys)) => {
                    if let Some(browse) = &mut self.agents.mcp.browse
                        && browse.kind == McpBrowseKind::Tools
                    {
                        browse.items = keys
                            .into_iter()
                            .map(|key| McpBrowseItem {
                                label: key.clone(),
                                insert: key,
                                detail: None,
                            })
                            .collect();
                        browse.loading = false;
                        browse.selected = 0;
                    }
                }
                Ok(Err(error)) => {
                    if let Some(browse) = &mut self.agents.mcp.browse {
                        browse.loading = false;
                        browse.error = Some(error);
                    }
                }
                Err(_) => self.agents.mcp.pending_browse_tools = Some(reply),
            }
        }

        let Some(browse) = &mut self.agents.mcp.browse else {
            return;
        };

        // Prompt/resource browse lists.
        if browse.loading
            && let Some(receiver) = browse.pending_list.as_ref()
        {
            match receiver.try_recv() {
                Ok(Ok(values)) => {
                    browse.pending_list = None;
                    browse.items = values
                        .into_iter()
                        .filter_map(|value| browse_item_from_value(&browse.kind, value))
                        .collect();
                    browse.loading = false;
                    browse.selected = 0;
                }
                Ok(Err(error)) => {
                    browse.pending_list = None;
                    browse.loading = false;
                    browse.error = Some(error);
                }
                Err(_) => {
                    // Still in flight; poll again next pump.
                }
            }
        }

        // Prompt content fetches: insert on success, report failures, and
        // never leave a dead receiver attached.
        if let Some(pending) = browse.pending_get.as_ref() {
            match pending.try_recv() {
                Ok(Ok(text)) => {
                    browse.pending_get = None;
                    self.agents_mcp_insert(&text);
                }
                Ok(Err(error)) => {
                    browse.pending_get = None;
                    browse.error = Some(error);
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    browse.pending_get = None;
                    browse.error = Some(String::from("MCP prompt fetch channel closed"));
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
    }

    /// `/mcp [tools|prompts|resources|close]` — health detail and
    /// browse pickers.
    pub(in crate::app) fn agents_mcp_command(&mut self, tail: &str) {
        if !self.config.agents.enabled {
            self.backend.status_message = Some(self.agents_status_message());
            return;
        }
        if !self.mcp_servers_configured() {
            self.backend.status_message = Some(String::from(
                "no MCP servers configured; run `ee agent mcp add <id> --command <bin>` or edit the user config",
            ));
            return;
        }
        if self.agents.layout == AgentPaneLayout::Closed {
            self.agents.layout = AgentPaneLayout::Full;
        }
        self.enter_agent_focus();
        self.start_mcp_servers();
        let mut parts = tail.split_whitespace();
        let command = parts.next().unwrap_or_default();
        let kind = match command {
            "" => {
                self.mcp_health_notice();
                return;
            }
            "tools" => Some(McpBrowseKind::Tools),
            "prompts" => Some(McpBrowseKind::Prompts),
            "resources" => Some(McpBrowseKind::Resources),
            "close" => {
                self.agents.mcp.browse = None;
                self.backend.status_message = Some(String::from("mcp browse closed"));
                return;
            }
            "reload" => {
                self.reload_mcp_host();
                self.mcp_health_notice();
                self.backend.status_message = Some(String::from("mcp host reloaded from config"));
                return;
            }
            "inspect" | "trust" | "diff" => {
                let Some(server) = parts.next() else {
                    self.backend.status_message = Some(format!("usage: /mcp {command} <server>"));
                    return;
                };
                let mode = parts.next().unwrap_or_default();
                if parts.next().is_some() {
                    self.backend.status_message =
                        Some(String::from("usage: /mcp trust <server> [pinned|unrestricted]"));
                    return;
                }
                if !mode.is_empty()
                    && !mode.eq_ignore_ascii_case("pinned")
                    && !mode.eq_ignore_ascii_case("unrestricted")
                {
                    self.backend.status_message =
                        Some(String::from("usage: /mcp trust <server> [pinned|unrestricted]"));
                    return;
                }
                if command != "trust" && !mode.is_empty() {
                    self.backend.status_message = Some(format!("usage: /mcp {command} <server>"));
                    return;
                }
                self.start_external_trust(
                    server,
                    command == "trust",
                    mode.eq_ignore_ascii_case("unrestricted"),
                );
                return;
            }
            "prompt" => {
                self.load_mcp_prompt(parts.collect::<Vec<_>>());
                return;
            }
            _ => {
                self.backend.status_message = Some(String::from(
                    "usage: /mcp [tools|prompts|resources|reload|inspect <server>|trust <server> [pinned|unrestricted]|diff <server>|prompt <server>/<name> [key=value ...]|close]",
                ));
                return;
            }
        };
        let Some(kind) = kind else {
            return;
        };
        self.agents.mcp.browse = Some(McpBrowseState {
            kind,
            items: Vec::new(),
            selected: 0,
            loading: true,
            error: None,
            pending_list: None,
            pending_get: None,
        });
        self.mcp_browse_request(kind);
        self.backend.status_message =
            Some(format!("mcp {} browse… (Enter insert, Esc close)", kind.label()));
    }

    /// Pushes a health notice into the active thread transcript.
    pub(super) fn mcp_health_notice(&mut self) {
        let lines = self.mcp_health_lines();
        if let Some(active) = self.agents.active_thread_index() {
            for line in lines {
                self.agents.threads[active].push_system(line);
            }
        }
    }

    /// Deterministic health lines: per-server state, identity, capabilities.
    pub(crate) fn mcp_health_lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        if let Some(mode) = &self.agents.mcp.proxy_mode {
            lines.push(format!("mcp proxy ee: {mode}"));
        } else if self.config.mcp.proxy.enabled {
            lines.push(String::from("mcp proxy ee: pending (session not started)"));
        }
        if self.agents.mcp.servers.is_empty() {
            lines.push(String::from("mcp: no servers started"));
            return lines;
        }
        // Load the MCP grant store once per health snapshot instead of once
        // per server row (previously S disk reads/parses).
        let grants = self.mcp_trust_store().and_then(|store| store.load().ok());
        let grant_modes: HashMap<&str, _> = grants
            .as_ref()
            .map(|trust| {
                trust
                    .grants()
                    .iter()
                    .map(|grant| (grant.server.as_str(), grant.trust_mode))
                    .collect()
            })
            .unwrap_or_default();
        for (id, server) in &self.agents.mcp.servers {
            let mut line = format!("mcp {id} [{}]", server.state);
            if let Some(identity) = &server.identity {
                line.push_str(&format!(" · {identity}"));
            }
            if !server.capabilities.is_empty() {
                line.push_str(&format!(" · {}", server.capabilities));
            }
            if let Some(error) = &server.error {
                line.push_str(&format!(" · {error}"));
            }
            if id != "ee" {
                match grant_modes.get(id.as_str()).copied() {
                    Some(mode) => line.push_str(&format!(" · mode={}", mode.as_str())),
                    None => {
                        line.push_str(&format!(" · UNTRUSTED (run `/mcp trust {id}` to pin tools)"))
                    }
                }
            }
            lines.push(line);
        }
        lines
    }

    /// Compact MCP state for `/status`: configured and live server states.
    pub(crate) fn mcp_status_summary(&self) -> String {
        let configured = self.config.mcp.servers.len();
        if configured == 0 && !self.config.mcp.proxy.enabled {
            return String::from("mcp:off");
        }
        let live = self
            .agents
            .mcp
            .servers
            .iter()
            .map(|(id, server)| format!("{id}:{}", server.state))
            .collect::<Vec<_>>();
        if live.is_empty() {
            format!("mcp:{configured} configured, not started")
        } else {
            format!("mcp:{configured} configured [{}]", live.join(","))
        }
    }

    /// Rebuilds the MCP host from the current config and trust state. Used by
    /// `:config_reload`, `/mcp reload`, and trust grant/revoke; live server
    /// caches must never outlive a config change. Open agent sessions receive
    /// a no-replay MCP descriptor refresh so trust changes apply without a
    /// reconnect.
    pub(in crate::app) fn reload_mcp_host(&mut self) {
        let active = self.agents.mcp.host.is_some();
        let had_proxy = self.agents.mcp.proxy.is_some();
        self.shutdown_mcp();
        let _ = self.reload_all_trust_state();
        if active || self.mcp_servers_configured() {
            self.start_mcp_servers();
        }
        if active || had_proxy || self.mcp_servers_configured() {
            self.refresh_agent_sessions_mcp();
        }
    }

    /// Enqueues a live MCP descriptor refresh for every open agent session.
    /// Does not replay or replace UI transcripts; failures leave the existing
    /// session intact for an explicit `/reconnect`.
    fn refresh_agent_sessions_mcp(&mut self) {
        if self.agents.host.is_none() {
            return;
        }
        let roots = self.agents_workspace_roots();
        let Some(cwd) = roots.first().cloned() else {
            return;
        };
        let additional_directories: Vec<PathBuf> = roots.iter().skip(1).cloned().collect();
        let sessions: Vec<(String, String)> = self
            .agents
            .threads
            .iter()
            .filter(|thread| {
                !matches!(
                    thread.state,
                    crate::app::ThreadUiState::Starting
                        | crate::app::ThreadUiState::Closed
                        | crate::app::ThreadUiState::Failed
                )
            })
            .filter(|thread| {
                !self.agents.pending_session_mcp_refreshes.contains_key(&thread.session_id)
            })
            .filter(|thread| {
                !self.agents.pending_sessions.keys().any(|key| {
                    key.agent_id == thread.agent_id
                        && key.session_id.as_deref() == Some(thread.session_id.as_str())
                })
            })
            .map(|thread| (thread.agent_id.clone(), thread.session_id.clone()))
            .collect();
        if sessions.is_empty() {
            return;
        }
        let mut requests = Vec::with_capacity(sessions.len());
        for (agent_id, session_id) in sessions {
            let mcp_servers = self.mcp_forward_entries(&agent_id);
            let ee_proxy_stdio_fallback = self
                .agents
                .mcp
                .proxy
                .as_ref()
                .map(crate::app::agents_mcp::proxy_stdio_fallback_entry);
            requests.push((agent_id, session_id, mcp_servers, ee_proxy_stdio_fallback));
        }
        let Some(host) = &self.agents.host else {
            return;
        };
        for (agent_id, session_id, mcp_servers, ee_proxy_stdio_fallback) in requests {
            let reply = host.request_refresh_session_mcp(
                agent_id,
                session_id.clone(),
                cwd.clone(),
                additional_directories.clone(),
                mcp_servers,
                ee_proxy_stdio_fallback,
            );
            self.agents.pending_session_mcp_refreshes.insert(session_id, reply);
        }
    }

    /// Requests the browse list for `kind` from the host.
    pub(super) fn mcp_browse_request(&mut self, kind: McpBrowseKind) {
        let Some(host) = &self.agents.mcp.host else {
            if let Some(browse) = &mut self.agents.mcp.browse {
                browse.loading = false;
                browse.error = Some(String::from("mcp host not started"));
            }
            return;
        };
        match kind {
            McpBrowseKind::Tools => {
                self.agents.mcp.pending_browse_tools = Some(host.list_tools());
            }
            McpBrowseKind::Prompts => {
                if let Some(browse) = &mut self.agents.mcp.browse {
                    browse.pending_list = Some(host.list_prompts());
                }
            }
            McpBrowseKind::Resources => {
                if let Some(browse) = &mut self.agents.mcp.browse {
                    browse.pending_list = Some(host.list_resources());
                }
            }
        }
    }

    /// Starts an external server trust inspection or whole-tool re-trust on a
    /// worker thread; the result is polled by [`Self::pump_mcp_replies`].
    fn start_external_trust(&mut self, server: &str, grant: bool, unrestricted: bool) {
        let workspace = self.current_workspace_root();
        let server = server.to_owned();
        let task_server = server.clone();
        let (reply_tx, reply_rx) = std_mpsc::channel();
        let _ = std::thread::Builder::new().name(String::from("ee-mcp-trust")).spawn(move || {
            let result = if grant {
                if unrestricted {
                    crate::mcp_trust::trust_external_server_unrestricted(&workspace, &task_server)
                } else {
                    crate::mcp_trust::trust_external_server(&workspace, &task_server)
                }
            } else {
                crate::mcp_trust::inspect_external_server(&workspace, &task_server)
            };
            let _ = reply_tx.send(result);
        });
        self.agents.mcp.pending_trust = Some((server.clone(), grant, reply_rx));
        self.backend.status_message = Some(format!(
            "mcp {} {server}\u{2026}",
            if grant {
                if unrestricted { "trusting (unrestricted)" } else { "trusting" }
            } else {
                "inspecting"
            }
        ));
    }

    /// Loads one namespaced prompt with `key=value` arguments into the prompt
    /// draft. Argument values parse as JSON when possible, else as strings.
    fn load_mcp_prompt(&mut self, args: Vec<&str>) {
        let Some(key) = args.first().copied() else {
            self.backend.status_message =
                Some(String::from("usage: /mcp prompt <server>/<name> [key=value ...]"));
            return;
        };
        let arguments = match parse_prompt_arguments(&args[1..]) {
            Ok(arguments) => arguments,
            Err(message) => {
                self.backend.status_message = Some(message);
                return;
            }
        };
        let Some(host) = &self.agents.mcp.host else {
            self.backend.status_message = Some(String::from("mcp host not started"));
            return;
        };
        let reply = host.get_prompt(key, arguments);
        self.agents.mcp.browse = Some(McpBrowseState {
            kind: McpBrowseKind::Prompts,
            items: Vec::new(),
            selected: 0,
            loading: false,
            error: None,
            pending_list: None,
            pending_get: Some(reply),
        });
        self.backend.status_message = Some(format!("loading mcp prompt {key}\u{2026}"));
    }

    /// Inserts browse text into the active thread's prompt draft.
    pub(super) fn agents_mcp_insert(&mut self, text: &str) {
        if let Some(active) = self.agents.active_thread_index() {
            let draft = &mut self.agents.threads[active].draft;
            if !draft.is_empty() && !draft.ends_with(' ') {
                draft.push(' ');
            }
            draft.push_str(text);
        }
        self.agents.mcp.browse = None;
        self.backend.status_message = Some(String::from("mcp item inserted into prompt draft"));
    }

    /// Moves the browse selection (wraps like IRC channel switching).
    pub(in crate::app) fn agents_mcp_select(&mut self, delta: isize) {
        let Some(browse) = &mut self.agents.mcp.browse else {
            return;
        };
        if browse.items.is_empty() {
            return;
        }
        let len = browse.items.len();
        browse.selected = (browse.selected as isize + delta).rem_euclid(len as isize) as usize;
    }

    /// Confirms the selected browse item (Enter).
    pub(in crate::app) fn agents_mcp_confirm(&mut self) {
        let Some(browse) = &self.agents.mcp.browse else {
            return;
        };
        if browse.loading || browse.items.is_empty() {
            return;
        }
        let Some(item) = browse.items.get(browse.selected).cloned() else {
            return;
        };
        match browse.kind {
            McpBrowseKind::Tools | McpBrowseKind::Resources => {
                self.agents_mcp_insert(&item.insert);
            }
            McpBrowseKind::Prompts => {
                // Prompt content is fetched before insertion; the namespaced
                // key is the insert text.
                if let Some(host) = &self.agents.mcp.host {
                    let reply = host.get_prompt(&item.insert, None);
                    if let Some(browse) = &mut self.agents.mcp.browse {
                        browse.pending_get = Some(reply);
                    }
                }
            }
        }
    }

    /// Shuts the MCP host down (app quit): stops servers and proxy listener.
    pub(in crate::app) fn shutdown_mcp(&mut self) {
        // Live agent connections hold the shared pool independently of this
        // bridge. Clear it on the host too, otherwise a later config reload
        // keeps reusing a manager whose servers were shut down.
        if let Some(host) = &self.agents.host {
            host.manager.set_mcp_pool(None);
        }
        if let Some(host) = self.agents.mcp.host.take() {
            drop(host);
        }
        self.agents.mcp.servers.clear();
        self.agents.mcp.browse = None;
        self.agents.mcp.proxy = None;
        self.agents.mcp.shared_manager = None;
        self.agents.mcp.proxy_mode = None;
    }
}

/// Parses `key=value` prompt arguments; values parse as JSON when possible
/// and fall back to plain strings.
fn parse_prompt_arguments(pairs: &[&str]) -> Result<Option<serde_json::Value>, String> {
    let mut arguments = serde_json::Map::new();
    for pair in pairs {
        let Some((name, raw)) = pair.split_once('=') else {
            return Err(format!("prompt argument {pair:?} must be key=value"));
        };
        let value = serde_json::from_str(raw)
            .unwrap_or_else(|_| serde_json::Value::String(raw.to_string()));
        arguments.insert(name.to_string(), value);
    }
    Ok((!arguments.is_empty()).then_some(serde_json::Value::Object(arguments)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_arguments_parse_json_values_and_plain_strings() {
        let parsed = parse_prompt_arguments(&["count=2", "who=ada", "flag=true"])
            .expect("parses")
            .expect("object");
        assert_eq!(parsed["count"], serde_json::json!(2));
        assert_eq!(parsed["who"], serde_json::json!("ada"));
        assert_eq!(parsed["flag"], serde_json::json!(true));
    }

    #[test]
    fn prompt_arguments_without_pairs_are_none() {
        assert_eq!(parse_prompt_arguments(&[]).expect("parses"), None);
    }

    #[test]
    fn prompt_arguments_reject_pairs_without_equals() {
        let error = parse_prompt_arguments(&["who"]).expect_err("rejected");
        assert!(error.contains("key=value"), "{error}");
    }
}

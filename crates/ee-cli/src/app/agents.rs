use super::*;

impl App {
    /// Opens the agents pane from non-command-line entry points such as
    /// `ee do agent shell`, preserving the same enabled/disabled behavior as
    /// `:agents`.
    pub(crate) fn open_agents_shell(&mut self) -> bool {
        self.dispatch_agents_command("agents", "")
    }

    /// Agents-mode command surface (Phase 0 inert path + Phase 3 pane).
    ///
    /// With the `agents` feature the full pane command set runs; without it
    /// every agents command reports a deterministic disabled message so
    /// keymaps and muscle memory stay stable across compile-time and runtime
    /// feature toggles.  Agent subprocesses are never started here when the
    /// feature or runtime config is off.
    pub(super) fn dispatch_agents_command(&mut self, head: &str, tail: &str) -> bool {
        #[cfg(feature = "agents")]
        return self.dispatch_agents_command_impl(head, tail);

        #[cfg(not(feature = "agents"))]
        {
            let _ = tail;
            let message = match head {
                "agents" => self.agents_status_message(),
                "agents_stop" | "agents_new" | "agents_threads" | "agents_clear"
                | "agents_close" | "agents_next" | "agents_prev" | "agents_layout"
                | "agents_thoughts" | "agents_mcp" => String::from("no active agent session"),
                _ => format!("unknown agents command: {head}"),
            };
            self.backend.status_message = Some(message);
            false
        }
    }

    #[cfg(feature = "agents")]
    pub(crate) fn agents_status_message(&self) -> String {
        if !self.config.agents.enabled {
            return String::from("agents mode disabled (set `agents.enabled = true` to enable)");
        }
        let (acp, _mcp) = ee_agent_host::supported_protocol_versions();
        let mut message = format!(
            "agents mode enabled (ACP {acp}, MCP {})",
            ee_agent_host::MCP_PROTOCOL_VERSION_RANGE
        );
        if !self.config.agents.servers.is_empty() {
            let agents = self
                .config
                .agents
                .servers
                .keys()
                .map(|id| format!("{id}:{}", self.agent_protocol_detail(id)))
                .collect::<Vec<_>>()
                .join("; ");
            message.push_str("; ");
            message.push_str(&agents);
        }
        message
    }

    /// One agent's configured ACP preference and live negotiated surface.
    ///
    /// Never starts a connection: a lazy agent reports `not started` until a
    /// session or an explicit readiness check opens it.
    #[cfg(feature = "agents")]
    pub(super) fn agent_protocol_detail(&self, agent_id: &str) -> String {
        let configured = self
            .config
            .agents
            .servers
            .get(agent_id)
            .map_or(crate::config::AgentProtocol::Auto, |server| server.protocol);
        let Some(host) = self.agents.host.as_ref() else {
            return format!("acp:{} (not started)", configured.label());
        };
        match host.manager.negotiated_protocol_version(agent_id) {
            Some(version) => {
                let capabilities =
                    host.manager.negotiated_agent_capabilities(agent_id).map_or_else(
                        || String::from("none"),
                        |caps| capability_summary(&caps, Some(version)),
                    );
                format!("acp:{}->v{} caps:{capabilities}", configured.label(), version.as_u16())
            }
            None => format!("acp:{} (not negotiated)", configured.label()),
        }
    }

    #[cfg(not(feature = "agents"))]
    pub(crate) fn agents_status_message(&self) -> String {
        String::from("agents mode disabled (compiled without `agents` feature)")
    }

    /// Feature-off stub: the pane never exists without `agents`.
    #[cfg(not(feature = "agents"))]
    pub(crate) fn agents_pane_open(&self) -> bool {
        false
    }

    /// Feature-off stub: thread focus is unreachable without `agents`.
    #[cfg(not(feature = "agents"))]
    #[allow(dead_code)]
    pub(crate) fn focus_thread(&mut self, _index: usize) {}
}

/// Compact capability names for status, doctor, and picker lines.
#[cfg(feature = "agents")]
fn capability_summary(
    capabilities: &ee_agent_protocol::AgentCapabilities,
    version: Option<ee_agent_protocol::ProtocolVersion>,
) -> String {
    let v2_baseline = version == Some(ee_agent_protocol::ProtocolVersion::V2);
    let mut names = Vec::new();
    if capabilities.load_session {
        names.push("load");
    }
    // ACP v2 treats list/resume/close as baseline when the session capability
    // is advertised; the v1-shaped capabilities struct has no markers for
    // them, so synthesize from the negotiated surface.
    if v2_baseline || capabilities.session_capabilities.list.is_some() {
        names.push("list");
    }
    if v2_baseline || capabilities.session_capabilities.resume.is_some() {
        names.push("resume");
    }
    if v2_baseline || capabilities.session_capabilities.close.is_some() {
        names.push("close");
    }
    if capabilities.session_capabilities.delete.is_some() {
        names.push("delete");
    }
    if capabilities.session_capabilities.additional_directories.is_some() {
        names.push("add-dirs");
    }
    if capabilities.prompt_capabilities.image {
        names.push("image");
    }
    if capabilities.prompt_capabilities.audio {
        names.push("audio");
    }
    if capabilities.prompt_capabilities.embedded_context {
        names.push("context");
    }
    if capabilities.mcp_capabilities.acp {
        names.push("mcp-acp");
    }
    if capabilities.mcp_capabilities.http {
        names.push("mcp-http");
    }
    if capabilities.auth.logout.is_some() {
        names.push("logout");
    }
    if names.is_empty() { String::from("none") } else { names.join(",") }
}

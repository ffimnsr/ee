//! One deterministic host-side `/rubber-duck` route resolver.
//!
//! Exactly one Rubber Duck is active at a time: either a contrasting model on
//! the active provider, or another configured provider/agent. The host decides
//! which one applies so provider-advertised and host-local commands can never
//! both run a critic for the same request.

use crate::config::RubberDuckTarget;

use super::super::*;

/// The single resolved critic route for the active session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RubberDuckRoute {
    /// Rubber Duck is disabled by configuration.
    Disabled,
    /// Run the active provider's in-process contrasting-model critic.
    SameProvider,
    /// Run another configured ACP agent as the host-owned critic.
    CrossProvider(String),
    /// Enabled, but no usable route exists. The reason is a one-line hint.
    Unavailable { reason: String },
}

impl RubberDuckRoute {
    pub(crate) fn cross_provider_agent(&self) -> Option<&str> {
        match self {
            Self::CrossProvider(agent_id) => Some(agent_id),
            _ => None,
        }
    }

    pub(crate) fn display_label(&self) -> String {
        match self {
            Self::Disabled => String::from("off"),
            Self::SameProvider => String::from("same-provider"),
            Self::CrossProvider(agent_id) => agent_id.clone(),
            Self::Unavailable { .. } => String::from("unavailable"),
        }
    }
}

impl App {
    /// Resolves the one active Rubber Duck route for the current settings.
    pub(crate) fn resolve_rubber_duck_route(&self) -> RubberDuckRoute {
        let settings = &self.config.agents.rubber_duck;
        if !settings.enabled {
            return RubberDuckRoute::Disabled;
        }
        let Some(active) = self.agents.active_thread_index() else {
            return RubberDuckRoute::Unavailable {
                reason: String::from("no active agent session"),
            };
        };
        let thread = &self.agents.threads[active];
        let active_agent_id = thread.agent_id.as_str();
        let advertises =
            thread.available_commands.iter().any(|command| command.name == "rubber-duck");
        match &settings.target {
            RubberDuckTarget::Agent(agent_id) => {
                if agent_id == active_agent_id {
                    return RubberDuckRoute::Unavailable {
                        reason: String::from(
                            "configured critic agent must differ from the active agent",
                        ),
                    };
                }
                if self.has_launchable_agent(agent_id) {
                    RubberDuckRoute::CrossProvider(agent_id.clone())
                } else {
                    RubberDuckRoute::Unavailable {
                        reason: format!("configured critic agent `{agent_id}` is not available"),
                    }
                }
            }
            RubberDuckTarget::Model(_) if advertises => RubberDuckRoute::SameProvider,
            RubberDuckTarget::Model(_) => RubberDuckRoute::Unavailable {
                reason: format!(
                    "active provider `{active_agent_id}` does not support same-provider critic models; use `agent:<id>` or `auto`"
                ),
            },
            RubberDuckTarget::Auto if advertises => RubberDuckRoute::SameProvider,
            RubberDuckTarget::Auto => {
                match self.sorted_cross_provider_agents(active_agent_id).first() {
                    Some(agent_id) => RubberDuckRoute::CrossProvider(agent_id.clone()),
                    None => RubberDuckRoute::Unavailable {
                        reason: String::from(
                            "add another provider/agent or use OpenCode/OpenRouter for automatic cross-model critique",
                        ),
                    },
                }
            }
        }
    }

    fn has_launchable_agent(&self, agent_id: &str) -> bool {
        self.agents.host.as_ref().is_some_and(|host| host.manager.has_agent(agent_id))
    }

    /// Configured providers other than the active one, sorted by id for a
    /// deterministic `auto` fallback.
    fn sorted_cross_provider_agents(&self, active_agent_id: &str) -> Vec<String> {
        self.config
            .agents
            .servers
            .keys()
            .filter(|agent_id| agent_id.as_str() != active_agent_id)
            .filter(|agent_id| self.has_launchable_agent(agent_id))
            .cloned()
            .collect()
    }
}

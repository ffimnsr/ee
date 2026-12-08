//! One deterministic host-side `/rubber-duck` route resolver.
//!
//! Exactly one Rubber Duck is active at a time: either a contrasting model on
//! the active ACP server, or another configured ACP server. Every route is
//! executed by the host over standard ACP; no provider implements a critic.

use ee_agent_host::{
    current_model_value, model_choices, model_config_option, select_contrasting_model,
};

use crate::config::RubberDuckTarget;

use super::super::*;

/// The single resolved critic route for the active session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RubberDuckRoute {
    /// Rubber Duck is disabled by configuration.
    Disabled,
    /// Run an isolated read-only session on the active ACP server with this
    /// contrasting model applied through `session/set_config_option`.
    SameProvider { model_id: String },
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

    pub(crate) fn same_provider_model(&self) -> Option<&str> {
        match self {
            Self::SameProvider { model_id } => Some(model_id),
            _ => None,
        }
    }

    pub(crate) fn display_label(&self) -> String {
        match self {
            Self::Disabled => String::from("off"),
            Self::SameProvider { model_id } => format!("same-provider {model_id}"),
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
        let options = thread.host.config_options();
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
            RubberDuckTarget::Model(model_id) => {
                if let Some(option) = model_config_option(&options) {
                    if model_choices(option).iter().any(|choice| &choice.value == model_id) {
                        return RubberDuckRoute::SameProvider { model_id: model_id.clone() };
                    }
                    return RubberDuckRoute::Unavailable {
                        reason: format!(
                            "active provider `{active_agent_id}` does not advertise critic model `{model_id}`"
                        ),
                    };
                }
                RubberDuckRoute::Unavailable {
                    reason: format!(
                        "active provider `{active_agent_id}` does not advertise a model config option; use `agent:<id>`"
                    ),
                }
            }
            RubberDuckTarget::Auto => {
                let model_option = model_config_option(&options);
                let active_model = model_option
                    .and_then(current_model_value)
                    .or_else(|| thread.current_model.clone());
                if model_option.is_some()
                    && let Some(model_id) =
                        select_contrasting_model(&options, active_model.as_deref())
                {
                    return RubberDuckRoute::SameProvider { model_id };
                }
                match self.sorted_cross_provider_agents(active_agent_id).first() {
                    Some(agent_id) => RubberDuckRoute::CrossProvider(agent_id.clone()),
                    None => RubberDuckRoute::Unavailable {
                        reason: String::from(
                            "add another ACP server or a contrasting model on the active server",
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

//! Editor configuration loading for ee.
//!
//! Settings are resolved by merging layers in priority order (lowest first):
//!   1. built-in defaults
//!   2. `/etc/ee/config.toml`
//!   3. `$XDG_CONFIG_HOME/ee/config.toml` or `~/.config/ee/config.toml`
//!   4. fallback `~/.ee.toml` when XDG user config is missing
//!   5. every ancestor `.ee.toml` from outermost to innermost
//!   6. `.editorconfig` (walked up from the open file, per spec)
//!
//! Later layers override earlier ones for any key that is explicitly set.

use super::raw::RubberDuckToml;
#[cfg(any(feature = "agents", test))]
use std::collections::BTreeSet;

#[cfg(any(feature = "agents", test))]
use ee_agent_host::{
    ResolvedRubberDuckConfig, RubberDuckBackend, RubberDuckConfig, RubberDuckMode,
};

const MAX_CRITIC_TIMEOUT_MS: u64 = 300_000;
const MAX_TARGET_FIELD_CHARS: usize = 256;

/// Where the one Rubber Duck runs.
///
/// `Auto` lets the host prefer a contrasting model on the active provider and
/// fall back to another configured provider/agent. `Agent` routes strictly to
/// another configured ACP agent (the active provider's in-process critic stays
/// off), while `Model` selects a contrasting model on the active provider.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) enum RubberDuckTarget {
    #[default]
    Auto,
    Agent(String),
    Model(String),
}

impl std::fmt::Display for RubberDuckTarget {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Auto => formatter.write_str("auto"),
            Self::Agent(id) => write!(formatter, "agent:{id}"),
            Self::Model(id) => write!(formatter, "model:{id}"),
        }
    }
}

impl RubberDuckTarget {
    /// Parses `auto`, `agent:<id>`, or `model:<id>`.
    ///
    /// # Errors
    ///
    /// Returns a user-facing reason when the prefix is unknown, the id is
    /// empty, or the id contains whitespace/control characters.
    pub(crate) fn parse(value: &str) -> Result<Self, String> {
        let value = value.trim();
        if value == "auto" {
            return Ok(Self::Auto);
        }
        if let Some(agent_id) = value.strip_prefix("agent:") {
            validate_target_id("agent", agent_id)?;
            return Ok(Self::Agent(agent_id.to_string()));
        }
        if let Some(model_id) = value.strip_prefix("model:") {
            validate_target_id("model", model_id)?;
            return Ok(Self::Model(model_id.to_string()));
        }
        Err(String::from("target must be auto, agent:<id>, or model:<id>"))
    }

    pub(crate) fn agent_id(&self) -> Option<&str> {
        match self {
            Self::Agent(id) => Some(id),
            _ => None,
        }
    }

    pub(crate) fn model_id(&self) -> Option<&str> {
        match self {
            Self::Model(id) => Some(id),
            _ => None,
        }
    }
}

fn validate_target_id(kind: &str, value: &str) -> Result<(), String> {
    if value.is_empty()
        || value.chars().count() > MAX_TARGET_FIELD_CHARS
        || value.chars().any(|character| character.is_whitespace() || character.is_control())
    {
        return Err(format!("{kind} target must be a non-empty id without whitespace"));
    }
    Ok(())
}

/// Fully merged frontend-owned rubber-duck settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RubberDuckSettings {
    pub enabled: bool,
    pub target: RubberDuckTarget,
    pub timeout_ms: Option<u64>,
}

impl Default for RubberDuckSettings {
    fn default() -> Self {
        Self { enabled: true, target: RubberDuckTarget::Auto, timeout_ms: None }
    }
}

#[cfg(any(feature = "agents", test))]
impl RubberDuckSettings {
    /// Translates frontend config into validated backend policy.
    ///
    /// A cross-provider `agent:<id>` target becomes the host-owned external
    /// backend; `auto` and `model:<id>` leave the backend unset so the active
    /// provider owns the in-process critic. Unknown optional ids degrade the
    /// critic only so ordinary agent operation remains usable.
    pub(crate) fn resolve_backend_policy(
        &self,
        agent_ids: &BTreeSet<String>,
    ) -> Result<ResolvedRubberDuckConfig, String> {
        let backend = if !self.enabled {
            None
        } else {
            match &self.target {
                RubberDuckTarget::Agent(agent_id) => Some(
                    RubberDuckBackend::from_external_id(Some(agent_id.clone()))
                        .map_err(|error| error.to_string())?
                        .expect("agent target produces an external backend"),
                ),
                RubberDuckTarget::Auto | RubberDuckTarget::Model(_) => None,
            }
        };
        let config = RubberDuckConfig {
            mode: if self.enabled { RubberDuckMode::Manual } else { RubberDuckMode::Off },
            backend,
            timeout: self.timeout_ms.map(std::time::Duration::from_millis),
        };
        config.resolve(agent_ids).map_err(|error| error.to_string())
    }
}

pub(super) fn merge_rubber_duck(
    existing: &RubberDuckSettings,
    patch: &RubberDuckToml,
) -> Result<RubberDuckSettings, String> {
    validate_rubber_duck_toml(patch)?;
    let mut resolved = existing.clone();
    if let Some(enabled) = patch.enabled {
        resolved.enabled = enabled;
    }
    if let Some(target) = &patch.target {
        resolved.target = RubberDuckTarget::parse(target)?;
    }
    if let Some(value) = patch.timeout_ms {
        resolved.timeout_ms = Some(value);
    }
    Ok(resolved)
}

pub(super) fn validate_rubber_duck_toml(config: &RubberDuckToml) -> Result<(), String> {
    if let Some(target) = &config.target {
        RubberDuckTarget::parse(target)?;
    }
    if config.timeout_ms.is_some_and(|value| value == 0 || value > MAX_CRITIC_TIMEOUT_MS) {
        return Err(format!("timeout_ms must be between 1 and {MAX_CRITIC_TIMEOUT_MS}"));
    }
    Ok(())
}

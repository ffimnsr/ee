//! Resolved rubber-duck policy translated from frontend-owned configuration.
//!
//! The critic itself is client-owned over ACP; this module only carries the
//! single selected route, timeout, and host configuration state.

use std::collections::BTreeSet;
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Hard per-call timeout.
pub const MAX_RUBBER_DUCK_TIMEOUT: Duration = Duration::from_secs(300);

/// User-selected critique mode.
///
/// `Off` disables the critic entirely; `Manual` keeps it available for explicit
/// `/rubber-duck` requests.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RubberDuckMode {
    Off,
    #[default]
    Manual,
}

/// One unambiguous critic backend route.
///
/// `Internal` means a contrasting model on the active ACP server, executed by
/// the client in an isolated read-only session. `ExternalAgent` means a second
/// configured ACP server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum RubberDuckBackend {
    /// Contrasting model on the active ACP server.
    Internal,
    ExternalAgent {
        agent_id: String,
    },
}

impl RubberDuckBackend {
    /// Resolves the one frontend-owned external backend id.
    pub fn from_external_id(
        external_agent_id: Option<String>,
    ) -> Result<Option<Self>, RubberDuckConfigError> {
        match external_agent_id {
            Some(agent_id) => {
                validate_id("critic agent id", &agent_id)?;
                Ok(Some(Self::ExternalAgent { agent_id }))
            }
            None => Ok(None),
        }
    }
}

/// Unbounded critic policy. Config loading remains frontend-owned; review
/// output and tool/model-call counts are deliberately not capped here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RubberDuckConfig {
    pub mode: RubberDuckMode,
    pub backend: Option<RubberDuckBackend>,
    /// Optional critic timeout. `None` means no forced cutoff; cancellation
    /// still stops execution immediately.
    pub timeout: Option<Duration>,
}

impl Default for RubberDuckConfig {
    fn default() -> Self {
        Self { mode: RubberDuckMode::Manual, backend: None, timeout: None }
    }
}

impl RubberDuckConfig {
    /// Validates the selected id shape and optional timeout bound.
    pub fn validate(&self) -> Result<(), RubberDuckConfigError> {
        if let Some(timeout) = self.timeout
            && (timeout.is_zero() || timeout > MAX_RUBBER_DUCK_TIMEOUT)
        {
            return Err(RubberDuckConfigError::InvalidTimeout);
        }
        if let Some(RubberDuckBackend::ExternalAgent { agent_id }) = &self.backend {
            validate_id("critic agent id", agent_id)?;
        }
        Ok(())
    }

    /// Resolves optional backend availability without breaking ordinary root operation.
    pub fn resolve(
        self,
        agent_ids: &BTreeSet<String>,
    ) -> Result<ResolvedRubberDuckConfig, RubberDuckConfigError> {
        self.validate()?;
        let unavailable = match &self.backend {
            Some(RubberDuckBackend::ExternalAgent { agent_id })
                if !agent_ids.contains(agent_id) =>
            {
                Some(RubberDuckConfigUnavailable::UnknownAgent { agent_id: agent_id.clone() })
            }
            _ => None,
        };
        Ok(ResolvedRubberDuckConfig { config: self, unavailable })
    }
}

/// Valid resolved policy plus optional critic-only degradation reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedRubberDuckConfig {
    pub config: RubberDuckConfig,
    pub unavailable: Option<RubberDuckConfigUnavailable>,
}

impl ResolvedRubberDuckConfig {
    #[must_use]
    pub fn critic_available(&self) -> bool {
        self.config.mode != RubberDuckMode::Off && self.unavailable.is_none()
    }
}

/// Optional backend unavailable after frontend resolution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reason", rename_all = "snake_case", deny_unknown_fields)]
pub enum RubberDuckConfigUnavailable {
    UnknownAgent { agent_id: String },
}

/// Invalid user configuration. Unlike unavailable optional backend, this rejects resolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RubberDuckConfigError {
    InvalidId { field: &'static str },
    InvalidTimeout,
}

impl std::fmt::Display for RubberDuckConfigError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidId { field } => write!(formatter, "{field} is empty or malformed"),
            Self::InvalidTimeout => write!(
                formatter,
                "rubber duck timeout must be between 1ms and {}s",
                MAX_RUBBER_DUCK_TIMEOUT.as_secs()
            ),
        }
    }
}

impl std::error::Error for RubberDuckConfigError {}

fn validate_id(field: &'static str, value: &str) -> Result<(), RubberDuckConfigError> {
    if value.is_empty()
        || value.len() > 128
        || !value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b'/' | b':')
        })
    {
        return Err(RubberDuckConfigError::InvalidId { field });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_and_unavailable_reason_roundtrip() {
        let config = RubberDuckConfig {
            mode: RubberDuckMode::Manual,
            backend: RubberDuckBackend::from_external_id(Some("critic/agent".into())).unwrap(),
            ..RubberDuckConfig::default()
        };
        let resolved = config.resolve(&BTreeSet::new()).unwrap();
        assert!(matches!(
            resolved.unavailable,
            Some(RubberDuckConfigUnavailable::UnknownAgent { .. })
        ));
        let json = serde_json::to_string(&resolved).unwrap();
        assert_eq!(serde_json::from_str::<ResolvedRubberDuckConfig>(&json).unwrap(), resolved);
    }

    #[test]
    fn internal_backend_needs_no_model_id_and_never_degrades() {
        let config = RubberDuckConfig {
            mode: RubberDuckMode::Manual,
            backend: Some(RubberDuckBackend::Internal),
            ..RubberDuckConfig::default()
        };
        let resolved = config.resolve(&BTreeSet::new()).unwrap();
        assert!(resolved.unavailable.is_none());
        assert!(resolved.critic_available());
    }

    #[test]
    fn timeout_is_optional_and_zero_is_rejected() {
        let config = RubberDuckConfig::default();
        assert_eq!(config.timeout, None);
        config.validate().expect("no timeout is valid");
        let config =
            RubberDuckConfig { timeout: Some(Duration::ZERO), ..RubberDuckConfig::default() };
        assert!(matches!(config.validate(), Err(RubberDuckConfigError::InvalidTimeout)));
    }
}

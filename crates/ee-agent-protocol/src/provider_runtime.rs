//! Host-to-built-in-agent runtime settings contract.
//!
//! `ee` resolves the typed `[agents.servers.<id>]` runtime settings and passes
//! them to a provider subprocess through these canonical environment
//! variables. Built-in provider binaries read the same names, so provider
//! configuration no longer depends on out-of-band JSON files or raw
//! provider-prefixed environment toggles.
//!
//! The values are deliberately provider-neutral: a provider that does not
//! support a knob (for example OpenCode has no endpoint override) rejects the
//! value at startup instead of silently ignoring it.
//!
//! Legacy file names live here too so the host diagnostics and both provider
//! binaries name the same deprecated paths.

use std::collections::BTreeMap;

/// Selected model id.
pub const MODEL_ENV: &str = "EE_AGENT_MODEL";
/// Configured `[agents.servers.<id>]` id for the running provider process.
pub const AGENT_SERVER_ID_ENV: &str = "EE_AGENT_SERVER_ID";
/// Provider endpoint override.
pub const BASE_URL_ENV: &str = "EE_AGENT_BASE_URL";
/// `/compact` strategy: `local`, `native`, or `auto`.
pub const COMPACTION_MODE_ENV: &str = "EE_AGENT_COMPACTION_MODE";
/// Whole-exchange timeout in milliseconds.
pub const TIMEOUT_TOTAL_ENV: &str = "EE_AGENT_TIMEOUT_TOTAL_MS";
/// Budget until response headers arrive, in milliseconds.
pub const TIMEOUT_HEADERS_ENV: &str = "EE_AGENT_TIMEOUT_HEADERS_MS";
/// Idle budget between streamed chunks, in milliseconds.
pub const TIMEOUT_CHUNK_ENV: &str = "EE_AGENT_TIMEOUT_CHUNK_MS";
/// Maximum transient retries per model call.
pub const RETRY_MAX_ATTEMPTS_ENV: &str = "EE_AGENT_RETRY_MAX_ATTEMPTS";
/// Initial retry backoff in milliseconds.
pub const RETRY_BASE_DELAY_MS_ENV: &str = "EE_AGENT_RETRY_BASE_DELAY_MS";
/// Retry backoff cap in milliseconds.
pub const RETRY_MAX_DELAY_MS_ENV: &str = "EE_AGENT_RETRY_MAX_DELAY_MS";
/// Optional critic/small model id.
pub const SMALL_MODEL_ENV: &str = "EE_AGENT_SMALL_MODEL";
/// Reject free catalog models for the primary route.
pub const DISABLE_FREE_MODELS_ENV: &str = "EE_AGENT_DISABLE_FREE_MODELS";
/// Provider organization id (OpenCode usage probe).
pub const ORG_ID_ENV: &str = "EE_AGENT_ORG_ID";
/// Opt-in git-worktree isolation for provider write subagents.
pub const WORKTREE_ISOLATION_ENV: &str = "EE_WORKTREE_ISOLATION";
/// Keep completed child worktrees for host apply instead of pruning them.
pub const KEEP_WORKTREES_ENV: &str = "EE_KEEP_WORKTREES";
/// Approval-classifier enablement: `off` (default) or `auto`.
pub const APPROVAL_CLASSIFIER_ENV: &str = "EE_APPROVAL_CLASSIFIER";
/// Registered model id used by the approval classifier.
pub const APPROVAL_CLASSIFIER_MODEL_ENV: &str = "EE_APPROVAL_CLASSIFIER_MODEL";

/// Deprecated out-of-band OpenCode configuration file name.
pub const LEGACY_OPENCODE_CONFIG_FILE: &str = "agent-opencode.json";
/// Deprecated out-of-band OpenRouter configuration file name.
pub const LEGACY_OPENROUTER_CONFIG_FILE: &str = "agent-openrouter.json";

/// Runtime settings a host may pass to a built-in provider subprocess.
///
/// Every field is optional: an unset knob keeps the provider's own default or
/// legacy environment fallback.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RuntimeOverrides {
    /// Selected model id.
    pub model: Option<String>,
    /// Endpoint override.
    pub base_url: Option<String>,
    /// `/compact` strategy spelling.
    pub compaction_mode: Option<String>,
    /// Whole-exchange timeout in milliseconds.
    pub timeout_ms: Option<u64>,
    /// Header timeout in milliseconds.
    pub headers_timeout_ms: Option<u64>,
    /// Streamed chunk idle timeout in milliseconds.
    pub chunk_timeout_ms: Option<u64>,
    /// Maximum transient retries per model call.
    pub retry_max_attempts: Option<u32>,
    /// Initial retry backoff in milliseconds.
    pub retry_base_delay_ms: Option<u64>,
    /// Retry backoff cap in milliseconds.
    pub retry_max_delay_ms: Option<u64>,
    /// Optional critic/small model id.
    pub small_model: Option<String>,
    /// Whether free catalog models are rejected for the primary route.
    pub disable_free_models: Option<bool>,
    /// Provider organization id (OpenCode usage probe).
    pub org_id: Option<String>,
}

impl RuntimeOverrides {
    /// Whether no setting was supplied.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }

    /// Reads the canonical variables through `lookup`.
    ///
    /// Empty values count as unset, matching every other provider selector.
    ///
    /// # Errors
    ///
    /// Returns a diagnostic naming the offending variable when a numeric value
    /// is malformed or the retry bounds are inverted.
    pub fn from_lookup<F>(mut lookup: F) -> Result<Self, String>
    where
        F: FnMut(&str) -> Option<String>,
    {
        let overrides = Self {
            model: trimmed(lookup(MODEL_ENV)),
            base_url: trimmed(lookup(BASE_URL_ENV)),
            compaction_mode: trimmed(lookup(COMPACTION_MODE_ENV)),
            timeout_ms: optional_u64(&mut lookup, TIMEOUT_TOTAL_ENV, true)?,
            headers_timeout_ms: optional_u64(&mut lookup, TIMEOUT_HEADERS_ENV, true)?,
            chunk_timeout_ms: optional_u64(&mut lookup, TIMEOUT_CHUNK_ENV, true)?,
            retry_max_attempts: optional_u32(&mut lookup, RETRY_MAX_ATTEMPTS_ENV)?,
            retry_base_delay_ms: optional_u64(&mut lookup, RETRY_BASE_DELAY_MS_ENV, false)?,
            retry_max_delay_ms: optional_u64(&mut lookup, RETRY_MAX_DELAY_MS_ENV, false)?,
            small_model: trimmed(lookup(SMALL_MODEL_ENV)),
            disable_free_models: optional_bool(&mut lookup, DISABLE_FREE_MODELS_ENV)?,
            org_id: trimmed(lookup(ORG_ID_ENV)),
        };
        if let (Some(base), Some(max)) =
            (overrides.retry_base_delay_ms, overrides.retry_max_delay_ms)
            && base > max
        {
            return Err(format!(
                "{RETRY_BASE_DELAY_MS_ENV} ({base}) must not exceed {RETRY_MAX_DELAY_MS_ENV} ({max})"
            ));
        }
        Ok(overrides)
    }

    /// Writes every set knob into a subprocess environment map.
    pub fn apply_to_env(&self, env: &mut BTreeMap<String, String>) {
        if let Some(value) = &self.model {
            env.insert(String::from(MODEL_ENV), value.clone());
        }
        if let Some(value) = &self.base_url {
            env.insert(String::from(BASE_URL_ENV), value.clone());
        }
        if let Some(value) = &self.compaction_mode {
            env.insert(String::from(COMPACTION_MODE_ENV), value.clone());
        }
        if let Some(value) = self.timeout_ms {
            env.insert(String::from(TIMEOUT_TOTAL_ENV), value.to_string());
        }
        if let Some(value) = self.headers_timeout_ms {
            env.insert(String::from(TIMEOUT_HEADERS_ENV), value.to_string());
        }
        if let Some(value) = self.chunk_timeout_ms {
            env.insert(String::from(TIMEOUT_CHUNK_ENV), value.to_string());
        }
        if let Some(value) = self.retry_max_attempts {
            env.insert(String::from(RETRY_MAX_ATTEMPTS_ENV), value.to_string());
        }
        if let Some(value) = self.retry_base_delay_ms {
            env.insert(String::from(RETRY_BASE_DELAY_MS_ENV), value.to_string());
        }
        if let Some(value) = self.retry_max_delay_ms {
            env.insert(String::from(RETRY_MAX_DELAY_MS_ENV), value.to_string());
        }
        if let Some(value) = &self.small_model {
            env.insert(String::from(SMALL_MODEL_ENV), value.clone());
        }
        if let Some(value) = self.disable_free_models {
            env.insert(String::from(DISABLE_FREE_MODELS_ENV), value.to_string());
        }
        if let Some(value) = &self.org_id {
            env.insert(String::from(ORG_ID_ENV), value.clone());
        }
    }
}

fn trimmed(value: Option<String>) -> Option<String> {
    value.map(|value| value.trim().to_string()).filter(|value| !value.is_empty())
}

fn optional_bool<F>(lookup: &mut F, name: &str) -> Result<Option<bool>, String>
where
    F: FnMut(&str) -> Option<String>,
{
    let Some(value) = trimmed(lookup(name)) else {
        return Ok(None);
    };
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(Some(true)),
        "0" | "false" | "no" | "off" => Ok(Some(false)),
        _ => Err(format!("{name} must be a boolean, got {value:?}")),
    }
}

fn optional_u64<F>(lookup: &mut F, name: &str, positive: bool) -> Result<Option<u64>, String>
where
    F: FnMut(&str) -> Option<String>,
{
    let Some(value) = trimmed(lookup(name)) else {
        return Ok(None);
    };
    let parsed = value
        .parse::<u64>()
        .map_err(|_| format!("{name} must be a non-negative integer, got {value:?}"))?;
    if positive && parsed == 0 {
        return Err(format!("{name} must be at least 1"));
    }
    Ok(Some(parsed))
}

fn optional_u32<F>(lookup: &mut F, name: &str) -> Result<Option<u32>, String>
where
    F: FnMut(&str) -> Option<String>,
{
    let Some(value) = trimmed(lookup(name)) else {
        return Ok(None);
    };
    let parsed = value
        .parse::<u32>()
        .map_err(|_| format!("{name} must be a non-negative integer, got {value:?}"))?;
    Ok(Some(parsed))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lookup(entries: &[(&str, &str)]) -> impl FnMut(&str) -> Option<String> {
        let entries = entries
            .iter()
            .map(|(name, value)| (String::from(*name), String::from(*value)))
            .collect::<BTreeMap<_, _>>();
        move |name: &str| entries.get(name).cloned()
    }

    #[test]
    fn parses_every_knob_and_writes_the_same_names_back() {
        let overrides = RuntimeOverrides::from_lookup(lookup(&[
            (MODEL_ENV, "gpt-test"),
            (BASE_URL_ENV, "https://example.test/v1"),
            (COMPACTION_MODE_ENV, "auto"),
            (TIMEOUT_TOTAL_ENV, "1000"),
            (TIMEOUT_HEADERS_ENV, "2000"),
            (TIMEOUT_CHUNK_ENV, "3000"),
            (RETRY_MAX_ATTEMPTS_ENV, "0"),
            (RETRY_BASE_DELAY_MS_ENV, "0"),
            (RETRY_MAX_DELAY_MS_ENV, "4000"),
        ]))
        .expect("runtime settings parse");

        assert_eq!(overrides.model.as_deref(), Some("gpt-test"));
        assert_eq!(overrides.retry_max_attempts, Some(0));
        let mut env = BTreeMap::new();
        overrides.apply_to_env(&mut env);
        assert_eq!(env.get(MODEL_ENV).map(String::as_str), Some("gpt-test"));
        assert_eq!(env.get(TIMEOUT_CHUNK_ENV).map(String::as_str), Some("3000"));
        assert_eq!(env.get(RETRY_MAX_DELAY_MS_ENV).map(String::as_str), Some("4000"));
    }

    #[test]
    fn empty_values_count_as_unset() {
        let overrides =
            RuntimeOverrides::from_lookup(lookup(&[(MODEL_ENV, "  "), (TIMEOUT_TOTAL_ENV, "")]))
                .expect("blank values are unset");
        assert!(overrides.is_empty());
    }

    #[test]
    fn rejects_zero_timeouts_and_inverted_retry_bounds() {
        let error = RuntimeOverrides::from_lookup(lookup(&[(TIMEOUT_TOTAL_ENV, "0")]))
            .expect_err("zero timeout rejected");
        assert!(error.contains(TIMEOUT_TOTAL_ENV), "{error}");

        let error = RuntimeOverrides::from_lookup(lookup(&[
            (RETRY_BASE_DELAY_MS_ENV, "500"),
            (RETRY_MAX_DELAY_MS_ENV, "100"),
        ]))
        .expect_err("inverted bounds rejected");
        assert!(error.contains(RETRY_MAX_DELAY_MS_ENV), "{error}");
    }

    #[test]
    fn rejects_malformed_numbers_with_the_variable_name() {
        let error = RuntimeOverrides::from_lookup(lookup(&[(RETRY_MAX_ATTEMPTS_ENV, "many")]))
            .expect_err("malformed retry count rejected");
        assert!(error.contains(RETRY_MAX_ATTEMPTS_ENV), "{error}");
    }
}

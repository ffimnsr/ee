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

use serde::{Deserialize, Serialize};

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
/// Typed per-model overrides encoded as a bounded JSON object.
pub const MODEL_OVERRIDES_ENV: &str = "EE_AGENT_MODEL_OVERRIDES";
/// Largest accepted typed per-model override block, in entries.
pub const MAX_MODEL_OVERRIDES: usize = 4096;
/// Largest accepted typed overrides payload, in bytes.
pub const MAX_MODEL_OVERRIDES_BYTES: usize = 1024 * 1024;
/// Largest accepted typed header name or value, in bytes.
pub const MAX_OVERRIDE_HEADER_BYTES: usize = 4096;
/// Largest accepted number of headers on one typed model override.
pub const MAX_OVERRIDE_HEADERS: usize = 32;
/// Opt-in git-worktree isolation for provider write subagents.
pub const WORKTREE_ISOLATION_ENV: &str = "EE_WORKTREE_ISOLATION";
/// Keep completed child worktrees for host apply instead of pruning them.
pub const KEEP_WORKTREES_ENV: &str = "EE_KEEP_WORKTREES";
/// Approval-classifier enablement: `off` (default) or `auto`.
pub const APPROVAL_CLASSIFIER_ENV: &str = "EE_APPROVAL_CLASSIFIER";
/// Registered model id used by the approval classifier.
pub const APPROVAL_CLASSIFIER_MODEL_ENV: &str = "EE_APPROVAL_CLASSIFIER_MODEL";
/// Canonical host-to-provider critic enable flag (`1` or `0`).
pub const CRITIC_ENABLED_ENV: &str = "EE_CRITIC_ENABLED";
/// Canonical host-to-provider critic model selector: `auto` or an exact id.
pub const CRITIC_MODEL_ENV: &str = "EE_CRITIC_MODEL";
/// Canonical host-to-provider critic timeout in milliseconds (omitted = none).
pub const CRITIC_TIMEOUT_MS_ENV: &str = "EE_CRITIC_TIMEOUT_MS";

/// Deprecated out-of-band OpenCode configuration file name.
pub const LEGACY_OPENCODE_CONFIG_FILE: &str = "agent-opencode.json";
/// Deprecated out-of-band OpenRouter configuration file name.
pub const LEGACY_OPENROUTER_CONFIG_FILE: &str = "agent-openrouter.json";

/// Typed per-model provider override.
///
/// The host serializes this map into [`MODEL_OVERRIDES_ENV`] so a typed
/// `[agents.servers.<id>.models.<model>]` block replaces the deprecated
/// out-of-band provider JSON files for disabled models, variants, headers,
/// and request-body overlays.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelRuntimeOverride {
    /// Exclude this model from flag, environment, and default selection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disabled: Option<bool>,
    /// Reasoning variant appended when the selector carries none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
    /// Extra request headers for this model.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    /// Request-body fields deep-merged into this model's requests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<serde_json::Value>,
}

impl ModelRuntimeOverride {
    /// Whether this block changes nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

/// Verifies one typed model override map is within the host contract bounds.
pub fn validate_model_overrides(
    overrides: &BTreeMap<String, ModelRuntimeOverride>,
) -> Result<(), String> {
    if overrides.len() > MAX_MODEL_OVERRIDES {
        return Err(format!("{MODEL_OVERRIDES_ENV} has more than {MAX_MODEL_OVERRIDES} entries"));
    }
    for (model, entry) in overrides {
        if model.trim().is_empty() {
            return Err(format!("{MODEL_OVERRIDES_ENV} contains an empty model id"));
        }
        if entry.headers.len() > MAX_OVERRIDE_HEADERS {
            return Err(format!(
                "{MODEL_OVERRIDES_ENV}.{model} has more than {MAX_OVERRIDE_HEADERS} headers"
            ));
        }
        for (name, value) in &entry.headers {
            if name.trim().is_empty()
                || name.len() > MAX_OVERRIDE_HEADER_BYTES
                || value.len() > MAX_OVERRIDE_HEADER_BYTES
            {
                return Err(format!(
                    "{MODEL_OVERRIDES_ENV}.{model}.headers contains an empty or oversized entry"
                ));
            }
        }
        if entry.variant.as_deref().is_some_and(|variant| variant.trim().is_empty()) {
            return Err(format!("{MODEL_OVERRIDES_ENV}.{model}.variant must not be empty"));
        }
        if entry.body.as_ref().is_some_and(|body| !body.is_object()) {
            return Err(format!("{MODEL_OVERRIDES_ENV}.{model}.body must be an object"));
        }
    }
    Ok(())
}
///
/// Every field is optional: an unset knob keeps the provider's own default or
/// legacy environment fallback.
#[derive(Debug, Clone, Default, PartialEq)]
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
    /// Typed per-model overrides keyed by exact provider model id.
    pub model_overrides: BTreeMap<String, ModelRuntimeOverride>,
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
            model_overrides: model_overrides_from_lookup(&mut lookup)?,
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
        if !self.model_overrides.is_empty()
            && let Ok(encoded) = serde_json::to_string(&self.model_overrides)
        {
            env.insert(String::from(MODEL_OVERRIDES_ENV), encoded);
        }
    }
}

fn model_overrides_from_lookup<F>(
    lookup: &mut F,
) -> Result<BTreeMap<String, ModelRuntimeOverride>, String>
where
    F: FnMut(&str) -> Option<String>,
{
    let Some(value) = trimmed(lookup(MODEL_OVERRIDES_ENV)) else {
        return Ok(BTreeMap::new());
    };
    if value.len() > MAX_MODEL_OVERRIDES_BYTES {
        return Err(format!("{MODEL_OVERRIDES_ENV} exceeds {MAX_MODEL_OVERRIDES_BYTES} bytes"));
    }
    let overrides: BTreeMap<String, ModelRuntimeOverride> =
        serde_json::from_str(&value).map_err(|error| {
            format!("{MODEL_OVERRIDES_ENV} is not a valid override object: {error}")
        })?;
    validate_model_overrides(&overrides)?;
    Ok(overrides)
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

    #[test]
    fn typed_model_overrides_round_trip_through_the_environment_contract() {
        let encoded = serde_json::json!({
            "vendor/model": {
                "disabled": true,
                "variant": "high",
                "headers": { "x-route": "test" },
                "body": { "reasoning": { "effort": "high" } }
            }
        })
        .to_string();
        let overrides = RuntimeOverrides::from_lookup(lookup(&[(MODEL_OVERRIDES_ENV, &encoded)]))
            .expect("typed model overrides parse");
        let model = overrides.model_overrides.get("vendor/model").expect("model entry");
        assert_eq!(model.disabled, Some(true));
        assert_eq!(model.variant.as_deref(), Some("high"));
        assert_eq!(model.headers.get("x-route").map(String::as_str), Some("test"));

        let mut env = BTreeMap::new();
        overrides.apply_to_env(&mut env);
        let encoded = env.get(MODEL_OVERRIDES_ENV).expect("overrides forwarded");
        let decoded: BTreeMap<String, ModelRuntimeOverride> =
            serde_json::from_str(encoded).expect("round-trip decode");
        assert_eq!(decoded, overrides.model_overrides);
    }

    #[test]
    fn rejects_malformed_or_unbounded_typed_model_overrides() {
        let error = RuntimeOverrides::from_lookup(lookup(&[(MODEL_OVERRIDES_ENV, "{not json")]))
            .expect_err("malformed override object rejected");
        assert!(error.contains(MODEL_OVERRIDES_ENV), "{error}");

        let error = RuntimeOverrides::from_lookup(lookup(&[(
            MODEL_OVERRIDES_ENV,
            r#"{"model":{"body":[1,2]}}"#,
        )]))
        .expect_err("non-object body rejected");
        assert!(error.contains("body"), "{error}");

        let oversized = "x".repeat(MAX_MODEL_OVERRIDES_BYTES + 1);
        let error = RuntimeOverrides::from_lookup(lookup(&[(MODEL_OVERRIDES_ENV, &oversized)]))
            .expect_err("oversized override payload rejected");
        assert!(error.contains("exceeds"), "{error}");
    }
}

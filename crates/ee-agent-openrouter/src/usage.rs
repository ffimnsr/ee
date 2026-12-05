//! OpenRouter `/usage` slash command and explicit credit probe.
//!
//! The command is advertised through the shared `CommandProvider` wrapper and
//! resolves the same key endpoint as `--usage`; no session startup path performs
//! the network call. Reports are bounded, terminal-safe text and never include
//! the API key.

use std::time::Duration;

use ee_agent_acp_server::{AgentCommand, ProviderFuture};
use ee_agent_protocol::AvailableCommand;
use serde_json::Value;

use crate::config::Config;

/// Advertised command name.
pub const USAGE_COMMAND_NAME: &str = "usage";
/// Largest accepted key-endpoint response.
const MAX_USAGE_RESPONSE_BYTES: usize = 1024 * 1024;
/// Hard cap for the rendered report.
const MAX_USAGE_TEXT_BYTES: usize = 8 * 1024;

/// The `/usage` command advertised to ACP clients.
#[must_use]
pub fn usage_available_command() -> AvailableCommand {
    AvailableCommand::new(
        USAGE_COMMAND_NAME,
        "Show OpenRouter credit usage, limits, and rate-limit status.",
    )
}

/// Resolved key-endpoint probe.
#[derive(Debug, Clone)]
pub struct UsageProbe {
    url: String,
    api_key: String,
    site_url: Option<String>,
    app_title: String,
    timeout: Duration,
}

impl UsageProbe {
    /// Resolves the probe from a finished provider configuration.
    ///
    /// # Errors
    ///
    /// Returns a diagnostic when the credential or endpoint is missing.
    pub fn resolve(config: &Config) -> Result<Self, String> {
        let api_key = config
            .api_key
            .clone()
            .filter(|key| !key.is_empty())
            .ok_or_else(|| String::from("OPENROUTER_API_KEY is required for /usage"))?;
        let url = crate::config::key_url(&config.api_url)?;
        Ok(Self {
            url,
            api_key,
            site_url: config.site_url.clone(),
            app_title: config.app_title.clone(),
            timeout: config.timeouts.total.unwrap_or(Duration::from_secs(30)),
        })
    }

    /// The resolved key endpoint.
    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }
}

/// Fetches the key/credit report. Explicit calls only.
///
/// # Errors
///
/// Returns a bounded diagnostic for transport, status, size, or JSON failures.
pub async fn fetch_usage(probe: &UsageProbe) -> Result<Value, String> {
    let client = reqwest::Client::builder()
        .timeout(probe.timeout)
        .build()
        .map_err(|error| format!("failed to build HTTP client: {error}"))?;
    let mut request = client.get(&probe.url).bearer_auth(&probe.api_key);
    if let Some(site) = probe.site_url.as_deref() {
        request = request.header("HTTP-Referer", site);
    }
    request = request.header("X-Title", &probe.app_title);
    let response = request.send().await.map_err(|error| format!("{}: {error}", probe.url))?;
    let status = response.status();
    if response.content_length().is_some_and(|length| length > MAX_USAGE_RESPONSE_BYTES as u64) {
        return Err(format!("{}: response exceeds {MAX_USAGE_RESPONSE_BYTES} bytes", probe.url));
    }
    let bytes = response.bytes().await.map_err(|error| format!("{}: {error}", probe.url))?;
    if bytes.len() > MAX_USAGE_RESPONSE_BYTES {
        return Err(format!("{}: response exceeds {MAX_USAGE_RESPONSE_BYTES} bytes", probe.url));
    }
    if !status.is_success() {
        return Err(format!("{}: HTTP {status}", probe.url));
    }
    serde_json::from_slice(&bytes).map_err(|error| format!("{}: invalid JSON: {error}", probe.url))
}

/// Renders one key/credit report as bounded, terminal-safe text.
#[must_use]
pub fn format_usage(value: &Value) -> String {
    let data = value.get("data").unwrap_or(value);
    let mut lines: Vec<String> = vec![String::from("OpenRouter usage")];
    if let Some(label) = data.get("label").and_then(Value::as_str)
        && !label.trim().is_empty()
    {
        lines.push(format!("key: {}", sanitize(label)));
    }
    if let Some(usage) = numeric(data, "usage") {
        lines.push(format!("usage: ${usage:.4}"));
    }
    if let Some(limit) = numeric(data, "limit") {
        lines.push(format!("limit: ${limit:.4}"));
    }
    if let Some(remaining) = numeric(data, "limit_remaining") {
        lines.push(format!("remaining: ${remaining:.4}"));
    }
    if let Some(free) = data.get("is_free_tier").and_then(Value::as_bool) {
        lines.push(format!("free tier: {free}"));
    }
    if let Some(rate) = data.get("rate_limit")
        && let (Some(requests), Some(interval)) = (
            rate.get("requests").and_then(Value::as_u64),
            rate.get("interval").and_then(Value::as_str),
        )
    {
        lines.push(format!("rate limit: {requests} requests per {interval}"));
    }
    bound(lines.join("\n"))
}

/// Renders one bounded usage failure.
#[must_use]
pub fn format_usage_error(error: &str) -> String {
    bound(format!("OpenRouter usage unavailable: {}", sanitize(error)))
}

fn numeric(data: &Value, key: &str) -> Option<f64> {
    data.get(key).and_then(Value::as_f64)
}

fn sanitize(value: &str) -> String {
    value.chars().filter(|ch| !ch.is_control()).take(160).collect()
}

fn bound(mut text: String) -> String {
    if text.len() > MAX_USAGE_TEXT_BYTES {
        let mut boundary = MAX_USAGE_TEXT_BYTES.saturating_sub(4);
        while !text.is_char_boundary(boundary) {
            boundary -= 1;
        }
        text.truncate(boundary);
        text.push_str("...");
    }
    text
}

/// The OpenRouter `/usage` command implementation.
pub struct UsageCommand {
    probe: UsageProbe,
}

impl UsageCommand {
    /// Wraps a resolved probe.
    #[must_use]
    pub fn new(probe: UsageProbe) -> Self {
        Self { probe }
    }
}

impl AgentCommand for UsageCommand {
    fn name(&self) -> &'static str {
        USAGE_COMMAND_NAME
    }

    fn description(&self) -> &'static str {
        "Show OpenRouter credit usage, limits, and rate-limit status."
    }

    fn execute(&self) -> ProviderFuture<Result<String, String>> {
        let probe = self.probe.clone();
        Box::pin(async move {
            Ok(fetch_usage(&probe)
                .await
                .map(|value| format_usage(&value))
                .unwrap_or_else(|error| format_usage_error(&error)))
        })
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser;
    use serde_json::json;

    use super::*;

    #[test]
    fn report_names_credits_and_rate_limit() {
        let report = json!({
            "data": {
                "label": "ee-test",
                "usage": 1.5,
                "limit": 10.0,
                "limit_remaining": 8.5,
                "is_free_tier": false,
                "rate_limit": { "requests": 60, "interval": "1m" }
            }
        });
        let text = format_usage(&report);
        assert!(text.contains("usage: $1.5000"), "{text}");
        assert!(text.contains("limit: $10.0000"), "{text}");
        assert!(text.contains("remaining: $8.5000"), "{text}");
        assert!(text.contains("rate limit: 60 requests per 1m"), "{text}");
    }

    #[test]
    fn report_sanitizes_control_characters_and_bounds_output() {
        let report = json!({ "data": { "label": "a\u{1b}[31m" } });
        let text = format_usage(&report);
        assert!(!text.contains('\u{1b}'), "{text}");

        let error = format_usage_error(&format!("bad\u{1b}[0m {}", "x".repeat(20_000)));
        assert!(error.len() <= MAX_USAGE_TEXT_BYTES, "{}", error.len());
        assert!(error.starts_with("OpenRouter usage unavailable:"), "{error}");
    }

    #[test]
    fn command_carries_name_and_description() {
        let command = usage_available_command();
        assert_eq!(command.name, USAGE_COMMAND_NAME);
        assert!(!command.description.is_empty());
    }

    #[test]
    fn probe_requires_a_key_and_derives_the_key_endpoint() {
        let dotenv = std::collections::BTreeMap::from([(
            String::from("OPENROUTER_API_KEY"),
            String::from("sk-test"),
        )]);
        let args = crate::config::Args::try_parse_from([
            "ee-agent-openrouter",
            "--model",
            "deepseek/deepseek-v4-flash",
        ])
        .expect("args");
        let config = Config::from_args_and_dotenv(args, &dotenv).expect("config");
        let probe = UsageProbe::resolve(&config).expect("probe");
        assert_eq!(probe.url(), "https://openrouter.ai/api/v1/key");

        let args = crate::config::Args::try_parse_from([
            "ee-agent-openrouter",
            "--model",
            "deepseek/deepseek-v4-flash",
        ])
        .expect("args");
        let config =
            Config::from_args_and_dotenv(args, &std::collections::BTreeMap::new()).expect("config");
        assert!(UsageProbe::resolve(&config).is_err(), "a key is required");
    }
}

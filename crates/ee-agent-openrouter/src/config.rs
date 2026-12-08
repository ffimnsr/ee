//! CLI arguments and runtime configuration for the OpenRouter agent.
//!
//! Every knob keeps its historical `OPENROUTER_*` environment variable and
//! default.  Values that are neither CLI flags nor environment variables can
//! come from the local `.env` file via [`Config::from_args_and_dotenv`].

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::str::FromStr;
use std::time::Duration;

use clap::{ArgAction, Parser, builder::BoolishValueParser};
use ee_agent_orchestrator::{ModelFamily, RubberDuckConfig, RubberDuckMode};
use ee_chat_completions::Timeouts;

pub use crate::config_file::ConfigError;

mod manifest;

pub use manifest::{remote_choices, setup_manifest};

/// Default OpenRouter chat-completions endpoint.
pub const DEFAULT_API_URL: &str = "https://openrouter.ai/api/v1/chat/completions";
/// Default OpenRouter Responses endpoint.
pub const DEFAULT_RESPONSES_URL: &str = "https://openrouter.ai/api/v1/responses";
/// Default OpenRouter model id.
pub const DEFAULT_MODEL: &str = "deepseek/deepseek-v4-flash-0731";
/// Default system prompt sent with each session history.
pub const DEFAULT_SYSTEM_PROMPT: &str = "You are an agent running inside ee editor. Answer concisely and help with software engineering tasks. Use available tools for workspace file reads; never print tool-call syntax as prose.";
/// Default stored messages kept verbatim at the tail after `/compact`.
pub const DEFAULT_COMPACT_RETAINED_TAIL: usize = 8;
/// Default maximum serialized bytes of history included in one compaction
/// request (system prompt and compaction prompt included).
pub const DEFAULT_COMPACT_MAX_INPUT_BYTES: usize = 64 * 1024;
/// Default model context-window size in tokens, used for the ACP
/// `usage_update` context-window denominator.
pub const DEFAULT_CONTEXT_WINDOW_TOKENS: u64 = 200_000;
/// Default percentage of the context window that triggers automatic session
/// compaction after OpenRouter reports a near-limit request.
pub const DEFAULT_AUTO_COMPACT_THRESHOLD_PERCENT: u8 = 80;
/// Default maximum transient/429 retries per model call.
pub const DEFAULT_RETRY_MAX_ATTEMPTS: u32 = 10;
/// Default initial retry backoff: 500 ms.
pub const DEFAULT_RETRY_BASE_DELAY_MS: u64 = 500;
/// Default retry backoff cap: 30 seconds.
pub const DEFAULT_RETRY_MAX_DELAY_MS: u64 = 30_000;
/// OpenRouter `/compact` strategy: `local` (default), `native`, or `auto`.
pub const COMPACTION_MODE_ENV: &str = "OPENROUTER_COMPACTION_MODE";

fn parse_positive_usize(value: &str) -> Result<usize, String> {
    let value = value.parse::<usize>().map_err(|_| String::from("must be a positive integer"))?;
    if value == 0 {
        return Err(String::from("must be at least 1"));
    }
    Ok(value)
}

fn parse_positive_u64(value: &str) -> Result<u64, String> {
    let value = value.parse::<u64>().map_err(|_| String::from("must be a positive integer"))?;
    if value == 0 {
        return Err(String::from("must be at least 1"));
    }
    Ok(value)
}

/// Builds the per-phase HTTP budgets from explicit arguments, typed runtime
/// settings, and the historical `OPENROUTER_TIMEOUT_*` variables.
///
/// The historical `--timeout-ms` / `OPENROUTER_TIMEOUT_MS` value is the
/// whole-exchange budget; the header and chunk budgets fall back to the shared
/// reference defaults when unset.
fn timeouts_from_args<F>(
    args: &Args,
    runtime: &ee_agent_protocol::RuntimeOverrides,
    lookup: &F,
) -> Result<Timeouts, ConfigError>
where
    F: Fn(&str) -> Option<String>,
{
    let defaults = Timeouts::new();
    let total = args
        .timeout_total_ms
        .or(args.timeout_ms)
        .or(runtime.timeout_ms)
        .or(env_option(lookup, "OPENROUTER_TIMEOUT_TOTAL_MS", parse_positive_u64)?)
        .or(env_option(lookup, "OPENROUTER_TIMEOUT_MS", parse_positive_u64)?);
    let headers = args
        .timeout_headers_ms
        .or(runtime.headers_timeout_ms)
        .or(env_option(lookup, "OPENROUTER_TIMEOUT_HEADERS_MS", parse_positive_u64)?)
        .map_or(defaults.headers, Duration::from_millis);
    let chunk = args
        .timeout_chunk_ms
        .or(runtime.chunk_timeout_ms)
        .or(env_option(lookup, "OPENROUTER_TIMEOUT_CHUNK_MS", parse_positive_u64)?)
        .map_or(defaults.chunk, Duration::from_millis);
    Ok(Timeouts { total: total.map(Duration::from_millis), headers, chunk })
}

/// Parses one environment or `.env` value with a bounded diagnostic.
fn env_option<T, F>(
    lookup: &F,
    variable: &'static str,
    parse: impl Fn(&str) -> Result<T, String>,
) -> Result<Option<T>, ConfigError>
where
    F: Fn(&str) -> Option<String>,
{
    match lookup(variable).filter(|value| !value.trim().is_empty()) {
        Some(raw) => parse(raw.trim()).map(Some).map_err(|detail| ConfigError::InvalidOption {
            variable: String::from(variable),
            detail,
        }),
        None => Ok(None),
    }
}

fn resolved_usize<F>(
    explicit: Option<usize>,
    lookup: &F,
    variable: &'static str,
    default: usize,
) -> Result<usize, ConfigError>
where
    F: Fn(&str) -> Option<String>,
{
    Ok(explicit.or(env_option(lookup, variable, parse_usize_value)?).unwrap_or(default))
}

fn parse_u32_value(raw: &str) -> Result<u32, String> {
    raw.parse::<u32>().map_err(|_| String::from("must be a non-negative integer"))
}

fn parse_u64_value(raw: &str) -> Result<u64, String> {
    raw.parse::<u64>().map_err(|_| String::from("must be a non-negative integer"))
}

fn parse_usize_value(raw: &str) -> Result<usize, String> {
    raw.parse::<usize>().map_err(|_| String::from("must be a non-negative integer"))
}

fn parse_bool_value(raw: &str) -> Result<bool, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        _ => Err(String::from("must be a boolean (true/false, 1/0, yes/no, on/off)")),
    }
}

/// Parses the canonical `EE_CRITIC_ENABLED` flag.
fn parse_critic_enabled(value: &str) -> Result<bool, ConfigError> {
    parse_bool_value(value).map_err(|detail| ConfigError::InvalidOption {
        variable: String::from(ee_agent_protocol::provider_runtime::CRITIC_ENABLED_ENV),
        detail,
    })
}

fn parse_critic_timeout_ms(value: &str) -> Result<u64, ConfigError> {
    let parsed = value.parse::<u64>().map_err(|_| ConfigError::InvalidOption {
        variable: String::from(ee_agent_protocol::provider_runtime::CRITIC_TIMEOUT_MS_ENV),
        detail: String::from("must be a positive integer"),
    })?;
    if parsed == 0 {
        return Err(ConfigError::InvalidOption {
            variable: String::from(ee_agent_protocol::provider_runtime::CRITIC_TIMEOUT_MS_ENV),
            detail: String::from("must be at least 1"),
        });
    }
    Ok(parsed)
}

/// Typed family for a known vendor prefix, or an explicit `other:` family for
/// unrecognized vendors. Custom explicit critic ids get a family from this
/// prefix before the provider fails.
fn vendor_family(model_id: &str) -> Option<ModelFamily> {
    let vendor = model_id.rsplit_once('/')?.0.trim().to_ascii_lowercase();
    if vendor.is_empty() {
        return None;
    }
    let family = match vendor.as_str() {
        "openai" => ModelFamily::OpenAi,
        "anthropic" => ModelFamily::Anthropic,
        "google" => ModelFamily::Google,
        "deepseek" => ModelFamily::DeepSeek,
        "meta" | "meta-llama" => ModelFamily::Meta,
        "mistral" | "mistralai" => ModelFamily::Mistral,
        "qwen" => ModelFamily::Qwen,
        "x-ai" | "xai" => ModelFamily::Xai,
        other => ModelFamily::Other(other.to_string()),
    };
    family.validate().ok()
}

fn family_for_model(model_id: &str) -> Option<ModelFamily> {
    let base = base_model_id(model_id);
    // Vendor identity wins over the catalog's upstream model-family slug: two
    // ids from the same vendor must not be treated as contrasting families.
    vendor_family(base).or_else(|| {
        crate::catalog::find(base).and_then(|entry| {
            if entry.family.trim().is_empty() {
                return None;
            }
            let family = ModelFamily::from_str(entry.family)
                .unwrap_or_else(|_| ModelFamily::Other(entry.family.to_string()));
            family.validate().ok()
        })
    })
}

fn family_label(family: &ModelFamily) -> String {
    match family {
        ModelFamily::OpenAi => String::from("openai"),
        ModelFamily::Anthropic => String::from("anthropic"),
        ModelFamily::Google => String::from("google"),
        ModelFamily::DeepSeek => String::from("deepseek"),
        ModelFamily::Meta => String::from("meta"),
        ModelFamily::Mistral => String::from("mistral"),
        ModelFamily::Qwen => String::from("qwen"),
        ModelFamily::Xai => String::from("xai"),
        ModelFamily::Other(identity) => format!("other:{identity}"),
        _ => String::from("other:unknown"),
    }
}

fn is_free_model(entry: &crate::catalog::CatalogModel) -> bool {
    entry.cost.is_some_and(|cost| cost.input_micros == 0 && cost.output_micros == 0)
}

/// Picks the zero-config critic: the first catalog chat model whose vendor
/// family differs from the root, skipping disabled and filtered-free entries.
fn auto_critic_model(
    root_model: &str,
    root_family: Option<&ModelFamily>,
    disable_free_models: bool,
    file: &crate::config_file::FileConfig,
) -> Option<(String, ModelFamily)> {
    let root_family = root_family?;
    for model_id in crate::catalog::chat_model_ids() {
        if model_id == root_model || file.resolve(model_id).disabled {
            continue;
        }
        let Some(entry) = crate::catalog::find(model_id) else {
            continue;
        };
        if disable_free_models && is_free_model(entry) {
            continue;
        }
        let Some(family) = family_for_model(model_id) else {
            continue;
        };
        if &family != root_family {
            return Some((model_id.to_string(), family));
        }
    }
    None
}

fn parse_percentage(value: &str) -> Result<u8, String> {
    let value =
        value.parse::<u8>().map_err(|_| String::from("must be an integer from 0 through 100"))?;
    if value > 100 {
        return Err(String::from("must be an integer from 0 through 100"));
    }
    Ok(value)
}

/// Protocol route a session uses on OpenRouter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OpenRouterApiKind {
    /// OpenAI-compatible `/chat/completions` (default).
    #[default]
    Chat,
    /// OpenAI `/responses`.
    Responses,
}

impl OpenRouterApiKind {
    /// Stable lowercase label used by configuration and listings.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Responses => "responses",
        }
    }

    /// Parses the configured route name.
    ///
    /// # Errors
    ///
    /// Returns guidance naming the accepted values.
    pub fn parse(value: &str) -> Result<Self, String> {
        match value.trim().to_ascii_lowercase().as_str() {
            "chat" | "chat-completions" => Ok(Self::Chat),
            "responses" => Ok(Self::Responses),
            other => Err(format!(
                "unsupported OpenRouter API kind {other:?}: expected \"chat\" or \"responses\""
            )),
        }
    }
}

/// Command-line arguments; every field also reads its `OPENROUTER_*`
/// environment variable.
#[derive(Debug, Parser)]
#[command(version, about = "ACP stdio bridge for OpenRouter chat completions")]
pub struct Args {
    /// Print ee setup manifest JSON and exit without starting the agent.
    #[arg(long)]
    pub ee_config: bool,
    /// List catalog models with limits, modalities, reasoning variants, and
    /// cost, then exit without reading a credential or contacting the network.
    #[arg(long, conflicts_with = "ee_config")]
    pub list_models: bool,
    /// Emit machine-readable JSON for `--list-models`.
    #[arg(long, requires = "list_models")]
    pub json: bool,
    /// Resolve and print the exact route for the selected model, then exit.
    #[arg(long, conflicts_with_all = ["print_catalog", "ee_config", "discover_models"])]
    pub print_route: bool,
    /// Print every documented OpenRouter catalog entry, then exit.
    #[arg(long, conflicts_with = "ee_config")]
    pub print_catalog: bool,
    /// Fetch provider model metadata (one network call) and print it as
    /// display-only JSON; live metadata never changes routing.
    #[arg(long, conflicts_with = "ee_config")]
    pub discover_models: bool,
    /// Query the OpenRouter key/credit endpoint, then exit. No other path
    /// performs this network call.
    #[arg(
        long,
        conflicts_with_all = ["print_route", "print_catalog", "list_models", "discover_models"]
    )]
    pub usage: bool,
    /// OpenRouter model id, e.g. deepseek/deepseek-v4-flash-0731.
    #[arg(long)]
    model: Option<String>,
    /// Declared root model family; optional override for custom routes.
    #[arg(long)]
    model_family: Option<String>,
    /// Chat completions endpoint.
    #[arg(long)]
    api_url: Option<String>,
    /// Protocol route: `chat` (default) or `responses`.
    #[arg(long, value_parser = OpenRouterApiKind::parse)]
    api_kind: Option<OpenRouterApiKind>,
    /// Responses endpoint used when `--api-kind responses`.
    #[arg(long)]
    responses_url: Option<String>,
    /// Optional HTTP-Referer value recommended by OpenRouter.
    #[arg(long)]
    site_url: Option<String>,
    /// Optional X-Title value recommended by OpenRouter.
    #[arg(long)]
    app_title: Option<String>,
    /// Whole-exchange timeout in milliseconds (historical alias; unset is
    /// unbounded and the per-phase budgets apply).
    #[arg(long, hide = true)]
    timeout_ms: Option<u64>,
    /// Whole-exchange timeout in milliseconds (unset = unbounded).
    #[arg(long)]
    timeout_total_ms: Option<u64>,
    /// Budget until response headers arrive, in milliseconds.
    #[arg(long)]
    timeout_headers_ms: Option<u64>,
    /// Idle budget between streamed chunks, in milliseconds.
    #[arg(long)]
    timeout_chunk_ms: Option<u64>,
    /// Emit provider session-affinity headers (`OPENROUTER_SESSION_HEADERS`).
    #[arg(long, action = ArgAction::Set)]
    session_headers: Option<bool>,
    /// Optional OpenRouter reasoning effort (`none`, `minimal`, `low`, `medium`,
    /// `high`, `xhigh`, or `max`; the selected model's catalog row decides which
    /// values reach the request).
    #[arg(long)]
    reasoning_effort: Option<String>,
    /// System prompt sent with each session history.
    #[arg(long)]
    system_prompt: Option<String>,
    /// Stored messages kept verbatim at the tail after `/compact`.
    #[arg(long)]
    compact_retained_tail: Option<usize>,
    /// Maximum serialized bytes of history included in one compaction request.
    #[arg(long)]
    compact_max_input_bytes: Option<usize>,
    /// Model context-window size in tokens (reported as `usage_update.size`).
    /// Blank uses the catalog limit, then the default.
    #[arg(long, value_parser = parse_positive_u64)]
    context_window: Option<u64>,
    /// Percentage of the context window that triggers automatic compaction after
    /// a reported near-limit request. Zero disables automatic compaction.
    #[arg(long, value_parser = parse_percentage)]
    auto_compact_threshold_percent: Option<u8>,
    /// Maximum model–tool iterations and model calls per orchestrated turn.
    /// Omit for unlimited.
    #[arg(long, value_parser = parse_positive_usize)]
    max_iterations: Option<usize>,
    /// Maximum transient/429 retries per model call before failing the turn.
    #[arg(long)]
    retry_max_attempts: Option<u32>,
    /// Initial retry backoff in milliseconds (doubles per attempt, capped).
    #[arg(long)]
    retry_base_delay_ms: Option<u64>,
    /// Retry backoff cap in milliseconds (and cap for server Retry-After hints).
    #[arg(long)]
    retry_max_delay_ms: Option<u64>,
    /// Directory for durable turn checkpoints (recovery); unset keeps
    /// checkpoints in memory only.
    #[arg(long)]
    checkpoint_dir: Option<PathBuf>,
    /// Explicit durable session-log root. Records and content-addressed
    /// message bodies are written under `<dir>/session-log`.
    #[arg(long)]
    session_log_dir: Option<PathBuf>,
    /// Durable session log under `<session-state-dir>/session-log`. Enabled by
    /// default; set `EE_SESSION_LOG_DURABLE=false` or
    /// `EE_SESSION_LOG_DISABLE=1` to opt out.
    #[arg(
        long,
        action = ArgAction::Set,
        value_parser = BoolishValueParser::new(),
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "true",
    )]
    session_log_durable: Option<bool>,
    /// `/compact` strategy: `local` (default), `native`, or `auto`.
    #[arg(long)]
    compaction_mode: Option<String>,
}

/// Resolved agent configuration.
#[derive(Clone)]
pub struct Config {
    /// OpenRouter model id.
    pub model: String,
    /// Explicit root model family identity.
    pub model_family: Option<String>,
    /// Optional independent rubber-duck critic model id.
    pub rubber_duck_model: Option<String>,
    /// Explicit critic model family identity.
    pub rubber_duck_model_family: Option<String>,
    /// Resolved internal critic mode and resource policy.
    pub rubber_duck: RubberDuckConfig,
    /// Chat completions endpoint.
    pub api_url: String,
    /// Protocol route: chat completions or OpenAI Responses.
    pub api_kind: OpenRouterApiKind,
    /// Responses endpoint used when `api_kind` is `Responses`.
    pub responses_url: String,
    /// OpenRouter API key; never logged, used only for the Authorization
    /// header.
    pub api_key: Option<String>,
    /// Optional HTTP-Referer value.
    pub site_url: Option<String>,
    /// X-Title value.
    pub app_title: String,
    /// Per-phase HTTP budgets.
    pub timeouts: Timeouts,
    /// System prompt sent with each session history.
    pub system_prompt: String,
    /// Optional reasoning effort passed as `reasoning.effort`.
    pub reasoning_effort: Option<String>,
    /// Stored messages kept verbatim at the tail after `/compact`.
    pub compact_retained_tail: usize,
    /// Maximum serialized bytes of history included in one compaction
    /// request (system prompt and compaction prompt included).
    pub compact_max_input_bytes: usize,
    /// Model context-window size in tokens; the ACP `usage_update.size`.
    pub context_window: u64,
    /// Percentage of the context window that triggers automatic compaction after
    /// a reported near-limit request. Zero disables automatic compaction.
    pub auto_compact_threshold_percent: u8,
    /// Shared maximum for model–tool iterations and model calls per turn.
    pub max_iterations: Option<usize>,
    /// Maximum transient/429 retries per model call before failing the turn.
    pub retry_max_attempts: u32,
    /// Initial retry backoff (doubles per attempt, capped at
    /// `retry_max_delay_ms`).
    pub retry_base_delay: Duration,
    /// Retry backoff cap and cap for server Retry-After hints.
    pub retry_max_delay: Duration,
    /// `.env` values loaded by the frontend before config resolution. They
    /// back request options that are not typed fields so `.env` and process
    /// env behave identically.
    pub dotenv: std::collections::BTreeMap<String, String>,
    /// Durable checkpoint directory for orchestrator recovery.
    pub checkpoint_dir: Option<PathBuf>,
    /// Explicit durable session-log root; the default root is the normal
    /// session-state directory when none is set.
    pub session_log_dir: Option<PathBuf>,
    /// Durable session log under the normal session-state directory.
    pub session_log_durable: bool,
    /// Whether provider session-affinity headers are emitted.
    pub session_headers: bool,
    /// `/compact` strategy; `local` keeps the summary path that works on every
    /// route.
    pub compaction_mode: ee_agent_orchestrator::CompactionMode,
    /// Overlay resolved from the optional agent configuration file.
    pub file: crate::config_file::ResolvedConfig,
}

impl std::fmt::Debug for Config {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Config")
            .field("model", &self.model)
            .field("model_family", &self.model_family)
            .field("rubber_duck_model", &self.rubber_duck_model)
            .field("rubber_duck_model_family", &self.rubber_duck_model_family)
            .field("rubber_duck", &self.rubber_duck)
            .field("api_url", &self.api_url)
            .field("api_kind", &self.api_kind)
            .field("responses_url", &self.responses_url)
            .field("api_key", &self.api_key.as_ref().map(|_| "[redacted]"))
            .field("site_url", &self.site_url)
            .field("app_title", &self.app_title)
            .field("timeouts", &self.timeouts)
            .field("compaction_mode", &self.compaction_mode)
            .field("file_headers", &self.file.headers.len())
            .field("file_body", &self.file.body.is_some())
            .finish_non_exhaustive()
    }
}

impl Config {
    /// Resolves a configuration from parsed arguments plus `.env` fallbacks
    /// for the variables that are not CLI flags (`OPENROUTER_API_KEY`,
    /// `OPENROUTER_SITE_URL`), then applies the optional agent config file.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError`] for a malformed configuration file, a disabled
    /// model, an invalid compaction mode, or provider compaction forced on a
    /// route that does not advertise it.
    pub fn from_args_and_dotenv(
        args: Args,
        dotenv: &BTreeMap<String, String>,
    ) -> Result<Self, ConfigError> {
        let mut lookup = |name: &str| Self::env_or_dotenv(name, dotenv);
        let file = crate::config_file::load(&mut lookup)
            .map_err(|detail| ConfigError::ConfigFile { detail })?;
        Self::from_args_and_dotenv_with_file(args, dotenv, file)
    }

    /// Resolves a configuration with an explicit configuration file.
    ///
    /// Test fixtures pass a parsed file here; production code goes through
    /// [`Config::from_args_and_dotenv`].
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError`] for a disabled model, an invalid compaction
    /// mode, or provider compaction forced on a route that does not advertise
    /// it.
    pub fn from_args_and_dotenv_with_file(
        args: Args,
        dotenv: &BTreeMap<String, String>,
        mut file: crate::config_file::FileConfig,
    ) -> Result<Self, ConfigError> {
        let lookup = |name: &str| Self::env_or_dotenv(name, dotenv);
        // Typed `[agents.servers.<id>]` settings arrive through the canonical
        // `EE_AGENT_*` variables and win over the historical provider-prefixed
        // variables. Explicit CLI flags remain the standalone override.
        let runtime =
            ee_agent_protocol::RuntimeOverrides::from_lookup(&lookup).map_err(|detail| {
                ConfigError::InvalidOption { variable: String::from("EE_AGENT_*"), detail }
            })?;
        // Typed per-model overrides are a higher-precedence layer over the
        // deprecated provider JSON file.
        file.apply_runtime_overrides(&runtime.model_overrides);
        let selected = args
            .model
            .clone()
            .or(runtime.model.clone())
            .or_else(|| lookup("OPENROUTER_MODEL"))
            .filter(|value| !value.trim().is_empty())
            .or_else(|| file.default_model.clone())
            .unwrap_or_else(|| default_model_for(&file));
        let base = base_model_id(&selected).to_string();
        if file.resolve(&base).disabled {
            return Err(ConfigError::DisabledModel { model_id: base });
        }
        // An empty `model#` selector is a configuration mistake, not "no
        // variant": OpenCode already fails closed on it and both agents must
        // agree.
        if selected.contains('#')
            && selected.rsplit_once('#').is_some_and(|(_, variant)| variant.trim().is_empty())
        {
            return Err(ConfigError::MissingVariant { model_id: base });
        }
        let model = match file.resolve(&base).variant {
            Some(variant) if !selected.contains('#') => {
                format!("{}#{variant}", selected.trim())
            }
            _ => selected,
        };
        let api_kind = args
            .api_kind
            .or(env_option(&lookup, "OPENROUTER_API_KIND", OpenRouterApiKind::parse)?)
            .unwrap_or_default();
        let compaction_mode = match args
            .compaction_mode
            .clone()
            .or(runtime.compaction_mode.clone())
            .or_else(|| lookup(COMPACTION_MODE_ENV))
            .or_else(|| file.compaction_mode.clone())
            .filter(|value| !value.trim().is_empty())
        {
            Some(value) => {
                ee_agent_orchestrator::CompactionMode::parse(&value).map_err(|detail| {
                    ConfigError::InvalidOption {
                        variable: String::from(COMPACTION_MODE_ENV),
                        detail,
                    }
                })?
            }
            None => ee_agent_orchestrator::CompactionMode::Local,
        };
        if compaction_mode == ee_agent_orchestrator::CompactionMode::Native
            && !crate::catalog::find(base_model_id(&model)).is_some_and(|entry| entry.compaction)
        {
            return Err(ConfigError::UnsupportedCompaction {
                model_id: model.clone(),
                route: match api_kind {
                    OpenRouterApiKind::Chat => "chat-completions",
                    OpenRouterApiKind::Responses => "responses",
                },
            });
        }
        let timeouts = timeouts_from_args(&args, &runtime, &lookup)?;
        let catalog_limits =
            crate::catalog::find(base_model_id(&model)).and_then(|entry| entry.limits);
        let context_window = args
            .context_window
            .or(env_option(&lookup, "OPENROUTER_CONTEXT_WINDOW", parse_positive_u64)?)
            .or_else(|| catalog_limits.map(|limits| limits.context))
            .unwrap_or(DEFAULT_CONTEXT_WINDOW_TOKENS);
        // Canonical host critic contract. Provider-prefixed `OPENROUTER_RUBBER_DUCK_*`
        // knobs and `small_model` no longer select a critic.
        let critic_enabled = lookup(ee_agent_protocol::provider_runtime::CRITIC_ENABLED_ENV)
            .filter(|value| !value.trim().is_empty())
            .map(|value| parse_critic_enabled(&value))
            .transpose()?
            .unwrap_or(true);
        let critic_timeout = lookup(ee_agent_protocol::provider_runtime::CRITIC_TIMEOUT_MS_ENV)
            .filter(|value| !value.trim().is_empty())
            .map(|value| parse_critic_timeout_ms(&value))
            .transpose()?
            .map(Duration::from_millis);
        let critic_selector = lookup(ee_agent_protocol::provider_runtime::CRITIC_MODEL_ENV)
            .filter(|value| !value.trim().is_empty());
        // Catalog rows and vendor prefixes carry the family identity, so setup
        // and ad-hoc config no longer have to hand-type `OPENROUTER_MODEL_FAMILY`;
        // an explicit value still wins.
        let model_family = args
            .model_family
            .or_else(|| lookup("OPENROUTER_MODEL_FAMILY"))
            .or_else(|| family_for_model(&model).map(|family| family_label(&family)));
        let root_family =
            model_family.as_deref().and_then(|value| ModelFamily::from_str(value).ok());
        let disable_free_models = runtime.disable_free_models.unwrap_or(false);
        let (rubber_duck_model, rubber_duck_model_family) = if !critic_enabled {
            (None, None)
        } else {
            match critic_selector.as_deref() {
                Some(value) if value.trim() != "auto" => {
                    let model_id = value.trim().to_string();
                    let family = family_for_model(&model_id).map(|family| family_label(&family));
                    (Some(model_id), family)
                }
                _ => auto_critic_model(&model, root_family.as_ref(), disable_free_models, &file)
                    .map(|(model_id, family)| (Some(model_id), Some(family_label(&family))))
                    .unwrap_or((None, None)),
            }
        };
        let resolved = file.resolve(base_model_id(&model));
        Ok(Self {
            dotenv: dotenv.clone(),
            model,
            model_family,
            rubber_duck: RubberDuckConfig {
                mode: if critic_enabled { RubberDuckMode::Manual } else { RubberDuckMode::Off },
                backend: None,
                timeout: critic_timeout,
            },

            rubber_duck_model,

            rubber_duck_model_family,

            api_url: args
                .api_url
                .or(runtime.base_url)
                .or_else(|| lookup("OPENROUTER_API_URL"))
                .or_else(|| file.base_url.clone())
                .unwrap_or_else(|| String::from(DEFAULT_API_URL)),
            api_kind,

            responses_url: args
                .responses_url
                .or_else(|| lookup("OPENROUTER_RESPONSES_URL"))
                .or_else(|| file.responses_url.clone())
                .unwrap_or_else(|| String::from(DEFAULT_RESPONSES_URL)),

            api_key: lookup("OPENROUTER_API_KEY"),

            site_url: args.site_url.or_else(|| lookup("OPENROUTER_SITE_URL")),

            app_title: args
                .app_title
                .or_else(|| lookup("OPENROUTER_APP_TITLE"))
                .unwrap_or_else(|| String::from("ee")),

            timeouts,

            system_prompt: args
                .system_prompt
                .or_else(|| lookup("OPENROUTER_SYSTEM_PROMPT"))
                .unwrap_or_else(|| String::from(DEFAULT_SYSTEM_PROMPT)),

            reasoning_effort: args
                .reasoning_effort
                .or_else(|| lookup("OPENROUTER_REASONING_EFFORT")),

            compact_retained_tail: resolved_usize(
                args.compact_retained_tail,
                &lookup,
                "OPENROUTER_COMPACT_RETAINED_TAIL",
                DEFAULT_COMPACT_RETAINED_TAIL,
            )?,

            compact_max_input_bytes: resolved_usize(
                args.compact_max_input_bytes,
                &lookup,
                "OPENROUTER_COMPACT_MAX_INPUT_BYTES",
                DEFAULT_COMPACT_MAX_INPUT_BYTES,
            )?,

            context_window,

            auto_compact_threshold_percent: args
                .auto_compact_threshold_percent
                .or(env_option(
                    &lookup,
                    "OPENROUTER_AUTO_COMPACT_THRESHOLD_PERCENT",
                    parse_percentage,
                )?)
                .unwrap_or(DEFAULT_AUTO_COMPACT_THRESHOLD_PERCENT),

            max_iterations: args.max_iterations.or(env_option(
                &lookup,
                "OPENROUTER_MAX_ITERATIONS",
                parse_positive_usize,
            )?),

            retry_max_attempts: args
                .retry_max_attempts
                .or(runtime.retry_max_attempts)
                .or(env_option(&lookup, "OPENROUTER_RETRY_MAX_ATTEMPTS", parse_u32_value)?)
                .unwrap_or(DEFAULT_RETRY_MAX_ATTEMPTS),

            retry_base_delay: Duration::from_millis(
                args.retry_base_delay_ms
                    .or(runtime.retry_base_delay_ms)
                    .or(env_option(&lookup, "OPENROUTER_RETRY_BASE_DELAY_MS", parse_u64_value)?)
                    .unwrap_or(DEFAULT_RETRY_BASE_DELAY_MS),
            ),

            retry_max_delay: Duration::from_millis(
                args.retry_max_delay_ms
                    .or(runtime.retry_max_delay_ms)
                    .or(env_option(&lookup, "OPENROUTER_RETRY_MAX_DELAY_MS", parse_u64_value)?)
                    .unwrap_or(DEFAULT_RETRY_MAX_DELAY_MS),
            ),

            checkpoint_dir: args
                .checkpoint_dir
                .or_else(|| lookup("EE_CHECKPOINT_DIR").map(PathBuf::from)),

            session_log_dir: args
                .session_log_dir
                .or_else(|| lookup("EE_SESSION_LOG_DIR").map(PathBuf::from)),

            session_log_durable: args
                .session_log_durable
                .or(env_option(&lookup, "EE_SESSION_LOG_DURABLE", parse_bool_value)?)
                .unwrap_or(true),

            session_headers: args
                .session_headers
                .or(env_option(&lookup, "OPENROUTER_SESSION_HEADERS", parse_bool_value)?)
                .unwrap_or(true),

            compaction_mode,
            file: resolved,
        })
    }

    /// Resolves the durable session-log root for `session_state_dir`.
    ///
    /// An explicit `EE_SESSION_LOG_DIR` wins; the default root is the normal
    /// session-state directory. `EE_SESSION_LOG_DURABLE=false` or
    /// `EE_SESSION_LOG_DISABLE=1` opts out and keeps the log in memory.
    #[must_use]
    pub fn session_log_root(&self, session_state_dir: &std::path::Path) -> Option<PathBuf> {
        if session_log_disabled_by_env(&self.dotenv) {
            return None;
        }
        if let Some(dir) = &self.session_log_dir {
            return Some(dir.clone());
        }
        self.session_log_durable.then(|| session_state_dir.to_path_buf())
    }

    /// Looks a variable up in the process environment first, then in the
    /// parsed `.env` map; empty values count as unset.
    pub fn env_or_dotenv(name: &str, dotenv: &BTreeMap<String, String>) -> Option<String> {
        ee_agent_acp_server::env_or_dotenv(name, dotenv)
    }

    /// Looks up one option with process env taking precedence over `.env`.
    pub(crate) fn option(&self, name: &str) -> Option<String> {
        Self::env_or_dotenv(name, &self.dotenv)
    }

    /// Model id without the optional `#variant` selector.
    #[must_use]
    pub fn base_model(&self) -> &str {
        base_model_id(&self.model)
    }

    /// Variant id requested by `OPENROUTER_MODEL` after `#`, when present.
    #[must_use]
    pub fn variant_id(&self) -> Option<&str> {
        self.model
            .rsplit_once('#')
            .map(|(_, variant)| variant.trim())
            .filter(|variant| !variant.is_empty())
    }

    /// Catalog row for the base model id, when models.dev lists it.
    #[must_use]
    pub fn catalog_entry(&self) -> Option<&'static crate::catalog::CatalogModel> {
        crate::catalog::find(self.base_model())
    }
}

/// Derives the `/models` endpoint from any documented API endpoint.
pub fn models_url(api_url: &str) -> Result<String, String> {
    endpoint_sibling(api_url, "/models")
}

/// Derives the `/key` endpoint from any documented API endpoint.
pub fn key_url(api_url: &str) -> Result<String, String> {
    endpoint_sibling(api_url, "/key")
}

/// Replaces the known API path suffix with `suffix` on the same origin.
pub fn endpoint_sibling(api_url: &str, suffix: &str) -> Result<String, String> {
    let parsed = url::Url::parse(api_url)
        .map_err(|error| format!("invalid provider endpoint {api_url:?}: {error}"))?;
    let mut path = parsed.path().trim_end_matches('/').to_string();
    for known in ["/chat/completions", "/responses", "/messages"] {
        if let Some(stripped) = path.strip_suffix(known) {
            path = stripped.to_string();
            break;
        }
    }
    let mut url = parsed;
    url.set_path(&format!("{path}{suffix}"));
    url.set_query(None);
    url.set_fragment(None);
    Ok(url.to_string())
}

/// Strips a trailing `#variant` and trims the model id.
pub(crate) fn base_model_id(model: &str) -> &str {
    match model.rsplit_once('#') {
        Some((base, _)) => base.trim(),
        None => model.trim(),
    }
}

/// Picks a deterministic default model when none was configured.
///
/// Walks the catalog's active chat models in id order and takes the first the
/// configuration file has not disabled. Falls back to [`DEFAULT_MODEL`] when the
/// catalog is empty, which keeps a generated-table defect from making startup
/// impossible.
fn default_model_for(file: &crate::config_file::FileConfig) -> String {
    crate::catalog::chat_model_ids()
        .into_iter()
        .find(|id| !file.resolve(id).disabled)
        .map(str::to_string)
        .unwrap_or_else(|| String::from(DEFAULT_MODEL))
}

/// `EE_SESSION_LOG_DISABLE` is an explicit opt-out for deployments that must
/// not write raw message bodies to disk.
fn session_log_disabled_by_env(dotenv: &std::collections::BTreeMap<String, String>) -> bool {
    ee_agent_acp_server::env_or_dotenv("EE_SESSION_LOG_DISABLE", dotenv).is_some_and(|value| {
        matches!(value.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on")
    })
}

#[cfg(test)]
mod tests;

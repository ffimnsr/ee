use std::sync::{Mutex, MutexGuard};

use ee_agent_protocol::setup::SETUP_MANIFEST_SCHEMA_VERSION;

use super::*;

static ENV_LOCK: Mutex<()> = Mutex::new(());

struct EnvGuard {
    _lock: MutexGuard<'static, ()>,
    name: &'static str,
    previous: Option<String>,
}

impl EnvGuard {
    fn set(name: &'static str, value: &str) -> Self {
        let lock = ENV_LOCK.lock().expect("env lock poisoned");
        let previous = std::env::var(name).ok();
        // SAFETY: test holds a process-wide env mutex for this crate and
        // restores the value in Drop before releasing the lock.
        unsafe { std::env::set_var(name, value) };
        Self { _lock: lock, name, previous }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        // SAFETY: guard still holds the env mutex, and this restores the
        // exact prior state before any other guarded env mutation can run.
        unsafe {
            match &self.previous {
                Some(value) => std::env::set_var(self.name, value),
                None => std::env::remove_var(self.name),
            }
        }
    }
}

fn args() -> Args {
    Args {
        ee_config: false,
        list_models: false,
        json: false,
        print_route: false,
        print_catalog: false,
        discover_models: false,
        usage: false,
        model: Some(String::from("test/model")),
        model_family: None,
        api_url: Some(String::from(DEFAULT_API_URL)),
        api_kind: Some(OpenRouterApiKind::Chat),
        responses_url: Some(String::from(DEFAULT_RESPONSES_URL)),
        site_url: None,
        app_title: Some(String::from("ee-test")),
        timeout_ms: Some(1_000),
        timeout_total_ms: None,
        timeout_headers_ms: None,
        timeout_chunk_ms: None,
        reasoning_effort: None,
        system_prompt: Some(String::from("system")),
        compact_retained_tail: Some(DEFAULT_COMPACT_RETAINED_TAIL),
        compact_max_input_bytes: Some(DEFAULT_COMPACT_MAX_INPUT_BYTES),
        context_window: None,
        auto_compact_threshold_percent: Some(DEFAULT_AUTO_COMPACT_THRESHOLD_PERCENT),
        max_iterations: None,
        retry_max_attempts: Some(DEFAULT_RETRY_MAX_ATTEMPTS),
        retry_base_delay_ms: Some(DEFAULT_RETRY_BASE_DELAY_MS),
        retry_max_delay_ms: Some(DEFAULT_RETRY_MAX_DELAY_MS),
        checkpoint_dir: None,
        session_log_dir: None,
        session_log_durable: Some(false),
        session_headers: Some(true),
        compaction_mode: None,
    }
}

#[test]
fn dotenv_supplies_every_runtime_option() {
    let dotenv = BTreeMap::from([
        (String::from("OPENROUTER_MODEL"), String::from("deepseek/deepseek-v4-flash")),
        (
            String::from("OPENROUTER_API_URL"),
            String::from("https://proxy.test/v1/chat/completions"),
        ),
        (String::from("OPENROUTER_API_KIND"), String::from("chat")),
        (String::from("OPENROUTER_RESPONSES_URL"), String::from("https://proxy.test/v1/responses")),
        (String::from("OPENROUTER_APP_TITLE"), String::from("dotenv-title")),
        (String::from("OPENROUTER_SYSTEM_PROMPT"), String::from("dotenv prompt")),
        (String::from("OPENROUTER_TIMEOUT_TOTAL_MS"), String::from("1234")),
        (String::from("OPENROUTER_TIMEOUT_HEADERS_MS"), String::from("234")),
        (String::from("OPENROUTER_TIMEOUT_CHUNK_MS"), String::from("345")),
        (String::from("OPENROUTER_RETRY_MAX_ATTEMPTS"), String::from("2")),
        (String::from("OPENROUTER_RETRY_BASE_DELAY_MS"), String::from("10")),
        (String::from("OPENROUTER_RETRY_MAX_DELAY_MS"), String::from("20")),
        (String::from("OPENROUTER_COMPACTION_MODE"), String::from("auto")),
        (String::from("OPENROUTER_SESSION_HEADERS"), String::from("false")),
        (String::from("EE_CRITIC_MODEL"), String::from("openai/gpt-5")),
        (String::from("EE_CRITIC_TIMEOUT_MS"), String::from("5000")),
        (String::from("OPENROUTER_MAX_ITERATIONS"), String::from("7")),
        (String::from("OPENROUTER_CONTEXT_WINDOW"), String::from("4096")),
        (String::from("OPENROUTER_AUTO_COMPACT_THRESHOLD_PERCENT"), String::from("50")),
        (String::from("OPENROUTER_COMPACT_RETAINED_TAIL"), String::from("1")),
        (String::from("OPENROUTER_COMPACT_MAX_INPUT_BYTES"), String::from("2048")),
        (String::from("EE_SESSION_LOG_DURABLE"), String::from("false")),
    ]);

    let config = Config::from_args_and_dotenv(bare_args(), &dotenv).expect("dotenv config");
    assert_eq!(config.model, "deepseek/deepseek-v4-flash");
    assert_eq!(config.api_url, "https://proxy.test/v1/chat/completions");
    assert_eq!(config.api_kind, OpenRouterApiKind::Chat);
    assert_eq!(config.responses_url, "https://proxy.test/v1/responses");
    assert_eq!(config.app_title, "dotenv-title");
    assert_eq!(config.system_prompt, "dotenv prompt");
    assert_eq!(config.timeouts.total, Some(Duration::from_millis(1234)));
    assert_eq!(config.timeouts.headers, Duration::from_millis(234));
    assert_eq!(config.timeouts.chunk, Duration::from_millis(345));
    assert_eq!(config.retry_max_attempts, 2);
    assert_eq!(config.retry_base_delay, Duration::from_millis(10));
    assert_eq!(config.retry_max_delay, Duration::from_millis(20));
    assert_eq!(config.compaction_mode, ee_agent_orchestrator::CompactionMode::Auto);
    assert!(!config.session_headers);
    assert_eq!(config.rubber_duck.mode, RubberDuckMode::Manual);
    assert_eq!(config.rubber_duck.timeout, Some(Duration::from_secs(5)));
    assert_eq!(config.rubber_duck_model.as_deref(), Some("openai/gpt-5"));
    assert_eq!(config.rubber_duck_model_family.as_deref(), Some("openai"));
    assert_eq!(config.max_iterations, Some(7));
    assert_eq!(config.context_window, 4096);
    assert_eq!(config.auto_compact_threshold_percent, 50);
    assert_eq!(config.compact_retained_tail, 1);
    assert_eq!(config.compact_max_input_bytes, 2048);
    assert!(!config.session_log_durable);
}

#[test]
fn canonical_agent_runtime_settings_override_provider_variables() {
    let dotenv = BTreeMap::from([
        (String::from("EE_AGENT_MODEL"), String::from("gpt-test")),
        (String::from("OPENROUTER_MODEL"), String::from("provider/model")),
        (String::from("EE_AGENT_TIMEOUT_TOTAL_MS"), String::from("999")),
        (String::from("EE_AGENT_RETRY_MAX_ATTEMPTS"), String::from("1")),
        (String::from("EE_AGENT_COMPACTION_MODE"), String::from("local")),
    ]);

    let typed = Config::from_args_and_dotenv(bare_args(), &dotenv).expect("typed wins");
    assert_eq!(typed.model, "gpt-test", "typed settings outrank provider env");
    assert_eq!(typed.timeouts.total, Some(Duration::from_millis(999)));
    assert_eq!(typed.retry_max_attempts, 1);

    let mut cli = bare_args();
    cli.model = Some(String::from("cli/model"));
    let cli = Config::from_args_and_dotenv(cli, &dotenv).expect("cli wins");
    assert_eq!(cli.model, "cli/model", "an explicit flag stays the standalone override");
}

#[test]
fn invalid_canonical_runtime_setting_fails_closed() {
    let dotenv = BTreeMap::from([(String::from("EE_AGENT_TIMEOUT_TOTAL_MS"), String::from("0"))]);
    let error =
        Config::from_args_and_dotenv(bare_args(), &dotenv).expect_err("zero timeout rejected");
    assert!(error.to_string().contains("EE_AGENT_TIMEOUT_TOTAL_MS"), "{error}");
}

fn bare_args() -> Args {
    let mut parsed = args();
    parsed.model = None;
    parsed.model_family = None;
    parsed.api_url = None;
    parsed.api_kind = None;
    parsed.responses_url = None;
    parsed.site_url = None;
    parsed.app_title = None;
    parsed.timeout_ms = None;
    parsed.timeout_total_ms = None;
    parsed.timeout_headers_ms = None;
    parsed.timeout_chunk_ms = None;
    parsed.session_headers = None;
    parsed.reasoning_effort = None;
    parsed.system_prompt = None;
    parsed.compact_retained_tail = None;
    parsed.compact_max_input_bytes = None;
    parsed.context_window = None;
    parsed.auto_compact_threshold_percent = None;
    parsed.max_iterations = None;
    parsed.retry_max_attempts = None;
    parsed.retry_base_delay_ms = None;
    parsed.retry_max_delay_ms = None;
    parsed.checkpoint_dir = None;
    parsed.session_log_dir = None;
    parsed.session_log_durable = None;
    parsed.compaction_mode = None;
    parsed
}

#[test]
fn model_family_auto_derives_from_the_catalog_and_an_explicit_value_wins() {
    let mut parsed = args();
    parsed.model = Some(String::from("deepseek/deepseek-v4-flash"));
    let config = Config::from_args_and_dotenv(parsed, &BTreeMap::new()).expect("config resolves");
    let expected = "deepseek";
    assert_eq!(config.model_family.as_deref(), Some(expected));

    let mut parsed = args();
    parsed.model = Some(String::from("deepseek/deepseek-v4-flash"));
    parsed.model_family = Some(String::from("other:custom"));
    let config = Config::from_args_and_dotenv(parsed, &BTreeMap::new()).expect("config resolves");
    assert_eq!(config.model_family.as_deref(), Some("other:custom"));
}

#[test]
fn catalog_context_window_fills_when_unset_and_an_explicit_value_wins() {
    let mut parsed = args();
    parsed.model = Some(String::from("deepseek/deepseek-v4-flash"));
    let config = Config::from_args_and_dotenv(parsed, &BTreeMap::new()).expect("config resolves");
    assert_eq!(config.context_window, 1_048_576, "catalog context replaces the default");

    let mut parsed = args();
    parsed.model = Some(String::from("deepseek/deepseek-v4-flash"));
    parsed.context_window = Some(32_768);
    let config = Config::from_args_and_dotenv(parsed, &BTreeMap::new()).expect("config resolves");
    assert_eq!(config.context_window, 32_768, "an explicit window wins");

    let config = Config::from_args_and_dotenv(args(), &BTreeMap::new()).expect("config resolves");
    assert_eq!(config.context_window, DEFAULT_CONTEXT_WINDOW_TOKENS);
}

#[test]
fn model_id_variant_suffix_is_split_and_the_base_id_resolves() {
    let mut parsed = args();
    parsed.model = Some(String::from("deepseek/deepseek-v4-flash#high"));
    let config = Config::from_args_and_dotenv(parsed, &BTreeMap::new()).expect("config resolves");

    assert_eq!(config.base_model(), "deepseek/deepseek-v4-flash");
    assert_eq!(config.variant_id(), Some("high"));
    assert_eq!(config.catalog_entry().map(|entry| entry.id), Some("deepseek/deepseek-v4-flash"));

    assert_eq!(config.base_model(), "deepseek/deepseek-v4-flash");
    let mut plain = args();
    plain.model = Some(String::from(" test/model "));
    let config = Config::from_args_and_dotenv(plain, &BTreeMap::new()).expect("config resolves");
    assert_eq!(config.base_model(), "test/model");
    assert_eq!(config.variant_id(), None);
    assert!(config.catalog_entry().is_none());
}

#[test]
fn an_empty_variant_selector_is_rejected() {
    let mut parsed = args();
    parsed.model = Some(String::from("deepseek/deepseek-v4-flash#"));
    let error =
        Config::from_args_and_dotenv(parsed, &BTreeMap::new()).expect_err("empty variant rejected");
    assert!(matches!(error, ConfigError::MissingVariant { .. }), "{error}");
}

#[test]
fn an_unconfigured_model_resolves_to_the_first_catalog_chat_model() {
    let ids = crate::catalog::chat_model_ids();
    let expected = ids.first().copied().expect("the catalog has chat models");
    let mut parsed = args();
    parsed.model = None;
    let config = Config::from_args_and_dotenv(parsed, &BTreeMap::new()).expect("config resolves");
    assert_eq!(config.base_model(), expected, "deterministic catalog default");
}

#[test]
fn api_kind_parses_the_documented_routes() {
    assert_eq!(OpenRouterApiKind::parse("chat"), Ok(OpenRouterApiKind::Chat));
    assert_eq!(OpenRouterApiKind::parse("RESPONSES"), Ok(OpenRouterApiKind::Responses));
    assert_eq!(OpenRouterApiKind::parse("chat-completions"), Ok(OpenRouterApiKind::Chat));
    assert!(OpenRouterApiKind::parse("grpc").is_err());
    assert_eq!(OpenRouterApiKind::Responses.as_str(), "responses");
}

#[test]
fn from_args_and_dotenv_keeps_all_args() {
    let mut parsed = args();
    parsed.timeout_ms = Some(42_000);
    let config = Config::from_args_and_dotenv(parsed, &BTreeMap::new()).expect("config resolves");

    assert_eq!(config.model, "test/model");
    assert_eq!(config.rubber_duck, RubberDuckConfig::default());
    assert_eq!(config.api_url, DEFAULT_API_URL);
    assert_eq!(config.app_title, "ee-test");
    assert_eq!(config.timeouts.total, Some(Duration::from_millis(42_000)));
    assert_eq!(config.system_prompt, "system");
    assert!(config.reasoning_effort.is_none());
    assert_eq!(config.compact_retained_tail, DEFAULT_COMPACT_RETAINED_TAIL);
    assert_eq!(config.compact_max_input_bytes, DEFAULT_COMPACT_MAX_INPUT_BYTES);
    assert_eq!(config.context_window, DEFAULT_CONTEXT_WINDOW_TOKENS);
    assert_eq!(config.auto_compact_threshold_percent, DEFAULT_AUTO_COMPACT_THRESHOLD_PERCENT);
    assert_eq!(config.max_iterations, None);
    assert_eq!(config.retry_max_attempts, DEFAULT_RETRY_MAX_ATTEMPTS);
    assert_eq!(config.retry_base_delay, Duration::from_millis(DEFAULT_RETRY_BASE_DELAY_MS));
    assert_eq!(config.retry_max_delay, Duration::from_millis(DEFAULT_RETRY_MAX_DELAY_MS));
    assert!(config.checkpoint_dir.is_none());
    assert!(config.api_key.is_none());
}

#[test]
fn setup_manifest_advertises_required_values_and_defaults() {
    let manifest = setup_manifest();

    assert_eq!(manifest.schema_version, SETUP_MANIFEST_SCHEMA_VERSION);
    assert_eq!(manifest.agent.id, "openrouter");
    assert_eq!(manifest.agent.display_name, "OpenRouter");
    assert_eq!(manifest.env_vars.len(), 1);
    assert_eq!(manifest.env_vars[0].name, "OPENROUTER_API_KEY");
    assert!(manifest.env_vars[0].required);
    assert!(manifest.env_vars[0].secret);
    assert_eq!(manifest.inputs[0].key, "model");
    assert_eq!(manifest.inputs[0].default.as_deref(), Some(DEFAULT_MODEL));
    assert_eq!(manifest.inputs[0].config.env, "OPENROUTER_MODEL");
    assert_eq!(manifest.inputs.len(), 7);
    assert_eq!(manifest.inputs[1].key, "model_family");
    assert_eq!(manifest.inputs[1].config.env, "OPENROUTER_MODEL_FAMILY");
    assert_eq!(manifest.inputs[2].key, "approval_classifier");
    assert_eq!(manifest.inputs[2].config.env, "EE_APPROVAL_CLASSIFIER");
    assert_eq!(manifest.inputs[2].default.as_deref(), Some("off"));
    assert_eq!(
        manifest.inputs[2].choices.iter().map(|choice| choice.value.as_str()).collect::<Vec<_>>(),
        ["off", "auto"]
    );
    assert_eq!(manifest.inputs[3].key, "approval_classifier_model");
    assert_eq!(manifest.inputs[3].config.env, "EE_APPROVAL_CLASSIFIER_MODEL");
    assert!(!manifest.inputs[3].remote_choices);
    assert_eq!(
        manifest.inputs[3].choices.iter().map(|choice| choice.value.as_str()).collect::<Vec<_>>(),
        ["default", "rubber_duck"]
    );
    assert!(
        !manifest.inputs[3].label.contains("built-in critic"),
        "the classifier label must not claim a separate built-in critic: {}",
        manifest.inputs[3].label
    );
    assert_eq!(manifest.inputs[4].key, "reasoning_effort");
    assert_eq!(manifest.inputs[4].config.env, "OPENROUTER_REASONING_EFFORT");
    assert!(manifest.inputs[4].remote_choices, "effort choices follow the selected model");
    assert!(manifest.inputs[4].choices.is_empty(), "no static effort list is offered");
    assert_eq!(manifest.inputs[5].key, "max_iterations");
    assert_eq!(manifest.inputs[5].default, None);
    assert_eq!(manifest.inputs[5].config.env, "OPENROUTER_MAX_ITERATIONS");
    assert_eq!(manifest.inputs[6].key, "session_log_dir");
    assert_eq!(manifest.inputs[6].config.env, "EE_SESSION_LOG_DIR");
    assert!(
        manifest.inputs.iter().all(|input| {
            !input.config.env.starts_with("OPENROUTER_RUBBER_DUCK_")
                && input.config.env != "OPENROUTER_CRITIC_MODEL"
        }),
        "no provider critic knobs remain in the setup manifest"
    );
}

#[test]
fn setup_manifest_offers_searchable_model_selections() {
    let manifest = setup_manifest();

    {
        let key = "model";
        let input = manifest.inputs.iter().find(|input| input.key == key).expect(key);
        assert!(input.remote_choices, "{key} may fetch the full catalog");
        assert!(
            input.choices.len() >= 8,
            "{key} keeps enough curated ids to trigger the host picker"
        );
        assert!(
            input.choices.iter().all(|choice| crate::catalog::find(&choice.value).is_some()),
            "{key} only lists committed catalog ids"
        );
        assert!(input.choices.iter().all(|choice| choice.when.is_none()));
    }
}

#[test]
fn remote_choices_return_the_active_chat_catalog_for_model_inputs() {
    let catalog = crate::catalog::chat_model_ids();
    let manifest = setup_manifest();
    let curated = manifest
        .inputs
        .iter()
        .find(|input| input.key == "model")
        .expect("model")
        .choices
        .iter()
        .map(|choice| choice.value.as_str())
        .collect::<Vec<_>>();

    {
        let key = "model";
        let choices = remote_choices(key, None).expect("model inputs accept remote choices");
        assert_eq!(choices.len(), catalog.len(), "{key} returns every active chat id exactly once");
        assert_eq!(
            choices
                .iter()
                .take(curated.len())
                .map(|choice| choice.value.as_str())
                .collect::<Vec<_>>(),
            curated,
            "{key} keeps the curated ids first"
        );
        assert!(choices.iter().all(|choice| choice.label.is_none() && choice.when.is_none()));
        assert!(
            catalog.iter().all(|model_id| choices.iter().any(|choice| choice.value == *model_id))
        );
        let encoded = serde_json::to_string(&choices).expect("choices serialize");
        assert!(
            encoded.len() < 16 * 1024,
            "{key} remote choices are {} bytes; the host cap is 16384",
            encoded.len()
        );
    }
    assert!(remote_choices("model_family", None).is_none());
    assert!(remote_choices("surface", None).is_none());
}

#[test]
fn reasoning_effort_choices_follow_the_selected_model() {
    let with_levels = crate::catalog::chat_model_ids()
        .into_iter()
        .find(|model_id| {
            crate::catalog::find(model_id).is_some_and(|entry| !entry.reasoning.efforts.is_empty())
        })
        .expect("the catalog declares at least one model with effort levels");
    let entry = crate::catalog::find(with_levels).expect("catalog row");
    let expected = entry
        .variants(ee_agent_orchestrator::ReasoningProtocol::OpenAiChat)
        .into_iter()
        .map(|variant| variant.id)
        .collect::<Vec<_>>();
    let choices = remote_choices("reasoning_effort", Some(with_levels))
        .expect("effort accepts remote choices");
    assert_eq!(
        choices.iter().map(|choice| choice.value.as_str()).collect::<Vec<_>>(),
        expected,
        "the setup list equals the runtime variants"
    );

    let variant_suffixed = format!("{with_levels}#{}", expected[0]);
    assert_eq!(
        remote_choices("reasoning_effort", Some(&variant_suffixed))
            .expect("a variant suffix still resolves")
            .len(),
        choices.len(),
        "the suffix selects a level but does not change the list"
    );

    let toggle_only = crate::catalog::chat_model_ids()
        .into_iter()
        .find(|model_id| {
            crate::catalog::find(model_id).is_some_and(|entry| {
                entry.reasoning.supported
                    && entry.reasoning.toggle
                    && entry.reasoning.efforts.is_empty()
            })
        })
        .expect("the catalog declares at least one toggle-only model");
    let choices = remote_choices("reasoning_effort", Some(toggle_only))
        .expect("toggle-only models accept remote choices");
    assert_eq!(
        choices.first().map(|choice| choice.value.as_str()),
        Some("none"),
        "a toggle-only model starts with the documented off value"
    );
    assert!(choices.len() > 1, "the protocol defaults remain selectable when the row omits levels");

    let unsupported = crate::catalog::chat_model_ids().into_iter().find(|model_id| {
        crate::catalog::find(model_id).is_some_and(|entry| !entry.reasoning.supported)
    });
    if let Some(unsupported) = unsupported {
        assert!(
            remote_choices("reasoning_effort", Some(unsupported))
                .expect("non-reasoning models are still queryable")
                .is_empty(),
            "a model without reasoning support offers nothing"
        );
    }
    assert!(
        remote_choices("reasoning_effort", None).expect("missing model").is_empty(),
        "without a model there is nothing to scope to"
    );
    assert!(
        remote_choices("reasoning_effort", Some("not/a-model")).expect("unknown model").is_empty(),
        "unknown models offer no effort list"
    );
}

#[test]
fn setup_manifest_stays_under_the_host_byte_cap() {
    let encoded = serde_json::to_string(&setup_manifest()).expect("manifest serializes");

    assert!(
        encoded.len() < 16 * 1024,
        "setup manifest is {} bytes; the host cap is 16384",
        encoded.len()
    );
}

#[test]
fn canonical_critic_settings_parse_without_provider_knobs() {
    let parsed = Args::try_parse_from(["ee-agent-openrouter", "--model-family", "anthropic"])
        .expect("model online metadata parses");
    assert_eq!(parsed.model_family.as_deref(), Some("anthropic"));
    let config = Config::from_args_and_dotenv(
        parsed,
        &BTreeMap::from([
            (String::from("EE_CRITIC_MODEL"), String::from("openai/gpt-5")),
            (String::from("EE_CRITIC_TIMEOUT_MS"), String::from("5000")),
        ]),
    )
    .expect("config resolves");
    assert_eq!(config.rubber_duck.mode, RubberDuckMode::Manual);
    assert_eq!(config.rubber_duck.timeout, Some(Duration::from_secs(5)));
    assert_eq!(config.rubber_duck_model.as_deref(), Some("openai/gpt-5"));
    assert_eq!(config.rubber_duck_model_family.as_deref(), Some("openai"));
    assert!(
        config.rubber_duck.backend.is_none(),
        "the provider-owned critic is selected by its registered role, not a config backend id"
    );
}

#[test]
fn auto_critic_picks_a_contrasting_family_with_zero_manual_setup() {
    for root in ["deepseek/deepseek-v4-flash", "anthropic/claude-sonnet-5", "openai/gpt-5.5"] {
        let mut parsed = args();
        parsed.model = Some(String::from(root));
        let config = Config::from_args_and_dotenv(parsed, &BTreeMap::new()).expect("config");
        let critic =
            config.rubber_duck_model.as_deref().unwrap_or_else(|| panic!("auto critic for {root}"));
        assert_ne!(critic, root, "critic must differ from the root model");
        let root_family = config.model_family.clone().unwrap_or_default();
        let critic_family = config.rubber_duck_model_family.clone().unwrap_or_default();
        assert_ne!(critic_family, root_family, "{root} critic must contrast");
    }
}

#[test]
fn disabled_critic_and_small_model_never_register_a_critic() {
    let file = crate::config_file::parse(&serde_json::json!({
        "small_model": "openai/gpt-5"
    }))
    .expect("file parses");
    let mut parsed = args();
    parsed.model = Some(String::from("deepseek/deepseek-v4-flash"));
    let config = Config::from_args_and_dotenv_with_file(
        parsed,
        &BTreeMap::from([(String::from("EE_CRITIC_ENABLED"), String::from("0"))]),
        file,
    )
    .expect("config resolves");
    assert!(config.rubber_duck_model.is_none(), "EE_CRITIC_ENABLED=0 wins over small_model");
    assert!(config.rubber_duck_model_family.is_none());
    assert_eq!(config.rubber_duck.mode, RubberDuckMode::Off);
}

#[test]
fn explicit_critic_id_derives_family_from_vendor_prefix() {
    let mut parsed = args();
    parsed.model = Some(String::from("deepseek/deepseek-v4-flash"));
    let config = Config::from_args_and_dotenv(
        parsed,
        &BTreeMap::from([(
            String::from("EE_CRITIC_MODEL"),
            String::from("openai/custom-private-model"),
        )]),
    )
    .expect("config resolves");
    assert_eq!(config.rubber_duck_model.as_deref(), Some("openai/custom-private-model"));
    assert_eq!(config.rubber_duck_model_family.as_deref(), Some("openai"));
}

#[test]
fn ee_config_flag_parses() {
    let parsed = Args::try_parse_from(["ee-agent-openrouter", "--ee-config"])
        .expect("setup manifest flag parses");

    assert!(parsed.ee_config);
}

#[test]
fn max_iterations_cli_and_env_override_share_one_limit() {
    let parsed = Args::try_parse_from(["ee-agent-openrouter", "--max-iterations", "64"])
        .expect("CLI iteration cap parses");
    let config = Config::from_args_and_dotenv(parsed, &BTreeMap::new()).expect("config resolves");
    assert_eq!(config.max_iterations, Some(64));

    let _env = EnvGuard::set("OPENROUTER_MAX_ITERATIONS", "32");
    let parsed =
        Args::try_parse_from(["ee-agent-openrouter"]).expect("environment iteration cap parses");
    let config = Config::from_args_and_dotenv(parsed, &BTreeMap::new()).expect("config resolves");
    assert_eq!(config.max_iterations, Some(32));
}

#[test]
fn zero_max_iterations_is_rejected() {
    let error = Args::try_parse_from(["ee-agent-openrouter", "--max-iterations", "0"])
        .expect_err("zero iteration cap must fail");

    assert!(error.to_string().contains("must be at least 1"));
}

#[test]
fn from_args_and_dotenv_falls_back_to_dotenv_values() {
    let dotenv = BTreeMap::from([
        (String::from("OPENROUTER_API_KEY"), String::from("sk-dotenv")),
        (String::from("OPENROUTER_SITE_URL"), String::from("https://dotenv.test")),
    ]);

    let config = Config::from_args_and_dotenv(args(), &dotenv).expect("config resolves");

    // The process environment may or may not export these variables, so
    // the assertion only holds when the environment leaves them unset.
    if std::env::var("OPENROUTER_API_KEY").ok().filter(|v| !v.is_empty()).is_none() {
        assert_eq!(config.api_key.as_deref(), Some("sk-dotenv"));
    }
    if std::env::var("OPENROUTER_SITE_URL").ok().filter(|v| !v.is_empty()).is_none() {
        assert_eq!(config.site_url.as_deref(), Some("https://dotenv.test"));
    }
}

#[test]
fn dotenv_fallback_ignores_empty_values() {
    let dotenv = BTreeMap::from([(String::from("OPENROUTER_API_KEY"), String::new())]);
    let config = Config::from_args_and_dotenv(args(), &dotenv).expect("config resolves");
    assert!(config.api_key.is_none());
}

#[test]
fn config_file_default_model_applies_when_unset_and_small_model_is_not_a_critic() {
    let file = crate::config_file::parse(&serde_json::json!({
        "default_model": "deepseek/deepseek-v4-flash",
        "small_model": "deepseek/deepseek-v4-flash"
    }))
    .expect("file parses");
    let mut plain = args();
    plain.model = None;
    let config = Config::from_args_and_dotenv_with_file(plain, &BTreeMap::new(), file)
        .expect("default model resolves");
    assert_eq!(config.model, "deepseek/deepseek-v4-flash");
    assert_ne!(
        config.rubber_duck_model.as_deref(),
        Some("deepseek/deepseek-v4-flash"),
        "the retired small_model path never selects the critic"
    );
}

#[test]
fn config_file_disabled_model_cannot_be_selected_by_flag() {
    let file = crate::config_file::parse(&serde_json::json!({
        "models": { "deepseek/deepseek-v4-flash": { "disabled": true } }
    }))
    .expect("file parses");
    let mut parsed = args();
    parsed.model = Some(String::from("deepseek/deepseek-v4-flash"));
    let error = Config::from_args_and_dotenv_with_file(parsed, &BTreeMap::new(), file)
        .expect_err("disabled model is rejected");
    assert!(matches!(error, ConfigError::DisabledModel { .. }), "{error}");
}

#[test]
fn native_compaction_is_refused_because_no_route_advertises_it() {
    let mut parsed = args();
    parsed.compaction_mode = Some(String::from("native"));
    let error = Config::from_args_and_dotenv_with_file(
        parsed,
        &BTreeMap::new(),
        crate::config_file::FileConfig::default(),
    )
    .expect_err("unsupported compaction is rejected");
    assert!(matches!(error, ConfigError::UnsupportedCompaction { .. }), "{error}");
    assert!(error.to_string().contains("chat-completions"), "{error}");
}

#[test]
fn config_file_body_overlay_reaches_the_profile() {
    let file = crate::config_file::parse(&serde_json::json!({
        "provider": { "body": { "provider": { "sort": "throughput" } } }
    }))
    .expect("file parses");
    let config = Config::from_args_and_dotenv_with_file(args(), &BTreeMap::new(), file)
        .expect("config resolves");
    let profile =
        crate::openrouter::openrouter_profile(&config, &config.model).expect("profile builds");
    let extensions = profile.extensions.expect("extensions");
    assert_eq!(extensions["provider"]["sort"], "throughput");
}

#[test]
fn durable_session_log_defaults_on_and_can_be_disabled() {
    let parsed = Args::try_parse_from(["ee-agent-openrouter"]).expect("parse defaults");
    assert_eq!(parsed.session_log_durable, None, "unset defers to the documented default");
    let config = Config::from_args_and_dotenv(parsed, &BTreeMap::new()).expect("config resolves");
    assert!(config.session_log_durable, "durable session log is on by default");
    let parsed = Args::try_parse_from(["ee-agent-openrouter", "--session-log-durable=false"])
        .expect("parse opt-out");
    assert_eq!(parsed.session_log_durable, Some(false));
}

#[test]
fn session_log_disable_env_opts_out() {
    let _guard = EnvGuard::set("EE_SESSION_LOG_DISABLE", "1");
    let mut parsed = args();
    parsed.session_log_durable = Some(true);
    let config = Config::from_args_and_dotenv(parsed, &BTreeMap::new()).expect("configured");
    assert!(config.session_log_root(std::path::Path::new("/tmp/session-state")).is_none());
}

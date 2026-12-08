//! Critic tests: exact-route resolution, family contrast, registry roles, and
//! the bounded degrade-to-root-only path. No test performs a network call.

use std::collections::{BTreeMap, BTreeSet};

use ee_agent_orchestrator::{ContrastUnavailable, ModelInfo};

use super::*;
use crate::adapter::test_support::{ScriptedAnswer, ScriptedCodec, test_config};
use crate::routes::{OpenCodeDialect, OpenCodeSurface};

/// Route for one exact model id on a surface.
fn route_of(surface: OpenCodeSurface, model_id: &str) -> OpenCodeRoute {
    routes::resolve_route(surface, model_id).expect("documented route")
}

fn config_with_critic(root_model: &str, critic: Option<&str>) -> Config {
    let mut config = test_config(OpenCodeSurface::Zen, root_model);
    config.critic_model = critic.map(String::from);
    config
}

/// Scripted adapter for one route.
fn scripted(route: OpenCodeRoute) -> Arc<dyn ModelAdapter> {
    let codec = Arc::new(ScriptedCodec::new(route.dialect, vec![ScriptedAnswer::text("unused")]));
    Arc::new(OpenCodeModelAdapter::with_codec(route, config_token(), codec))
}

fn config_token() -> ee_chat_completions::TokenSource {
    crate::adapter::test_support::test_token_source()
}

fn model_ids(models: &[ModelInfo]) -> Vec<String> {
    models.iter().map(|model| model.id.clone()).collect()
}

fn required_capabilities() -> BTreeSet<ModelCapability> {
    BTreeSet::from([ModelCapability::ChatCompletion, ModelCapability::Tools])
}

#[test]
fn critic_requires_one_exact_route_on_the_root_surface() {
    assert_eq!(
        resolve_critic(&config_with_critic("gpt-5.5", None)).expect_err("no critic"),
        "no critic model configured"
    );

    let error = resolve_critic(&config_with_critic("gpt-5.5", Some("not-a-model")))
        .expect_err("unknown id");
    assert!(error.contains("is not usable on this surface"), "{error}");
    assert!(error.contains("not a documented OpenCode zen model"), "{error}");

    let error = resolve_critic(&config_with_critic("gpt-5.5", Some("opencode/grok-4.5")))
        .expect_err("TUI alias");
    assert!(error.contains("TUI alias"), "{error}");

    let error = resolve_critic(&config_with_critic("gpt-5.5", Some("kimi-k3")))
        .expect("kimi-k3 is documented on zen chat completions");
    assert_eq!(error.model_id, "kimi-k3");
    assert_eq!(error.dialect, OpenCodeDialect::OpenAiChatCompletions);
}

#[test]
fn critic_must_differ_from_the_root_model_and_family() {
    let error =
        resolve_critic(&config_with_critic("gpt-5.5", Some("gpt-5.5"))).expect_err("same model");
    assert!(error.contains("must differ from the root model id"), "{error}");

    let error = resolve_critic(&config_with_critic("gpt-5.5", Some("gpt-5.6-luna")))
        .expect_err("same vendor family");
    assert!(error.contains("critic vendor family openai"), "{error}");
    assert!(error.contains("must differ from the root vendor family"), "{error}");
}

#[test]
fn critic_accepts_a_different_vendor_in_the_same_dialect() {
    let route = resolve_critic(&config_with_critic("gpt-5.5", Some("grok-4.5")))
        .expect("grok is a different declared family");

    assert_eq!(route.model_id, "grok-4.5");
    assert_eq!(route.dialect, OpenCodeDialect::OpenAiResponses);
}

#[test]
fn unsupported_and_retired_critic_ids_keep_their_guidance() {
    let error = resolve_critic(&config_with_critic("gpt-5.5", Some("gemini-3-flash")))
        .expect_err("google dialect is unsupported");
    assert!(error.contains("does not support yet"), "{error}");

    let error = resolve_critic(&config_with_critic("gpt-5.5", Some("gpt-5.1-codex")))
        .expect_err("retired id");
    assert!(error.contains("deprecated"), "{error}");
}

#[test]
fn registry_registers_the_critic_under_the_rubber_duck_role() {
    let root_route = route_of(OpenCodeSurface::Zen, "gpt-5.5");
    let critic_route = route_of(OpenCodeSurface::Zen, "kimi-k3");

    let registry = registry_with_root(
        scripted(root_route),
        root_route,
        Some((critic_route, scripted(critic_route))),
    )
    .expect("registry builds");

    let ids = model_ids(&registry.advertised());
    assert_eq!(ids.len(), 2, "{ids:?}");
    assert!(ids.contains(&String::from(DEFAULT_MODEL_ID)), "{ids:?}");
    assert!(ids.contains(&String::from(RUBBER_DUCK_ROLE)), "{ids:?}");

    let contrast = registry
        .select_contrasting(DEFAULT_MODEL_ID, &required_capabilities())
        .expect("a different-family critic is selectable");
    assert_eq!(contrast.selected.id, RUBBER_DUCK_ROLE);
    assert_eq!(contrast.selected.identity.model_id, "kimi-k3");
    assert_eq!(contrast.active.identity.model_id, "gpt-5.5");
}

#[test]
fn registry_without_a_critic_reports_no_contrast_instead_of_guessing() {
    let root_route = route_of(OpenCodeSurface::Zen, "gpt-5.5");
    let registry = registry_with_root(scripted(root_route), root_route, None).expect("registry");

    assert_eq!(model_ids(&registry.advertised()), vec![String::from(DEFAULT_MODEL_ID)]);
    assert!(
        matches!(
            registry.select_contrasting(DEFAULT_MODEL_ID, &required_capabilities()),
            Err(ContrastUnavailable::NoAlternative)
        ),
        "a root-only registry cannot offer contrast"
    );
}

#[test]
fn registry_refuses_a_critic_from_the_root_vendor_family() {
    let root_route = route_of(OpenCodeSurface::Zen, "gpt-5.5");
    let critic_route = route_of(OpenCodeSurface::Zen, "gpt-5.6-luna");

    let registry = registry_with_root(
        scripted(root_route),
        root_route,
        Some((critic_route, scripted(critic_route))),
    )
    .expect("registry builds");

    assert!(
        matches!(
            registry.select_contrasting(DEFAULT_MODEL_ID, &required_capabilities()),
            Err(ContrastUnavailable::SameFamilyOnly { .. })
        ),
        "the framework rule blocks a same-family critic"
    );
}

#[test]
fn production_builder_degrades_to_root_only_with_one_bounded_warning() {
    for (critic, expected) in [
        (None, "no critic model configured"),
        (Some("not-a-model"), "is not usable on this surface"),
        (Some("gpt-5.5"), "must differ from the root model id"),
        (Some("gpt-5.6-luna"), "must differ from the root vendor family"),
    ] {
        let config = config_with_critic("gpt-5.5", critic);
        let (provider, warning) = opencode_multi_model_provider(
            &config,
            PathBuf::from("/tmp/ee-opencode-critic-degrade"),
            &BTreeMap::new(),
        )
        .expect("root provider still builds");

        assert_eq!(provider.inner().registered_models().len(), 1, "root-only for {critic:?}");
        let warning = warning.expect("unavailable critic explains itself");
        assert!(warning.starts_with("rubber duck unavailable: "), "{warning}");
        assert!(warning.contains(expected), "{warning}");
        assert!(!warning.contains("sk-"), "{warning}");
    }
}

#[test]
fn production_builder_registers_the_configured_critic_route() {
    let config = config_with_critic("gpt-5.5", Some("kimi-k3"));
    let (provider, warning) = opencode_multi_model_provider(
        &config,
        PathBuf::from("/tmp/ee-opencode-critic-valid"),
        &BTreeMap::new(),
    )
    .expect("provider builds");

    assert!(warning.is_none(), "{warning:?}");
    let ids = model_ids(&provider.inner().registered_models());
    assert_eq!(ids.len(), 2, "{ids:?}");
    assert!(ids.contains(&String::from(RUBBER_DUCK_ROLE)), "{ids:?}");
}

#[test]
fn critic_routes_and_codecs_are_independent_of_the_root_dialect() {
    let root_route = route_of(OpenCodeSurface::Go, "minimax-m3");
    let critic_route = route_of(OpenCodeSurface::Go, "kimi-k3");
    assert_ne!(root_route.dialect, critic_route.dialect);

    let registry = registry_with_root(
        scripted(root_route),
        root_route,
        Some((critic_route, scripted(critic_route))),
    )
    .expect("registry builds");

    let contrast = registry
        .select_contrasting(DEFAULT_MODEL_ID, &required_capabilities())
        .expect("cross-dialect critic");
    assert_eq!(contrast.selected.identity.family, family::route_family(&critic_route).unwrap());
}

#[test]
fn zero_config_auto_critic_contrasts_for_every_root_vendor() {
    for root in ["gpt-5.5", "claude-opus-4-5", "deepseek-v4-flash"] {
        let config = Config::from_args_and_dotenv(
            crate::config::Args::for_tests(Some("zen"), Some(root)),
            &BTreeMap::new(),
        )
        .expect("config resolves");
        let critic = resolve_critic(&config).unwrap_or_else(|error| panic!("{root}: {error}"));
        let root_family = family::route_family(&config.route).expect("root family");
        let critic_family = family::route_family(&critic).expect("critic family");
        assert_ne!(critic_family, root_family, "{root} needs a contrasting auto critic");
    }
}

#[test]
fn disabled_canonical_critic_skips_small_model_and_role_registration() {
    let file = crate::config_file::parse(&serde_json::json!({
        "small_model": "kimi-k3"
    }))
    .expect("file parses");
    let dotenv = BTreeMap::from([(
        String::from(ee_agent_protocol::provider_runtime::CRITIC_ENABLED_ENV),
        String::from("0"),
    )]);
    let config = Config::from_args_and_dotenv_with_file(
        crate::config::Args::for_tests(Some("zen"), Some("gpt-5.5")),
        &dotenv,
        file,
    )
    .expect("config resolves");
    assert_eq!(config.rubber_duck.mode, ee_agent_orchestrator::RubberDuckMode::Off);
    assert!(config.critic_model.is_none(), "EE_CRITIC_ENABLED=0 wins over small_model");

    let (provider, warning) = opencode_multi_model_provider(
        &config,
        PathBuf::from("/tmp/ee-opencode-critic-disabled"),
        &BTreeMap::new(),
    )
    .expect("root provider still builds");
    assert_eq!(
        model_ids(&provider.inner().registered_models()),
        vec![String::from(DEFAULT_MODEL_ID)]
    );
    assert!(warning.is_some_and(|warning| warning.contains("no critic model configured")));
}

#[test]
fn explicit_canonical_critic_model_is_honored() {
    let dotenv = BTreeMap::from([(
        String::from(ee_agent_protocol::provider_runtime::CRITIC_MODEL_ENV),
        String::from("kimi-k3"),
    )]);
    let config = Config::from_args_and_dotenv(
        crate::config::Args::for_tests(Some("zen"), Some("gpt-5.5")),
        &dotenv,
    )
    .expect("config resolves");
    assert_eq!(config.critic_model.as_deref(), Some("kimi-k3"));
    assert_eq!(resolve_critic(&config).expect("explicit critic").model_id, "kimi-k3");
}

#[test]
fn auto_critic_respects_disabled_and_free_model_filters() {
    let surface = OpenCodeSurface::Zen;
    let root = "gpt-5.5";
    let root_family = family::route_family(&route_of(surface, root)).expect("root family");
    let first_contrast = routes::chat_model_ids(surface)
        .into_iter()
        .find(|model_id| {
            *model_id != root
                && routes::resolve_route(surface, model_id).is_ok_and(|route| {
                    family::route_family(&route).is_some_and(|family| family != root_family)
                })
        })
        .expect("a contrasting catalog model exists");

    let mut models = serde_json::Map::new();
    models.insert(first_contrast.to_string(), serde_json::json!({ "disabled": true }));
    let file =
        crate::config_file::parse(&serde_json::json!({ "models": models })).expect("file parses");
    let config = Config::from_args_and_dotenv_with_file(
        crate::config::Args::for_tests(Some("zen"), Some(root)),
        &BTreeMap::new(),
        file,
    )
    .expect("config resolves");
    assert!(config.critic_model.is_some());
    assert_ne!(
        config.critic_model.as_deref(),
        Some(first_contrast),
        "a disabled model cannot be auto-selected"
    );

    let dotenv = BTreeMap::from([(
        String::from(ee_agent_protocol::provider_runtime::DISABLE_FREE_MODELS_ENV),
        String::from("1"),
    )]);
    let config = Config::from_args_and_dotenv(
        crate::config::Args::for_tests(Some("zen"), Some(root)),
        &dotenv,
    )
    .expect("config resolves");
    let critic = config.critic_model.as_deref().expect("auto critic");
    let route = routes::resolve_route(surface, critic).expect("critic route");
    assert!(
        !route.cost().is_some_and(|cost| cost.input_micros == 0 && cost.output_micros == 0),
        "disable_free_models must filter free catalog entries"
    );
}

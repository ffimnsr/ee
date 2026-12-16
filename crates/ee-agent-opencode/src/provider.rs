//! Production OpenCode ACP provider: one root route plus every catalog route
//! advertised through the standard ACP `model` config option.
//!
//! The client owns Rubber Duck over ACP, so this crate never registers a
//! critic role, parses critic environment variables, or answers `/rubber-duck`.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use ee_agent_orchestrator::{
    DEFAULT_MODEL_ID, ModelAdapter, ModelCapability, ModelIdentity, ModelRegistration,
    ModelRegistry, ModelTier, OrchestratorProvider, critic_advertise_rank,
};

use crate::adapter::{OpenCodeModelAdapter, opencode_orchestrator_config};
use crate::config::Config;
use crate::family;
use crate::routes::{self, OpenCodeRoute};
use crate::usage_command::{ConfigUsageReporter, UsageCommand, UsageReporter};

const ROUTE_CAPABILITIES: [ModelCapability; 3] =
    [ModelCapability::ChatCompletion, ModelCapability::Tools, ModelCapability::Streaming];

/// Builds the production provider and serves the OpenCode `/usage` command.
///
/// # Errors
///
/// Returns a diagnostic when the root route, a registered catalog route, or the
/// usage reporter cannot be built.
pub fn opencode_provider(
    config: &Config,
    session_state_dir: PathBuf,
    dotenv: &BTreeMap<String, String>,
) -> Result<ee_agent_acp_server::CommandProvider<OrchestratorProvider>, String> {
    let root = OpenCodeModelAdapter::new(config)?;
    let mut routes = Vec::new();
    for route in routes::catalog().filter(|route| route.surface == config.route.surface) {
        if route.model_id == config.route.model_id {
            continue;
        }
        let route_config = Config {
            route,
            context_window: route
                .limits()
                .map(|limits| limits.context)
                .unwrap_or(config.context_window),
            ..config.clone()
        };
        match OpenCodeModelAdapter::new(&route_config) {
            Ok(adapter) => routes.push((route, Arc::new(adapter) as Arc<dyn ModelAdapter>)),
            Err(_) => continue,
        }
    }
    provider_from_adapters(
        config,
        session_state_dir,
        Arc::new(root),
        routes,
        Arc::new(ConfigUsageReporter::resolve(dotenv)?),
    )
}

/// Builds the provider over injected dialect codecs (tests).
///
/// # Errors
///
/// Returns a diagnostic when a registry entry cannot be built.
#[cfg(any(test, feature = "test-utils"))]
pub fn opencode_provider_with_codecs(
    config: &Config,
    session_state_dir: PathBuf,
    root: (OpenCodeRoute, Arc<dyn crate::adapter::DialectCodec>),
    additional: Vec<(OpenCodeRoute, Arc<dyn crate::adapter::DialectCodec>)>,
) -> Result<ee_agent_acp_server::CommandProvider<OrchestratorProvider>, String> {
    let (root_route, root_codec) = root;
    let token = config.token_source();
    let root = OpenCodeModelAdapter::with_codec(root_route, token.clone(), root_codec);
    let additional = additional
        .into_iter()
        .map(|(route, codec)| {
            let adapter = OpenCodeModelAdapter::with_codec(route, token.clone(), codec);
            (route, Arc::new(adapter) as Arc<dyn ModelAdapter>)
        })
        .collect();
    provider_from_adapters(
        config,
        session_state_dir,
        Arc::new(root),
        additional,
        Arc::new(DisabledUsageReporter),
    )
}

/// Deterministic reporter for tests and test-utils builds: the command is
/// advertised and intercepted, but never contacts the network.
#[cfg(any(test, feature = "test-utils"))]
struct DisabledUsageReporter;

#[cfg(any(test, feature = "test-utils"))]
impl UsageReporter for DisabledUsageReporter {
    fn report(
        &self,
    ) -> ee_agent_acp_server::ProviderFuture<Result<crate::usage::UsageReport, String>> {
        Box::pin(async { Err(String::from("usage probing is disabled in this test fixture")) })
    }
}

fn provider_from_adapters(
    config: &Config,
    session_state_dir: PathBuf,
    root: Arc<dyn ModelAdapter>,
    additional: Vec<(OpenCodeRoute, Arc<dyn ModelAdapter>)>,
    reporter: Arc<dyn UsageReporter>,
) -> Result<ee_agent_acp_server::CommandProvider<OrchestratorProvider>, String> {
    let registry = registry_with_root(root, config.route, config.context_window, additional)?;
    let workspace = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    let plugins = Arc::new(
        ee_agent_orchestrator::plugin_runtime::AgentPluginHost::new(
            ee_agent_orchestrator::plugin_runtime::AgentPluginHostConfig::new(workspace),
            Arc::new(ee_agent_orchestrator::plugin_runtime::NoopAgentNotifier),
        )
        .map_err(|error| error.to_string())?,
    );
    plugins.models().adopt_registry(&registry).map_err(|error| error.to_string())?;
    let provider = OrchestratorProvider::with_model_registry_and_host(
        opencode_orchestrator_config(config, session_state_dir),
        registry,
        ee_agent_orchestrator::default_agent_policy(),
        plugins,
    )
    .map_err(|error| error.to_string())?;
    Ok(ee_agent_acp_server::CommandProvider::new(
        provider,
        std::sync::Arc::new(UsageCommand::new(reporter)),
    ))
}

fn registry_with_root(
    root: Arc<dyn ModelAdapter>,
    root_route: OpenCodeRoute,
    root_context_window: u64,
    additional: Vec<(OpenCodeRoute, Arc<dyn ModelAdapter>)>,
) -> Result<ModelRegistry, String> {
    let mut registry = ModelRegistry::new();
    registry
        .register_model(
            DEFAULT_MODEL_ID,
            root,
            ModelRegistration::new(route_identity(&root_route)?)
                .tier(ModelTier::Strong)
                .context_window_tokens(Some(root_context_window)),
        )
        .map_err(|error| format!("invalid root model registration: {error}"))?;
    for (route, adapter) in additional {
        registry
            .register_model(
                route.model_id,
                adapter,
                ModelRegistration::new(route_identity(&route)?)
                    .tier(ModelTier::Strong)
                    .context_window_tokens(route.limits().map(|limits| limits.context))
                    .advertise_rank(critic_advertise_rank(
                        route.entry.status.is_empty() && !route.entry.legacy,
                        route.entry.tools_supported,
                        route.entry.reasoning.supported,
                        route.entry.limits,
                        route.entry.cost,
                    )),
            )
            .map_err(|error| format!("invalid model registration: {error}"))?;
    }
    Ok(registry)
}

fn route_identity(route: &OpenCodeRoute) -> Result<ModelIdentity, String> {
    let family = family::route_family(route)
        .ok_or_else(|| format!("model {} has no declared vendor family", route.model_id))?;
    ModelIdentity::new(route.model_id, "opencode", family, route.model_id, ROUTE_CAPABILITIES)
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use ee_agent_orchestrator::{ModelAdapter, test_support::FakeModel};

    use super::*;
    use crate::routes::{OpenCodeSurface, resolve_route};

    fn fake() -> Arc<dyn ModelAdapter> {
        Arc::new(FakeModel::new(Vec::new()))
    }

    fn route(model_id: &str) -> OpenCodeRoute {
        resolve_route(OpenCodeSurface::Go, model_id).expect("Go route")
    }

    #[test]
    fn critic_rank_orders_the_advertised_go_catalog() {
        let root = route("deepseek-v4.1-flash");
        let root_limit = root.limits().expect("root route limits").context;
        let claude = route("claude-haiku-5-5");
        let claude_limit = claude.limits().expect("claude route limits").context;
        let registry = registry_with_root(
            fake(),
            root,
            root_limit,
            vec![
                (claude, fake()),
                (route("glm-5.3"), fake()),
                (route("kimi-k3"), fake()),
                (route("beam-free"), fake()),
                (route("cat-jam-free"), fake()),
            ],
        )
        .expect("registry builds");

        let advertised = registry.advertised();
        let ids: Vec<&str> = advertised.iter().map(|model| model.id.as_str()).collect();
        assert_eq!(
            ids,
            ["default", "kimi-k3", "glm-5.3", "claude-haiku-5-5", "beam-free", "cat-jam-free"]
        );
        assert_eq!(
            registry.info(DEFAULT_MODEL_ID).and_then(|info| info.context_window_tokens),
            Some(root_limit),
        );
        assert_eq!(
            registry.info("claude-haiku-5-5").and_then(|info| info.context_window_tokens),
            Some(claude_limit),
        );
    }

    #[tokio::test]
    async fn session_usage_tracks_root_and_switched_catalog_context_limits() {
        use ee_agent_acp_server::{AgentProvider, NewSessionContext, SetConfigOptionContext};
        use ee_agent_protocol::SessionConfigOptionValue;

        let root = route("deepseek-v4.1-flash");
        let alt = route("kimi-k3");
        let root_limit = root.limits().expect("root limits").context;
        let alt_limit = alt.limits().expect("alt limits").context;
        assert_ne!(root_limit, alt_limit, "test needs two models with distinct context windows");

        let dir = tempfile::tempdir().expect("tempdir");
        let mut config =
            crate::adapter::test_support::test_config(OpenCodeSurface::Go, root.model_id);
        config.context_window = root_limit;
        let provider = provider_from_adapters(
            &config,
            dir.path().to_path_buf(),
            fake(),
            vec![(alt, fake())],
            Arc::new(DisabledUsageReporter),
        )
        .expect("provider builds");

        let init =
            provider.new_session(NewSessionContext::new(dir.path())).await.expect("new_session");
        let usage = init.usage.expect("new_session populates initial usage");
        assert_eq!(usage.used, 0);
        assert_eq!(usage.size, root_limit);

        provider
            .set_config_option(SetConfigOptionContext::new(
                init.session_id.clone(),
                "model",
                SessionConfigOptionValue::ValueId { value: alt.model_id.into() },
            ))
            .await
            .expect("switch model");
        let switched =
            provider.session_usage(&init.session_id).expect("session_usage after model switch");
        assert_eq!(switched.used, 0);
        assert_eq!(switched.size, alt_limit);
    }
}

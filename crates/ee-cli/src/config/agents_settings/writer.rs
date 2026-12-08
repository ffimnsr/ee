//! Config writers for agent servers, rubber duck, and generated TOML.

use super::*;
use crate::config::agent_mcp_allowlist;

pub(crate) fn agents_settings_to_toml(agents: &AgentsSettings) -> Option<AgentsToml> {
    Some(AgentsToml {
        enabled: Some(agents.enabled),
        default_agent: agents.default_agent.clone(),
        worktree_isolation: agents.worktree_isolation,
        keep_worktrees: agents.keep_worktrees,
        max_concurrent_prompts: Some(agents.max_concurrent_prompts),
        read_only_modes: Some(agents.read_only_modes.iter().cloned().collect()),
        approval: Some(AgentApprovalToml {
            alignment: Some(agents.approval.alignment.label().to_string()),
            classifier: agents.approval.classifier.map(|mode| mode.label().to_string()),
            classifier_model: agents.approval.classifier_model.clone(),
        }),
        permissions: agents.permissions.clone(),
        remote_permission_mode: agents.remote_permission_mode.clone(),
        references: (!agents.references.is_empty()).then(|| {
            agents
                .references
                .iter()
                .map(|(name, reference)| {
                    let value = match reference {
                        AgentReferenceSettings::Local(path) => {
                            serde_json::Value::String(path.display().to_string())
                        }
                        AgentReferenceSettings::Remote { repository, branch } => {
                            let mut map = serde_json::Map::new();
                            map.insert(
                                String::from("repository"),
                                serde_json::Value::String(repository.clone()),
                            );
                            if let Some(branch) = branch {
                                map.insert(
                                    String::from("branch"),
                                    serde_json::Value::String(branch.clone()),
                                );
                            }
                            serde_json::Value::Object(map)
                        }
                    };
                    (name.clone(), value)
                })
                .collect()
        }),
        workspace_memory: Some(WorkspaceMemoryToml {
            enabled: Some(agents.workspace_memory.enabled),
            persist_notes: Some(agents.workspace_memory.persist_notes),
            max_value_bytes: Some(agents.workspace_memory.max_value_bytes),
            max_active_facts: Some(agents.workspace_memory.max_active_facts),
            max_active_bytes: Some(agents.workspace_memory.max_active_bytes),
            max_total_facts: Some(agents.workspace_memory.max_total_facts),
            max_total_bytes: Some(agents.workspace_memory.max_total_bytes),
            max_recall_results: Some(agents.workspace_memory.max_recall_results),
            busy_timeout_ms: Some(agents.workspace_memory.busy_timeout_ms),
            default_expiry_days: Some(agents.workspace_memory.default_expiry_days),
            candidate_retention_days: Some(agents.workspace_memory.candidate_retention_days),
            stale_retention_days: Some(agents.workspace_memory.stale_retention_days),
            superseded_retention_days: Some(agents.workspace_memory.superseded_retention_days),
        }),
        rubber_duck: Some(RubberDuckToml {
            mode: Some(
                match agents.rubber_duck.mode {
                    RubberDuckModeSetting::Off => "off",
                    RubberDuckModeSetting::Manual => "manual",
                    RubberDuckModeSetting::Automatic => "automatic",
                }
                .to_string(),
            ),
            external_agent_id: agents.rubber_duck.external_agent_id.clone(),
            max_calls: Some(agents.rubber_duck.max_calls),
            max_context_bytes: Some(agents.rubber_duck.max_context_bytes),
            max_output_bytes: Some(agents.rubber_duck.max_output_bytes),
            timeout_ms: Some(agents.rubber_duck.timeout_ms),
        }),
        sandbox: Some(AgentSandboxToml {
            common: SandboxCommonToml::default(),
            terminal: Some(AgentTerminalSandboxToml {
                mode: Some(agents.sandbox.terminal.mode.label().to_string()),
                common: SandboxCommonToml {
                    read: Some(agents.sandbox.terminal.read.label().to_string()),
                    network: Some(agents.sandbox.terminal.network.label().to_string()),
                    on_unavailable: Some(
                        agents.sandbox.terminal.on_unavailable.label().to_string(),
                    ),
                    write_paths: Some(
                        agents
                            .sandbox
                            .terminal
                            .write_paths
                            .iter()
                            .map(|path| path.display().to_string())
                            .collect(),
                    ),
                    limits: Some(SandboxLimitsToml {
                        wall_seconds: agents.sandbox.terminal.limits.wall_seconds,
                        max_rss_bytes: agents.sandbox.terminal.limits.max_rss_bytes,
                        max_cpu_seconds: agents.sandbox.terminal.limits.max_cpu_seconds,
                        max_open_files: agents.sandbox.terminal.limits.max_open_files,
                        max_file_bytes: agents.sandbox.terminal.limits.max_file_bytes,
                        max_processes: agents.sandbox.terminal.limits.max_processes,
                    }),
                },
            }),
            agent_process: Some(AgentProcessSandboxToml {
                mode: Some(agents.sandbox.agent_process.mode.label().to_string()),
                common: SandboxCommonToml {
                    read: Some(agents.sandbox.agent_process.read.label().to_string()),
                    network: Some(agents.sandbox.agent_process.network.label().to_string()),
                    on_unavailable: Some(
                        agents.sandbox.agent_process.on_unavailable.label().to_string(),
                    ),
                    write_paths: Some(
                        agents
                            .sandbox
                            .agent_process
                            .write_paths
                            .iter()
                            .map(|path| path.display().to_string())
                            .collect(),
                    ),
                    limits: Some(SandboxLimitsToml {
                        wall_seconds: agents.sandbox.agent_process.limits.wall_seconds,
                        max_rss_bytes: agents.sandbox.agent_process.limits.max_rss_bytes,
                        max_cpu_seconds: agents.sandbox.agent_process.limits.max_cpu_seconds,
                        max_open_files: agents.sandbox.agent_process.limits.max_open_files,
                        max_file_bytes: agents.sandbox.agent_process.limits.max_file_bytes,
                        max_processes: agents.sandbox.agent_process.limits.max_processes,
                    }),
                },
            }),
        }),
        web_context: {
            #[cfg(any(feature = "agents", test))]
            {
                agent_web_context_settings_to_toml(&agents.web_context)
            }
            #[cfg(not(any(feature = "agents", test)))]
            {
                None
            }
        },
        servers: agents
            .servers
            .iter()
            .map(|(id, server)| {
                (
                    id.clone(),
                    AgentServerToml {
                        label: server.label.clone(),
                        command: Some(server.command.clone()),
                        args: Some(server.args.clone()),
                        // Display paths keep the raw text: literals and
                        // `secret://` references exactly as configured.
                        env: server
                            .env
                            .iter()
                            .map(|(key, value)| (key.clone(), value.raw.clone()))
                            .collect(),
                        cwd: server.cwd.clone(),
                        protocol: (server.protocol != AgentProtocol::Auto)
                            .then(|| server.protocol.label().to_string()),
                        mcp_servers: agent_mcp_allowlist::to_toml(server),
                        model: server.runtime.model.clone(),
                        base_url: server.runtime.base_url.clone(),
                        compaction_mode: server.runtime.compaction_mode.as_deref().and_then(
                            |value| match value {
                                "local" => Some(AgentCompactionModeToml::Local),
                                "native" => Some(AgentCompactionModeToml::Native),
                                "auto" => Some(AgentCompactionModeToml::Auto),
                                _ => None,
                            },
                        ),
                        timeout_ms: server.runtime.timeout_ms,
                        headers_timeout_ms: server.runtime.headers_timeout_ms,
                        chunk_timeout_ms: server.runtime.chunk_timeout_ms,
                        retry_max_attempts: server.runtime.retry_max_attempts,
                        retry_base_delay_ms: server.runtime.retry_base_delay_ms,
                        retry_max_delay_ms: server.runtime.retry_max_delay_ms,
                        small_model: server.runtime.small_model.clone(),
                        disable_free_models: server.runtime.disable_free_models,
                        org_id: server.runtime.org_id.clone(),
                        models: (!server.runtime.model_overrides.is_empty()).then(|| {
                            server
                                .runtime
                                .model_overrides
                                .iter()
                                .map(|(id, entry)| {
                                    (
                                        id.clone(),
                                        AgentModelOverrideToml {
                                            disabled: entry.disabled,
                                            variant: entry.variant.clone(),
                                            headers: entry.headers.clone(),
                                            body: entry.body.clone(),
                                        },
                                    )
                                })
                                .collect()
                        }),
                    },
                )
            })
            .collect(),
    })
}

#[cfg(feature = "agents")]
/// Writes one complete agent-server definition to the user config layer.
///
/// Agent setup is deliberately global when the user asks for `--user`:
/// workspace config must never receive machine-local executable paths or
/// encrypted secret references.
pub(crate) fn configure_global_agent_server(
    agent_id: &str,
    command: &Path,
    args: &[String],
    env_values: &BTreeMap<String, String>,
    make_default: bool,
    cwd: Option<&Path>,
) -> Result<PathBuf, String> {
    configure_global_agent_server_with_env(
        agent_id,
        command,
        args,
        env_values,
        make_default,
        cwd,
        &ConfigEnvironment::from_process(),
    )
}

#[cfg(feature = "agents")]
pub(crate) fn configure_global_agent_server_with_env(
    agent_id: &str,
    command: &Path,
    args: &[String],
    env_values: &BTreeMap<String, String>,
    make_default: bool,
    cwd: Option<&Path>,
    env: &ConfigEnvironment,
) -> Result<PathBuf, String> {
    configure_agent_server_with_env(
        ConfigScope::Global,
        agent_id,
        command,
        args,
        env_values,
        AgentConfigWriteOptions { make_default, cwd },
        env,
    )
}

#[cfg(feature = "agents")]
/// Writes one complete agent-server definition to the workspace config layer.
/// Secret `secret://` references are written as-is; they resolve only when
/// the workspace trust decision recorded for this repository allows it.
pub(crate) fn configure_local_agent_server(
    agent_id: &str,
    command: &Path,
    args: &[String],
    env_values: &BTreeMap<String, String>,
    make_default: bool,
    cwd: Option<&Path>,
) -> Result<PathBuf, String> {
    configure_agent_server_with_env(
        ConfigScope::Local,
        agent_id,
        command,
        args,
        env_values,
        AgentConfigWriteOptions { make_default, cwd },
        &ConfigEnvironment::from_process(),
    )
}

/// Optional writes for one agent-server entry.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct AgentConfigWriteOptions<'a> {
    /// Make this server the default agent.
    pub make_default: bool,
    /// Working directory written for the server.
    pub cwd: Option<&'a Path>,
}

#[cfg(feature = "agents")]
pub(crate) fn configure_agent_server_with_env(
    scope: ConfigScope,
    agent_id: &str,
    command: &Path,
    args: &[String],
    env_values: &BTreeMap<String, String>,
    options: AgentConfigWriteOptions<'_>,
    env: &ConfigEnvironment,
) -> Result<PathBuf, String> {
    let AgentConfigWriteOptions { make_default, cwd } = options;
    let command =
        command.to_str().ok_or_else(|| String::from("agent executable path is not valid UTF-8"))?;
    let split = split_provider_env(command, env_values);
    mutate_config_at_scope(scope, env, |root| {
        let agents = ensure_named_table(root, "agents", "agents")?;
        agents.insert(String::from("enabled"), toml::Value::Boolean(true));
        if make_default {
            agents.insert(String::from("default_agent"), toml::Value::String(agent_id.to_owned()));
        }
        // Setup is authoritative for every input it asks, but it must not
        // wipe settings it does not collect (typed runtime fields, cwd, MCP
        // allowlists, labels). Start from the existing table and overwrite the
        // setup-owned keys below.
        let existing = servers_table(agents, agent_id);
        let mut server = existing.cloned().unwrap_or_default();
        server.insert(String::from("command"), toml::Value::String(command.to_owned()));
        server.insert(
            String::from("protocol"),
            server
                .get("protocol")
                .cloned()
                .unwrap_or_else(|| toml::Value::String(String::from(AgentProtocol::Auto.label()))),
        );
        server.insert(
            String::from("args"),
            toml::Value::Array(args.iter().cloned().map(toml::Value::String).collect()),
        );
        server.insert(
            String::from("env"),
            toml::Value::Table(
                split
                    .env
                    .iter()
                    .map(|(name, value)| (name.clone(), toml::Value::String(value.clone())))
                    .collect(),
            ),
        );
        if let Some(cwd) = cwd {
            server.insert(String::from("cwd"), toml::Value::String(cwd.display().to_string()));
        }
        insert_optional_string(&mut server, "model", split.runtime.model.as_deref());
        insert_optional_string(&mut server, "base_url", split.runtime.base_url.as_deref());
        insert_optional_string(
            &mut server,
            "compaction_mode",
            split.runtime.compaction_mode.as_deref(),
        );
        insert_optional_integer(&mut server, "timeout_ms", split.runtime.timeout_ms);
        insert_optional_integer(
            &mut server,
            "headers_timeout_ms",
            split.runtime.headers_timeout_ms,
        );
        insert_optional_integer(&mut server, "chunk_timeout_ms", split.runtime.chunk_timeout_ms);
        insert_optional_integer(
            &mut server,
            "retry_max_attempts",
            split.runtime.retry_max_attempts.map(u64::from),
        );
        insert_optional_integer(
            &mut server,
            "retry_base_delay_ms",
            split.runtime.retry_base_delay_ms,
        );
        insert_optional_integer(
            &mut server,
            "retry_max_delay_ms",
            split.runtime.retry_max_delay_ms,
        );
        let servers = ensure_named_table(agents, "servers", "agents.servers")?;
        servers.insert(agent_id.to_owned(), toml::Value::Table(server));
        // The approval classifier is a host-global policy even though setup
        // reaches it through one server's manifest. Mirror the collected value
        // into `[agents.approval]` so `ee do config` and the launcher share one
        // typed source; keep the server env as the capability marker.
        if let Some(value) = env_values.get("EE_APPROVAL_CLASSIFIER").map(String::as_str) {
            let approval = ensure_named_table(agents, "approval", "agents.approval")?;
            approval.insert(
                String::from("classifier"),
                toml::Value::String(value.trim().to_ascii_lowercase()),
            );
        }
        if let Some(value) = env_values.get("EE_APPROVAL_CLASSIFIER_MODEL").map(String::as_str) {
            let approval = ensure_named_table(agents, "approval", "agents.approval")?;
            approval.insert(
                String::from("classifier_model"),
                toml::Value::String(value.trim().to_owned()),
            );
        }
        Ok(())
    })
}

fn servers_table<'a>(
    agents: &'a toml::map::Map<String, toml::Value>,
    id: &str,
) -> Option<&'a toml::map::Map<String, toml::Value>> {
    agents.get("servers")?.as_table()?.get(id)?.as_table()
}

fn insert_optional_string(
    table: &mut toml::map::Map<String, toml::Value>,
    key: &str,
    value: Option<&str>,
) {
    if let Some(value) = value {
        table.insert(key.to_owned(), toml::Value::String(value.to_owned()));
    }
}

fn insert_optional_integer(
    table: &mut toml::map::Map<String, toml::Value>,
    key: &str,
    value: Option<u64>,
) {
    if let Some(value) = value {
        // TOML integers are signed; manifests bound these fields well below
        // i64::MAX.
        table
            .insert(key.to_owned(), toml::Value::Integer(i64::try_from(value).unwrap_or(i64::MAX)));
    }
}

/// Setup inputs that predate typed runtime settings arrive as provider-prefixed
/// environment variables. For built-in providers, move the shared runtime knobs
/// into the typed server table and drop them from `env` so the configuration is
/// visible to `ee do config|validate|doctor` and to the canonical `EE_AGENT_*`
/// launch contract. External agents keep their environment untouched.
fn split_provider_env(command: &str, env: &BTreeMap<String, String>) -> ProviderEnvSplit {
    let file = Path::new(command).file_name().and_then(|name| name.to_str()).unwrap_or("");
    if !(file.starts_with("ee-agent-opencode") || file.starts_with("ee-agent-openrouter")) {
        return ProviderEnvSplit {
            env: env.clone(),
            runtime: ee_agent_protocol::RuntimeOverrides::default(),
        };
    }
    let mut env = env.clone();
    let runtime = ee_agent_protocol::RuntimeOverrides {
        model: take_string(&mut env, &["OPENCODE_MODEL", "OPENROUTER_MODEL"]),
        base_url: take_string(&mut env, &["OPENROUTER_API_URL"]),
        compaction_mode: take_string(
            &mut env,
            &["OPENCODE_COMPACTION_MODE", "OPENROUTER_COMPACTION_MODE"],
        ),
        timeout_ms: take_parsed(
            &mut env,
            &[
                "OPENCODE_TIMEOUT_TOTAL_MS",
                "OPENCODE_TIMEOUT_MS",
                "OPENROUTER_TIMEOUT_TOTAL_MS",
                "OPENROUTER_TIMEOUT_MS",
            ],
        ),
        headers_timeout_ms: take_parsed(
            &mut env,
            &["OPENCODE_TIMEOUT_HEADERS_MS", "OPENROUTER_TIMEOUT_HEADERS_MS"],
        ),
        chunk_timeout_ms: take_parsed(
            &mut env,
            &["OPENCODE_TIMEOUT_CHUNK_MS", "OPENROUTER_TIMEOUT_CHUNK_MS"],
        ),
        retry_max_attempts: take_parsed(
            &mut env,
            &["OPENCODE_RETRY_MAX_ATTEMPTS", "OPENROUTER_RETRY_MAX_ATTEMPTS"],
        ),
        retry_base_delay_ms: take_parsed(
            &mut env,
            &["OPENCODE_RETRY_BASE_DELAY_MS", "OPENROUTER_RETRY_BASE_DELAY_MS"],
        ),
        retry_max_delay_ms: take_parsed(
            &mut env,
            &["OPENCODE_RETRY_MAX_DELAY_MS", "OPENROUTER_RETRY_MAX_DELAY_MS"],
        ),
        small_model: take_string(
            &mut env,
            &["OPENCODE_CRITIC_MODEL", "OPENROUTER_RUBBER_DUCK_MODEL"],
        ),
        disable_free_models: take_string(&mut env, &["OPENCODE_DISABLE_FREE_MODELS"]).map(
            |value| {
                matches!(value.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on")
            },
        ),
        org_id: take_string(&mut env, &["OPENCODE_ORG_ID"]),
        model_overrides: BTreeMap::new(),
    };
    ProviderEnvSplit { env, runtime }
}

struct ProviderEnvSplit {
    env: BTreeMap<String, String>,
    runtime: ee_agent_protocol::RuntimeOverrides,
}

fn take_string(env: &mut BTreeMap<String, String>, names: &[&str]) -> Option<String> {
    let value = names.iter().find_map(|name| env.remove(*name));
    // A duplicate spelling from an older setup must not stay behind and
    // compete with the typed value at launch time.
    for name in names {
        env.remove(*name);
    }
    value.filter(|value| !value.trim().is_empty())
}

fn take_parsed<T: std::str::FromStr>(
    env: &mut BTreeMap<String, String>,
    names: &[&str],
) -> Option<T> {
    let value = names.iter().find_map(|name| env.get(*name).cloned());
    let parsed = value.and_then(|value| value.trim().parse::<T>().ok());
    if parsed.is_some() {
        for name in names {
            env.remove(*name);
        }
    }
    parsed
}

#[cfg(feature = "agents")]
/// Writes `[agents.rubber_duck]` mode and the external critic agent id into the
/// chosen config layer. Limits stay at defaults unless already configured; the
/// retired `internal_model_id` key is removed so an upgraded file cannot keep a
/// dead backend.
pub(crate) fn configure_rubber_duck(
    scope: ConfigScope,
    mode: RubberDuckModeSetting,
    external_agent_id: Option<&str>,
) -> Result<PathBuf, String> {
    configure_rubber_duck_with_env(
        scope,
        mode,
        external_agent_id,
        &ConfigEnvironment::from_process(),
    )
}

#[cfg(feature = "agents")]
pub(crate) fn configure_rubber_duck_with_env(
    scope: ConfigScope,
    mode: RubberDuckModeSetting,
    external_agent_id: Option<&str>,
    env: &ConfigEnvironment,
) -> Result<PathBuf, String> {
    if matches!(mode, RubberDuckModeSetting::Off) {
        return Err(String::from("rubber duck setup cannot write mode `off`"));
    }
    if external_agent_id.is_none() {
        return Err(String::from("rubber duck external agent backend is required"));
    }
    mutate_config_at_scope(scope, env, |root| {
        let agents = ensure_named_table(root, "agents", "agents")?;
        let duck = ensure_named_table(agents, "rubber_duck", "agents.rubber_duck")?;
        duck.insert(
            String::from("mode"),
            toml::Value::String(
                match mode {
                    RubberDuckModeSetting::Manual => "manual",
                    RubberDuckModeSetting::Automatic => "automatic",
                    RubberDuckModeSetting::Off => unreachable!("rejected above"),
                }
                .to_owned(),
            ),
        );
        duck.remove("internal_model_id");
        if let Some(agent_id) = external_agent_id {
            duck.insert(
                String::from("external_agent_id"),
                toml::Value::String(agent_id.to_owned()),
            );
        }
        Ok(())
    })
}

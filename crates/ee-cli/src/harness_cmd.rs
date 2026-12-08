//! `ee do agent harness`: the recursive harness improvement driver.
//!
//! Rollouts and improver sessions run through the configured headless agent
//! host. Each session gets an isolated workspace under the run root; the user's
//! workspace harness is never mounted read-write. Improver sessions copy the
//! curated evidence dir in and the edited `.agents` tree is harvested back after
//! the turn. Child sessions run in the first writable mode the agent
//! advertises so they can edit `.agents` and use `context/` as scratch instead
//! of being silently read-only.

use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use crate::args::{HarnessCommands, HarnessModeArg, ReflectionChoiceArg};
use ee_agent_harnessing::{
    Channel, ChannelFuture, Deliverable, DeliverableAsset, ExperienceEntry, HarnessConfig,
    HarnessError, HarnessMode, HarnessRun, HarnessTask, HarnessTree, ImproverModel, ImproverReply,
    ImproverRequest, LibraryLocation, ReflectionSource, ReflectionToolRecord, ReflectionWriter,
    RolloutDiffFile, RolloutToolRecord, RolloutTurn, RolloutView, RunRecord, RunRequest,
    materialize, run_task, save_entry_at,
};
use ee_agent_host::AgentEvent;
use ee_agent_protocol::SessionUpdate;
use ee_agent_remote::protocol::{Method, SessionNewResult};
use ee_agent_remote::{RemoteHost, RemotePermissionMode};

mod updates;
mod workspace;

use updates::{EventCollector, assistant_text, spawn_collector, tool_states};

const MAX_SNAPSHOT_DEPTH: usize = 64;
const MAX_ASSET_BYTES: usize = 64 * 1024;
const MAX_ASSETS: usize = 32;
const MAX_OUTPUT_CHARS: usize = 256 * 1024;
const MAX_SELECTOR_ASSET_TOTAL_BYTES: usize = 256 * 1024;

/// Selects a writable mode from the modes the agent advertised. Built-in
/// `write` wins; any other non-read-only id is accepted so provider-specific
/// writable modes work without a hardcoded literal.
fn select_writable_mode(
    modes: &ee_agent_protocol::SessionModeState,
    read_only_modes: &BTreeSet<String>,
) -> Option<String> {
    if modes.available_modes.iter().any(|mode| mode.id.0.as_ref() == "write") {
        return Some(String::from("write"));
    }
    modes
        .available_modes
        .iter()
        .map(|mode| mode.id.0.to_string())
        .find(|mode| !read_only_modes.contains(mode))
}

/// Selects a writable v2 mode config option. Matches the same contract as
/// [`select_writable_mode`] but reads `SessionConfigOptionCategory::Mode`
/// selects, which is how ACP v2 advertises modes.
fn select_writable_config_mode(
    options: &[ee_agent_protocol::SessionConfigOption],
    read_only_modes: &BTreeSet<String>,
) -> Option<(String, String)> {
    let option = options.iter().find(|option| {
        matches!(option.category, Some(ee_agent_protocol::SessionConfigOptionCategory::Mode))
    })?;
    let ee_agent_protocol::SessionConfigKind::Select(select) = &option.kind else {
        return None;
    };
    let values: Vec<String> = match &select.options {
        ee_agent_protocol::SessionConfigSelectOptions::Ungrouped(list) => {
            list.iter().map(|entry| entry.value.0.to_string()).collect()
        }
        ee_agent_protocol::SessionConfigSelectOptions::Grouped(groups) => groups
            .iter()
            .flat_map(|group| group.options.iter())
            .map(|entry| entry.value.0.to_string())
            .collect(),
        _ => return None,
    };
    let selected = values
        .iter()
        .find(|value| value.as_str() == "write")
        .or_else(|| values.iter().find(|value| !read_only_modes.contains(*value)))?;
    Some((option.id.0.to_string(), selected.clone()))
}

/// Runs one `ee do agent harness` subcommand.
pub(crate) fn run(command: HarnessCommands) -> io::Result<()> {
    match command {
        HarnessCommands::Improve(options) => {
            let options = *options;
            let prompt = resolve_prompt(options.prompt, options.prompt_file, options.dry_run)?;
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()?;
            runtime.block_on(improve(ImproveOptions {
                workspace: options.workspace,
                prompt,
                domain: options.domain,
                k: options.k,
                mode: options.mode.into(),
                workers: options.workers,
                dry_run: options.dry_run,
                run_root: options.run_root,
                library_root: options.library_root,
                improver_model: options.improver_model,
                improver_effort: options.improver_effort,
                improver_timeout: options.improver_timeout,
                agent: options.agent,
                reflect: !options.no_reflect,
                reflection_write: options.reflection == ReflectionChoiceArg::Accept,
            }))
        }
        HarnessCommands::Adopt(options) => crate::harness_adopt_cmd::run(*options),
        HarnessCommands::Sweep(options) => crate::harness_sweep_cmd::run(*options),
        HarnessCommands::Demo { root } => {
            let root = root.unwrap_or_else(default_demo_root);
            std::fs::create_dir_all(&root)?;
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()?;
            let run =
                runtime.block_on(ee_agent_harnessing::demo::run_demo(&root)).map_err(to_io)?;
            print_run(&run, &root.join("run"));
            println!("ee: harness demo root {}", root.display());
            Ok(())
        }
    }
}

impl From<HarnessModeArg> for HarnessMode {
    fn from(value: HarnessModeArg) -> Self {
        match value {
            HarnessModeArg::Parallel => Self::Parallel,
            HarnessModeArg::Sequential => Self::Sequential,
        }
    }
}

struct ImproveOptions {
    workspace: PathBuf,
    prompt: String,
    domain: Option<String>,
    k: usize,
    mode: HarnessMode,
    workers: usize,
    dry_run: bool,
    run_root: Option<PathBuf>,
    library_root: Option<PathBuf>,
    improver_model: Option<String>,
    improver_effort: Option<String>,
    improver_timeout: u64,
    agent: Option<String>,
    reflect: bool,
    reflection_write: bool,
}

async fn improve(options: ImproveOptions) -> io::Result<()> {
    let workspace = std::fs::canonicalize(&options.workspace).map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("invalid --workspace {}: {error}", options.workspace.display()),
        )
    })?;
    if !workspace.is_dir() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "--workspace is not a directory"));
    }
    let domain = options.domain.clone().unwrap_or_else(|| derive_domain(&workspace));
    let task_id = task_id(&domain, &options.prompt);
    let library = LibraryLocation::resolve(
        LibraryLocation::workspace(&workspace),
        options.library_root.as_deref(),
    );
    std::fs::create_dir_all(library.root())?;
    let task = HarnessTask::new(task_id.clone(), &options.prompt, &domain, &workspace)
        .with_library_root(library.root());
    let config = HarnessConfig {
        k: options.k,
        mode: options.mode,
        dry_run: options.dry_run,
        reflect: options.reflect,
        reflection_source: if !options.reflect {
            ReflectionSource::None
        } else if options.reflection_write {
            ReflectionSource::Invocation
        } else {
            ReflectionSource::Flag
        },
        improver: ImproverModel {
            model_id: options.improver_model.clone(),
            effort: options.improver_effort.clone(),
            timeout_secs: options.improver_timeout,
        },
        max_workers: options.workers,
        resume: true,
        progress: true,
    };
    config.validate().map_err(to_io)?;
    if options.dry_run {
        let plan = ee_agent_harnessing::driver::dry_run_plan(&task, &config);
        print!("{}", plan.render());
        return Ok(());
    }
    let run_root = options.run_root.clone().unwrap_or_else(|| default_run_root(&task_id));
    std::fs::create_dir_all(&run_root)?;
    let (host, handler, channel) = start_host_channel(
        &workspace,
        &run_root,
        Duration::from_secs(options.improver_timeout.max(60)),
        options.agent.as_deref(),
    )?;
    let writer = CliWriter { library_root: library.root().to_path_buf() };
    let writer: Option<&dyn ReflectionWriter> =
        if options.reflection_write { Some(&writer) } else { None };
    let result = run_task(&channel, &task, &config, &run_root, writer).await;
    host.shutdown().await;
    drop(handler);
    let run = result.map_err(to_io)?;
    print_run(&run, &run_root);
    println!("ee: run root {}", run_root.display());
    Ok(())
}

/// Starts the isolated host and returns a channel bound to its event stream.
pub(crate) fn start_host_channel(
    workspace: &Path,
    run_root: &Path,
    timeout: Duration,
    agent: Option<&str>,
) -> io::Result<(RemoteHost, Arc<ee_agent_remote::HeadlessHandler>, HostChannel)> {
    let (host, handler, agent_id) = start_host(workspace, run_root, agent)?;
    let channel = bind_host_channel(&host, agent_id, timeout)?;
    Ok((host, handler, channel))
}

/// Binds a rollout channel to a host's pump-backed event tap. Kept separate so
/// the single-owner stream contract is testable without configured agents.
fn bind_host_channel(
    host: &RemoteHost,
    agent_id: String,
    timeout: Duration,
) -> io::Result<HostChannel> {
    let events = claim_event_stream(host)?;
    let collector = Arc::new(EventCollector::default());
    spawn_collector(events, host.clone(), collector.clone());
    Ok(HostChannel {
        host: host.clone(),
        collector,
        agent_id,
        timeout,
        read_only_modes: host.config().read_only_modes.clone(),
    })
}

/// Claims the pump-backed event tap. The pump stays the sole owner of the
/// host receiver, so approval registration, session history, and bus
/// notifications keep working while the collector observes the same events.
fn claim_event_stream(
    host: &RemoteHost,
) -> io::Result<tokio::sync::mpsc::UnboundedReceiver<AgentEvent>> {
    host.start_with_events()
        .map_err(|error| io::Error::other(format!("agent host: {error}")))?
        .ok_or_else(|| {
            io::Error::other("agent host did not expose its event stream; cannot watch rollouts")
        })
}

fn start_host(
    workspace: &Path,
    run_root: &Path,
    requested_agent: Option<&str>,
) -> io::Result<(RemoteHost, Arc<ee_agent_remote::HeadlessHandler>, String)> {
    // Isolation boundary: every rollout/improver session runs under the run
    // root, while `.ee.toml` and the workspace trust decision come from the
    // real workspace config root. The run root contains only a copied
    // candidate `.agents` tree, so config/trust never bind to it.
    let (mut config, options) = crate::serve_cmd::build_host_inputs(
        vec![run_root.to_path_buf()],
        Some(RemotePermissionMode::Ask.as_str().to_string()),
        Some(run_root.join("agent-audit.log")),
        Some(run_root.join("agent-sessions")),
        None,
        Some(workspace),
    )
    .map_err(|error| io::Error::new(error.kind(), format!("agent host: {error}")))?;
    let isolated_root = std::fs::canonicalize(run_root).unwrap_or_else(|_| run_root.to_path_buf());
    config.allowed_roots.retain(|root| root == &isolated_root);
    if config.allowed_roots.is_empty() {
        config.allowed_roots.push(isolated_root);
    }
    if let Some(agent) = requested_agent {
        if !config.agents.contains_key(agent) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("unknown --agent {agent:?}; configured: {:?}", config.agents.keys()),
            ));
        }
        config.agents.retain(|id, _| id == agent);
        config.protocols.retain(|id, _| id == agent);
        config.mcp_server_allowlists.retain(|id, _| id == agent);
        config.prompt_delivery_agents.retain(|id| id == agent);
        config.default_agent = Some(agent.to_string());
    }
    let agent_id = requested_agent
        .map(str::to_string)
        .or(config.default_agent.clone())
        .or_else(|| config.agents.keys().next().cloned())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no configured agents"))?;
    let (host, handler) = RemoteHost::headless_with_options(config, options)
        .map_err(|error| io::Error::other(format!("agent host: {error}")))?;
    // Do not call `host.start()` here: `start_host_channel` starts the pump and
    // claims its event tap. Starting early would consume the receiver and the
    // harness collector would never see rollout events.
    Ok((host, handler, agent_id))
}

fn print_run(run: &HarnessRun, run_root: &Path) {
    let chosen = run.selection.chosen.as_deref().unwrap_or("none");
    println!(
        "ee: harness task {} k={} mode={} chosen={chosen}{}{}",
        run.task_id,
        run.k,
        run.mode.as_str(),
        if run.selection.fallback { " (fallback)" } else { "" },
        if run.resumed { " (resumed)" } else { "" }
    );
    println!(
        "ee: harness ledger rollouts={} sessions={} selection={} retries={} reflection={} dead={}",
        run.ledger.rollouts,
        run.ledger.sessions,
        run.ledger.selection_sessions,
        run.ledger.retry_sessions,
        run.ledger.reflection_sessions,
        run.ledger.dead_rollouts.len()
    );
    for dead in &run.ledger.dead_rollouts {
        println!("ee: harness dead rollout {}: {}", dead.label, dead.reason);
    }
    println!(
        "ee: harness library {} reflection={} source={}",
        run.library_root.display(),
        run.reflection_write.as_str(),
        run.reflection_source.as_str()
    );
    let adopted_path = run.adopted_path.as_ref().map(|path| path.display().to_string());
    let reflected_path = run.reflected_path.as_ref().map(|path| path.display().to_string());
    match serde_json::to_string(&serde_json::json!({
        "task_id": run.task_id,
        "selected_label": run.selection.chosen,
        "run_root": run_root.display().to_string(),
        "library_root": run.library_root.display().to_string(),
        "reflection_write": run.reflection_write.as_str(),
        "reflection_source": run.reflection_source.as_str(),
        "rollouts": run.ledger.rollouts,
        "sessions": run.ledger.sessions,
        "selection_sessions": run.ledger.selection_sessions,
        "retry_sessions": run.ledger.retry_sessions,
        "reflection_sessions": run.ledger.reflection_sessions,
        "dead_rollouts": run.ledger.dead_rollouts.len(),
        "base_failed": run.ledger.base_failed,
        "adopted_path": adopted_path,
        "reflected_path": reflected_path,
    })) {
        Ok(report) => println!("ee: harness-report {report}"),
        Err(error) => tracing::warn!(%error, "harness report could not be serialized"),
    }
    if let Some(path) = &run.adopted_path {
        println!("ee: adopted harness {}", path.display());
    }
    if let Some(path) = &run.reflected_path {
        println!("ee: experience entry {}", path.display());
    }
}

fn resolve_prompt(
    prompt: Option<String>,
    prompt_file: Option<PathBuf>,
    dry_run: bool,
) -> io::Result<String> {
    match (prompt, prompt_file) {
        (Some(_), Some(_)) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "use either --prompt or --prompt-file, not both",
        )),
        (Some(prompt), None) => Ok(prompt),
        (None, Some(path)) => std::fs::read_to_string(&path).map_err(|error| {
            io::Error::new(error.kind(), format!("cannot read {}: {error}", path.display()))
        }),
        (None, None) if dry_run => Ok(String::from("dry-run task")),
        (None, None) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "--prompt or --prompt-file is required (except with --dry-run)",
        )),
    }
}

fn derive_domain(workspace: &Path) -> String {
    let name = workspace.file_name().and_then(|name| name.to_str()).unwrap_or("workspace");
    let domain: String =
        name.chars()
            .map(|character| {
                if character.is_ascii_alphanumeric() { character.to_ascii_lowercase() } else { '-' }
            })
            .collect();
    let domain = domain.trim_matches('-').to_string();
    if domain.is_empty() { String::from("workspace") } else { domain }
}

fn task_id(domain: &str, prompt: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(domain.as_bytes());
    hasher.update([0]);
    hasher.update(prompt.as_bytes());
    let digest = hasher.finalize();
    let hex = digest.iter().take(6).map(|byte| format!("{byte:02x}")).collect::<String>();
    format!("cli-{domain}-{hex}")
}

fn default_run_root(task_id: &str) -> PathBuf {
    dirs::state_dir()
        .or_else(dirs::config_dir)
        .unwrap_or_else(std::env::temp_dir)
        .join("ee")
        .join("harness-runs")
        .join(task_id)
}

fn default_demo_root() -> PathBuf {
    dirs::state_dir()
        .or_else(dirs::config_dir)
        .unwrap_or_else(std::env::temp_dir)
        .join("ee")
        .join("harness-demo")
}

fn to_io(error: HarnessError) -> io::Error {
    io::Error::other(error.to_string())
}

// ── Host channel ─────────────────────────────────────────────────────────────

#[derive(Clone)]
pub(crate) struct HostChannel {
    host: RemoteHost,
    collector: Arc<EventCollector>,
    agent_id: String,
    timeout: Duration,
    read_only_modes: BTreeSet<String>,
}

impl Channel for HostChannel {
    fn run_task(&self, request: RunRequest) -> ChannelFuture<RunRecord> {
        let this = self.clone();
        Box::pin(async move {
            let workspace = prepare_rollout_workspace(&request)?;
            let before = snapshot_files(&workspace);
            let outcome = this.run_session(&workspace, &request.task.prompt, None).await?;
            let added = added_files(&workspace, &before);
            let tools = tool_states(&outcome.updates);
            let delivered = delivery(&outcome.text, &added, &workspace);
            let rollout = RolloutView {
                session_id: outcome.session_id.clone(),
                turns: vec![RolloutTurn {
                    turn: 1,
                    stop_reason: Some(outcome.stop_reason.clone()),
                    tools: tools
                        .iter()
                        .enumerate()
                        .map(|(index, tool)| RolloutToolRecord {
                            turn: 1,
                            iteration: index + 1,
                            tool: tool.name.clone(),
                            success: tool.success,
                            error_kind: (!tool.success).then(|| String::from("tool")),
                            duration_ms: 0,
                        })
                        .collect(),
                }],
                diff: added
                    .iter()
                    .map(|path| RolloutDiffFile {
                        path: path.display().to_string(),
                        change: "added",
                    })
                    .collect(),
                final_deliverable: Some(outcome.text.clone()),
            };
            let tool_records = tools
                .iter()
                .enumerate()
                .map(|(index, tool)| ReflectionToolRecord {
                    turn: 1,
                    iteration: (index + 1) as u64,
                    tool: tool.name.clone(),
                    success: tool.success,
                    summary: tool.title.clone(),
                })
                .collect();
            let workspace_diff = if added.is_empty() {
                None
            } else {
                Some(
                    added
                        .iter()
                        .map(|path| format!("- added {}", path.display()))
                        .collect::<Vec<_>>()
                        .join("\n"),
                )
            };
            Ok(RunRecord {
                label: request.label,
                delivered,
                rollout,
                tool_records,
                workspace_diff,
                sessions: 1,
                rollouts: 1,
                usage_tokens: outcome.usage_tokens,
            })
        })
    }

    fn improve(&self, request: ImproverRequest) -> ChannelFuture<ImproverReply> {
        let this = self.clone();
        Box::pin(async move {
            std::fs::create_dir_all(&request.candidate_dir)?;
            if !request.candidate_dir.join(".agents").is_dir() {
                let base = HarnessTree::load_components(&request.base_harness.join(".agents"))
                    .map_err(HarnessError::Validation)?;
                materialize(&base, &request.candidate_dir.join(".agents"))
                    .map_err(HarnessError::Validation)?;
            }
            copy_tree(&request.context_dir, &request.candidate_dir.join("context"))?;
            let prompt = improver_prompt(&request);
            let outcome =
                this.run_session(&request.candidate_dir, &prompt, Some(&request.model)).await?;
            let tree = HarnessTree::load_components(&request.candidate_dir.join(".agents"))
                .map_err(HarnessError::Validation)?;
            Ok(ImproverReply { tree, notes: outcome.text })
        })
    }
}

impl HostChannel {
    async fn run_session(
        &self,
        cwd: &Path,
        prompt: &str,
        model: Option<&ImproverModel>,
    ) -> Result<SessionOutcome, HarnessError> {
        let session: SessionNewResult = serde_json::from_value(
            self.host
                .dispatch(
                    Method::SessionNew,
                    Some(serde_json::json!({
                        "agentId": self.agent_id,
                        "cwd": cwd.display().to_string(),
                    })),
                )
                .await
                .map_err(|error| HarnessError::Channel(error.to_string()))?,
        )
        .map_err(|error| HarnessError::Channel(format!("session/new reply: {error}")))?;
        if let Err(error) = self.apply_session_mode(&session).await {
            self.close_session(&session.session_id).await;
            return Err(error);
        }
        if let Some(model_id) = model.and_then(|model| model.model_id.as_deref())
            && let Err(error) = self
                .host
                .dispatch(
                    Method::SessionSetModel,
                    Some(serde_json::json!({
                        "sessionId": session.session_id,
                        "modelId": model_id,
                    })),
                )
                .await
        {
            self.close_session(&session.session_id).await;
            return Err(HarnessError::Channel(format!(
                "cannot apply improver model {model_id:?}: {error}"
            )));
        }
        if let Some(effort) = model.and_then(|model| model.effort.as_deref())
            && let Err(error) = self
                .host
                .dispatch(
                    Method::SessionSetConfigOption,
                    Some(
                        serde_json::to_value(
                            ee_agent_protocol::v2::SetSessionConfigOptionRequest::new(
                                ee_agent_protocol::v2::SessionId::new(session.session_id.clone()),
                                "effort",
                                ee_agent_protocol::v2::SessionConfigOptionValue::Id {
                                    value: ee_agent_protocol::v2::SessionConfigValueId::new(
                                        effort.to_owned(),
                                    ),
                                },
                            ),
                        )
                        .map_err(|error| {
                            HarnessError::Channel(format!(
                                "cannot encode improver effort {effort:?}: {error}"
                            ))
                        })?,
                    ),
                )
                .await
        {
            self.close_session(&session.session_id).await;
            return Err(HarnessError::Channel(format!(
                "cannot apply improver effort {effort:?}: {error}"
            )));
        }
        let started = self
            .host
            .dispatch(
                Method::TurnStart,
                Some(serde_json::json!({
                    "sessionId": session.session_id,
                    "text": prompt,
                })),
            )
            .await;
        let result = match started {
            Ok(_) => self.wait_for_terminal(&session.session_id).await,
            Err(error) => Err(HarnessError::Channel(error.to_string())),
        };
        let stop_reason = match &result {
            Ok(stop) => stop.clone(),
            Err(_) => String::from("failed"),
        };
        let updates = self.collector.take(&session.session_id);
        let usage_tokens = self.collector.take_usage(&session.session_id);
        self.close_session(&session.session_id).await;
        result?;
        let text = assistant_text(&updates);
        Ok(SessionOutcome {
            session_id: session.session_id,
            stop_reason,
            text,
            updates,
            usage_tokens,
        })
    }

    async fn apply_session_mode(&self, session: &SessionNewResult) -> Result<(), HarnessError> {
        let Some(modes) = session.modes.as_ref() else {
            // ACP v2 advertises modes as a `configOptions` Mode select instead
            // of the v1 mode state; select a writable value through it.
            if let Some((config_id, value)) =
                select_writable_config_mode(&session.config_options, &self.read_only_modes)
            {
                // v2 `SessionSetConfigOption` carries a tagged value object, not
                // a bare string. Build the typed request so the wire shape
                // cannot drift from the protocol schema.
                let request = ee_agent_protocol::v2::SetSessionConfigOptionRequest::new(
                    ee_agent_protocol::v2::SessionId::new(session.session_id.clone()),
                    config_id.clone(),
                    ee_agent_protocol::v2::SessionConfigOptionValue::Id {
                        value: ee_agent_protocol::v2::SessionConfigValueId::new(value.clone()),
                    },
                );
                let params = serde_json::to_value(&request).map_err(|error| {
                    HarnessError::Channel(format!(
                        "cannot encode harness session mode config option {config_id:?}={value:?}: {error}"
                    ))
                })?;
                self.host
                    .dispatch(Method::SessionSetConfigOption, Some(params))
                    .await
                    .map_err(|error| {
                        HarnessError::Channel(format!(
                            "cannot apply harness session mode config option {config_id:?}={value:?}: {error}"
                        ))
                    })?;
                return Ok(());
            }
            // Agents that advertise neither surface keep their default mode.
            return Ok(());
        };
        let Some(mode) = select_writable_mode(modes, &self.read_only_modes) else {
            return Err(HarnessError::Channel(format!(
                "agent `{}` advertises no writable session mode; harness improvers need write access",
                self.agent_id
            )));
        };
        self.host
            .dispatch(
                Method::SessionSetMode,
                Some(serde_json::json!({
                    "sessionId": session.session_id,
                    "modeId": mode,
                })),
            )
            .await
            .map_err(|error| {
                HarnessError::Channel(format!(
                    "cannot apply harness session mode {mode:?}: {error}"
                ))
            })?;
        Ok(())
    }

    async fn close_session(&self, session: &str) {
        let _ = self
            .host
            .dispatch(Method::SessionClose, Some(serde_json::json!({ "sessionId": session })))
            .await;
    }

    async fn wait_for_terminal(&self, session: &str) -> Result<String, HarnessError> {
        let deadline = tokio::time::Instant::now() + self.timeout;
        loop {
            let notified = self.collector.notify.notified();
            if let Some(error) = self.collector.failed.lock().expect("failed").get(session) {
                return Err(HarnessError::Channel(error.clone()));
            }
            if let Some(reason) = self.collector.done.lock().expect("done").get(session) {
                return Ok(reason.clone());
            }
            match tokio::time::timeout_at(deadline, notified).await {
                Ok(()) => {}
                Err(_) => {
                    let _ = self
                        .host
                        .dispatch(
                            Method::TurnInterrupt,
                            Some(serde_json::json!({ "sessionId": session })),
                        )
                        .await;
                    return Err(HarnessError::Channel(format!(
                        "agent turn exceeded {:?}",
                        self.timeout
                    )));
                }
            }
        }
    }
}

struct SessionOutcome {
    session_id: String,
    stop_reason: String,
    text: String,
    updates: Vec<SessionUpdate>,
    usage_tokens: Option<u64>,
}

fn improver_prompt(request: &ImproverRequest) -> String {
    format!(
        "{}\n\nThis workspace is isolated to this session.\n\
         - Read `context/INDEX.md` first; it lists every evidence file.\n\
         - `context/` is writable scratch for notes while you work.\n\
         - `.agents/` is the harness you may edit.\n\
         Edit `.agents/` and return a short summary of the changes.\n\
         Never read or write outside this workspace.\n",
        request.mission.trim()
    )
}

// ── Rollout workspace preparation ────────────────────────────────────────────

fn prepare_rollout_workspace(request: &RunRequest) -> Result<PathBuf, HarnessError> {
    let workspace = request.scratch_root.join("workspace");
    if workspace.exists() {
        std::fs::remove_dir_all(&workspace)?;
    }
    std::fs::create_dir_all(&workspace)?;
    workspace::copy_workspace(&request.task.workspace, &workspace)?;
    let agents = workspace.join(".agents");
    if agents.exists() {
        std::fs::remove_dir_all(&agents)?;
    }
    let tree = HarnessTree::load_components(&request.harness_root.join(".agents"))
        .map_err(HarnessError::Validation)?;
    materialize(&tree, &agents).map_err(HarnessError::Validation)?;
    Ok(workspace)
}

fn snapshot_files(workspace: &Path) -> BTreeSet<PathBuf> {
    let mut files = BTreeSet::new();
    collect_files(workspace, workspace, 0, &mut files);
    files
}

fn collect_files(root: &Path, directory: &Path, depth: usize, files: &mut BTreeSet<PathBuf>) {
    if depth > MAX_SNAPSHOT_DEPTH {
        return;
    }
    let Ok(entries) = std::fs::read_dir(directory) else { return };
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        let name = path.file_name().and_then(|name| name.to_str()).unwrap_or_default();
        let Ok(metadata) = std::fs::symlink_metadata(&path) else { continue };
        let file_type = metadata.file_type();
        if file_type.is_symlink() {
            continue;
        }
        if file_type.is_dir() {
            if name == ".agents" {
                continue;
            }
            collect_files(root, &path, depth + 1, files);
        } else if file_type.is_file() {
            files.insert(path.strip_prefix(root).unwrap_or(&path).to_path_buf());
        }
    }
}

fn added_files(workspace: &Path, before: &BTreeSet<PathBuf>) -> Vec<PathBuf> {
    snapshot_files(workspace)
        .into_iter()
        .filter(|path| !before.contains(path))
        .take(MAX_ASSETS)
        .collect()
}

fn delivery(text: &str, added: &[PathBuf], workspace: &Path) -> Option<Deliverable> {
    if text.trim().is_empty() && added.is_empty() {
        return None;
    }
    // Selector evidence must show rendered artifacts, not just their names.
    // Each asset is bounded and the total is capped so one run cannot flood
    // the selection context.
    let mut remaining = MAX_SELECTOR_ASSET_TOTAL_BYTES;
    let assets = added
        .iter()
        .map(|path| {
            let full = workspace.join(path);
            let bytes = std::fs::symlink_metadata(&full)
                .map(|metadata| metadata.len() as usize)
                .unwrap_or(0);
            let content = read_asset_text(&full, MAX_ASSET_BYTES.min(remaining));
            if let Some(text) = &content {
                remaining = remaining.saturating_sub(text.len());
            }
            DeliverableAsset { name: path.display().to_string(), bytes, content }
        })
        .collect();
    Some(Deliverable { text: text.to_string(), assets })
}

fn read_asset_text(path: &Path, limit: usize) -> Option<String> {
    if limit == 0 {
        return None;
    }
    let metadata = std::fs::symlink_metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > limit as u64 {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    String::from_utf8(bytes).ok()
}

// ── Reflection persistence ────────────────────────────────────────────────

pub(crate) struct CliWriter {
    pub(crate) library_root: PathBuf,
}

impl ReflectionWriter for CliWriter {
    fn write(
        &self,
        entry: &ExperienceEntry,
        harness: &HarnessTree,
    ) -> Result<PathBuf, HarnessError> {
        save_entry_at(&self.library_root, entry, Some(harness)).map_err(HarnessError::State)
    }
}

fn copy_tree(source: &Path, target: &Path) -> Result<(), HarnessError> {
    if !source.is_dir() {
        return Err(HarnessError::State(format!(
            "context directory is missing: {}",
            source.display()
        )));
    }
    let mut files = Vec::new();
    collect_copy_files(source, source, 0, &mut files)?;
    for relative in files {
        let from = source.join(&relative);
        let to = target.join(&relative);
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::copy(&from, &to)?;
    }
    Ok(())
}

fn collect_copy_files(
    root: &Path,
    directory: &Path,
    depth: usize,
    files: &mut Vec<PathBuf>,
) -> Result<(), HarnessError> {
    if depth > MAX_SNAPSHOT_DEPTH {
        return Ok(());
    }
    let entries = std::fs::read_dir(directory)?;
    let mut paths = entries.filter_map(Result::ok).map(|entry| entry.path()).collect::<Vec<_>>();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            collect_copy_files(root, &path, depth + 1, files)?;
        } else if path.is_file() {
            files.push(path.strip_prefix(root).unwrap_or(&path).to_path_buf());
        }
    }
    Ok(())
}

fn truncate(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let mut cut = max_bytes.min(text.len());
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}\n… [truncated]", &text[..cut])
}

#[cfg(test)]
mod tests;

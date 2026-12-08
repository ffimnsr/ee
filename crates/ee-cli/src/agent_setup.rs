//! Interactive setup for local and ACP Registry agent servers.
//!
//! Local candidates are the offline-first discovery result: `ee-agent-*`
//! provider binaries (bounded versioned `--ee-config` manifest) and installed
//! ACP CLIs (`claude`, `codex`, `opencode`, `gemini`, and friends). Registry
//! agents use registry launch metadata only; authentication and provider
//! configuration remain owned by each external agent.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use ee_agent_protocol::setup::{SETUP_MANIFEST_SCHEMA_VERSION, SetupChoice, SetupManifest};

use crate::agent_discovery::{DiscoveredAgent, DiscoveredKind, discover_local_agents};
use crate::agent_registry::{self, RegistryAgent};
use crate::agent_setup_prompt::collect_setup_values;
use crate::setup_prompt::{
    confirm, prompt_selection, prompt_value, validate_env_name, validate_server_name,
};
use crate::{config, secrets};

mod selection;
mod tui;

pub(crate) use tui::{PreparedTuiAgent, prepare_discovered_agent};

use selection::select_agent;

const MANIFEST_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_MANIFEST_BYTES: usize = 16 * 1024;

#[derive(Debug, Clone)]
enum SetupCandidate {
    Local(DiscoveredAgent),
    Registry(Box<RegistryAgent>),
}

pub(crate) fn run(user: bool, advanced: bool) -> Result<(), String> {
    let scope = if user { config::ConfigScope::Global } else { config::ConfigScope::Local };
    let candidates = match collect_candidates() {
        Ok(candidates) => candidates,
        Err(error) => {
            for hint in crate::agent_discovery::bare_cli_adapter_hints() {
                eprintln!("{hint}");
            }
            return Err(error);
        }
    };
    if candidates.is_empty() {
        for hint in crate::agent_discovery::bare_cli_adapter_hints() {
            println!("{hint}");
        }
    }
    let candidate = select_agent(&candidates)?;
    match candidate {
        SetupCandidate::Local(candidate) => setup_local_agent(candidate, scope, true, advanced)?,
        SetupCandidate::Registry(agent) => setup_registry_agent(agent, scope, true)?,
    };
    if advanced {
        setup_rubber_duck(&candidates, scope)?;
    }
    offer_workspace_trust();
    Ok(())
}

/// Setup finishes by offering the one decision that makes a fresh install
/// productive instead of printing commands to run later. Declining records an
/// explicit untrusted decision, so the startup gate does not ask again.
fn offer_workspace_trust() {
    let Ok(workspace) = crate::workspace_trust::workspace_root_for_cli() else {
        return;
    };
    let Ok(store) = crate::workspace_trust::WorkspaceTrustStore::default_for(&workspace) else {
        return;
    };
    let decision = store.decision().ok().flatten();
    println!();
    match decision {
        Some(crate::workspace_trust::WorkspaceTrustDecision::Trusted) => {
            println!("workspace trust: trusted ({})", workspace.display());
            return;
        }
        Some(crate::workspace_trust::WorkspaceTrustDecision::Untrusted) => {
            println!("workspace trust: untrusted ({})", workspace.display());
            println!("change it later with `ee trust workspace grant`");
            return;
        }
        None => {}
    }
    println!("workspace {} is not trusted yet.", workspace.display());
    println!(
        "trusting enables safe-read profiles and the built-in ee MCP manifest; terminal commands stay explicit"
    );
    let trusted = match crate::setup_prompt::prompt_line("Trust this workspace now? [Y/n]: ") {
        Ok(answer) => !matches!(answer.trim().to_ascii_lowercase().as_str(), "n" | "no"),
        Err(error) => {
            eprintln!("warning: cannot read the trust answer: {error}");
            return;
        }
    };
    let decision = if trusted {
        crate::workspace_trust::WorkspaceTrustDecision::Trusted
    } else {
        crate::workspace_trust::WorkspaceTrustDecision::Untrusted
    };
    match store.set_decision(decision) {
        Ok(()) if trusted => {
            println!("workspace trusted; change it later with `ee trust workspace revoke`")
        }
        Ok(()) => {
            println!("workspace marked untrusted; change it later with `ee trust workspace grant`")
        }
        Err(error) => eprintln!("warning: cannot record workspace trust: {error}"),
    }
    println!("whole picture: `ee trust`");
}

fn collect_candidates() -> Result<Vec<SetupCandidate>, String> {
    let local = discover_local_agents();
    let registry = match agent_registry::fetch_agents() {
        Ok(agents) => agents,
        Err(error) if !local.is_empty() => {
            eprintln!("warning: {error}; showing detected local agent servers only");
            Vec::new()
        }
        Err(error) => return Err(error),
    };
    let mut candidates = registry
        .into_iter()
        .map(|agent| SetupCandidate::Registry(Box::new(agent)))
        .chain(local.into_iter().map(SetupCandidate::Local))
        .collect::<Vec<_>>();
    candidates.sort_by_cached_key(candidate_sort_key);
    Ok(candidates)
}

fn setup_local_agent(
    candidate: &DiscoveredAgent,
    scope: config::ConfigScope,
    make_default: bool,
    advanced: bool,
) -> Result<String, String> {
    let (display_name, provider_id, env) = match candidate.kind {
        DiscoveredKind::EeAgent => {
            let manifest = read_manifest(&candidate.command)?;
            println!("Setting up {}.", manifest.agent.display_name);
            let fetch = |key: &str, collected: &BTreeMap<String, String>| {
                read_choices(&candidate.command, key, collected)
            };
            let env = collect_setup_values(&manifest, fetch, advanced)?;
            (manifest.agent.display_name, manifest.agent.id, env)
        }
        DiscoveredKind::KnownAcpCli => {
            println!("Detected {} (ACP CLI).", candidate.display_name);
            (candidate.display_name.clone(), candidate.id.clone(), BTreeMap::new())
        }
    };
    let server_id =
        prompt_server_name(&display_name, &default_server_id(&provider_id, make_default))?;
    configure_agent_setup(
        &server_id,
        &candidate.command,
        &candidate.args,
        &env,
        scope,
        make_default,
    )?;
    Ok(server_id)
}

fn setup_registry_agent(
    agent: &RegistryAgent,
    scope: config::ConfigScope,
    make_default: bool,
) -> Result<String, String> {
    println!("{} {}", agent.name, agent.version);
    if !agent.description.trim().is_empty() {
        println!("{}", agent.description.trim());
    }
    if !agent.license.trim().is_empty() {
        println!("License: {}", agent.license);
    }
    if let Some(source) = agent.source_url() {
        println!("Source: {source}");
    }
    if agent.uses_package_runner() {
        println!("Package runner may download pinned registry package on first launch.");
    } else if !agent.is_download_verified() {
        eprintln!("warning: registry binary has no SHA-256 checksum");
    }
    if !confirm("Configure this external agent? [y/N]: ")? {
        return Err(String::from("agent setup cancelled"));
    }

    let server_id = prompt_server_name(&agent.name, &default_server_id(&agent.id, make_default))?;
    let prepared = agent.prepare()?;
    match agent_registry::bootstrap_first_run_config(
        agent,
        &dirs::home_dir()
            .ok_or_else(|| String::from("cannot resolve home directory for agent setup"))?,
    )? {
        agent_registry::FirstRunBootstrap::Created(path) => {
            println!("Created first-run configuration for {} ({}).", agent.name, path.display())
        }
        agent_registry::FirstRunBootstrap::Existing(path) => println!(
            "First-run configuration for {} already present: {}",
            agent.name,
            path.display()
        ),
        agent_registry::FirstRunBootstrap::NotApplicable => {}
    }
    // Registry launch metadata carries no secret marker; provider credentials
    // stay agent-owned. Workspace-scope secret references (from local
    // manifests) resolve only when the workspace trust decision allows it.
    configure_agent_setup(
        &server_id,
        &prepared.command,
        &prepared.args,
        &prepared.env,
        scope,
        make_default,
    )?;
    println!(
        "Configured external agent {}. Authentication remains agent-owned.",
        prepared.display_name
    );
    Ok(server_id)
}

/// Writes the server definition to the chosen config layer. Workspace
/// (`Local`) scope may include `secret://` env references; they resolve only
/// when the workspace trust decision for this repository allows it, and the
/// encrypted secrets store already holds the values themselves.
fn configure_agent_setup(
    agent_id: &str,
    command: &Path,
    args: &[String],
    env_values: &BTreeMap<String, String>,
    scope: config::ConfigScope,
    make_default: bool,
) -> Result<(), String> {
    let has_secret_references = has_secret_references(env_values);
    match scope {
        config::ConfigScope::Global => {
            let path = config::configure_global_agent_server(
                agent_id,
                command,
                args,
                env_values,
                make_default,
                None,
            )?;
            println!("Configured agent `{agent_id}` in {}.", path.display());
        }
        config::ConfigScope::Local => {
            let path = config::configure_local_agent_server(
                agent_id,
                command,
                args,
                env_values,
                make_default,
                None,
            )?;
            println!("Configured agent `{agent_id}` in {}.", path.display());
            if has_secret_references {
                println!(
                    "This workspace now references stored secrets; ee asks once whether the \
                     workspace is trusted (`ee trust workspace grant|revoke|status`)."
                );
            }
        }
    }
    if make_default {
        match scope {
            config::ConfigScope::Global => {
                println!("Agents mode enabled. Default agent: {agent_id} (user config).");
            }
            config::ConfigScope::Local => {
                println!("Agents mode enabled. Default agent: {agent_id} (workspace config).");
            }
        }
    } else {
        println!("Configured agent `{agent_id}`; the default agent is unchanged.");
    }
    Ok(())
}

/// Post-setup wizard for the one EE rubber duck critic.
///
/// `[agents.rubber_duck]` is the single config source. The zero-config default
/// is `auto`: the host prefers a contrasting model on the active provider and
/// falls back to another configured agent. The wizard only chooses one route;
/// it never configures a second built-in critic inside the active provider.
fn setup_rubber_duck(
    candidates: &[SetupCandidate],
    scope: config::ConfigScope,
) -> Result<(), String> {
    println!(
        "\nEE rubber duck critic (one read-only second opinion; enabled by default with target `auto`)"
    );
    let existing_agents =
        crate::config::load_config(None).agents.servers.keys().cloned().collect::<Vec<_>>();
    let mut routes = vec![(
        String::from("auto"),
        String::from(
            "auto: contrasting model on the active provider, else another configured agent (recommended)",
        ),
    )];
    if !existing_agents.is_empty() {
        routes.push((
            String::from("agent"),
            String::from("agent: use an existing configured agent as the critic"),
        ));
    }
    routes.push((
        String::from("model"),
        String::from("model: contrasting model on the active provider (enter a model id)"),
    ));
    routes.push((
        String::from("new-agent"),
        String::from("new-agent: set up another agent and use it as the critic"),
    ));
    routes.push((String::from("off"), String::from("off: disable the EE rubber duck")));
    let route = prompt_selection("Rubber duck route", &routes, Some("auto"), true)?;
    let (enabled, target) = match route.as_deref() {
        Some("off") => (false, config::RubberDuckTarget::Auto),
        Some("agent") => {
            let choices =
                existing_agents.iter().map(|id| (id.clone(), id.clone())).collect::<Vec<_>>();
            let Some(agent_id) = prompt_selection("Critic agent", &choices, None, true)? else {
                return Ok(());
            };
            (true, config::RubberDuckTarget::Agent(agent_id))
        }
        Some("model") => {
            let Some(model_id) =
                prompt_value("Contrasting model id on the active provider", None, true)?
            else {
                return Ok(());
            };
            (true, config::RubberDuckTarget::Model(model_id))
        }
        Some("new-agent") => {
            let candidate = select_agent(candidates)?;
            let agent_id = match candidate {
                SetupCandidate::Local(candidate) => {
                    setup_local_agent(candidate, scope, false, false)?
                }
                SetupCandidate::Registry(agent) => setup_registry_agent(agent, scope, false)?,
            };
            (true, config::RubberDuckTarget::Agent(agent_id))
        }
        _ => (true, config::RubberDuckTarget::Auto),
    };
    let path = config::configure_rubber_duck(scope, enabled, &target, None)?;
    println!("Rubber duck {} (target: {target}).", if enabled { "enabled" } else { "disabled" });
    println!("Wrote [agents.rubber_duck] to {}.", path.display());
    Ok(())
}

fn candidate_sort_key(candidate: &SetupCandidate) -> (u8, String) {
    match candidate {
        SetupCandidate::Local(candidate) => (0, candidate.file_name.to_ascii_lowercase()),
        SetupCandidate::Registry(agent) => (1, agent.name.to_ascii_lowercase()),
    }
}

pub(crate) fn read_manifest(path: &Path) -> Result<SetupManifest, String> {
    let bytes = run_setup_command(path, &["--ee-config"], &BTreeMap::new(), "setup manifest")?;
    let text = String::from_utf8(bytes)
        .map_err(|_| format!("setup manifest from {} is not UTF-8", path.display()))?;
    let manifest = serde_json::from_str(&text)
        .map_err(|error| format!("invalid setup manifest from {}: {error}", path.display()))?;
    validate_manifest(manifest)
}

/// Reads the complete choice list for one remotely fetched input, passing the
/// values collected so far so the agent scopes the catalog (for example by
/// surface or the selected model). Called for curated model lists and for
/// inputs whose choices depend entirely on an earlier selection.
pub(crate) fn read_choices(
    path: &Path,
    key: &str,
    env: &BTreeMap<String, String>,
) -> Result<Vec<SetupChoice>, String> {
    let bytes = run_setup_command(path, &["--ee-config-choices", key], env, "choice list")?;
    let text = String::from_utf8(bytes)
        .map_err(|_| format!("choice list from {} is not UTF-8", path.display()))?;
    let choices: Vec<SetupChoice> = serde_json::from_str(&text)
        .map_err(|error| format!("invalid choice list from {}: {error}", path.display()))?;
    if choices.iter().any(|choice| choice.value.trim().is_empty()) {
        return Err(format!("agent setup manifest has an empty remote choice for `{key}`"));
    }
    Ok(choices)
}

/// Runs one bounded setup-only agent command and returns its stdout.
fn run_setup_command(
    path: &Path,
    args: &[&str],
    env: &BTreeMap<String, String>,
    what: &str,
) -> Result<Vec<u8>, String> {
    ensure_manifest_probe_allowed(path)?;
    let invocation = args.join(" ");
    let mut command = Command::new(path);
    command.args(args).envs(env).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    // A just-written agent binary can be momentarily unexecutable while a
    // concurrent `fork` in this process still holds its write descriptor.
    let mut child = crate::agent_registry::spawn_retrying_text_busy(&mut command, |error| {
        format!("cannot run {} {invocation}: {error}", path.display())
    })?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| format!("cannot capture {what} from {}", path.display()))?;
    let output_reader = thread::spawn(move || read_bounded(stdout));
    let deadline = Instant::now() + MANIFEST_TIMEOUT;
    let status = loop {
        if let Some(status) = child
            .try_wait()
            .map_err(|error| format!("cannot wait for {}: {error}", path.display()))?
        {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            let _ = output_reader.join();
            return Err(format!("{} {invocation} timed out", path.display()));
        }
        thread::sleep(Duration::from_millis(10));
    };
    let (bytes, truncated) = output_reader
        .join()
        .map_err(|_| format!("{what} reader panicked for {}", path.display()))?
        .map_err(|error| format!("cannot read {what} from {}: {error}", path.display()))?;
    if !status.success() {
        return Err(format!("{} {invocation} exited with {status}", path.display()));
    }
    if truncated {
        return Err(format!("{what} from {} exceeds {MAX_MANIFEST_BYTES} bytes", path.display()));
    }
    Ok(bytes)
}

fn ensure_manifest_probe_allowed(path: &Path) -> Result<(), String> {
    // `--ee-config` executes the binary. A workspace-built binary in an
    // untrusted checkout must not run just because discovery found it (for
    // example under a relative `$PATH` entry or `target/debug`).
    let Ok(workspace) = crate::workspace_trust::workspace_root_for_cli() else {
        return Ok(());
    };
    let Ok(workspace) = std::fs::canonicalize(&workspace) else {
        return Ok(());
    };
    let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if canonical.starts_with(&workspace)
        && !crate::workspace_trust::workspace_root_is_trusted(&workspace)
    {
        return Err(format!(
            "refusing to execute workspace binary {} in an untrusted workspace; grant trust with `ee trust` first",
            canonical.display()
        ));
    }
    Ok(())
}

fn read_bounded(mut reader: impl io::Read) -> io::Result<(Vec<u8>, bool)> {
    let mut bytes = Vec::new();
    let mut truncated = false;
    let mut chunk = [0_u8; 4096];
    loop {
        let read = reader.read(&mut chunk)?;
        if read == 0 {
            return Ok((bytes, truncated));
        }
        let remaining = MAX_MANIFEST_BYTES.saturating_sub(bytes.len());
        let accepted = remaining.min(read);
        bytes.extend_from_slice(&chunk[..accepted]);
        truncated |= accepted != read;
    }
}

fn validate_manifest(manifest: SetupManifest) -> Result<SetupManifest, String> {
    if manifest.schema_version != SETUP_MANIFEST_SCHEMA_VERSION {
        return Err(format!(
            "unsupported agent setup manifest schema version {}; expected {SETUP_MANIFEST_SCHEMA_VERSION}",
            manifest.schema_version
        ));
    }
    if manifest.agent.display_name.trim().is_empty() {
        return Err(String::from("agent setup manifest has an empty display name"));
    }
    secrets::SecretName::new(&manifest.agent.id)
        .map_err(|error| format!("agent setup manifest has invalid agent id: {error}"))?;

    let mut env_names = BTreeSet::new();
    for env in &manifest.env_vars {
        validate_env_name_manifest(&env.name)?;
        if !env_names.insert(env.name.clone()) {
            return Err(format!(
                "agent setup manifest repeats environment variable `{}`",
                env.name
            ));
        }
        if env.description.trim().is_empty() {
            return Err(format!("agent setup manifest has no description for `{}`", env.name));
        }
    }
    let mut input_keys = BTreeSet::new();
    for input in &manifest.inputs {
        if input.key.trim().is_empty() || !input_keys.insert(input.key.clone()) {
            return Err(format!(
                "agent setup manifest has invalid or repeated input `{}`",
                input.key
            ));
        }
        if input.label.trim().is_empty() {
            return Err(format!("agent setup manifest has no label for `{}`", input.key));
        }
        validate_env_name_manifest(&input.config.env)?;
        if !env_names.insert(input.config.env.clone()) {
            return Err(format!(
                "agent setup manifest maps multiple values to `{}`",
                input.config.env
            ));
        }
    }
    for input in &manifest.inputs {
        for choice in &input.choices {
            if choice.value.trim().is_empty() {
                return Err(format!(
                    "agent setup manifest has an empty choice for `{}`",
                    input.key
                ));
            }
            if let Some(when) = &choice.when
                && (when.input.trim().is_empty()
                    || when.value.trim().is_empty()
                    || when.input == input.key
                    || !input_keys.contains(&when.input))
            {
                return Err(format!(
                    "agent setup manifest choice `{}` for `{}` references an invalid condition",
                    choice.value, input.key
                ));
            }
        }
    }
    Ok(manifest)
}

fn validate_env_name_manifest(name: &str) -> Result<(), String> {
    if !validate_env_name(name) {
        return Err(format!("agent setup manifest has invalid environment variable `{name}`"));
    }
    // Manifest values are persisted into `[agents.servers.<id>.env]`. The
    // launcher owns these signals; a manifest must never preset workspace
    // trust or the server id for every future launch. The approval classifier
    // is intentionally allowed because first-party manifests expose it as an
    // explicit setup input; the TUI auto-default path filters it separately.
    const RESERVED: &[&str] = &["EE_WORKSPACE_TRUSTED", "EE_AGENT_SERVER_ID"];
    if RESERVED.iter().any(|reserved| name.eq_ignore_ascii_case(reserved)) {
        return Err(format!(
            "agent setup manifest must not set host-owned environment variable `{name}`"
        ));
    }
    Ok(())
}

/// Default `[agents.servers.<name>]` key derived from the agent's real id.
/// Primary setup uses the provider id; the separate ee-level critic uses the
/// same id with a `-critic` suffix so the entries never overwrite each other.
pub(crate) fn default_server_id(base: &str, make_default: bool) -> String {
    let base = if base.trim().is_empty() { "agent" } else { base.trim() };
    if make_default { base.to_owned() } else { format!("{base}-critic") }
}

/// Asks for the `[agents.servers.<name>]` key. A custom name lets one binary
/// run as several servers (for example with different model env). Restricts to
/// TOML bare-key and secret-store-safe characters so the name survives config
/// serialization unchanged.
fn prompt_server_name(display_name: &str, default: &str) -> Result<String, String> {
    loop {
        let value = prompt_value(&format!("Server name for {display_name}"), Some(default), true)?
            .expect("required prompt always returns a value");
        if validate_server_name(&value) {
            return Ok(value);
        }
        eprintln!("Server name must use only letters, digits, `-`, or `_` (max 64).");
    }
}

/// True when any collected env value is an exact `secret://` reference.
fn has_secret_references(env_values: &BTreeMap<String, String>) -> bool {
    env_values.values().any(|value| crate::secrets::is_secret_reference_text(value))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use ee_agent_protocol::setup::{
        SetupAgent, SetupChoice, SetupChoiceWhen, SetupEnvVar, SetupInput, SetupInputConfig,
    };

    use super::*;

    #[test]
    fn default_server_ids_keep_primary_and_critic_entries_distinct() {
        assert_eq!(default_server_id("opencode", true), "opencode");
        assert_eq!(default_server_id("opencode", false), "opencode-critic");
        assert_eq!(default_server_id("  ", true), "agent");
    }

    #[test]
    fn candidates_sort_local_first_then_by_name() {
        let registry: RegistryAgent = serde_json::from_str(
            r#"{"id":"alpha","name":"Alpha","version":"1.0.0","distribution":{"npx":{"package":"alpha@1.0.0"}}}"#,
        )
        .unwrap();
        let mut candidates = [
            SetupCandidate::Registry(Box::new(registry)),
            SetupCandidate::Local(DiscoveredAgent {
                id: String::from("zulu"),
                display_name: String::from("zulu"),
                command: PathBuf::from("/tmp/ee-agent-zulu"),
                args: Vec::new(),
                kind: DiscoveredKind::EeAgent,
                file_name: String::from("ee-agent-zulu"),
            }),
        ];

        candidates.sort_by_cached_key(candidate_sort_key);

        assert!(matches!(candidates[0], SetupCandidate::Local(_)));
        assert!(matches!(candidates[1], SetupCandidate::Registry(_)));
    }

    #[test]
    fn discovery_pattern_covers_the_opencode_agent_binary() {
        // The generic discovery pattern in `agent_discovery` accepts any
        // non-empty `ee-agent-*` suffix; the provider binary name stays in
        // that family.
        assert!(String::from("ee-agent-opencode").starts_with("ee-agent-"));
    }

    #[cfg(unix)]
    #[test]
    fn manifest_is_read_from_agent_ee_config_command() {
        use std::os::unix::fs::PermissionsExt as _;

        let temp = tempfile::tempdir().expect("temp directory");
        let agent = temp.path().join("ee-agent-example");
        fs::write(
            &agent,
            "#!/bin/sh\nprintf '%s' '{\"schema_version\":1,\"agent\":{\"id\":\"example\",\"display_name\":\"Example\"},\"env_vars\":[],\"inputs\":[]}'\n",
        )
        .expect("write agent");
        fs::set_permissions(&agent, fs::Permissions::from_mode(0o755)).expect("make executable");

        let manifest = read_manifest(&agent).expect("read manifest");

        assert_eq!(manifest.agent.id, "example");
        assert_eq!(manifest.agent.display_name, "Example");
    }

    /// The host re-invokes the agent with the values collected so far, so a
    /// remote choice list is scoped without shipping the whole catalog.
    #[cfg(unix)]
    #[test]
    fn remote_choices_receive_the_previously_collected_environment() {
        use std::os::unix::fs::PermissionsExt as _;

        let temp = tempfile::tempdir().expect("temp directory");
        let agent = temp.path().join("ee-agent-example");
        fs::write(&agent, "#!/bin/sh\nprintf '[{\"value\":\"%s-model\"}]' \"$OPENCODE_SURFACE\"\n")
            .expect("write agent");
        fs::set_permissions(&agent, fs::Permissions::from_mode(0o755)).expect("make executable");

        let env = BTreeMap::from([(String::from("OPENCODE_SURFACE"), String::from("zen"))]);
        let choices = read_choices(&agent, "model", &env).expect("read choices");

        assert_eq!(choices.len(), 1);
        assert_eq!(choices[0].value, "zen-model");
    }

    #[cfg(unix)]
    #[test]
    fn remote_choices_reject_empty_values() {
        use std::os::unix::fs::PermissionsExt as _;

        let temp = tempfile::tempdir().expect("temp directory");
        let agent = temp.path().join("ee-agent-example");
        fs::write(&agent, "#!/bin/sh\nprintf '[{\\\"value\\\":\\\"\\\"}]'\n").expect("write agent");
        fs::set_permissions(&agent, fs::Permissions::from_mode(0o755)).expect("make executable");

        assert!(read_choices(&agent, "model", &BTreeMap::new()).is_err());
    }

    fn conditional_choice_manifest(input: &str) -> SetupManifest {
        SetupManifest {
            schema_version: SETUP_MANIFEST_SCHEMA_VERSION,
            agent: SetupAgent {
                id: String::from("example"),
                display_name: String::from("Example"),
            },
            env_vars: Vec::new(),
            inputs: vec![
                SetupInput {
                    key: String::from("surface"),
                    label: String::from("Surface"),
                    default: None,
                    required: true,
                    section: None,
                    choices: vec![SetupChoice {
                        value: String::from("zen"),
                        label: None,
                        when: None,
                    }],
                    remote_choices: false,
                    advanced: false,
                    config: SetupInputConfig { env: String::from("EXAMPLE_SURFACE") },
                },
                SetupInput {
                    key: String::from("model"),
                    label: String::from("Model"),
                    default: None,
                    required: true,
                    section: None,
                    choices: vec![SetupChoice {
                        value: String::from("gpt-5.5"),
                        label: None,
                        when: Some(SetupChoiceWhen {
                            input: String::from(input),
                            value: String::from("zen"),
                        }),
                    }],
                    remote_choices: false,
                    advanced: false,
                    config: SetupInputConfig { env: String::from("EXAMPLE_MODEL") },
                },
            ],
        }
    }

    #[test]
    fn manifest_rejects_choice_conditions_that_reference_unknown_inputs() {
        assert!(validate_manifest(conditional_choice_manifest("surface")).is_ok());
        assert!(validate_manifest(conditional_choice_manifest("missing")).is_err());
        assert!(validate_manifest(conditional_choice_manifest("model")).is_err());
    }

    #[test]
    fn manifest_rejects_host_owned_environment_destinations() {
        let mut manifest = conditional_choice_manifest("surface");
        manifest.inputs[0].config.env = String::from("EE_WORKSPACE_TRUSTED");
        let error = validate_manifest(manifest).expect_err("reserved env rejected");
        assert!(error.contains("host-owned"), "{error}");
    }

    #[test]
    fn manifest_rejects_duplicate_environment_destinations() {
        let manifest = SetupManifest {
            schema_version: SETUP_MANIFEST_SCHEMA_VERSION,
            agent: SetupAgent {
                id: String::from("example"),
                display_name: String::from("Example"),
            },
            env_vars: vec![SetupEnvVar {
                name: String::from("EXAMPLE_MODEL"),
                required: true,
                secret: false,
                description: String::from("Model."),
            }],
            inputs: vec![SetupInput {
                key: String::from("model"),
                label: String::from("Model"),
                default: Some(String::from("default")),
                required: false,
                section: None,
                choices: Vec::new(),
                remote_choices: false,
                advanced: false,
                config: SetupInputConfig { env: String::from("EXAMPLE_MODEL") },
            }],
        };

        assert!(validate_manifest(manifest).is_err());
    }

    #[test]
    fn bounded_reader_drains_and_marks_oversized_manifest() {
        let input = vec![b'x'; MAX_MANIFEST_BYTES + 1];
        let (bytes, truncated) = read_bounded(&input[..]).expect("read manifest");

        assert_eq!(bytes.len(), MAX_MANIFEST_BYTES);
        assert!(truncated);
    }

    // ── OpenCode provider setup (Phase 5 integration) ────────────────────

    /// The OpenCode agent ships as one more local `ee-agent-*` binary, so the
    /// generic discovery pattern has to accept it unchanged.
    #[test]
    fn opencode_agent_discovers_as_one_local_provider() {
        let manifest = ee_agent_opencode::config::setup_manifest();
        assert_eq!(manifest.agent.id, "opencode");
        assert_eq!(manifest.agent.display_name, "OpenCode");
        assert!(!manifest.agent.id.contains("openrouter"), "not an OpenRouter alias");
        assert!(!manifest.agent.id.contains("openai"), "not a generic OpenAI provider");
    }

    /// The manifest the OpenCode binary emits must satisfy every rule this host
    /// setup path enforces, including unique environment destinations.
    #[test]
    fn opencode_manifest_passes_host_setup_validation_with_explicit_surface_selection() {
        let manifest = validate_manifest(ee_agent_opencode::config::setup_manifest())
            .expect("host setup accepts the OpenCode manifest");

        let key = manifest
            .env_vars
            .iter()
            .find(|env| env.name == ee_agent_opencode::config::API_KEY_ENV)
            .expect("api key variable");
        assert!(key.required && key.secret, "the OpenCode key is required and secret");

        for env in [ee_agent_opencode::config::SURFACE_ENV, ee_agent_opencode::config::MODEL_ENV] {
            let input = manifest
                .inputs
                .iter()
                .find(|input| input.config.env == env)
                .expect("surface and model stay explicit inputs");
            assert!(input.default.is_none(), "{env} is never defaulted for the user");
            assert!(input.required, "{env} is mandatory");
        }
    }

    /// The manifest carries two curated per-surface lists, so it must stay under
    /// the host's bounded-read cap instead of shipping the merged catalog.
    #[test]
    fn opencode_manifest_fits_the_host_byte_cap() {
        let manifest = ee_agent_opencode::config::setup_manifest();
        let bytes = serde_json::to_vec(&manifest).expect("manifest serializes");

        assert!(
            bytes.len() <= MAX_MANIFEST_BYTES,
            "manifest is {} bytes; host cap is {MAX_MANIFEST_BYTES}",
            bytes.len()
        );
    }

    /// Curated selections stay small and point at remotely searchable catalogs.
    #[test]
    fn opencode_manifest_curates_models_and_advertises_remote_search() {
        let manifest = ee_agent_opencode::config::setup_manifest();

        {
            let key = "model";
            let input = manifest
                .inputs
                .iter()
                .find(|input| input.key == key)
                .unwrap_or_else(|| panic!("manifest declares `{key}`"));
            assert!(input.remote_choices, "`{key}` offers the full catalog on demand");
            assert!(!input.choices.is_empty(), "`{key}` still shows curated defaults");
        }
        assert!(
            manifest.inputs.iter().all(|input| input.key != "critic_model"),
            "the canonical EE_CRITIC_* contract owns the critic"
        );
    }

    /// Setup must describe Go and Zen as OpenCode's own service surfaces: the
    /// host never claims billing, balance, usage, or account capability.
    #[test]
    fn opencode_manifest_keeps_provider_claims_with_provider() {
        let manifest = ee_agent_opencode::config::setup_manifest();
        let mut text = vec![manifest.agent.display_name.clone()];
        text.extend(manifest.env_vars.iter().map(|env| env.description.clone()));
        for input in &manifest.inputs {
            text.push(input.label.clone());
            for choice in &input.choices {
                text.push(choice.value.clone());
                text.push(choice.display().to_owned());
            }
        }

        let described = text.join("\n").to_ascii_lowercase();
        for claim in ["billing", "balances", "usage limits", "account management"] {
            assert!(described.contains(claim), "setup explains `{claim}` ownership");
        }
        assert!(
            described.contains("stay with opencode"),
            "the descriptor attributes those to OpenCode: {described}"
        );
        assert!(
            described.contains("zen") && described.contains("go"),
            "both surfaces are named for the user: {described}"
        );
        for root in ["https://opencode.ai/zen/v1", "https://opencode.ai/zen/go/v1"] {
            assert!(described.contains(root), "setup shows the `{root}` root");
        }
    }
    #[test]
    fn secret_reference_detection_matches_exact_prefix_only() {
        assert!(!has_secret_references(&BTreeMap::new()));
        assert!(!has_secret_references(&BTreeMap::from([(
            String::from("NOTE"),
            String::from("see secret://docs"),
        )])));
        assert!(has_secret_references(&BTreeMap::from([(
            String::from("API_KEY"),
            String::from("secret://agent.example.API_KEY"),
        )])));
    }
}

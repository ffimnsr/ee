//! Interactive setup for local and ACP Registry agent servers.
//!
//! Local `ee-agent-*` candidates provide a bounded versioned `--ee-config`
//! manifest. Registry agents use registry launch metadata only; authentication
//! and provider configuration remain owned by each external agent.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use ee_agent_protocol::setup::{SETUP_MANIFEST_SCHEMA_VERSION, SetupChoice, SetupManifest};

use crate::agent_registry::{self, RegistryAgent};
use crate::agent_setup_prompt::{collect_setup_values, collect_setup_values_for_critic};
use crate::setup_prompt::{
    confirm, prompt_selection, prompt_value, validate_env_name, validate_server_name,
};
use crate::{config, secrets};

mod selection;

use selection::select_agent;

const AGENT_BIN_DIRECTORY: [&str; 2] = [".local", "bin"];
const MANIFEST_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_MANIFEST_BYTES: usize = 16 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
struct AgentCandidate {
    path: PathBuf,
    file_name: String,
}

#[derive(Debug, Clone)]
enum SetupCandidate {
    Local(AgentCandidate),
    Registry(Box<RegistryAgent>),
}

pub(crate) fn run(user: bool) -> Result<(), String> {
    let scope = if user { config::ConfigScope::Global } else { config::ConfigScope::Local };
    let candidates = collect_candidates()?;
    let candidate = select_agent(&candidates)?;
    match candidate {
        SetupCandidate::Local(candidate) => setup_local_agent(candidate, scope, true, false)?,
        SetupCandidate::Registry(agent) => setup_registry_agent(agent, scope, true)?,
    };
    let result = setup_rubber_duck(&candidates, scope);
    if result.is_ok() {
        print_trust_summary();
    }
    result
}

/// Setup finishes with the trust picture so a fresh install is productive:
/// the recorded workspace decision, what a trusted decision carries
/// automatically, and the one command that shows the whole state.
fn print_trust_summary() {
    let Ok(workspace) = crate::workspace_trust::workspace_root_for_cli() else {
        return;
    };
    let decision = crate::workspace_trust::WorkspaceTrustStore::default_for(&workspace)
        .ok()
        .and_then(|store| store.decision().ok())
        .flatten();
    let label = match decision {
        Some(crate::workspace_trust::WorkspaceTrustDecision::Trusted) => "trusted",
        Some(crate::workspace_trust::WorkspaceTrustDecision::Untrusted) => "untrusted",
        None => "undecided",
    };
    println!();
    println!("agent trust: workspace {label}");
    if label == "trusted" {
        println!("safe-read profiles and the built-in ee MCP manifest follow this decision");
    } else {
        println!(
            "trust it with `ee do trust workspace grant` from {} to carry the",
            workspace.display()
        );
        println!("built-in safe-read profiles and the ee MCP manifest automatically");
    }
    println!(
        "terminal commands stay explicit: the first prompt offers `Always: terminal commands in this workspace`"
    );
    println!("whole picture: `ee do trust`");
}

fn collect_candidates() -> Result<Vec<SetupCandidate>, String> {
    let directories = agent_search_directories();
    let mut local = Vec::new();
    for directory in directories {
        local.extend(discover_agents(&directory)?);
    }
    local.sort_by(|left, right| left.path.cmp(&right.path));
    local.dedup_by(|left, right| left.path == right.path);
    let registry = match agent_registry::fetch_agents() {
        Ok(agents) => agents,
        Err(error) if !local.is_empty() => {
            eprintln!("warning: {error}; showing local agent servers only");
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

/// Every directory that can carry an `ee-agent-*` executable: the two common
/// user bin directories, every `$PATH` entry, and the directory holding the
/// running `ee` binary (covers Cargo target/debug and packaged layouts).
fn agent_search_directories() -> Vec<PathBuf> {
    let executable = std::env::current_exe().ok();
    agent_search_directories_from(
        dirs::home_dir(),
        std::env::var_os("PATH").as_deref(),
        executable.as_deref(),
    )
}

/// Pure form of [`agent_search_directories`] so directory precedence, `$PATH`
/// expansion, and deduplication stay testable without mutating process env.
fn agent_search_directories_from(
    home: Option<PathBuf>,
    path: Option<&std::ffi::OsStr>,
    executable: Option<&Path>,
) -> Vec<PathBuf> {
    let mut directories = Vec::new();
    if let Some(home) = home {
        directories.push(
            home.join(
                AGENT_BIN_DIRECTORY.iter().fold(PathBuf::new(), |path, part| path.join(part)),
            ),
        );
        directories.push(home.join(".cargo").join("bin"));
    }
    if let Some(path) = path {
        directories.extend(std::env::split_paths(path));
    }
    if let Some(parent) = executable.and_then(Path::parent) {
        directories.push(parent.to_path_buf());
    }
    let mut seen = BTreeSet::new();
    directories
        .into_iter()
        .filter(|directory| {
            let canonical = fs::canonicalize(directory).unwrap_or_else(|_| directory.clone());
            seen.insert(canonical.clone())
        })
        .collect()
}

fn setup_local_agent(
    candidate: &AgentCandidate,
    scope: config::ConfigScope,
    make_default: bool,
    for_critic: bool,
) -> Result<String, String> {
    let manifest = read_manifest(&candidate.path)?;
    println!("Setting up {}.", manifest.agent.display_name);
    let server_id =
        prompt_server_name(&manifest.agent.display_name, default_server_name(make_default))?;
    let fetch = |key: &str, collected: &BTreeMap<String, String>| {
        read_choices(&candidate.path, key, collected)
    };
    // A critic agent does not need its own critic configured: that would ask
    // the same class of question twice in one setup run.
    let env = if for_critic {
        collect_setup_values_for_critic(&manifest, fetch)?
    } else {
        collect_setup_values(&manifest, fetch)?
    };
    configure_agent_setup(&server_id, &candidate.path, &[], &env, scope, make_default)?;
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

    let server_id = prompt_server_name(&agent.name, default_server_name(make_default))?;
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
            )?;
            println!("Configured agent `{agent_id}` in {}.", path.display());
            if has_secret_references {
                println!(
                    "This workspace now references stored secrets; ee asks once whether the \
                     workspace is trusted (`ee do trust workspace grant|revoke|status`)."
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

/// Post-setup wizard: optionally enable the EE-level rubber duck critic and
/// point it at a fully configured external ACP agent server. The EE critic is
/// an external agent by design; `[agents.rubber_duck]` is its single config
/// source. A built-in provider's own critic is configured by that provider's
/// manifest and is a separate feature.
fn setup_rubber_duck(
    candidates: &[SetupCandidate],
    scope: config::ConfigScope,
) -> Result<(), String> {
    println!(
        "\nEE rubber duck critic (second opinion requested by ee; separate from any built-in critic inside the agent)"
    );
    if !confirm("Enable the EE rubber duck critic? [y/N]: ")? {
        return Ok(());
    }

    let mode_choices = vec![
        (String::from("manual"), String::from("manual: review only when you ask")),
        (String::from("automatic"), String::from("automatic: review risky turns")),
    ];
    let mode =
        match prompt_selection("EE critic mode", &mode_choices, Some("manual"), true)?.as_deref() {
            Some("automatic") => config::RubberDuckModeSetting::Automatic,
            _ => config::RubberDuckModeSetting::Manual,
        };

    println!("The EE critic runs as a separate configured ACP agent server:");
    let candidate = select_agent(candidates)?;
    let agent_id = match candidate {
        SetupCandidate::Local(candidate) => setup_local_agent(candidate, scope, false, true)?,
        SetupCandidate::Registry(agent) => setup_registry_agent(agent, scope, false)?,
    };
    let path = config::configure_rubber_duck(scope, mode, Some(&agent_id))?;
    let mode_name = match mode {
        config::RubberDuckModeSetting::Manual => "manual",
        config::RubberDuckModeSetting::Automatic => "automatic",
        config::RubberDuckModeSetting::Off => unreachable!("wizard never writes off"),
    };
    println!("EE rubber duck critic enabled (mode: {mode_name}, external agent: `{agent_id}`).");
    println!("Wrote [agents.rubber_duck] to {}.", path.display());
    Ok(())
}

fn candidate_sort_key(candidate: &SetupCandidate) -> (u8, String) {
    match candidate {
        SetupCandidate::Local(candidate) => (0, candidate.file_name.to_ascii_lowercase()),
        SetupCandidate::Registry(agent) => (1, agent.name.to_ascii_lowercase()),
    }
}

fn discover_agents(directory: &Path) -> Result<Vec<AgentCandidate>, String> {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("cannot read {}: {error}", directory.display())),
    };

    let mut candidates = Vec::new();
    for entry in entries {
        let entry =
            entry.map_err(|error| format!("cannot inspect {}: {error}", directory.display()))?;
        let path = entry.path();
        let Some(file_name) = path.file_name().and_then(OsStr::to_str).map(str::to_owned) else {
            continue;
        };
        if !is_agent_file_name(&file_name) || !is_executable_file(&path)? {
            continue;
        }
        candidates.push(AgentCandidate { path, file_name });
    }
    candidates.sort_by(|left, right| left.file_name.cmp(&right.file_name));

    Ok(candidates)
}

fn is_agent_file_name(name: &str) -> bool {
    name.strip_prefix("ee-agent-").is_some_and(|name| !name.is_empty())
}

fn is_executable_file(path: &Path) -> Result<bool, String> {
    let metadata = fs::metadata(path)
        .map_err(|error| format!("cannot inspect {}: {error}", path.display()))?;
    if !metadata.is_file() {
        return Ok(false);
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        Ok(metadata.permissions().mode() & 0o111 != 0)
    }

    #[cfg(not(unix))]
    {
        Ok(true)
    }
}

fn read_manifest(path: &Path) -> Result<SetupManifest, String> {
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
    if validate_env_name(name) {
        Ok(())
    } else {
        Err(format!("agent setup manifest has invalid environment variable `{name}`"))
    }
}

/// Default `[agents.servers.<name>]` key. Primary setup uses `agent`; the
/// separate ee-level critic uses `agent-critic` so the two entries never
/// overwrite each other by default.
fn default_server_name(make_default: bool) -> &'static str {
    if make_default { "agent" } else { "agent-critic" }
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

    use ee_agent_protocol::setup::{
        SetupAgent, SetupChoice, SetupChoiceWhen, SetupEnvVar, SetupInput, SetupInputConfig,
    };

    use super::*;

    #[test]
    fn default_server_names_keep_primary_and_critic_entries_distinct() {
        assert_eq!(default_server_name(true), "agent");
        assert_eq!(default_server_name(false), "agent-critic");
    }

    #[test]
    fn candidates_sort_local_first_then_by_name() {
        let registry: RegistryAgent = serde_json::from_str(
            r#"{"id":"alpha","name":"Alpha","version":"1.0.0","distribution":{"npx":{"package":"alpha@1.0.0"}}}"#,
        )
        .unwrap();
        let mut candidates = [
            SetupCandidate::Registry(Box::new(registry)),
            SetupCandidate::Local(AgentCandidate {
                path: PathBuf::from("/tmp/ee-agent-zulu"),
                file_name: String::from("ee-agent-zulu"),
            }),
        ];

        candidates.sort_by_cached_key(candidate_sort_key);

        assert!(matches!(candidates[0], SetupCandidate::Local(_)));
        assert!(matches!(candidates[1], SetupCandidate::Registry(_)));
    }

    #[test]
    fn agent_file_name_requires_nonempty_ee_agent_name_pattern() {
        assert!(is_agent_file_name("ee-agent-openrouter"));
        assert!(is_agent_file_name("ee-agent-a"));
        assert!(!is_agent_file_name("ee-agent-"));
        assert!(!is_agent_file_name("agent-openrouter"));
        assert!(!is_agent_file_name("ee-openrouter-agent"));
    }

    #[test]
    fn discovery_only_returns_executable_agent_servers() {
        let temp = tempfile::tempdir().expect("temp directory");
        let executable = temp.path().join("ee-agent-openrouter");
        let not_executable = temp.path().join("ee-agent-other");
        let unrelated = temp.path().join("ee-not-agent.txt");
        fs::write(&executable, "#!/bin/sh\n").expect("write executable");
        fs::write(&not_executable, "#!/bin/sh\n").expect("write non-executable");
        fs::write(&unrelated, "ignored").expect("write unrelated");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&executable, fs::Permissions::from_mode(0o755))
                .expect("make executable");
        }

        let candidates = discover_agents(temp.path()).expect("discover agents");

        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].file_name, "ee-agent-openrouter");
    }

    #[test]
    fn agent_search_directories_include_path_cargo_local_bin_and_exe_dir_once() {
        let root = tempfile::tempdir().expect("root");
        let home = root.path().join("home");
        let path_a = root.path().join("bin-a");
        let path_b = root.path().join("bin-b");
        let exe_dir = root.path().join("target/debug");
        for directory in [&home, &path_a, &path_b, &exe_dir] {
            fs::create_dir_all(directory).expect("directory");
        }
        let path_var = std::env::join_paths([&path_a, &path_b, &path_a]).expect("PATH");
        let executable = exe_dir.join("ee");

        let directories =
            agent_search_directories_from(Some(home.clone()), Some(&path_var), Some(&executable));

        assert!(directories.contains(&home.join(".local/bin")));
        assert!(directories.contains(&home.join(".cargo/bin")));
        assert!(directories.contains(&path_a));
        assert!(directories.contains(&path_b));
        assert!(directories.contains(&exe_dir));
        let canonical: BTreeSet<_> = directories
            .iter()
            .map(|directory| fs::canonicalize(directory).unwrap_or_else(|_| directory.clone()))
            .collect();
        assert_eq!(canonical.len(), directories.len(), "duplicate directories are removed");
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
        assert!(is_agent_file_name("ee-agent-opencode"));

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

        for key in ["model", "critic_model"] {
            let input = manifest
                .inputs
                .iter()
                .find(|input| input.key == key)
                .unwrap_or_else(|| panic!("manifest declares `{key}`"));
            assert!(input.remote_choices, "`{key}` offers the full catalog on demand");
            assert!(!input.choices.is_empty(), "`{key}` still shows curated defaults");
        }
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

//! Non-interactive preparation used by the in-TUI setup picker.
//!
//! The terminal wizard collects credentials and advanced knobs from stdin.
//! The TUI cannot block on stdin, so it uses the manifest's own defaults and
//! first applicable static choice for each input, skips advanced inputs, and
//! lets the external agent report any missing credential through ACP auth.

use std::collections::BTreeMap;
use std::path::PathBuf;

use ee_agent_protocol::setup::{SetupChoice, SetupManifest};

use crate::agent_discovery::{DiscoveredAgent, DiscoveredKind};

use super::read_manifest;

/// One agent server ready to be written to the user config layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PreparedTuiAgent {
    pub(crate) id: String,
    pub(crate) display_name: String,
    pub(crate) command: PathBuf,
    pub(crate) args: Vec<String>,
    pub(crate) env: BTreeMap<String, String>,
}

/// Prepares a detected executable for a one-key TUI setup. `ee-agent-*`
/// binaries are queried for their bounded setup manifest; known ACP CLIs use
/// the fixed launch command discovery already resolved.
pub(crate) fn prepare_discovered_agent(
    candidate: &DiscoveredAgent,
) -> Result<PreparedTuiAgent, String> {
    match candidate.kind {
        DiscoveredKind::EeAgent => {
            let manifest = read_manifest(&candidate.command)?;
            Ok(PreparedTuiAgent {
                id: manifest.agent.id.clone(),
                display_name: manifest.agent.display_name.clone(),
                command: candidate.command.clone(),
                args: candidate.args.clone(),
                env: manifest_defaults(&manifest),
            })
        }
        DiscoveredKind::KnownAcpCli => Ok(PreparedTuiAgent {
            id: candidate.id.clone(),
            display_name: candidate.display_name.clone(),
            command: candidate.command.clone(),
            args: candidate.args.clone(),
            env: BTreeMap::new(),
        }),
    }
}

/// Values a TUI setup can apply without prompting: explicit defaults, then the
/// first static choice whose sibling condition matches a value already chosen.
/// Advanced and remote-only inputs are skipped so the agent keeps its own
/// defaults.
fn manifest_defaults(manifest: &SetupManifest) -> BTreeMap<String, String> {
    /// Values the launcher owns. A manifest's static default must not arm
    /// workspace trust or the approval classifier for every TUI install.
    const HOST_OWNED: &[&str] = &[
        "EE_WORKSPACE_TRUSTED",
        "EE_APPROVAL_CLASSIFIER",
        "EE_APPROVAL_CLASSIFIER_MODEL",
        "EE_AGENT_SERVER_ID",
    ];
    let mut selected = BTreeMap::new();
    let mut env = BTreeMap::new();
    for input in &manifest.inputs {
        if input.advanced {
            continue;
        }
        if HOST_OWNED.iter().any(|reserved| input.config.env.eq_ignore_ascii_case(reserved)) {
            continue;
        }
        let value = input
            .default
            .clone()
            .or_else(|| input.choices.iter().find_map(|choice| applicable(choice, &selected)));
        let Some(value) = value else {
            continue;
        };
        selected.insert(input.key.clone(), value.clone());
        env.insert(input.config.env.clone(), value);
    }
    env
}

fn applicable(choice: &SetupChoice, selected: &BTreeMap<String, String>) -> Option<String> {
    match &choice.when {
        Some(when) => (selected.get(&when.input).is_some_and(|value| value == &when.value))
            .then(|| choice.value.clone()),
        None => Some(choice.value.clone()),
    }
}

#[cfg(test)]
mod tests {
    use ee_agent_protocol::setup::{
        SETUP_MANIFEST_SCHEMA_VERSION, SetupAgent, SetupChoiceWhen, SetupInput, SetupInputConfig,
    };

    use super::*;

    fn input(key: &str, env: &str, default: Option<&str>, advanced: bool) -> SetupInput {
        SetupInput {
            key: key.to_owned(),
            label: key.to_owned(),
            default: default.map(str::to_owned),
            required: true,
            section: None,
            choices: Vec::new(),
            remote_choices: false,
            advanced,
            config: SetupInputConfig { env: env.to_owned() },
        }
    }

    #[test]
    fn defaults_skip_advanced_inputs_and_apply_first_matching_choice() {
        let mut surface = input("surface", "EXAMPLE_SURFACE", None, false);
        surface.choices = vec![
            SetupChoice { value: String::from("go"), label: None, when: None },
            SetupChoice { value: String::from("zen"), label: None, when: None },
        ];
        let mut model = input("model", "EXAMPLE_MODEL", None, false);
        model.choices = vec![SetupChoice {
            value: String::from("zen-model"),
            label: None,
            when: Some(SetupChoiceWhen {
                input: String::from("surface"),
                value: String::from("zen"),
            }),
        }];
        let manifest = SetupManifest {
            schema_version: SETUP_MANIFEST_SCHEMA_VERSION,
            agent: SetupAgent {
                id: String::from("example"),
                display_name: String::from("Example"),
            },
            env_vars: Vec::new(),
            inputs: vec![
                surface,
                model,
                input("timeout", "EXAMPLE_TIMEOUT", Some("30"), true),
                input("explicit", "EXAMPLE_EXPLICIT", Some("default"), false),
            ],
        };

        let defaults = manifest_defaults(&manifest);
        assert_eq!(defaults.get("EXAMPLE_SURFACE").map(String::as_str), Some("go"));
        assert!(!defaults.contains_key("EXAMPLE_MODEL"));
        assert!(!defaults.contains_key("EXAMPLE_TIMEOUT"));
        assert_eq!(defaults.get("EXAMPLE_EXPLICIT").map(String::as_str), Some("default"));
    }

    #[test]
    fn host_owned_defaults_are_never_persisted() {
        let manifest = SetupManifest {
            schema_version: SETUP_MANIFEST_SCHEMA_VERSION,
            agent: SetupAgent {
                id: String::from("example"),
                display_name: String::from("Example"),
            },
            env_vars: Vec::new(),
            inputs: vec![
                input("trust", "EE_WORKSPACE_TRUSTED", Some("1"), false),
                input("classifier", "EE_APPROVAL_CLASSIFIER", Some("auto"), false),
                input("model", "EXAMPLE_MODEL", Some("example-model"), false),
            ],
        };

        let defaults = manifest_defaults(&manifest);
        assert_eq!(defaults.get("EXAMPLE_MODEL").map(String::as_str), Some("example-model"));
        assert!(!defaults.contains_key("EE_WORKSPACE_TRUSTED"));
        assert!(!defaults.contains_key("EE_APPROVAL_CLASSIFIER"));
    }
}

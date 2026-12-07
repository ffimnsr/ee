//! Manifest-driven prompt collection for `ee do config setup agent`.
//!
//! Kept separate from `agent_setup.rs` so the wizard orchestration stays below
//! the repository's 1,000-line threshold. The manifest owns labels, defaults,
//! choices, sections, and the advanced-options flag; this module only renders
//! them and collects the resulting environment values.

use std::collections::BTreeMap;

use ee_agent_protocol::setup::{SetupChoice, SetupInput, SetupManifest};

use crate::secrets;
use crate::setup_prompt::{
    prompt_fuzzy_pick, prompt_searchable_selection, prompt_selection, prompt_value,
    read_hidden_value,
};

/// Collects every environment value the manifest declares.
///
/// `fetch_remote` is called for inputs that set [`SetupInput::remote_choices`]:
/// directly when the manifest carries no static choices (the list depends on an
/// earlier selection) and through the searchable picker otherwise. It receives
/// the values collected so far as environment for the agent process.
pub(crate) fn collect_setup_values(
    manifest: &SetupManifest,
    fetch_remote: impl Fn(&str, &BTreeMap<String, String>) -> Result<Vec<SetupChoice>, String>,
    advanced: bool,
) -> Result<BTreeMap<String, String>, String> {
    collect_setup_values_with(manifest, fetch_remote, false, advanced)
}

/// Collects values for an agent that will serve as the EE-level critic.
///
/// A critic agent does not need its own critic configured, so built-in critic
/// inputs are skipped instead of asking the same class of question twice in one
/// setup run.
pub(crate) fn collect_setup_values_for_critic(
    manifest: &SetupManifest,
    fetch_remote: impl Fn(&str, &BTreeMap<String, String>) -> Result<Vec<SetupChoice>, String>,
    advanced: bool,
) -> Result<BTreeMap<String, String>, String> {
    collect_setup_values_with(manifest, fetch_remote, true, advanced)
}

fn collect_setup_values_with(
    manifest: &SetupManifest,
    fetch_remote: impl Fn(&str, &BTreeMap<String, String>) -> Result<Vec<SetupChoice>, String>,
    for_critic: bool,
    advanced: bool,
) -> Result<BTreeMap<String, String>, String> {
    let mut env_values = BTreeMap::new();
    let mut selected_inputs = BTreeMap::new();
    let mut secret_store = None;

    collect_env_values(manifest, &mut env_values, &mut secret_store)?;
    collect_manifest_inputs(
        manifest,
        &mut env_values,
        &mut selected_inputs,
        &fetch_remote,
        for_critic,
        advanced,
    )?;

    Ok(env_values)
}

/// Whether a manifest input configures the agent's own built-in critic.
fn is_critic_input(input: &SetupInput) -> bool {
    let env = input.config.env.as_str();
    env.starts_with("OPENCODE_CRITIC_")
        || env.starts_with("OPENCODE_RUBBER_DUCK_")
        || env.starts_with("OPENROUTER_RUBBER_DUCK_")
}

fn collect_env_values(
    manifest: &SetupManifest,
    env_values: &mut BTreeMap<String, String>,
    secret_store: &mut Option<Result<secrets::SecretStore, secrets::SecretStoreError>>,
) -> Result<(), String> {
    if manifest.env_vars.is_empty() {
        return Ok(());
    }
    println!("\nCredentials:");

    for env in &manifest.env_vars {
        println!(
            "{}{}: {}",
            env.name,
            if env.required { " (required)" } else { " (optional)" },
            env.description
        );
        let value = if env.secret {
            read_hidden_value(env.required)?
                .map(|value| {
                    let secret_name = secrets::SecretName::new(&format!(
                        "agent.{}.{}",
                        manifest.agent.id, env.name
                    ))
                    .map_err(|error| {
                        format!("cannot store secret `{}`: invalid name: {error}", env.name)
                    })?;
                    let reference =
                        secrets::SecretReference::from_name(secret_name.clone()).to_string();
                    let store = secret_store.get_or_insert_with(secrets::SecretStore::default);
                    let store = store
                        .as_ref()
                        .map_err(|error| format!("cannot open encrypted secrets store: {error}"))?;
                    store
                        .set(&secret_name, &value)
                        .map_err(|error| format!("cannot store secret `{}`: {error}", env.name))?;
                    Ok::<String, String>(reference)
                })
                .transpose()?
        } else {
            prompt_value(&env.name, None, env.required)?
        };
        if let Some(value) = value {
            env_values.insert(env.name.clone(), value);
        }
    }
    Ok(())
}

fn collect_manifest_inputs(
    manifest: &SetupManifest,
    env_values: &mut BTreeMap<String, String>,
    selected_inputs: &mut BTreeMap<String, String>,
    fetch_remote: &impl Fn(&str, &BTreeMap<String, String>) -> Result<Vec<SetupChoice>, String>,
    for_critic: bool,
    advanced: bool,
) -> Result<(), String> {
    let include_advanced = should_collect_advanced(manifest, for_critic, advanced)?;
    let mut last_section: Option<&str> = None;

    for input in &manifest.inputs {
        if for_critic && is_critic_input(input) {
            continue;
        }
        if input.advanced && !include_advanced {
            continue;
        }
        if let Some(section) = input.section.as_deref()
            && last_section != Some(section)
        {
            println!("\n{section}:");
            last_section = Some(section);
        }

        let value = prompt_manifest_input(input, selected_inputs, env_values, fetch_remote)?;
        if let Some(value) = value {
            selected_inputs.insert(input.key.clone(), value.clone());
            env_values.insert(input.config.env.clone(), value);
        }
    }

    Ok(())
}

/// Advanced knobs stay behind `--advanced` unless the agent marks one
/// required. Required advanced inputs cannot be hidden, so they force the gate
/// open instead of producing an incomplete configuration.
fn should_collect_advanced(
    manifest: &SetupManifest,
    for_critic: bool,
    advanced: bool,
) -> Result<bool, String> {
    let inputs = manifest
        .inputs
        .iter()
        .filter(|input| !(for_critic && is_critic_input(input)))
        .filter(|input| input.advanced)
        .collect::<Vec<_>>();
    if inputs.is_empty() {
        return Ok(false);
    }
    if inputs.iter().any(|input| input.required) {
        println!("\nAdvanced options are required by this agent.");
        return Ok(true);
    }
    if advanced {
        return Ok(true);
    }
    println!("Keeping agent defaults for advanced options (use --advanced to configure them).");
    Ok(false)
}

fn prompt_manifest_input(
    input: &SetupInput,
    selected_inputs: &BTreeMap<String, String>,
    env_values: &BTreeMap<String, String>,
    fetch_remote: &impl Fn(&str, &BTreeMap<String, String>) -> Result<Vec<SetupChoice>, String>,
) -> Result<Option<String>, String> {
    let choices = applicable_choices(input, selected_inputs);
    if input.remote_choices && !choices.is_empty() {
        let collected = env_values.clone();
        return prompt_searchable_selection(
            &input.label,
            &choices,
            input.default.as_deref(),
            input.required,
            || {
                fetch_remote(&input.key, &collected).map(|all| {
                    all.into_iter()
                        .map(|choice| (choice.value.clone(), choice.display().to_owned()))
                        .collect()
                })
            },
        );
    }
    // A model-scoped input (for example reasoning effort) has no static list:
    // the choices depend on a value collected earlier, so fetch them directly
    // and fall back to free-form when the selected model advertises none.
    if input.remote_choices {
        let collected = env_values.clone();
        match fetch_remote(&input.key, &collected) {
            Ok(all) if !all.is_empty() => {
                let all = all
                    .into_iter()
                    .map(|choice| (choice.value.clone(), choice.display().to_owned()))
                    .collect::<Vec<_>>();
                if let Some(value) = prompt_fuzzy_pick(&input.label, &all)? {
                    return Ok(Some(value));
                }
                return prompt_selection(
                    &input.label,
                    &all,
                    input.default.as_deref(),
                    input.required,
                );
            }
            Ok(_) if !input.required => {
                println!(
                    "{}: no catalog-declared values for the current selection; keeping the provider default.",
                    input.label
                );
                return Ok(None);
            }
            Ok(_) => {}
            Err(error) => eprintln!("warning: cannot fetch the full {} list: {error}", input.label),
        }
    }
    if choices.is_empty() {
        return prompt_value(&input.label, input.default.as_deref(), input.required);
    }
    prompt_selection(&input.label, &choices, input.default.as_deref(), input.required)
}

/// Keeps only choices whose sibling-input condition matches a value already
/// collected in this run.
fn applicable_choices(
    input: &SetupInput,
    selected_inputs: &BTreeMap<String, String>,
) -> Vec<(String, String)> {
    input
        .choices
        .iter()
        .filter(|choice| choice_applies(choice, selected_inputs))
        .map(|choice| (choice.value.clone(), choice.display().to_owned()))
        .collect()
}

fn choice_applies(choice: &SetupChoice, selected_inputs: &BTreeMap<String, String>) -> bool {
    match &choice.when {
        Some(when) => {
            selected_inputs.get(&when.input).is_some_and(|selected| selected == &when.value)
        }
        None => true,
    }
}

#[cfg(test)]
mod tests {
    use ee_agent_protocol::setup::{
        SETUP_MANIFEST_SCHEMA_VERSION, SetupAgent, SetupChoiceWhen, SetupInputConfig, SetupManifest,
    };

    use super::*;

    fn input_with_choices() -> SetupInput {
        SetupInput {
            key: String::from("model"),
            label: String::from("Model"),
            default: None,
            required: true,
            section: Some(String::from("Model selection")),
            choices: vec![
                SetupChoice {
                    value: String::from("gpt-5.5"),
                    label: Some(String::from("gpt-5.5 (zen)")),
                    when: Some(SetupChoiceWhen {
                        input: String::from("surface"),
                        value: String::from("zen"),
                    }),
                },
                SetupChoice {
                    value: String::from("kimi-k3"),
                    label: Some(String::from("kimi-k3 (go)")),
                    when: Some(SetupChoiceWhen {
                        input: String::from("surface"),
                        value: String::from("go"),
                    }),
                },
                SetupChoice {
                    value: String::from("gpt-5.5"),
                    label: Some(String::from("gpt-5.5 (go)")),
                    when: None,
                },
            ],
            remote_choices: false,
            advanced: false,
            config: SetupInputConfig { env: String::from("OPENCODE_MODEL") },
        }
    }

    #[test]
    fn advanced_inputs_stay_behind_the_cli_flag_unless_required() {
        let mut manifest = SetupManifest {
            schema_version: SETUP_MANIFEST_SCHEMA_VERSION,
            agent: SetupAgent {
                id: String::from("example"),
                display_name: String::from("Example"),
            },
            env_vars: Vec::new(),
            inputs: vec![input_with_choices()],
        };
        assert!(!should_collect_advanced(&manifest, false, false).unwrap());

        manifest.inputs[0].advanced = true;
        manifest.inputs[0].required = false;
        assert!(!should_collect_advanced(&manifest, false, false).unwrap());
        assert!(should_collect_advanced(&manifest, false, true).unwrap());

        manifest.inputs[0].required = true;
        assert!(should_collect_advanced(&manifest, false, false).unwrap());
    }

    #[test]
    fn critic_inputs_are_detected_by_provider_env() {
        for env in [
            "OPENCODE_CRITIC_MODEL",
            "OPENROUTER_RUBBER_DUCK_MODEL",
            "OPENROUTER_RUBBER_DUCK_MODE",
            "OPENROUTER_RUBBER_DUCK_MAX_CALLS",
        ] {
            let mut input = input_with_choices();
            input.config.env = String::from(env);
            assert!(is_critic_input(&input), "{env}");
        }
        for env in ["OPENCODE_MODEL", "OPENROUTER_MODEL", "OPENROUTER_MODEL_FAMILY"] {
            let mut input = input_with_choices();
            input.config.env = String::from(env);
            assert!(!is_critic_input(&input), "{env}");
        }
    }

    #[test]
    fn choices_filter_by_an_already_selected_sibling_input() {
        let input = input_with_choices();
        let zen = BTreeMap::from([(String::from("surface"), String::from("zen"))]);
        let go = BTreeMap::from([(String::from("surface"), String::from("go"))]);

        assert_eq!(
            applicable_choices(&input, &zen),
            vec![
                (String::from("gpt-5.5"), String::from("gpt-5.5 (zen)")),
                (String::from("gpt-5.5"), String::from("gpt-5.5 (go)")),
            ]
        );
        assert_eq!(
            applicable_choices(&input, &go),
            vec![
                (String::from("kimi-k3"), String::from("kimi-k3 (go)")),
                (String::from("gpt-5.5"), String::from("gpt-5.5 (go)")),
            ]
        );
    }

    #[test]
    fn conditional_choices_stay_hidden_until_the_sibling_value_exists() {
        let input = input_with_choices();

        assert_eq!(
            applicable_choices(&input, &BTreeMap::new()),
            vec![(String::from("gpt-5.5"), String::from("gpt-5.5 (go)"))]
        );
    }

    #[test]
    fn optional_remote_input_without_catalog_values_keeps_the_default() {
        let input = SetupInput {
            key: String::from("reasoning_effort"),
            label: String::from("Reasoning effort"),
            default: None,
            required: false,
            section: Some(String::from("Agent behavior")),
            choices: Vec::new(),
            remote_choices: true,
            advanced: false,
            config: SetupInputConfig { env: String::from("OPENCODE_REASONING_EFFORT") },
        };

        let selected =
            prompt_manifest_input(&input, &BTreeMap::new(), &BTreeMap::new(), &|_, _| {
                Ok(Vec::new())
            })
            .expect("no prompt runs when the catalog has no values");

        assert_eq!(selected, None, "an empty catalog keeps the provider default");
    }
}

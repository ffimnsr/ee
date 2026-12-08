//! Prompt/config validation and wake-up snapshot helpers.

use super::*;

pub(super) fn is_mode_config_option(option: &SessionConfigOption) -> bool {
    matches!(option.category, Some(SessionConfigOptionCategory::Mode))
}

pub(super) fn validate_prompt_blocks(
    connection: &AgentConnection,
    prompt: &[ContentBlock],
) -> Result<(), AgentError> {
    for block in prompt {
        match block {
            ContentBlock::Text(_) | ContentBlock::ResourceLink(_) => {}
            ContentBlock::Image(_) if connection.supports_prompt_images() => {}
            ContentBlock::Audio(_) if connection.supports_prompt_audio() => {}
            ContentBlock::Resource(_) if connection.supports_prompt_embedded_context() => {}
            ContentBlock::Image(_) => {
                return Err(AgentError::invalid_params(
                    "prompt content type image requires agentCapabilities.promptCapabilities.image",
                ));
            }
            ContentBlock::Audio(_) => {
                return Err(AgentError::invalid_params(
                    "prompt content type audio requires agentCapabilities.promptCapabilities.audio",
                ));
            }
            ContentBlock::Resource(_) => {
                return Err(AgentError::invalid_params(
                    "prompt content type resource requires agentCapabilities.promptCapabilities.embeddedContext",
                ));
            }
            _ => {
                return Err(AgentError::invalid_params(
                    "prompt contains unsupported content type for session/prompt",
                ));
            }
        }
    }
    Ok(())
}

pub(super) fn validate_config_option_value(
    connection: &AgentConnection,
    option: &SessionConfigOption,
    value: &SessionConfigOptionValue,
) -> Result<(), AgentError> {
    match (&option.kind, value) {
        (SessionConfigKind::Select(select), SessionConfigOptionValue::ValueId { value }) => {
            if select_option_exists(&select.options, value) {
                Ok(())
            } else {
                Err(AgentError::invalid_params(format!(
                    "config option {:?} does not advertise value {:?}",
                    option.id, value
                )))
            }
        }
        (SessionConfigKind::Boolean(_), SessionConfigOptionValue::Boolean { .. }) => {
            if connection.supports_boolean_session_config_options() {
                Ok(())
            } else {
                Err(AgentError::CapabilityUnsupported {
                    method: "session/set_config_option".into(),
                })
            }
        }
        (SessionConfigKind::Select(_), _) => Err(AgentError::invalid_params(format!(
            "config option {:?} expects a select value id",
            option.id
        ))),
        (SessionConfigKind::Boolean(_), _) => Err(AgentError::invalid_params(format!(
            "config option {:?} expects a boolean value",
            option.id
        ))),
        _ => Err(AgentError::invalid_params(format!(
            "config option {:?} has unsupported kind for local validation",
            option.id
        ))),
    }
}

pub(super) fn select_option_exists(
    options: &SessionConfigSelectOptions,
    value: &SessionConfigValueId,
) -> bool {
    match options {
        SessionConfigSelectOptions::Ungrouped(options) => {
            options.iter().any(|option| &option.value == value)
        }
        SessionConfigSelectOptions::Grouped(groups) => groups
            .iter()
            .flat_map(|group| group.options.iter())
            .any(|option| &option.value == value),
        _ => false,
    }
}

/// Maximum active facts included in the new-session memory wake-up snapshot.
pub(super) const SESSION_WAKE_UP_FACT_LIMIT: usize = 20;
/// Maximum rendered bytes of the wake-up snapshot; longer lines are dropped.
pub(super) const SESSION_WAKE_UP_BYTES: usize = 32 * 1024;

/// Renders a bounded, byte-capped snapshot of active facts as untrusted data.
/// Facts outside the `default` namespace or in a non-active state are skipped.
pub(super) fn wake_up_snapshot(facts: &[ee_mcp::WorkspaceFact]) -> String {
    let mut lines = Vec::new();
    let mut bytes = 0usize;
    for fact in facts {
        if fact.namespace != "default"
            || fact.state != "active"
            || fact.key.trim().is_empty()
            || fact.value.trim().is_empty()
        {
            continue;
        }
        let line = format!("- {}: {} (authority={})", fact.key, fact.value, fact.authority);
        if bytes.saturating_add(line.len()) > SESSION_WAKE_UP_BYTES {
            break;
        }
        bytes += line.len();
        lines.push(line);
    }
    if lines.is_empty() {
        return String::new();
    }
    let truncated = facts.len() > lines.len();
    let mut body = format!(
        "WORKSPACE MEMORY (wake-up; {} active fact{}):{}",
        lines.len(),
        if lines.len() == 1 { "" } else { "s" },
        if truncated { " truncated" } else { "" },
    );
    body.push('\n');
    body.push_str(&lines.join("\n"));
    body
}

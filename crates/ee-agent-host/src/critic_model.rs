//! Deterministic model selection for client-owned ACP critics.
//!
//! The broker reads only the standard ACP `model` config option. Both flat
//! select options and grouped `SessionConfigSelectGroup` choices are supported;
//! vendor family derivation is deterministic and never probes a provider.

use ee_agent_protocol::{
    SessionConfigKind, SessionConfigOption, SessionConfigOptionCategory, SessionConfigSelectGroup,
    SessionConfigSelectOption, SessionConfigSelectOptions,
};

/// Returns the standard model selector from advertised session config options.
#[must_use]
pub fn model_config_option(options: &[SessionConfigOption]) -> Option<&SessionConfigOption> {
    options.iter().find(|option| {
        matches!(option.category, Some(SessionConfigOptionCategory::Model))
            || option.id.0.as_ref() == "model"
    })
}

/// Returns the standard mode selector from advertised session config options.
#[must_use]
pub fn mode_config_option(options: &[SessionConfigOption]) -> Option<&SessionConfigOption> {
    options.iter().find(|option| {
        matches!(option.category, Some(SessionConfigOptionCategory::Mode))
            || option.id.0.as_ref() == "mode"
    })
}

/// One model choice with its deterministic vendor family.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelChoice {
    pub value: String,
    pub name: String,
    pub family: Option<String>,
}

/// Flattens flat or grouped select choices in advertisement order.
#[must_use]
pub fn model_choices(option: &SessionConfigOption) -> Vec<ModelChoice> {
    let SessionConfigKind::Select(select) = &option.kind else {
        return Vec::new();
    };
    match &select.options {
        SessionConfigSelectOptions::Ungrouped(options) => options.iter().map(flat_choice).collect(),
        SessionConfigSelectOptions::Grouped(groups) => {
            groups.iter().flat_map(grouped_choices).collect()
        }
        _ => Vec::new(),
    }
}

/// Current value of a select option, when advertised.
#[must_use]
pub fn current_model_value(option: &SessionConfigOption) -> Option<String> {
    let SessionConfigKind::Select(select) = &option.kind else {
        return None;
    };
    Some(select.current_value.0.to_string())
}

/// Picks the first advertisement-order model whose vendor family differs from
/// `root_model_id`'s family. Returns `None` when no contrasting family exists.
#[must_use]
pub fn select_contrasting_model(
    options: &[SessionConfigOption],
    root_model_id: Option<&str>,
) -> Option<String> {
    let option = model_config_option(options)?;
    let root = root_model_id
        .filter(|id| !id.trim().is_empty())
        .map(str::to_string)
        .or_else(|| current_model_value(option))?;
    let choices = model_choices(option);
    let root_family = choices
        .iter()
        .find(|choice| choice.value == root)
        .and_then(|choice| choice.family.clone())
        .or_else(|| model_vendor_family(&root).map(str::to_string))?;
    choices
        .into_iter()
        .filter(|choice| choice.value != root)
        .find(|choice| {
            choice.family.as_deref().is_some_and(|family| family != root_family.as_str())
        })
        .map(|choice| choice.value)
}

/// Resolves whether a read-only mode advertised by the critic session should be
/// entered. Config-option modes are preferred; legacy `modes` are the fallback.
#[must_use]
pub fn read_only_mode(
    options: &[SessionConfigOption],
    legacy_modes: &[String],
    read_only_modes: &std::collections::BTreeSet<String>,
) -> Option<String> {
    if let Some(option) = mode_config_option(options) {
        let choice = model_choices(option).into_iter().find(|choice| {
            read_only_modes.contains(&choice.value) || read_only_modes.contains(&choice.name)
        });
        if let Some(choice) = choice {
            return Some(choice.value);
        }
    }
    legacy_modes.iter().find(|mode| read_only_modes.contains(*mode)).cloned()
}

fn flat_choice(option: &SessionConfigSelectOption) -> ModelChoice {
    let value = option.value.0.to_string();
    ModelChoice {
        family: model_vendor_family(&value)
            .or_else(|| model_vendor_family(&option.name))
            .map(str::to_string),
        value,
        name: option.name.clone(),
    }
}

fn grouped_choices(group: &SessionConfigSelectGroup) -> Vec<ModelChoice> {
    let group_family = model_vendor_family(group.group.0.as_ref())
        .or_else(|| model_vendor_family(&group.name))
        .map(str::to_string)
        .or_else(|| Some(group.group.0.to_string()));
    group
        .options
        .iter()
        .map(|option| ModelChoice {
            value: option.value.0.to_string(),
            name: option.name.clone(),
            family: group_family.clone(),
        })
        .collect()
}

/// Deterministic lowercase vendor family for a model id or label.
///
/// Recognizes `vendor/model` prefixes and common family names. Unknown ids
/// return `None` so contrast selection fails closed instead of guessing.
#[must_use]
pub fn model_vendor_family(model_id: &str) -> Option<&'static str> {
    let lower = model_id.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return None;
    }
    let prefix = lower.split('/').next().unwrap_or(lower.as_str());
    let haystacks = [prefix, lower.as_str()];
    for haystack in haystacks {
        for (needle, family) in FAMILY_MARKERS {
            if haystack.contains(needle) {
                return Some(family);
            }
        }
    }
    None
}

const FAMILY_MARKERS: &[(&str, &str)] = &[
    ("claude", "anthropic"),
    ("anthropic", "anthropic"),
    ("gpt", "openai"),
    ("openai", "openai"),
    ("o1", "openai"),
    ("o3", "openai"),
    ("o4", "openai"),
    ("chatgpt", "openai"),
    ("gemini", "google"),
    ("google", "google"),
    ("palm", "google"),
    ("llama", "meta"),
    ("meta", "meta"),
    ("mistral", "mistral"),
    ("mixtral", "mistral"),
    ("codestral", "mistral"),
    ("deepseek", "deepseek"),
    ("qwen", "qwen"),
    ("grok", "xai"),
    ("x-ai", "xai"),
    ("xai", "xai"),
    ("command", "cohere"),
    ("cohere", "cohere"),
    ("kimi", "moonshot"),
    ("moonshot", "moonshot"),
    ("glm", "zhipu"),
    ("zhipu", "zhipu"),
    ("yi", "01ai"),
    ("ernie", "baidu"),
    ("baidu", "baidu"),
    ("minimax", "minimax"),
    ("hunyuan", "tencent"),
    ("nova", "amazon"),
    ("phi", "microsoft"),
];

#[cfg(test)]
mod tests {
    use super::*;
    use ee_agent_protocol::SessionConfigSelectOption;

    fn select(current: &'static str, values: &[&'static str]) -> SessionConfigOption {
        SessionConfigOption::select(
            "model",
            "Model",
            current,
            values
                .iter()
                .map(|value| SessionConfigSelectOption::new(*value, *value))
                .collect::<Vec<_>>(),
        )
        .category(SessionConfigOptionCategory::Model)
    }

    #[test]
    fn opaque_root_value_uses_the_choice_display_name_for_family() {
        let option = SessionConfigOption::select(
            "model",
            "Model",
            "default",
            vec![
                SessionConfigSelectOption::new("default", "deepseek-v4.1-flash"),
                SessionConfigSelectOption::new("kimi-k3", "kimi-k3"),
                SessionConfigSelectOption::new("claude-haiku-5-5", "claude-haiku-5-5"),
            ],
        )
        .category(SessionConfigOptionCategory::Model);
        assert_eq!(
            select_contrasting_model(&[option], Some("default")).as_deref(),
            Some("kimi-k3")
        );
    }

    #[test]
    fn opaque_choice_value_uses_its_display_name_for_family() {
        let mut option = select("claude-sonnet-4", &["claude-opus-4", "opaque-model"]);
        if let SessionConfigKind::Select(select) = &mut option.kind
            && let SessionConfigSelectOptions::Ungrouped(options) = &mut select.options
        {
            options[1].name = String::from("gpt-5");
        }
        assert_eq!(
            select_contrasting_model(&[option], Some("claude-sonnet-4")).as_deref(),
            Some("opaque-model")
        );
    }

    #[test]
    fn flat_choices_pick_a_contrasting_family_in_order() {
        let option = select("claude-sonnet-4", &["claude-opus-4", "gpt-5", "gemini-3-pro"]);
        assert_eq!(
            select_contrasting_model(&[option], Some("claude-sonnet-4")).as_deref(),
            Some("gpt-5")
        );
    }

    #[test]
    fn grouped_choices_use_the_group_family() {
        let groups = vec![
            SessionConfigSelectGroup::new(
                "anthropic",
                "Anthropic",
                vec![SessionConfigSelectOption::new("claude-sonnet-4", "Sonnet 4")],
            ),
            SessionConfigSelectGroup::new(
                "openai",
                "OpenAI",
                vec![SessionConfigSelectOption::new("gpt-5", "GPT-5")],
            ),
        ];
        let option = SessionConfigOption::select(
            "model",
            "Model",
            "claude-sonnet-4",
            SessionConfigSelectOptions::Grouped(groups),
        )
        .category(SessionConfigOptionCategory::Model);
        assert_eq!(
            select_contrasting_model(&[option], Some("claude-sonnet-4")).as_deref(),
            Some("gpt-5")
        );
    }

    #[test]
    fn same_family_or_unknown_ids_have_no_contrast() {
        let option = select("claude-sonnet-4", &["claude-opus-4"]);
        assert!(select_contrasting_model(&[option], Some("claude-sonnet-4")).is_none());
        let option = select("unknown-a", &["unknown-b"]);
        assert!(select_contrasting_model(&[option], Some("unknown-a")).is_none());
    }

    #[test]
    fn family_derivation_is_deterministic() {
        assert_eq!(model_vendor_family("openai/gpt-5"), Some("openai"));
        assert_eq!(model_vendor_family("kimi-k3"), Some("moonshot"));
        assert_eq!(model_vendor_family("vendor/unknown"), None);
    }
}

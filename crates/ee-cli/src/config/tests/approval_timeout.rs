use super::super::*;
use std::time::{Duration, SystemTime};

fn system_time(seconds: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)
}

#[test]
fn approval_prompt_timeout_defaults_to_thirty_seconds_allow() {
    let settings = EditorSettings::default();
    let approval = &settings.agents.approval;
    assert_eq!(approval.prompt_timeout_ms, DEFAULT_AGENT_APPROVAL_PROMPT_TIMEOUT_MS);
    assert_eq!(approval.prompt_timeout(), Some(Duration::from_secs(30)));
    assert_eq!(approval.on_timeout, AgentApprovalTimeoutAction::Allow);
    let started = system_time(1_000);
    assert!(!approval.prompt_expired(started, started + Duration::from_secs(29)));
    assert_eq!(
        approval.prompt_remaining(started, started + Duration::from_secs(29)),
        Some(Duration::from_secs(1))
    );
    assert!(approval.prompt_expired(started, started + Duration::from_secs(30)));
}

#[test]
fn approval_prompt_timeout_parses_and_zero_disables() {
    let raw: EeToml =
        toml::from_str("[agents.approval]\nprompt_timeout_ms = 1200\non_timeout = \"deny\"\n")
            .unwrap();
    let mut settings = EditorSettings::default();
    settings.merge_toml(&raw, ConfigLayerKind::UserXdg);
    assert_eq!(settings.agents.approval.prompt_timeout_ms, 1200);
    assert_eq!(settings.agents.approval.on_timeout, AgentApprovalTimeoutAction::Deny);
    let started = system_time(50);
    assert!(
        !settings.agents.approval.prompt_expired(started, started + Duration::from_millis(1_199))
    );
    assert!(
        settings.agents.approval.prompt_expired(started, started + Duration::from_millis(1_200))
    );

    let disabled: EeToml = toml::from_str("[agents.approval]\nprompt_timeout_ms = 0\n").unwrap();
    settings.merge_toml(&disabled, ConfigLayerKind::UserXdg);
    assert_eq!(settings.agents.approval.prompt_timeout(), None);
    assert!(
        !settings.agents.approval.prompt_expired(started, started + Duration::from_secs(86_400))
    );

    let invalid: EeToml = toml::from_str("[agents.approval]\non_timeout = \"maybe\"\n").unwrap();
    settings.merge_toml(&invalid, ConfigLayerKind::UserXdg);
    assert_eq!(
        settings.agents.approval.on_timeout,
        AgentApprovalTimeoutAction::Deny,
        "invalid values keep the previous action"
    );
}

#[test]
fn repository_layers_can_only_tighten_prompt_timeout() {
    let host: EeToml = toml::from_str("[agents.approval]\nprompt_timeout_ms = 5000\n").unwrap();
    let mut settings = EditorSettings::default();
    settings.merge_toml(&host, ConfigLayerKind::UserXdg);
    assert_eq!(settings.agents.approval.prompt_timeout_ms, 5000);

    let shorter: EeToml = toml::from_str("[agents.approval]\nprompt_timeout_ms = 1000\n").unwrap();
    settings.merge_toml(&shorter, ConfigLayerKind::Ancestor);
    assert_eq!(
        settings.agents.approval.prompt_timeout_ms, 5000,
        "repository layers must not shorten the host timeout"
    );

    let longer: EeToml = toml::from_str("[agents.approval]\nprompt_timeout_ms = 9000\n").unwrap();
    settings.merge_toml(&longer, ConfigLayerKind::Ancestor);
    assert_eq!(settings.agents.approval.prompt_timeout_ms, 9000);

    let disabled: EeToml = toml::from_str("[agents.approval]\nprompt_timeout_ms = 0\n").unwrap();
    settings.merge_toml(&disabled, ConfigLayerKind::Ancestor);
    assert_eq!(settings.agents.approval.prompt_timeout_ms, 0);

    let reenabled: EeToml =
        toml::from_str("[agents.approval]\nprompt_timeout_ms = 60000\n").unwrap();
    settings.merge_toml(&reenabled, ConfigLayerKind::Ancestor);
    assert_eq!(
        settings.agents.approval.prompt_timeout_ms, 0,
        "a repository layer cannot re-enable a disabled host timeout"
    );
}

#[test]
fn repository_layers_can_only_tighten_timeout_action() {
    let mut settings = EditorSettings::default();
    let repo_allow: EeToml = toml::from_str("[agents.approval]\non_timeout = \"allow\"\n").unwrap();
    settings.merge_toml(&repo_allow, ConfigLayerKind::Ancestor);
    assert_eq!(settings.agents.approval.on_timeout, AgentApprovalTimeoutAction::Allow);

    let repo_deny: EeToml = toml::from_str("[agents.approval]\non_timeout = \"deny\"\n").unwrap();
    settings.merge_toml(&repo_deny, ConfigLayerKind::Ancestor);
    assert_eq!(settings.agents.approval.on_timeout, AgentApprovalTimeoutAction::Deny);

    let host_allow: EeToml = toml::from_str("[agents.approval]\non_timeout = \"allow\"\n").unwrap();
    settings.merge_toml(&host_allow, ConfigLayerKind::UserXdg);
    assert_eq!(settings.agents.approval.on_timeout, AgentApprovalTimeoutAction::Allow);
}

#[test]
fn approval_prompt_timeout_rejects_oversized_values() {
    let raw: EeToml = toml::from_str("[agents.approval]\nprompt_timeout_ms = 86400001\n").unwrap();
    let mut settings = EditorSettings::default();
    settings.merge_toml(&raw, ConfigLayerKind::UserXdg);
    assert_eq!(
        settings.agents.approval.prompt_timeout_ms,
        DEFAULT_AGENT_APPROVAL_PROMPT_TIMEOUT_MS
    );
}

#[test]
fn approval_prompt_timeout_serializes_into_typed_table() {
    let raw: EeToml =
        toml::from_str("[agents.approval]\nprompt_timeout_ms = 4500\non_timeout = \"deny\"\n")
            .unwrap();
    let mut settings = EditorSettings::default();
    settings.merge_toml(&raw, ConfigLayerKind::UserXdg);
    let toml = agents_settings_to_toml(&settings.agents).expect("settings serialize");
    let approval = toml.approval.expect("approval table");
    assert_eq!(approval.prompt_timeout_ms, Some(4500));
    assert_eq!(approval.on_timeout.as_deref(), Some("deny"));
}

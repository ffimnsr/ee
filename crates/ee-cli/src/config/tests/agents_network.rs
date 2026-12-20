//! Sandbox terminal network default and override tests.

use super::super::*;

#[test]
fn sandbox_terminal_network_defaults_allow_and_explicit_deny_applies() {
    let default = EditorSettings::default();
    assert_eq!(default.agents.sandbox.terminal.policy().network, ee_sandbox::NetworkAccess::Allow);

    let raw: EeToml = toml::from_str(
        r#"
[agents.sandbox]
network = "deny"
"#,
    )
    .unwrap();
    let mut settings = EditorSettings::default();
    settings.merge_toml(&raw, ConfigLayerKind::UserXdg);
    assert_eq!(settings.agents.sandbox.terminal.policy().network, ee_sandbox::NetworkAccess::Deny);
    assert_eq!(
        settings.agents.sandbox.agent_process.policy().network,
        ee_sandbox::NetworkAccess::Allow,
        "root network stays terminal-scoped"
    );

    let raw: EeToml = toml::from_str(
        r#"
[agents.sandbox.terminal]
network = "deny"
"#,
    )
    .unwrap();
    settings.merge_toml(&raw, ConfigLayerKind::UserXdg);
    assert_eq!(settings.agents.sandbox.terminal.policy().network, ee_sandbox::NetworkAccess::Deny);
}

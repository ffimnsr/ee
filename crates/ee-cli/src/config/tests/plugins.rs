use super::super::*;

use serde_json::json;

#[test]
fn plugin_settings_merge_layers_and_render_host_config() {
    let temp = tempfile::tempdir().unwrap();
    let env = test_config_environment(temp.path());
    write_config_layer(
        &env,
        ConfigLayerKind::UserXdg,
        "[plugins.xi-lsp-plugin]\nenabled = false\n\n[plugins.xi-lsp-plugin.config]\nkeep = \"user\"\noverride = \"user\"\n",
    );
    write_config_layer(
        &env,
        ConfigLayerKind::Ancestor,
        "[plugins.xi-lsp-plugin]\nenabled = true\n\n[plugins.xi-lsp-plugin.config]\noverride = \"workspace\"\nadded = 2\n",
    );

    let settings = load_config_for_test(&env);
    let plugin = settings.plugins.get("xi-lsp-plugin").unwrap();
    assert_eq!(plugin.enabled, Some(true));
    assert_eq!(
        plugin.config,
        Some(json!({
            "keep": "user",
            "override": "workspace",
            "added": 2,
        }))
    );
    assert_eq!(
        settings.plugins_config_table().get("xi-lsp-plugin"),
        Some(&json!({
            "enabled": true,
            "config": {
                "keep": "user",
                "override": "workspace",
                "added": 2,
            },
        }))
    );
}

#[test]
fn plugin_host_config_omits_unset_optional_fields() {
    let temp = tempfile::tempdir().unwrap();
    let env = test_config_environment(temp.path());
    write_config_layer(&env, ConfigLayerKind::Ancestor, "[plugins.demo]\nenabled = false\n");

    let settings = load_config_for_test(&env);

    assert_eq!(settings.plugins_config_table().get("demo"), Some(&json!({"enabled": false})));
}

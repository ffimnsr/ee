use super::super::*;

// The process cwd is process-global; lock it while mutating.
#[test]
fn set_config_value_creates_global_file_and_get_reads_it() {
    let temp = tempfile::tempdir().unwrap();
    let env = test_config_environment(temp.path());
    std::fs::create_dir_all(env.cwd.as_path()).unwrap();

    let written =
        set_config_value_with_env(ConfigScope::Global, "wrap_lines", "true", &env).unwrap();
    let value =
        get_config_value_with_env(Some(ConfigScope::Global), "wrap_lines", &env).unwrap().unwrap();

    assert_eq!(written, temp.path().join("xdg").join("ee").join("config.toml"));
    assert_eq!(value, "true");
}
#[test]
fn set_config_value_writes_local_nested_keys() {
    let temp = tempfile::tempdir().unwrap();
    let env = test_config_environment(temp.path());
    std::fs::create_dir_all(env.cwd.as_path()).unwrap();

    let written = set_config_value_with_env(
        ConfigScope::Local,
        "lsp.servers.rust.command",
        "rust-analyzer",
        &env,
    )
    .unwrap();
    let contents = std::fs::read_to_string(&written).unwrap();

    assert_eq!(written, env.cwd.join(".ee.toml"));
    assert!(contents.contains("[lsp.servers.rust]"));
    assert!(contents.contains("command = \"rust-analyzer\""));
}

#[test]
fn get_config_value_none_merges_layers_while_scopes_stay_single_layer() {
    let temp = tempfile::tempdir().unwrap();
    let env = test_config_environment(temp.path());
    std::fs::create_dir_all(env.cwd.as_path()).unwrap();
    write_config_layer(&env, ConfigLayerKind::UserXdg, "wrap_lines = false\ncursor_line = true\n");
    write_config_layer(&env, ConfigLayerKind::Ancestor, "wrap_lines = true\n");

    assert_eq!(
        get_config_value_with_env(None, "wrap_lines", &env).unwrap().as_deref(),
        Some("true")
    );
    assert_eq!(
        get_config_value_with_env(None, "cursor_line", &env).unwrap().as_deref(),
        Some("true")
    );

    assert_eq!(
        get_config_value_with_env(Some(ConfigScope::Global), "wrap_lines", &env)
            .unwrap()
            .as_deref(),
        Some("false")
    );
    assert_eq!(
        get_config_value_with_env(Some(ConfigScope::Global), "cursor_line", &env)
            .unwrap()
            .as_deref(),
        Some("true")
    );
    assert_eq!(
        get_config_value_with_env(Some(ConfigScope::Local), "wrap_lines", &env).unwrap().as_deref(),
        Some("true")
    );
    assert!(get_config_value_with_env(Some(ConfigScope::Local), "cursor_line", &env).is_err());
}

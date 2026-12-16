//! Non-interactive agent-server config mutations used by `ee agent add|rm`.

use std::path::PathBuf;

use super::*;

/// Removes one `[agents.servers.<id>]` entry from the selected config layer.
/// A matching `default_agent` is cleared so it cannot point at a removed
/// server. Other layers are untouched and may still provide the id.
pub(crate) fn remove_agent_server(scope: ConfigScope, id: &str) -> Result<PathBuf, String> {
    remove_agent_server_with_env(scope, id, &ConfigEnvironment::from_process())
}

fn remove_agent_server_with_env(
    scope: ConfigScope,
    id: &str,
    env: &ConfigEnvironment,
) -> Result<PathBuf, String> {
    if !crate::setup_prompt::validate_server_name(id) {
        return Err(format!(
            "agent id must be 1-64 characters of letters, digits, '-' or '_', got {id:?}"
        ));
    }
    let key = format!("agents.servers.{id}.command");
    if get_config_value_with_env(Some(scope), &key, env)?.is_none() {
        let layer = match scope {
            ConfigScope::Global => "user",
            ConfigScope::Local => "workspace",
        };
        return Err(format!("no agent `{id}` configured in the {layer} layer"));
    }
    mutate_config_at_scope(scope, env, |root| {
        let Some(agents) = root.get_mut("agents").and_then(toml::Value::as_table_mut) else {
            return Ok(());
        };
        if let Some(servers) = agents.get_mut("servers").and_then(toml::Value::as_table_mut) {
            servers.remove(id);
        }
        if agents.get("default_agent").and_then(toml::Value::as_str) == Some(id) {
            agents.remove("default_agent");
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remove_clears_only_the_target_and_a_matching_default() {
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let config = workspace.join(".ee.toml");
        std::fs::write(
            &config,
            "[agents]\ndefault_agent = \"demo\"\n\n[agents.servers.demo]\ncommand = \"demo-agent\"\n\n[agents.servers.other]\ncommand = \"other-agent\"\n",
        )
        .unwrap();
        let env = ConfigEnvironment {
            cwd: workspace.clone(),
            home_dir: Some(workspace.clone()),
            config_dir: Some(workspace.clone()),
            system_config_path: workspace.join("system.toml"),
        };

        remove_agent_server_with_env(ConfigScope::Local, "demo", &env).unwrap();

        let text = std::fs::read_to_string(&config).unwrap();
        assert!(!text.contains("servers.demo"), "{text}");
        assert!(text.contains("servers.other"), "{text}");
        assert!(!text.contains("default_agent"), "{text}");
    }

    #[test]
    fn remove_rejects_a_server_from_another_layer_without_creating_a_file() {
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let config_dir = temp.path().join("config");
        std::fs::create_dir_all(config_dir.join("ee")).unwrap();
        std::fs::write(
            config_dir.join("ee").join("config.toml"),
            "[agents.servers.demo]\ncommand = \"demo-agent\"\n",
        )
        .unwrap();
        let env = ConfigEnvironment {
            cwd: workspace.clone(),
            home_dir: Some(temp.path().to_path_buf()),
            config_dir: Some(config_dir),
            system_config_path: temp.path().join("system.toml"),
        };

        let error = remove_agent_server_with_env(ConfigScope::Local, "demo", &env).unwrap_err();

        assert!(error.contains("workspace"), "{error}");
        assert!(
            !workspace.join(".ee.toml").exists(),
            "a failed --local removal must not create a workspace file"
        );
    }

    #[test]
    fn remove_rejects_an_invalid_server_id() {
        let temp = tempfile::tempdir().unwrap();
        let env = ConfigEnvironment {
            cwd: temp.path().to_path_buf(),
            home_dir: Some(temp.path().to_path_buf()),
            config_dir: Some(temp.path().to_path_buf()),
            system_config_path: temp.path().join("system.toml"),
        };
        assert!(remove_agent_server_with_env(ConfigScope::Local, "bad id", &env).is_err());
    }
}

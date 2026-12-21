//! `ee plugins` command: list, validate, and schema.
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ee_plugin_api::effect::Effect;
use ee_plugin_api::error::PluginError;
use ee_plugin_api::host::{HostAdapter, HostKind};
use ee_plugin_api::ids::PluginId;
use ee_plugin_api::manifest::{MANIFEST_VERSION, ManifestV2, manifest_schema};
use ee_plugin_runtime::discovery::{DiscoveryOptions, RootKind};
use ee_plugin_runtime::manager::{PluginManager, PluginManagerConfig};

use super::*;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct PluginListRow {
    pub(crate) name: String,
    pub(crate) version: String,
    pub(crate) runtime: String,
    pub(crate) activation: String,
    pub(crate) origin: Option<PathBuf>,
    pub(crate) health: &'static str,
}

/// Diagnostics-only host adapter. Listing and validation must never execute a
/// plugin, so effects are rejected instead of silently dropped.
struct DiagnosticsAdapter;

impl HostAdapter for DiagnosticsAdapter {
    fn host_kind(&self) -> HostKind {
        HostKind::Editor
    }

    fn submit_effects(
        &self,
        _plugin: Option<&PluginId>,
        _effects: Vec<Effect>,
    ) -> Result<(), PluginError> {
        Err(PluginError::Unsupported { feature: "plugin effects during diagnostics" })
    }
}

pub(crate) fn plugin_activation_label(manifest: &ManifestV2) -> String {
    let mut labels = Vec::new();
    if manifest.activation.on_startup {
        labels.push(String::from("startup"));
    }
    labels.extend(
        manifest.activation.on_language.iter().map(|language| format!("language:{language}")),
    );
    labels
        .extend(manifest.activation.on_command.iter().map(|command| format!("command:{command}")));
    labels.extend(manifest.activation.on_event.iter().map(|event| format!("event:{event}")));
    if labels.is_empty() {
        String::from("manual")
    } else {
        labels.sort();
        labels.dedup();
        labels.join(",")
    }
}

pub(crate) fn configured_plugin_paths() -> Vec<PathBuf> {
    let config_dir = config::xi_core_config_dir().map(|path| path.join("plugins"));
    [config::xi_core_client_extras_dir(), config_dir]
        .into_iter()
        .flatten()
        .filter(|path| path.exists())
        .collect()
}

fn workspace_root() -> PathBuf {
    std::env::current_dir()
        .ok()
        .map(|cwd| crate::workspace_root::resolve_existing_workspace_root(&cwd).unwrap_or(cwd))
        .unwrap_or_else(|| PathBuf::from("."))
}

pub(crate) fn configured_discovery() -> DiscoveryOptions {
    let mut discovery = DiscoveryOptions::new();
    for (index, path) in configured_plugin_paths().iter().enumerate() {
        let kind = if index == 0 { RootKind::ClientExtra } else { RootKind::User };
        discovery.push_root(kind, path);
    }
    let workspace = workspace_root();
    discovery.push_root(RootKind::Workspace, workspace.join(".ee").join("plugins"));
    discovery.trust_workspace(crate::workspace_trust::workspace_path_is_trusted(&workspace))
}

/// Number of workspace plugin manifests under `<root>/.ee/plugins`. Used by
/// status surfaces to explain what workspace trust blocks or activates.
pub(crate) fn workspace_plugin_manifest_count(root: &Path) -> usize {
    let plugin_root = root.join(".ee").join("plugins");
    if plugin_root.join("manifest.toml").is_file() {
        return 1;
    }
    let Ok(entries) = std::fs::read_dir(&plugin_root) else {
        return 0;
    };
    entries
        .filter_map(Result::ok)
        .filter(|entry| entry.path().join("manifest.toml").is_file())
        .count()
}

fn plugin_host_config(workspace: &Path) -> serde_json::Value {
    serde_json::json!({
        "plugins": config::load_config(Some(workspace)).plugins_config_table(),
    })
}

fn diagnostics_manager(discovery: DiscoveryOptions) -> PluginManager {
    let workspace = workspace_root();
    let config_dir = config::xi_core_config_dir().unwrap_or_default();
    let config = PluginManagerConfig::new(HostKind::Editor, config_dir, workspace.clone())
        .with_discovery(discovery)
        .with_host_config(plugin_host_config(&workspace));
    PluginManager::new(Arc::new(DiagnosticsAdapter), config)
}

pub(crate) fn plugin_list_rows(manager: &PluginManager) -> Vec<PluginListRow> {
    let statuses = manager.status().plugins.into_iter().map(|status| (status.name.clone(), status));
    let statuses = statuses.collect::<std::collections::BTreeMap<_, _>>();
    let mut rows = manager
        .manifests()
        .iter()
        .map(|(name, manifest)| {
            let status = statuses.get(name);
            PluginListRow {
                name: name.clone(),
                version: manifest.version.clone(),
                runtime: manifest.kind.as_str().to_owned(),
                activation: plugin_activation_label(manifest),
                origin: status.and_then(|status| status.origin.clone()),
                health: status.map_or("loaded", |status| status.health.state.as_str()),
            }
        })
        .collect::<Vec<_>>();
    rows.sort_by(|left, right| left.name.cmp(&right.name));
    rows
}

fn include_test_plugin_root(path: &Path) -> bool {
    let test_process = cfg!(test) || std::env::var_os("EE_TEST_DISABLE_USER_PLUGINS").is_some();
    if !test_process {
        return true;
    }
    path.starts_with(std::env::temp_dir())
}

/// Discover plugins under `discovery` without executing them and return only
/// plugins that are currently available (`loaded` or `reloaded`).
pub(crate) fn available_plugins_with_discovery(
    discovery: DiscoveryOptions,
    workspace: &Path,
) -> Result<Vec<PluginListRow>, String> {
    let config_dir = config::xi_core_config_dir().unwrap_or_default();
    let config = PluginManagerConfig::new(HostKind::Editor, config_dir, workspace.to_path_buf())
        .with_discovery(discovery)
        .with_host_config(plugin_host_config(workspace));
    let mut manager = PluginManager::new(Arc::new(DiagnosticsAdapter), config);
    manager.load().map_err(|error| error.to_string())?;
    Ok(plugin_list_rows(&manager)
        .into_iter()
        .filter(|row| matches!(row.health, "loaded" | "reloaded"))
        .collect())
}

/// Return currently available plugins for `workspace` (skipping missing dirs,
/// blocked/untrusted plugins, and real user plugins during isolated tests).
pub(crate) fn available_plugins_for_workspace(
    workspace: &Path,
) -> Result<Vec<PluginListRow>, String> {
    let mut discovery = DiscoveryOptions::new();
    for (index, path) in configured_plugin_paths().iter().enumerate() {
        if !include_test_plugin_root(path) {
            continue;
        }
        let kind = if index == 0 { RootKind::ClientExtra } else { RootKind::User };
        discovery.push_root(kind, path);
    }
    let workspace_plugins = workspace.join(".ee").join("plugins");
    if workspace_plugins.exists() {
        discovery.push_root(RootKind::Workspace, workspace_plugins);
    }
    let discovery =
        discovery.trust_workspace(crate::workspace_trust::workspace_path_is_trusted(workspace));
    available_plugins_with_discovery(discovery, workspace)
}

fn print_diagnostics(manager: &PluginManager) {
    let diagnostics = manager.diagnostics();
    if diagnostics.is_empty() {
        return;
    }
    println!();
    println!("diagnostics");
    for diagnostic in diagnostics {
        let plugin = diagnostic.plugin.as_deref().unwrap_or("-");
        let origin = diagnostic
            .origin
            .as_ref()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| String::from("-"));
        println!(
            "  [{}/{}/{}] plugin={} origin={} {}",
            diagnostic.class.as_str(),
            diagnostic.code,
            diagnostic.phase.as_str(),
            plugin,
            origin,
            diagnostic.message
        );
    }
}

pub(crate) fn cmd_plugins_list() {
    let discovery = configured_discovery();
    let mut manager = diagnostics_manager(discovery);
    if let Err(error) = manager.load() {
        exit_cli_error_context("plugin discovery failed", &error);
    }

    println!("ee plugins list");
    println!("───────────────");

    let plugin_paths = configured_plugin_paths();
    if plugin_paths.is_empty() {
        println!("No plugin directories found.");
    } else {
        println!("plugin paths");
        for path in &plugin_paths {
            println!("  {}", path.display());
        }
    }

    let rows = plugin_list_rows(&manager);
    println!();
    if rows.is_empty() {
        println!("No plugins installed.");
    } else {
        println!("installed plugins");
        for row in &rows {
            println!(
                "  {}  [version={}] [runtime={}] [activation={}] [health={}]",
                row.name, row.version, row.runtime, row.activation, row.health
            );
            if let Some(origin) = &row.origin {
                println!("    manifest: {}", origin.display());
            }
        }
    }

    let diagnostics = manager.diagnostics().len();
    print_diagnostics(&manager);
    if diagnostics > 0 {
        std::process::exit(1);
    }
}

fn manifest_path(path: &Path) -> PathBuf {
    if path.is_dir() { path.join("manifest.toml") } else { path.to_path_buf() }
}

fn validate_manifest_file(path: &Path) -> Result<ManifestV2, PluginError> {
    let path = manifest_path(path);
    let raw = std::fs::read_to_string(&path)
        .map_err(|error| PluginError::Io { message: format!("{}: {error}", path.display()) })?;
    let value: toml::Value = toml::from_str(&raw)
        .map_err(|error| PluginError::Schema { message: format!("{}: {error}", path.display()) })?;
    let version = value.get("manifest_version").and_then(toml::Value::as_integer);
    if version != Some(i64::from(MANIFEST_VERSION)) {
        return Err(PluginError::Manifest(
            ee_plugin_api::manifest::ManifestError::UnsupportedVersion {
                found: version.and_then(|version| u32::try_from(version).ok()).unwrap_or(0),
                expected: MANIFEST_VERSION,
            },
        ));
    }
    let manifest: ManifestV2 = value
        .try_into()
        .map_err(|error| PluginError::Schema { message: format!("{}: {error}", path.display()) })?;
    manifest.validate()?;
    Ok(manifest)
}

pub(crate) fn cmd_plugins_validate(path: Option<&Path>) {
    let Some(path) = path else {
        let mut manager = diagnostics_manager(configured_discovery());
        if let Err(error) = manager.load() {
            exit_cli_error_context("plugin discovery failed", &error);
        }
        print_diagnostics(&manager);
        if manager.diagnostics().is_empty() {
            println!("All discovered plugin manifests are valid.");
        } else {
            std::process::exit(1);
        }
        return;
    };

    match validate_manifest_file(path) {
        Ok(manifest) => {
            println!("Plugin {} {} is valid.", manifest.name, manifest.version);
        }
        Err(error) => {
            exit_cli_error_context("invalid plugin manifest", &error);
        }
    }
}

pub(crate) fn cmd_plugins_schema(output: &Path) {
    let schema = serde_json::to_string_pretty(&manifest_schema()).expect("manifest schema");
    if let Some(parent) = output.parent()
        && let Err(error) = std::fs::create_dir_all(parent)
    {
        exit_cli_error_context(&format!("cannot create {}", parent.display()), &error);
    }
    if let Err(error) = std::fs::write(output, format!("{schema}\n")) {
        exit_cli_error_context(&format!("cannot write {}", output.display()), &error);
    }
    println!("Generated plugin manifest schema: {}", output.display());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::helpers::EnvVarGuard;
    use ee_plugin_runtime::HealthState;
    use tempfile::TempDir;

    fn write_manifest(dir: &Path, body: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("manifest.toml"), body).unwrap();
    }

    fn v2_manifest(name: &str) -> String {
        format!(
            "manifest_version = 2\nname = \"{name}\"\nversion = \"1.0.0\"\napi = \"ee-plugin/2\"\ntargets = [\"editor\"]\nkind = \"native\"\nentry = \"bin/{name}\"\n"
        )
    }

    #[test]
    fn list_rows_include_discovered_manifest() {
        let root = TempDir::new().unwrap();
        write_manifest(&root.path().join("demo"), &v2_manifest("demo"));
        // Wasm entries must end in `.wasm`; the runtime validates the suffix.
        write_manifest(
            &root.path().join("wasm"),
            &v2_manifest("wasm")
                .replace("kind = \"native\"", "kind = \"wasm\"")
                .replace("entry = \"bin/wasm\"", "entry = \"bin/wasm.wasm\""),
        );

        let mut manager =
            diagnostics_manager(DiscoveryOptions::new().with_root(RootKind::User, root.path()));
        manager.load().unwrap();
        let rows = plugin_list_rows(&manager);
        assert_eq!(rows.iter().map(|row| row.name.as_str()).collect::<Vec<_>>(), ["demo", "wasm"]);
        assert_eq!(rows[0].runtime, "native");
        assert_eq!(rows[1].runtime, "wasm");
        assert!(manager.diagnostics().is_empty());
    }

    #[test]
    fn validate_accepts_v2_manifest_and_rejects_v1() {
        let root = TempDir::new().unwrap();
        write_manifest(&root.path().join("valid"), &v2_manifest("valid"));
        write_manifest(
            &root.path().join("v1"),
            &format!(
                "manifest_version = {}\nname = \"old\"\nversion = \"0.1.0\"\nexec_path = \"bin/old\"\n",
                1
            ),
        );

        assert!(validate_manifest_file(&root.path().join("valid")).is_ok());
        let error = validate_manifest_file(&root.path().join("v1")).unwrap_err();
        assert!(matches!(
            error,
            PluginError::Manifest(ee_plugin_api::manifest::ManifestError::UnsupportedVersion {
                found: 1,
                ..
            })
        ));
    }

    #[test]
    fn blocked_workspace_plugin_surfaces_permission_diagnostic() {
        let workspace = TempDir::new().unwrap();
        let plugin_root = workspace.path().join(".ee/plugins/workspace-demo");
        write_manifest(&plugin_root, &v2_manifest("workspace-demo"));

        let discovery = DiscoveryOptions::new()
            .with_root(RootKind::Workspace, workspace.path().join(".ee/plugins"));
        let mut manager = diagnostics_manager(discovery);
        manager.load().unwrap();

        assert!(manager.diagnostics().iter().any(|diagnostic| {
            diagnostic.class == ee_plugin_api::error::ErrorClass::Permission
                && diagnostic.plugin.as_deref() == Some("workspace-demo")
        }));
        let rows = plugin_list_rows(&manager);
        assert_eq!(rows[0].health, HealthState::Blocked.as_str());
    }

    #[test]
    fn schema_output_is_current_manifest_schema() {
        let dir = TempDir::new().unwrap();
        let output = dir.path().join("plugin-manifest-v2.json");
        cmd_plugins_schema(&output);

        let written: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&output).unwrap()).unwrap();
        assert_eq!(written, manifest_schema());
    }

    #[test]
    fn plugin_host_config_reads_disabled_plugin_from_workspace_toml() {
        let workspace = TempDir::new().unwrap();
        std::fs::write(workspace.path().join(".ee.toml"), "[plugins.demo]\nenabled = false\n")
            .unwrap();

        let host = plugin_host_config(workspace.path());

        assert_eq!(host["plugins"]["demo"]["enabled"], false);
        assert!(host["plugins"]["demo"].get("config").is_none());
    }

    #[test]
    fn configured_paths_ignore_missing_directories() {
        let home = TempDir::new().unwrap();
        let _guard = EnvVarGuard::set("XDG_CONFIG_HOME", home.path());
        assert!(configured_plugin_paths().iter().all(|path| path.exists()));
    }

    #[test]
    fn available_plugins_hides_blocked_workspace_plugins() {
        let user_root = TempDir::new().unwrap();
        let workspace = TempDir::new().unwrap();
        write_manifest(&user_root.path().join("ready-plugin"), &v2_manifest("ready-plugin"));
        write_manifest(
            &workspace.path().join(".ee/plugins/blocked-plugin"),
            &v2_manifest("blocked-plugin"),
        );

        let discovery = DiscoveryOptions::new()
            .with_root(RootKind::User, user_root.path())
            .with_root(RootKind::Workspace, workspace.path().join(".ee/plugins"))
            .trust_workspace(false);

        let available = available_plugins_with_discovery(discovery, workspace.path()).unwrap();
        assert_eq!(
            available.iter().map(|row| row.name.as_str()).collect::<Vec<_>>(),
            vec!["ready-plugin"]
        );
    }
}

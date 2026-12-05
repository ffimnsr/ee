//! `ee do doctor` command.
use std::fmt::Write as _;
use std::path::PathBuf;

use super::language_cmd::print_language_query_diagnostics;
use super::*;

// ── Subcommand handlers ───────────────────────────────────────────────────────

pub(crate) fn doctor_report(config_path: Option<&PathBuf>) -> String {
    let mut report = String::new();
    writeln!(&mut report, "ee do doctor").unwrap();
    writeln!(&mut report, "─────────").unwrap();

    if let Some(explicit) = config_path {
        let status = if explicit.exists() { "found" } else { "not found" };
        writeln!(&mut report, "  --config {explicit:?}  [{status}]").unwrap();
    } else {
        let search_report = config::config_search_report(None);
        writeln!(&mut report, "  anchor {:?}", search_report.anchor).unwrap();
        writeln!(&mut report, "  layers (low -> high)").unwrap();
        for layer in search_report.layers {
            let status = if layer.loaded {
                "loaded"
            } else if layer.exists {
                "skipped"
            } else {
                "not found"
            };
            write!(&mut report, "  {:?}  [{}] [{}]", layer.path, layer.kind.label(), status)
                .unwrap();
            if let Some(root) = layer.root {
                write!(&mut report, " [root={root}]").unwrap();
            }
            if let Some(note) = layer.note {
                write!(&mut report, " {note}").unwrap();
            }
            writeln!(&mut report).unwrap();
        }
        if !search_report.editorconfig_applies {
            writeln!(
                &mut report,
                "  .editorconfig  [file-specific] [not evaluated without file path]"
            )
            .unwrap();
        }
    }

    writeln!(&mut report).unwrap();
    writeln!(&mut report, "  provider runtime settings").unwrap();
    let provider_lines = provider_runtime_lines(
        &config::load_config(config_path.map(PathBuf::as_path)).agents.servers,
    );
    if provider_lines.is_empty() {
        writeln!(&mut report, "  none").unwrap();
    } else {
        for line in provider_lines {
            writeln!(&mut report, "  {line}").unwrap();
        }
    }

    writeln!(&mut report).unwrap();
    writeln!(&mut report, "  legacy agent configuration").unwrap();
    let notes = legacy_agent_config_notes(dirs::config_dir().as_deref());
    if notes.is_empty() {
        writeln!(&mut report, "  none").unwrap();
    } else {
        for note in notes {
            writeln!(&mut report, "  {note}").unwrap();
        }
    }

    writeln!(&mut report).unwrap();
    writeln!(&mut report, "  log files").unwrap();
    for candidate in logs::discover_log_paths() {
        let status = if candidate.path.is_file() { "found" } else { "not found" };
        writeln!(&mut report, "  {:?}  [{}] [{}]", candidate.path, candidate.label, status)
            .unwrap();
    }

    report
}
pub(crate) fn terminal_sandbox_report() -> String {
    let probe = ee_sandbox::cached_probe();
    let mut report = format!("  terminal sandbox: {}\n", probe.summary());
    if cfg!(target_os = "linux") && !probe.available {
        report.push_str(
            "    Ubuntu 23.10+: install bubblewrap and the bwrap-userns-restrict AppArmor profile\n",
        );
    }
    if probe.setuid {
        report
            .push_str("    setuid bwrap is rejected; install the non-setuid bubblewrap package\n");
    }
    report
}

/// Deprecation notes for the out-of-band provider files that pre-date typed
/// `[agents.servers.<id>]` runtime settings. `config_dir` is the platform
/// config root (usually `$XDG_CONFIG_HOME`).
fn provider_runtime_lines(
    servers: &std::collections::BTreeMap<String, crate::config::AgentServerSettings>,
) -> Vec<String> {
    servers
        .iter()
        .filter_map(|(id, server)| {
            let runtime = &server.runtime;
            if runtime.is_empty() {
                return None;
            }
            let mut parts = Vec::new();
            if let Some(model) = &runtime.model {
                parts.push(format!("model={model}"));
            }
            if runtime.base_url.is_some() {
                // Never print the URL: a deliberately configured endpoint may
                // carry query data. Presence is enough for a health report.
                parts.push(String::from("base_url=set"));
            }
            if let Some(mode) = &runtime.compaction_mode {
                parts.push(format!("compaction={mode}"));
            }
            if runtime.timeout_ms.is_some()
                || runtime.headers_timeout_ms.is_some()
                || runtime.chunk_timeout_ms.is_some()
            {
                parts.push(String::from("timeouts=set"));
            }
            if runtime.retry_max_attempts.is_some()
                || runtime.retry_base_delay_ms.is_some()
                || runtime.retry_max_delay_ms.is_some()
            {
                parts.push(String::from("retry=set"));
            }
            Some(format!("provider {id}: {}", parts.join(" ")))
        })
        .collect()
}

fn legacy_agent_config_notes(config_dir: Option<&std::path::Path>) -> Vec<String> {
    let Some(directory) = config_dir else {
        return Vec::new();
    };
    let agents = directory.join("ee").join("agents");
    let mut notes = Vec::new();
    for (file, replacement) in [
        (
            ee_agent_protocol::provider_runtime::LEGACY_OPENCODE_CONFIG_FILE,
            "model, compaction_mode, timeouts, and retry settings",
        ),
        (
            ee_agent_protocol::provider_runtime::LEGACY_OPENROUTER_CONFIG_FILE,
            "model, base_url, compaction_mode, timeouts, and retry settings",
        ),
    ] {
        let path = agents.join(file);
        if path.exists() {
            notes.push(format!(
                "{} [deprecated] move {replacement} into typed [agents.servers.<id>] config",
                path.display()
            ));
        }
    }
    notes
}

pub(crate) fn cmd_doctor(config_path: Option<&PathBuf>) {
    print!("{}", doctor_report(config_path));
    print!("{}", terminal_sandbox_report());
    println!();
    print_language_query_diagnostics();
    println!();
    if legacy_agent_config_notes(dirs::config_dir().as_deref()).is_empty() {
        println!("No problems detected.");
    } else {
        println!("Deprecated agent configuration found; migrate it as shown above.");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_sandbox_report_names_the_backend() {
        let report = terminal_sandbox_report();
        assert!(report.contains("terminal sandbox:"));
        assert!(report.contains("bubblewrap") || report.contains("seatbelt"));
    }

    #[test]
    fn provider_runtime_lines_report_presence_without_endpoint_values() {
        let runtime = ee_agent_protocol::RuntimeOverrides {
            model: Some(String::from("gpt-test")),
            base_url: Some(String::from("https://proxy.test/v1?token=secret")),
            compaction_mode: Some(String::from("auto")),
            timeout_ms: Some(1000),
            retry_max_attempts: Some(2),
            ..Default::default()
        };
        let servers = std::collections::BTreeMap::from([(
            String::from("provider"),
            crate::config::AgentServerSettings {
                label: None,
                command: String::from("ee-agent-openrouter"),
                args: Vec::new(),
                env: Default::default(),
                cwd: None,
                protocol: crate::config::AgentProtocol::V1,
                mcp_servers: None,
                runtime,
            },
        )]);
        let lines = provider_runtime_lines(&servers);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("model=gpt-test"), "{}", lines[0]);
        assert!(lines[0].contains("base_url=set"), "{}", lines[0]);
        assert!(!lines[0].contains("token=secret"), "{}", lines[0]);
        assert!(lines[0].contains("timeouts=set"), "{}", lines[0]);
        assert!(lines[0].contains("retry=set"), "{}", lines[0]);
    }

    #[test]
    fn legacy_agent_config_notes_name_only_existing_files() {
        let temp = tempfile::tempdir().unwrap();
        let agents = temp.path().join("ee").join("agents");
        std::fs::create_dir_all(&agents).unwrap();
        assert!(legacy_agent_config_notes(Some(temp.path())).is_empty());

        let path = agents.join(ee_agent_protocol::provider_runtime::LEGACY_OPENCODE_CONFIG_FILE);
        std::fs::write(&path, "{}").unwrap();
        let notes = legacy_agent_config_notes(Some(temp.path()));
        assert_eq!(notes.len(), 1);
        assert!(notes[0].contains("deprecated"), "{}", notes[0]);
        assert!(notes[0].contains("agents.servers"), "{}", notes[0]);
    }
}

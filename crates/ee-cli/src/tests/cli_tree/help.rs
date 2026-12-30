use std::collections::BTreeMap;
use std::ffi::OsString;

use clap::{CommandFactory, Parser};
use xi_core_lib::runtime_loader::{RuntimeGrammarHealth, RuntimeHealthReport, RuntimeRoots};

const ROOT_COMMANDS: [&str; 12] = [
    "agent",
    "ask",
    "trust",
    "secrets",
    "config",
    "diff",
    "merge",
    "runtime",
    "plugins",
    "file",
    "doctor",
    "completions",
];

#[test]
fn root_help_groups_all_twelve_commands_with_usage_lines() {
    let help = crate::Cli::command().render_help().to_string();
    for section in ["Agent & AI:", "Editor & Workspace:", "Diagnostics & Shell:"] {
        assert!(help.contains(section), "missing grouped section {section}: {help}");
    }
    for usage in [
        "ee [OPTIONS] [FILE]...",
        "ee -a | ee agent",
        "ee ask [PROMPT...]",
        "ee <COMMAND> [ARGS...]",
        "ee -- <FILE>...",
    ] {
        assert!(help.contains(usage), "missing usage line {usage}: {help}");
    }
    for command in ROOT_COMMANDS {
        assert!(help.contains(command), "missing root command {command}: {help}");
    }
    assert!(!help.contains("ee do"), "removed `do` path leaked into root help: {help}");
    assert!(
        !help.lines().any(|line| line.trim_start().starts_with("do ")),
        "removed `do` row leaked into root help: {help}"
    );

    let mut cmd = crate::Cli::command();
    let agent_help =
        cmd.find_subcommand_mut("agent").expect("agent command").render_help().to_string();
    assert!(agent_help.contains("Usage:"), "child help must keep standard usage: {agent_help}");
    assert!(
        agent_help.contains("Commands:"),
        "child help must keep standard commands: {agent_help}"
    );
    assert!(agent_help.contains("Options:"), "child help must keep standard options: {agent_help}");
    assert!(
        !agent_help.contains("Agent & AI:"),
        "child help must not inherit the grouped root template: {agent_help}"
    );
}

#[test]
fn completions_cover_all_twelve_commands_without_do_subcommand() {
    for shell in [clap_complete::Shell::Bash, clap_complete::Shell::Zsh, clap_complete::Shell::Fish]
    {
        let mut cmd = crate::Cli::command();
        let mut bytes = Vec::new();
        clap_complete::generate(shell, &mut cmd, "ee", &mut bytes);
        let text = String::from_utf8(bytes).expect("completion script is UTF-8");
        for command in ROOT_COMMANDS {
            assert!(text.contains(command), "{shell:?} completion missing {command}: {text}");
        }
        assert!(
            !text.contains("cmd=\"ee__subcmd__do\"") && !text.contains("ee,do)"),
            "{shell:?} completion has removed do mapping: {text}"
        );
        assert!(
            !text.lines().any(|line| line.trim() == "(do)"),
            "{shell:?} completion has removed do case: {text}"
        );
        assert!(
            !text.lines().any(|line| {
                line.contains("__fish_ee_needs_command") && line.contains("-a \"do\"")
            }),
            "{shell:?} completion has removed do entry: {text}"
        );
        assert!(
            !text.contains("__fish_ee_using_subcommand do;"),
            "{shell:?} completion has removed do guard: {text}"
        );
    }
}

#[test]
fn bare_subcommand_collision_tip_is_returned_for_existing_cwd_paths() {
    for name in ["config", "file"] {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join(name), "existing path").unwrap();
        let args = [OsString::from("ee"), OsString::from(name)];
        let (error, tip) = crate::entry::parse_cli_with_collision_tip(&args, temp.path())
            .expect_err("bare nested subcommand fails");
        assert!(
            error.kind() == clap::error::ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
                || error.kind() == clap::error::ErrorKind::MissingSubcommand,
            "unexpected clap error kind: {:?}",
            error.kind()
        );
        let tip = tip.expect("existing CWD path produces a collision tip");
        assert!(
            tip.contains(&format!("'./{name}' exists here — open it in the editor with 'ee ./{name}' or 'ee -- {name}'")),
            "{tip}"
        );
    }
}

#[test]
fn bare_subcommand_collision_tip_is_omitted_without_path_or_with_extra_args() {
    let temp = tempfile::tempdir().unwrap();
    let args = [OsString::from("ee"), OsString::from("config")];
    let (_, tip) = crate::entry::parse_cli_with_collision_tip(&args, temp.path())
        .expect_err("bare nested subcommand fails");
    assert!(tip.is_none(), "missing CWD path must not produce a tip: {tip:?}");

    std::fs::write(temp.path().join("config"), "existing path").unwrap();
    let extra = [OsString::from("ee"), OsString::from("config"), OsString::from("schema")];
    let (_, tip) = crate::entry::parse_cli_with_collision_tip(&extra, temp.path())
        .expect_err("nested missing subcommand fails");
    assert!(tip.is_none(), "extra args must suppress the collision tip: {tip:?}");
}

fn authority_overview(
    directory: &std::path::Path,
) -> crate::effective_authority::EffectiveAuthority {
    let workspace = directory.join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let identity = crate::policy::WorkspaceIdentity::from_canonical_root_bytes(
        workspace.as_os_str().as_encoded_bytes(),
    );
    let settings = crate::config::AgentsSettings::default();
    let mcp_servers = BTreeMap::new();
    crate::effective_authority::collect(crate::effective_authority::AuthorityInputs {
        workspace: workspace.display().to_string(),
        identity,
        decision: None,
        session_trusted: false,
        terminal: false,
        terminal_unrestricted: false,
        effective_rules: &[],
        stored_mcp_grants: &[],
        settings: &settings,
        mcp_servers: &mcp_servers,
        legacy_acp_disabled: 0,
        sandbox_backend: String::from("sandbox"),
        sandbox_available: true,
        session_approvals: Vec::new(),
        active_modes: Vec::new(),
        process_classifier: crate::effective_authority::ClassifierMode::Off,
        store_path: directory.join("trust.toml"),
        workspace_secret_refs: 0,
        workspace_plugins: 0,
        workspace_grammar_overrides: 0,
        additional_workspace_dirs: 0,
    })
}

fn backticked_ee_commands(text: &str) -> Vec<String> {
    let mut commands = Vec::new();
    let mut remainder = text;
    while let Some(start) = remainder.find('`') {
        let after = &remainder[start + 1..];
        let Some(end) = after.find('`') else {
            break;
        };
        let token = &after[..end];
        if token.starts_with("ee ") {
            commands.push(token.to_string());
        }
        remainder = &after[end + 1..];
    }
    commands
}

#[test]
fn trust_and_runtime_guidance_commands_parse() {
    let temp = tempfile::tempdir().unwrap();
    let mut overview = authority_overview(temp.path());
    let mut trust_lines = crate::trust_status_cmd::guidance_lines(&overview);

    overview.trusted = true;
    overview.mcp_builtin_effective = false;
    overview.terminal = false;
    trust_lines.extend(crate::trust_status_cmd::guidance_lines(&overview));

    overview.mcp_builtin_effective = true;
    overview.terminal = true;
    overview.mcp_grants.push(crate::effective_authority::McpAuthorityGrant {
        server: String::from("atlas"),
        origin: "external",
        transport: String::from("stdio"),
        mode: "pinned",
        tools: 1,
        execute: false,
        terminal_unrestricted: false,
        stale: true,
        effective: true,
    });
    trust_lines.extend(crate::trust_status_cmd::guidance_lines(&overview));

    let mut commands = Vec::new();
    for line in &trust_lines {
        commands.extend(backticked_ee_commands(line));
    }

    let report = RuntimeHealthReport {
        requested_language: Some(String::from("rust")),
        requested_injection_language: None,
        file_path: None,
        detection_source: None,
        language_id: Some(String::from("rust")),
        display_name: Some(String::from("rust")),
        injection_match: None,
        asset_source: None,
        effective_runtime_root: None,
        grammar_path: None,
        grammar_status: RuntimeGrammarHealth::Missing,
        query_reports: Vec::new(),
        runtime_roots: RuntimeRoots::new("/bundle", "/user/ee", None),
    };
    let runtime_text = crate::render_runtime_report(&report);
    assert!(runtime_text.contains("install with: ee runtime install rust"), "{runtime_text}");
    let install = runtime_text
        .lines()
        .find_map(|line| line.strip_prefix("install with: "))
        .expect("missing runtime install guidance");
    commands.push(install.to_string());

    assert!(!commands.is_empty(), "expected rendered guidance commands");
    for command in commands {
        let argv = command.split_whitespace().map(str::to_string).collect::<Vec<_>>();
        assert!(
            crate::Cli::try_parse_from(argv.clone()).is_ok(),
            "guidance command must parse: {command:?}"
        );
    }
}

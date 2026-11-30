use std::env;
use std::fs;
use std::path::PathBuf;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use clap::{CommandFactory, Parser};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use serde_json::{Value, json};
use xi_core_lib::runtime_loader::{
    RuntimeGrammarHealth, RuntimeHealthReport, RuntimeInjectionMatch,
    RuntimeLanguageDetectionSource, RuntimeQueryHealth, RuntimeQueryHealthReport, RuntimeQueryKind,
    RuntimeRoots,
};

use crate::app::{App, Mode};
use crate::backend::BackendEvent;
use crate::buffer::BufferManager;
use crate::picker::PickerKind;
use crate::tests::helpers::*;

#[test]
fn agent_trust_grant_persists_host_local_read_and_git_rules() {
    let state = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let store = crate::policy::TrustStore::at(state.path(), workspace.path()).unwrap();

    let document = crate::grant_agent_trust_profiles_at(
        &store,
        crate::policy::clock::fixture_now(),
        crate::ALL_AGENT_TRUST_PROFILES,
    )
    .unwrap();
    assert!(document.workspace_enabled);
    assert!(store.path().starts_with(state.path().join("trust")));
    assert!(!store.path().starts_with(workspace.path()));

    let read_rules = document
        .rules
        .iter()
        .filter_map(|rule| match rule {
            crate::policy::TrustRule::McpReadProfile(rule) => Some(rule),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(read_rules.len(), 2);
    assert!(read_rules.iter().any(|rule| rule.transport_identity == "stdio:ee --mcp-proxy"));
    assert!(read_rules.iter().any(|rule| rule.transport_identity == "acp:ee"));
    assert!(read_rules.iter().all(|rule| {
        rule.server == "ee"
            && rule.tool_schema_version == crate::policy::EE_MCP_SAFE_READ_TOOL_SCHEMA_VERSION
            && rule.profile == crate::policy::EE_MCP_SAFE_READ_PROFILE
    }));
    for profile in ["git_readonly", crate::policy::TERMINAL_READONLY_PROFILE] {
        assert!(
            document.rules.iter().any(|rule| {
                matches!(rule, crate::policy::TrustRule::Profile(rule) if rule.profile == profile)
            }),
            "missing {profile} grant"
        );
    }
}

#[test]
fn agent_trust_profiles_are_selective_and_revocable() {
    let state = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let store = crate::policy::TrustStore::at(state.path(), workspace.path()).unwrap();
    let now = crate::policy::clock::fixture_now();

    let terminal = crate::grant_agent_trust_profiles_at(
        &store,
        now,
        &[crate::AgentTrustProfile::TerminalReadonly],
    )
    .unwrap();
    assert!(terminal.workspace_enabled);
    assert!(terminal.rules.iter().any(|rule| {
        matches!(rule, crate::policy::TrustRule::Profile(rule)
            if rule.profile == crate::policy::TERMINAL_READONLY_PROFILE)
    }));
    assert!(!terminal.rules.iter().any(|rule| {
        matches!(rule, crate::policy::TrustRule::Profile(rule) if rule.profile == "git_readonly")
    }));
    assert!(
        !terminal
            .rules
            .iter()
            .any(|rule| matches!(rule, crate::policy::TrustRule::McpReadProfile(_)))
    );

    assert_eq!(
        crate::revoke_agent_trust_profiles_at(
            &store,
            now,
            &[crate::AgentTrustProfile::TerminalReadonly],
        )
        .unwrap(),
        1
    );
    let after_revoke = store.load_at(now).unwrap();
    assert!(after_revoke.workspace_enabled, "revoke keeps the workspace gate for other rules");
    assert!(after_revoke.rules.is_empty());

    let mcp =
        crate::grant_agent_trust_profiles_at(&store, now, &[crate::AgentTrustProfile::McpSafeRead])
            .unwrap();
    assert_eq!(
        mcp.rules
            .iter()
            .filter(|rule| matches!(rule, crate::policy::TrustRule::McpReadProfile(_)))
            .count(),
        2
    );
    assert_eq!(
        crate::revoke_agent_trust_profiles_at(
            &store,
            now,
            &[crate::AgentTrustProfile::McpSafeRead],
        )
        .unwrap(),
        2
    );
}

#[test]
fn cli_restore_session_flag_parses() {
    let cli = crate::Cli::try_parse_from(["ee", "--restore-session"]).unwrap();

    assert!(cli.restore_session);
    assert!(cli.files.is_empty());
    assert!(cli.command.is_none());
}

#[test]
fn cli_utility_commands_live_under_do() {
    let cli = crate::Cli::try_parse_from(["ee", "do", "doctor"]).unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do { command: crate::DoCommands::Doctor })
    ));

    let cli = crate::Cli::try_parse_from(["ee", "do", "config", "show"]).unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Config { command: crate::ConfigCommands::Show }
        })
    ));

    let cli = crate::Cli::try_parse_from(["ee", "do", "config", "init"]).unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Config {
                command: crate::ConfigCommands::Init { global: false }
            }
        })
    ));

    let cli = crate::Cli::try_parse_from(["ee", "do", "config", "init", "--global"]).unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Config {
                command: crate::ConfigCommands::Init { global: true }
            }
        })
    ));

    let cli = crate::Cli::try_parse_from(["ee", "do", "config", "get", "--global", "wrap_lines"])
        .unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Config { command: crate::ConfigCommands::Get { .. } }
        })
    ));

    let cli = crate::Cli::try_parse_from([
        "ee",
        "do",
        "config",
        "set",
        "--local",
        "lsp.servers.rust.command",
        "rust-analyzer",
    ])
    .unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Config { command: crate::ConfigCommands::Set { .. } }
        })
    ));

    let cli = crate::Cli::try_parse_from(["ee", "do", "agent", "shell"]).unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Agent { command: crate::AgentCommands::Shell }
        })
    ));

    let cli = crate::Cli::try_parse_from([
        "ee",
        "do",
        "agent",
        "harness",
        "improve",
        "--workspace",
        ".",
        "--prompt",
        "do the task",
        "--k",
        "2",
        "--mode",
        "sequential",
        "--dry-run",
    ])
    .unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Agent {
                command: crate::AgentCommands::Harness {
                    command: crate::HarnessCommands::Improve(args)
                }
            }
        }) if args.k == 2
            && args.dry_run
            && args.mode == crate::HarnessModeArg::Sequential
    ));

    let cli = crate::Cli::try_parse_from([
        "ee",
        "do",
        "agent",
        "harness",
        "improve",
        "--prompt",
        "do the task",
        "--reflection",
        "decline",
    ])
    .unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Agent {
                command: crate::AgentCommands::Harness {
                    command: crate::HarnessCommands::Improve(args)
                }
            }
        }) if args.reflection == crate::args::ReflectionChoiceArg::Decline
            && !args.no_reflect
    ));

    let cli = crate::Cli::try_parse_from([
        "ee",
        "do",
        "agent",
        "harness",
        "improve",
        "--prompt",
        "do the task",
        "--no-reflect",
    ])
    .unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Agent {
                command: crate::AgentCommands::Harness {
                    command: crate::HarnessCommands::Improve(args)
                }
            }
        }) if args.no_reflect
            && args.reflection == crate::args::ReflectionChoiceArg::Accept
    ));
    assert!(
        crate::Cli::try_parse_from([
            "ee",
            "do",
            "agent",
            "harness",
            "improve",
            "--prompt",
            "do the task",
            "--yes",
        ])
        .is_err(),
        "improve no longer accepts --yes; adoption owns it"
    );

    let cli = crate::Cli::try_parse_from([
        "ee",
        "do",
        "agent",
        "harness",
        "adopt",
        "--run-root",
        "/tmp/run",
        "--workspace",
        ".",
        "--dry-run",
        "--include-memories",
    ])
    .unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Agent {
                command: crate::AgentCommands::Harness {
                    command: crate::HarnessCommands::Adopt(args)
                }
            }
        }) if args.run_root.as_deref() == Some(std::path::Path::new("/tmp/run"))
            && args.dry_run
            && args.include_memories
            && !args.yes
    ));
    assert!(
        crate::Cli::try_parse_from([
            "ee",
            "do",
            "agent",
            "harness",
            "adopt",
            "--run-root",
            "/tmp/run",
            "--experience",
            "rust/1",
        ])
        .is_err(),
        "adopt takes one source"
    );

    let cli = crate::Cli::try_parse_from([
        "ee",
        "do",
        "agent",
        "harness",
        "sweep",
        "--tasks",
        "tasks.json",
        "--k",
        "2",
        "--mode",
        "sequential",
        "--workers",
        "3",
        "--run-root",
        "/tmp/run",
        "--library-root",
        "/tmp/lib",
        "--no-reflect",
        "--dry-run",
    ])
    .unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Agent {
                command: crate::AgentCommands::Harness {
                    command: crate::HarnessCommands::Sweep(args)
                }
            }
        }) if args.k == 2
            && args.mode == crate::HarnessModeArg::Sequential
            && args.workers == 3
            && args.no_reflect
            && args.dry_run
            && args.library_root.as_deref() == Some(std::path::Path::new("/tmp/lib"))
    ));

    let cli = crate::Cli::try_parse_from(["ee", "do", "agent", "trust", "grant"]).unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Agent {
                command: crate::AgentCommands::Trust {
                    command: crate::AgentTrustCommands::Grant { profiles }
                }
            }
        }) if profiles.is_empty()
    ));

    let cli = crate::Cli::try_parse_from([
        "ee",
        "do",
        "agent",
        "trust",
        "grant",
        "--profile",
        "terminal_readonly",
        "--profile",
        "git_readonly",
    ])
    .unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Agent {
                command: crate::AgentCommands::Trust {
                    command: crate::AgentTrustCommands::Grant { profiles }
                }
            }
        }) if profiles == vec![
            crate::AgentTrustProfile::TerminalReadonly,
            crate::AgentTrustProfile::GitReadonly,
        ]
    ));

    let cli = crate::Cli::try_parse_from([
        "ee",
        "do",
        "agent",
        "trust",
        "revoke",
        "--profile",
        "terminal_readonly",
    ])
    .unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Agent {
                command: crate::AgentCommands::Trust {
                    command: crate::AgentTrustCommands::Revoke { profiles }
                }
            }
        }) if profiles == vec![crate::AgentTrustProfile::TerminalReadonly]
    ));
    assert!(crate::Cli::try_parse_from(["ee", "do", "agent", "trust", "revoke"]).is_err());

    let cli = crate::Cli::try_parse_from([
        "ee", "do", "agent", "trust", "mcp", "grant", "--server", "ee", "--yolo",
    ])
    .unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Agent {
                command: crate::AgentCommands::Trust {
                    command: crate::AgentTrustCommands::Mcp {
                        command: crate::McpTrustCommands::Grant { yolo: true, .. }
                    }
                }
            }
        })
    ));

    let cli = crate::Cli::try_parse_from([
        "ee", "do", "agent", "trust", "mcp", "tools", "--server", "atlas", "--json",
    ])
    .unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Agent {
                command: crate::AgentCommands::Trust {
                    command: crate::AgentTrustCommands::Mcp {
                        command: crate::McpTrustCommands::Tools { server, json }
                    }
                }
            }
        }) if server == "atlas" && json
    ));

    let cli = crate::Cli::try_parse_from([
        "ee",
        "do",
        "agent",
        "trust",
        "mcp",
        "grant",
        "--server",
        "atlas",
        "--read",
        "query_graph",
        "--create",
        "save_note",
        "--write",
        "edit_note",
        "--delete",
        "forget_note",
        "--execute-tool",
        "run_command",
    ])
    .unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Agent {
                command: crate::AgentCommands::Trust {
                    command: crate::AgentTrustCommands::Mcp {
                        command: crate::McpTrustCommands::Grant {
                            server,
                            read,
                            create,
                            write,
                            delete,
                            execute_tool,
                            ..
                        }
                    }
                }
            }
        }) if server == "atlas"
            && read == vec!["query_graph"]
            && create == vec!["save_note"]
            && write == vec!["edit_note"]
            && delete == vec!["forget_note"]
            && execute_tool == vec!["run_command"]
    ));

    let cli = crate::Cli::try_parse_from([
        "ee",
        "do",
        "agent",
        "trust",
        "mcp",
        "grant",
        "--server",
        "atlas",
        "--yolo",
        "--read",
        "query_graph",
    ])
    .unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Agent {
                command: crate::AgentCommands::Trust {
                    command: crate::AgentTrustCommands::Mcp {
                        command: crate::McpTrustCommands::Grant { yolo, read, .. }
                    }
                }
            }
        }) if yolo && read == vec!["query_graph"]
    ));

    assert!(
        crate::Cli::try_parse_from([
            "ee",
            "do",
            "agent",
            "trust",
            "mcp",
            "grant",
            "--server",
            "atlas",
            "--yolo",
            "--write",
            "save_note",
        ])
        .is_err(),
        "--yolo cannot be combined with tier flags"
    );

    let cli = crate::Cli::try_parse_from([
        "ee",
        "do",
        "agent",
        "trust",
        "workspace",
        "grant",
        "--execute",
    ])
    .unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Agent {
                command: crate::AgentCommands::Trust {
                    command: crate::AgentTrustCommands::Workspace {
                        command: crate::WorkspaceTrustCommands::Grant {
                            execute: true,
                            yolo: false,
                        }
                    }
                }
            }
        })
    ));

    let cli =
        crate::Cli::try_parse_from(["ee", "do", "agent", "trust", "workspace", "status"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Agent {
                command: crate::AgentCommands::Trust {
                    command: crate::AgentTrustCommands::Workspace {
                        command: crate::WorkspaceTrustCommands::Status
                    }
                }
            }
        })
    ));

    let cli =
        crate::Cli::try_parse_from(["ee", "do", "agent", "trust", "workspace", "grant", "--yolo"])
            .unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Agent {
                command: crate::AgentCommands::Trust {
                    command: crate::AgentTrustCommands::Workspace {
                        command: crate::WorkspaceTrustCommands::Grant {
                            execute: false,
                            yolo: true,
                        }
                    }
                }
            }
        })
    ));

    let cli = crate::Cli::try_parse_from([
        "ee",
        "do",
        "agent",
        "trust",
        "workspace",
        "revoke",
        "--execute",
    ])
    .unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Agent {
                command: crate::AgentCommands::Trust {
                    command: crate::AgentTrustCommands::Workspace {
                        command: crate::WorkspaceTrustCommands::Revoke { execute: true }
                    }
                }
            }
        })
    ));

    let cli = crate::Cli::try_parse_from([
        "ee", "do", "agent", "trust", "mcp", "grant", "--server", "ee",
    ])
    .unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Agent {
                command: crate::AgentCommands::Trust {
                    command: crate::AgentTrustCommands::Mcp {
                        command: crate::McpTrustCommands::Grant { server, .. }
                    }
                }
            }
        }) if server == "ee"
    ));
    assert!(crate::Cli::try_parse_from(["ee", "do", "agent", "trust", "mcp", "grant"]).is_err());

    let cli = crate::Cli::try_parse_from([
        "ee",
        "do",
        "agent",
        "trust",
        "mcp",
        "grant",
        "--server",
        "ee",
        "--transport",
        "acp",
    ])
    .unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Agent {
                command: crate::AgentCommands::Trust {
                    command: crate::AgentTrustCommands::Mcp {
                        command: crate::McpTrustCommands::Grant {
                            transport: crate::McpTrustTransport::Acp,
                            ..
                        }
                    }
                }
            }
        })
    ));

    let cli = crate::Cli::try_parse_from([
        "ee",
        "do",
        "agent",
        "trust",
        "mcp",
        "revoke",
        "--server",
        "ee",
        "--execute",
    ])
    .unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Agent {
                command: crate::AgentCommands::Trust {
                    command: crate::AgentTrustCommands::Mcp {
                        command: crate::McpTrustCommands::Revoke { execute: true, .. }
                    }
                }
            }
        })
    ));
    assert!(
        crate::Cli::try_parse_from(["ee", "do", "trust", "status"]).is_err(),
        "top-level do trust alias must be removed"
    );
    assert!(
        crate::Cli::try_parse_from(["ee", "do", "mcp", "trust", "status"]).is_err(),
        "top-level do mcp alias must be removed"
    );

    let cli = crate::Cli::try_parse_from([
        "ee",
        "do",
        "agent",
        "mcp",
        "add",
        "--id",
        "demo",
        "--command",
        "demo-server",
        "--arg",
        "serve",
    ])
    .unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Agent {
                command: crate::AgentCommands::Mcp {
                    command: crate::AgentMcpCommands::Add(args)
                }
            }
        }) if args.id == "demo" && args.command.as_deref() == Some("demo-server")
    ));

    let cli = crate::Cli::try_parse_from(["ee", "do", "agent", "mcp", "list"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Agent {
                command: crate::AgentCommands::Mcp { command: crate::AgentMcpCommands::List(_) }
            }
        })
    ));

    let cli =
        crate::Cli::try_parse_from(["ee", "do", "agent", "mcp", "rm", "--id", "demo"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Agent {
                command: crate::AgentCommands::Mcp {
                    command: crate::AgentMcpCommands::Rm(args)
                }
            }
        }) if args.id == "demo"
    ));

    let cli = crate::Cli::try_parse_from(["ee", "do", "agent", "serve-mcp"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Agent { command: crate::AgentCommands::ServeMcp { .. } }
        })
    ));

    let cli = crate::Cli::try_parse_from(["ee", "do", "plugins", "list"]).unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Plugins { command: crate::PluginCommands::List }
        })
    ));

    let cli = crate::Cli::try_parse_from(["ee", "do", "plugins", "ls"]).unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Plugins { command: crate::PluginCommands::List }
        })
    ));

    let cli =
        crate::Cli::try_parse_from(["ee", "do", "plugins", "validate", "plugins/demo"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Plugins {
                command: crate::PluginCommands::Validate { path: Some(path) }
            }
        }) if path == std::path::Path::new("plugins/demo")
    ));

    let cli = crate::Cli::try_parse_from(["ee", "do", "plugins", "schema"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Plugins { command: crate::PluginCommands::Schema { .. } }
        })
    ));

    let cli =
        crate::Cli::try_parse_from(["ee", "do", "language", "list", "--dir", "sample"]).unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Language { command: crate::LanguageCommands::List { .. } }
        })
    ));

    let cli = crate::Cli::try_parse_from([
        "ee",
        "do",
        "runtime",
        "--file",
        "sample.rs",
        "--language",
        "rust",
    ])
    .unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do { command: crate::DoCommands::Runtime { command: None, .. } })
    ));

    let cli = crate::Cli::try_parse_from([
        "ee",
        "do",
        "runtime",
        "fetch",
        "--all",
        "--source-root",
        "target/runtime-sources",
    ])
    .unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Runtime {
                command: Some(crate::RuntimeCommands::Fetch {
                    all: true,
                    trust_workspace: false,
                    ..
                }),
                ..
            }
        })
    ));

    let cli =
        crate::Cli::try_parse_from(["ee", "do", "runtime", "fetch", "--all", "--trust-workspace"])
            .unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Runtime {
                command: Some(crate::RuntimeCommands::Fetch {
                    all: true,
                    trust_workspace: true,
                    ..
                }),
                ..
            }
        })
    ));

    let cli = crate::Cli::try_parse_from([
        "ee",
        "do",
        "runtime",
        "build",
        "--language",
        "rust",
        "--output-root",
        "target/runtime",
        "--skip-load",
    ])
    .unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Runtime {
                command: Some(crate::RuntimeCommands::Build {
                    skip_load: true,
                    trust_workspace: false,
                    ..
                }),
                ..
            }
        })
    ));

    let cli = crate::Cli::try_parse_from([
        "ee",
        "do",
        "runtime",
        "build",
        "--language",
        "rust",
        "--trust-workspace",
    ])
    .unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Runtime {
                command: Some(crate::RuntimeCommands::Build { trust_workspace: true, .. }),
                ..
            }
        })
    ));

    let cli = crate::Cli::try_parse_from([
        "ee",
        "do",
        "runtime",
        "install",
        "python",
        "--pack",
        "pack.tar.gz",
        "--sha256",
        "abc",
        "--force",
    ])
    .unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Runtime {
                command: Some(crate::RuntimeCommands::Install {
                    all: false,
                    force: true,
                    ref languages,
                    ..
                }),
                ..
            }
        }) if languages == &[String::from("python")]
    ));

    let cli = crate::Cli::try_parse_from(["ee", "do", "runtime", "install", "--all"]).unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Runtime {
                command: Some(crate::RuntimeCommands::Install { all: true, .. }),
                ..
            }
        })
    ));

    let cli =
        crate::Cli::try_parse_from(["ee", "do", "validate", "--config", "custom.ee.toml"]).unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do { command: crate::DoCommands::Validate { .. } })
    ));

    let cli = crate::Cli::try_parse_from(["ee", "do", "completions", "bash"]).unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do { command: crate::DoCommands::Completions { .. } })
    ));

    let cli = crate::Cli::try_parse_from(["ee", "do", "file", "line-check", "sample.txt"]).unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::File { command: crate::FileCommands::LineCheck { .. } }
        })
    ));

    let cli =
        crate::Cli::try_parse_from(["ee", "do", "file", "head", "-n", "3", "sample.txt"]).unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::File {
                command: crate::FileCommands::Head { lines: 3, .. }
            }
        })
    ));

    let cli = crate::Cli::try_parse_from(["ee", "do", "file", "tail", "sample.txt"]).unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::File {
                command: crate::FileCommands::Tail { lines: 10, .. }
            }
        })
    ));

    let cli =
        crate::Cli::try_parse_from(["ee", "do", "secrets", "set", "api-key", "--stdin"]).unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Secrets {
                command: crate::SecretsCommands::Set { stdin: true, .. }
            }
        })
    ));

    let cli =
        crate::Cli::try_parse_from(["ee", "do", "secrets", "get", "api-key", "--force"]).unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Secrets {
                command: crate::SecretsCommands::Get { force: true, .. }
            }
        })
    ));

    let cli = crate::Cli::try_parse_from(["ee", "do", "secrets", "list"]).unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Secrets { command: crate::SecretsCommands::List }
        })
    ));

    let cli = crate::Cli::try_parse_from(["ee", "do", "secrets", "delete", "api-key"]).unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Secrets { command: crate::SecretsCommands::Delete { .. } }
        })
    ));

    let cli = crate::Cli::try_parse_from(["ee", "do", "secrets", "status"]).unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Secrets { command: crate::SecretsCommands::Status }
        })
    ));
}

#[test]
fn cli_long_version_includes_build_metadata() {
    let command = crate::Cli::command();
    let long_version = command.get_long_version().expect("long version missing");

    assert!(long_version.starts_with(env!("CARGO_PKG_VERSION")));
    assert!(long_version.contains("git "));
    assert!(long_version.contains("commit "));
    assert!(long_version.contains("built "));
    assert!(long_version.contains("profile "));
    assert!(long_version.contains("rustc "));
}

#[test]
fn cli_allows_utility_names_as_file_paths() {
    let cli = crate::Cli::try_parse_from(["ee", "doctor", "validate", "completions"]).unwrap();

    assert!(cli.command.is_none());
    assert_eq!(cli.files, ["doctor", "validate", "completions"].map(PathBuf::from));
}

#[test]
fn discover_log_paths_lists_editor_and_plugin_candidates_for_doctor() {
    let _cwd_lock = cwd_test_lock().lock().unwrap();
    let _cwd_guard = CurrentDirGuard::capture();
    let temp = tempfile::tempdir().unwrap();
    let state_home = temp.path().join("state-home");
    let editor_override = temp.path().join("custom-editor.log");
    let plugin_override = temp.path().join("custom-plugin.log");
    env::set_current_dir(temp.path()).unwrap();
    let _editor_guard = EnvVarGuard::set("EE_EDITOR_LOG", &editor_override);
    let _plugin_guard = EnvVarGuard::set("EE_PLUGIN_LOG", &plugin_override);
    let _state_guard = EnvVarGuard::set("XDG_STATE_HOME", &state_home);

    let paths = crate::logs::discover_log_paths()
        .into_iter()
        .map(|candidate| (candidate.label, candidate.path))
        .collect::<Vec<_>>();

    assert!(paths.contains(&("editor", editor_override.clone())));
    assert!(paths.contains(&("plugin", plugin_override.clone())));
    assert!(paths.contains(&("editor", temp.path().join("ee.log"))));
    assert!(paths.contains(&("editor", temp.path().join("editor.log"))));
    assert!(paths.contains(&("plugin", temp.path().join("xi-lsp-plugin.log"))));
    assert!(paths.contains(&("editor", state_home.join("ee").join("editor.log"))));
    assert!(paths.contains(&("plugin", state_home.join("ee").join("xi-lsp-plugin.log"))));
}

#[cfg(unix)]
#[test]
fn discover_log_paths_prefers_logical_cwd_paths_when_overrides_live_in_cwd() {
    use std::os::unix::fs::symlink;

    let _cwd_lock = cwd_test_lock().lock().unwrap();
    let _cwd_guard = CurrentDirGuard::capture();
    let temp = tempfile::tempdir().unwrap();
    let real_cwd = temp.path().join("real-cwd");
    let alias_cwd = temp.path().join("alias-cwd");
    let state_home = temp.path().join("state-home");
    fs::create_dir_all(&real_cwd).unwrap();
    symlink(&real_cwd, &alias_cwd).unwrap();
    env::set_current_dir(&alias_cwd).unwrap();

    let editor_override = alias_cwd.join("custom-editor.log");
    let plugin_override = alias_cwd.join("custom-plugin.log");
    let _editor_guard = EnvVarGuard::set("EE_EDITOR_LOG", &editor_override);
    let _plugin_guard = EnvVarGuard::set("EE_PLUGIN_LOG", &plugin_override);
    let _state_guard = EnvVarGuard::set("XDG_STATE_HOME", &state_home);

    let paths = crate::logs::discover_log_paths()
        .into_iter()
        .map(|candidate| (candidate.label, candidate.path))
        .collect::<Vec<_>>();

    assert!(paths.contains(&("editor", alias_cwd.join("ee.log"))));
    assert!(!paths.contains(&("editor", real_cwd.join("ee.log"))));
    assert_eq!(
        paths.iter().filter(|(label, path)| *label == "editor" && path.ends_with("ee.log")).count(),
        1
    );
}

#[test]
fn doctor_report_adds_blank_line_before_log_files() {
    let report = crate::doctor_report(Some(&PathBuf::from("custom.toml")));

    assert!(report.contains("[not found]\n\n  log files\n"));
}

#[test]
fn file_line_check_reuses_streaming_vlf_counter() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("sample.txt");
    fs::write(&path, "alpha\nbeta\ngamma\n").unwrap();

    let count = crate::count_file_line_feeds(&path).unwrap();

    assert_eq!(count, 3);
}

#[test]
fn file_line_check_matches_wc_lf_semantics_without_trailing_newline() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("sample.txt");
    fs::write(&path, "alpha\nbeta\ngamma").unwrap();

    let count = crate::count_file_line_feeds(&path).unwrap();

    assert_eq!(count, 2);
}

#[test]
fn file_head_reads_first_requested_lines() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("sample.txt");
    fs::write(&path, "alpha\nbeta\ngamma\ndelta\n").unwrap();

    let head = crate::read_file_head(&path, 2).unwrap();

    assert_eq!(head, "alpha\nbeta\n");
}

#[test]
fn file_head_keeps_partial_last_line_without_trailing_newline() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("sample.txt");
    fs::write(&path, "alpha\nbeta\ngamma").unwrap();

    let head = crate::read_file_head(&path, 3).unwrap();

    assert_eq!(head, "alpha\nbeta\ngamma");
}

#[test]
fn runtime_report_renders_resolution_and_query_health() {
    let report = RuntimeHealthReport {
        requested_language: Some(String::from("C++")),
        requested_injection_language: None,
        file_path: Some(PathBuf::from("sample.rs")),
        detection_source: Some(RuntimeLanguageDetectionSource::Explicit),
        language_id: Some(String::from("C++")),
        display_name: Some(String::from("C++")),
        injection_match: None,
        asset_source: None,
        effective_runtime_root: Some(PathBuf::from("/runtime")),
        grammar_path: Some(PathBuf::from("/runtime/grammars/libtree-sitter-rust.so")),
        grammar_status: RuntimeGrammarHealth::Loaded,
        query_reports: vec![
            RuntimeQueryHealthReport {
                kind: RuntimeQueryKind::Highlights,
                status: RuntimeQueryHealth::Loaded,
                source_paths: vec![PathBuf::from("/runtime/queries/Rust/highlights.scm")],
            },
            RuntimeQueryHealthReport {
                kind: RuntimeQueryKind::Indents,
                status: RuntimeQueryHealth::Missing,
                source_paths: Vec::new(),
            },
        ],
        runtime_roots: RuntimeRoots::new(
            "/bundle",
            "/user/ee",
            Some(PathBuf::from("/workspace/.ee")),
        ),
    };

    let rendered = crate::render_runtime_report(&report);
    assert!(rendered.contains("requested language: cpp"));
    assert!(rendered.contains("resolved language: cpp [cpp] via explicit"));
    assert!(rendered.contains("grammar: loaded"));
    assert!(rendered.contains("highlights  loaded"));
    assert!(rendered.contains("indents     missing"));
    assert!(rendered.contains("effective runtime root: /runtime"));
}

#[test]
fn runtime_report_exit_code_classifies_runtime_failures() {
    let mut healthy = RuntimeHealthReport {
        requested_language: Some(String::from("rust")),
        requested_injection_language: None,
        file_path: None,
        detection_source: Some(RuntimeLanguageDetectionSource::Explicit),
        language_id: Some(String::from("rust")),
        display_name: Some(String::from("rust")),
        injection_match: None,
        asset_source: None,
        effective_runtime_root: None,
        grammar_path: None,
        grammar_status: RuntimeGrammarHealth::Loaded,
        query_reports: Vec::new(),
        runtime_roots: RuntimeRoots::new("/bundle", "/user/ee", None),
    };
    assert_eq!(crate::runtime_report_exit_code(&healthy), 0);

    healthy.language_id = None;
    assert_eq!(crate::runtime_report_exit_code(&healthy), crate::EXIT_RUNTIME_CONFIG_MERGE);

    healthy.language_id = Some(String::from("rust"));
    healthy.grammar_status = RuntimeGrammarHealth::Missing;
    assert_eq!(crate::runtime_report_exit_code(&healthy), crate::EXIT_RUNTIME_ASSET);

    healthy.grammar_status = RuntimeGrammarHealth::Loaded;
    healthy.query_reports = vec![RuntimeQueryHealthReport {
        kind: RuntimeQueryKind::Highlights,
        status: RuntimeQueryHealth::Missing,
        source_paths: Vec::new(),
    }];
    assert_eq!(crate::runtime_report_exit_code(&healthy), crate::EXIT_RUNTIME_ASSET);
}

#[test]
fn runtime_report_renders_injection_resolution() {
    let report = RuntimeHealthReport {
        requested_language: None,
        requested_injection_language: Some(String::from("tsx")),
        file_path: None,
        detection_source: None,
        language_id: Some(String::from("C#")),
        display_name: Some(String::from("C#")),
        injection_match: Some(RuntimeInjectionMatch {
            canonical_id: String::from("C#"),
            display_name: String::from("C#"),
        }),
        asset_source: None,
        effective_runtime_root: None,
        grammar_path: None,
        grammar_status: RuntimeGrammarHealth::Loaded,
        query_reports: Vec::new(),
        runtime_roots: RuntimeRoots::new("/bundle", "/user/ee", None),
    };

    let rendered = crate::render_runtime_report(&report);
    assert!(rendered.contains("requested injection language: tsx"));
    assert!(rendered.contains("injection language: csharp [csharp]"));
}

#[test]
fn runtime_languages_report_renders_effective_rows() {
    let row = crate::EffectiveRuntimeLanguageRow {
        canonical_id: String::from("C#"),
        display_name: String::from("C#"),
        asset_source: String::from("Bundled"),
        fetch_status: String::from("bundled"),
        grammar_status: String::from("loaded"),
        query_status: String::from("loaded 4, missing 0, unsupported 4, errors 0"),
        file_types: vec![String::from("rs")],
        globs: vec![String::from("*.rs.in")],
        shebangs: Vec::new(),
        query_language: String::from("C++"),
        scope: Some(String::from("source.rust")),
        grammar_library: Some(String::from("tree-sitter-rust")),
        grammar_symbol: Some(String::from("tree_sitter_rust")),
        grammar_source: Some(String::from("crate tree-sitter-rust@0.23.0")),
        injection_regex: Some(String::from("^(rust|rs)$")),
        match_priority: 10,
    };

    let runtime_rendered = crate::render_runtime_languages_report(
        "ee do runtime languages",
        std::slice::from_ref(&row),
    );
    assert!(runtime_rendered.contains("ee do runtime languages"));
    assert!(runtime_rendered.contains("csharp [csharp]"));
    assert!(runtime_rendered.contains("fetch status: bundled"));
    assert!(runtime_rendered.contains("grammar status: loaded"));
    assert!(runtime_rendered.contains("queries: loaded 4, missing 0, unsupported 4, errors 0"));
    assert!(runtime_rendered.contains("query language: cpp"));
    assert!(runtime_rendered.contains("grammar source: crate tree-sitter-rust@0.23.0"));
    assert!(runtime_rendered.contains("injection regex: ^(rust|rs)$"));

    let language_rendered = crate::render_runtime_languages_report("ee do language list", &[row]);
    assert!(language_rendered.contains("ee do language list"));
}

#[test]
fn file_tail_reads_last_requested_lines() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("sample.txt");
    fs::write(&path, "alpha\nbeta\ngamma\ndelta\n").unwrap();

    let tail = crate::read_file_tail(&path, 2).unwrap();

    assert_eq!(tail, "gamma\ndelta\n");
}

#[test]
fn file_tail_keeps_partial_last_line_without_trailing_newline() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("sample.txt");
    fs::write(&path, "alpha\nbeta\ngamma").unwrap();

    let tail = crate::read_file_tail(&path, 1).unwrap();

    assert_eq!(tail, "gamma");
}

#[test]
fn terminal_command_opens_named_transcript_buffer() {
    let mut app = App::from_path(None).unwrap();

    app.handle_event(Event::Key(KeyEvent::new(KeyCode::Char(':'), KeyModifiers::NONE)));
    #[cfg(windows)]
    let command = "!echo hello-from-shell";
    #[cfg(not(windows))]
    let command = "!printf 'hello-from-shell\\n'";
    for ch in command.chars() {
        app.handle_event(Event::Key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE)));
    }
    app.handle_event(Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)));
    wait_until_with_backend(
        &mut app.backend,
        "terminal transcript body",
        Duration::from_secs(2),
        |backend| backend.lines.iter().any(|line| line.contains("hello-from-shell")),
    );

    assert_eq!(app.backend.buf_count(), 2);
    assert!(app.backend.title().starts_with("term: "));
    assert!(app.backend.lines.iter().any(|line| line.contains("hello-from-shell")));
}

#[test]
fn named_scratch_buffer_uses_display_name() {
    let mut app = App::from_path(None).unwrap();

    let buf_id = app.backend.open_named_scratch_buffer("term: cargo test").unwrap();
    app.backend.switch_to_id(buf_id).unwrap();

    assert_eq!(app.backend.title(), "term: cargo test");
}

#[test]
fn write_command_saves_file() {
    let path = unique_temp_path("ee-cli-save");
    fs::write(&path, "seed").unwrap();

    let mut app = App::from_path(Some(path.clone())).unwrap();
    app.handle_event(Event::Key(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE)));
    app.handle_event(Event::Key(KeyEvent::new(KeyCode::Char('!'), KeyModifiers::NONE)));
    app.handle_event(Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)));
    app.handle_event(Event::Key(KeyEvent::new(KeyCode::Char(':'), KeyModifiers::NONE)));
    app.handle_event(Event::Key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::NONE)));
    app.handle_event(Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)));

    let final_text = wait_until_file_matches(
        &mut app.backend,
        "write command saves file",
        &path,
        Duration::from_secs(2),
        |text| text.starts_with('!'),
    );
    fs::remove_file(&path).unwrap();
    assert!(final_text.starts_with('!'));
}

#[test]
fn write_non_permission_error_does_not_enter_privilege_confirm() {
    let mut app = App::from_path(None).unwrap();
    app.handle_event(Event::Key(KeyEvent::new(KeyCode::Char(':'), KeyModifiers::NONE)));
    app.handle_event(Event::Key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::NONE)));
    app.handle_event(Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)));

    assert_eq!(app.mode, Mode::Normal);
    assert!(app.privileged_save_pending.is_none());
    assert!(
        app.backend
            .status_message
            .as_deref()
            .unwrap_or_default()
            .contains("scratch buffer has no path")
    );
}

#[test]
fn save_buffer_returns_permission_denied_when_save_result_reports_permission_error() {
    let path = unique_temp_path("ee-cli-save-permission-denied");
    fs::write(&path, "seed\n").unwrap();

    let (tx, rx) = mpsc::channel();
    let (backend_tx, backend_rx) = mpsc::channel();
    let mut client = BufferManager::test_new(tx, backend_rx, String::from("view-id-1"));
    let pending = client.pending_requests_for_test();
    let buf_id = client.active().id;
    client.set_buffer_path(buf_id, path.clone()).unwrap();

    let save_thread = thread::spawn(move || client.save_buffer(buf_id));
    let mut save_seen = false;
    let deadline = Instant::now() + Duration::from_secs(2);

    while Instant::now() < deadline {
        if save_seen && save_thread.is_finished() {
            break;
        }

        let raw = match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(raw) => raw,
            Err(_) => continue,
        };
        let message: Value = serde_json::from_str(&raw).unwrap();
        let method = message.get("method").and_then(Value::as_str).unwrap_or_default();
        if let Some(id) = message.get("id").and_then(Value::as_u64) {
            let response = match method {
                "selections_preview" => Some(json!({ "jsonrpc": "2.0", "id": id, "result": null })),
                "save_status" => Some(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": { "generation": 1, "complete": true }
                })),
                _ => None,
            };
            if let Some(response) = response {
                let sender = pending.lock().unwrap().remove(&id).expect("pending rpc sender");
                sender.send(response).unwrap();
            }
            continue;
        }

        if method == "save" {
            save_seen = true;
            backend_tx
                .send(BackendEvent::SaveProgress {
                    view_id: String::from("view-id-1"),
                    complete: true,
                    generation: 1,
                })
                .unwrap();
            backend_tx
                .send(BackendEvent::SaveResult {
                    view_id: String::from("view-id-1"),
                    generation: 1,
                    success: false,
                    permission_denied: true,
                    message: Some(String::from("permission denied")),
                })
                .unwrap();
        }
    }

    assert!(save_seen, "save notification not observed");
    assert!(save_thread.is_finished(), "save thread did not finish");
    let err = save_thread.join().unwrap().expect_err("save should fail");
    assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
    assert!(err.to_string().contains("permission denied"));

    fs::remove_file(&path).unwrap();
}

#[test]
fn edit_config_command_opens_nearest_workspace_config() {
    let _cwd_lock = cwd_test_lock().lock().unwrap();
    let _cwd_guard = CurrentDirGuard::capture();
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    let src = project.join("src");
    fs::create_dir_all(&src).unwrap();
    let config_path = project.join(".ee.toml");
    let file_path = src.join("main.rs");
    fs::write(&config_path, "cursor_line = true\n").unwrap();
    fs::write(&file_path, "fn main() {}\n").unwrap();
    env::set_current_dir(&src).unwrap();

    let mut app = App::from_path(Some(file_path)).unwrap();

    run_ex(&mut app, "edit_config");

    assert_eq!(app.backend.active().path.as_deref(), Some(config_path.as_path()));
    assert!(app.picker.is_none());
}

#[test]
fn resolve_startup_launch_without_files_opens_no_file() {
    let launch = crate::resolve_startup_launch(&[]).unwrap();
    let (app, additional) = crate::build_startup_app(launch).unwrap();

    assert!(additional.is_empty());
    assert!(app.backend.active().path.is_none());
    assert!(app.picker.is_none());
}

#[test]
fn resolve_startup_launch_for_dot_opens_picker_in_current_directory() {
    let _cwd_lock = cwd_test_lock().lock().unwrap();
    let _cwd_guard = CurrentDirGuard::capture();
    let temp = tempfile::tempdir().unwrap();
    fs::write(temp.path().join("sample.rs"), "fn main() {}\n").unwrap();
    env::set_current_dir(temp.path()).unwrap();

    let launch = crate::resolve_startup_launch(&[PathBuf::from(".")]).unwrap();
    let (app, additional) = crate::build_startup_app(launch).unwrap();

    assert!(additional.is_empty());
    assert!(app.backend.active().path.is_none());
    assert_eq!(env::current_dir().unwrap(), temp.path().canonicalize().unwrap());
    let picker = app.picker.as_ref().expect("directory launch should open picker");
    assert_eq!(picker.kind, PickerKind::Files);
    assert_eq!(picker.title, "Files");
    assert!(
        picker
            .visible_items_range(0, picker.visible_count())
            .iter()
            .any(|item| item == "sample.rs")
    );
}

#[test]
fn resolve_startup_launch_for_directory_path_opens_picker_from_that_directory() {
    let _cwd_lock = cwd_test_lock().lock().unwrap();
    let _cwd_guard = CurrentDirGuard::capture();
    let temp = tempfile::tempdir().unwrap();
    let nested = temp.path().join("nested");
    fs::create_dir_all(&nested).unwrap();
    fs::write(nested.join("inside.rs"), "fn inside() {}\n").unwrap();
    env::set_current_dir(temp.path()).unwrap();

    let launch = crate::resolve_startup_launch(std::slice::from_ref(&nested)).unwrap();
    let (app, additional) = crate::build_startup_app(launch).unwrap();

    assert!(additional.is_empty());
    assert!(app.backend.active().path.is_none());
    assert_eq!(env::current_dir().unwrap(), nested.canonicalize().unwrap());
    let picker = app.picker.as_ref().expect("directory launch should open picker");
    assert_eq!(picker.kind, PickerKind::Files);
    assert!(
        picker
            .visible_items_range(0, picker.visible_count())
            .iter()
            .any(|item| item == "inside.rs")
    );
}

#[test]
fn keymap_command_lists_all_default_bindings() {
    let _cwd_lock = cwd_test_lock().lock().unwrap();
    let _cwd_guard = CurrentDirGuard::capture();
    let temp = tempfile::tempdir().unwrap();
    env::set_current_dir(temp.path()).unwrap();

    let mut app = App::from_path(None).unwrap();
    run_ex(&mut app, "keymap");

    let picker = app.picker.as_ref().expect("keymap should open picker");
    assert_eq!(picker.kind, PickerKind::Help);
    assert_eq!(picker.title, "Keymap");
    let lines = picker.visible_items_range(0, picker.visible_count());
    // Default single-key binding: normal-mode `u` → undo.
    assert!(
        lines.iter().any(|line| line.contains("normal") && line.contains("undo")),
        "default u undo row missing: {lines:?}"
    );
    // Vim single-key rows and space-prefixed sequence rows are both listed.
    assert!(
        lines.iter().any(|line| line.contains("hjkl") || line.contains("move_left")),
        "normal-mode h/j/k/l rows missing"
    );
    assert!(
        lines.iter().any(|line| line.contains("SPC")),
        "space-prefixed sequence rows missing: {lines:?}"
    );
    assert!(
        lines.iter().all(|line| !line.contains("[config]")),
        "pure-default dump must not carry config tags"
    );
    assert!(lines.len() > 100, "expected a full keymap dump, got {} rows", lines.len());
}

#[test]
fn keymap_command_shows_config_rows_and_unbinds() {
    let _cwd_lock = cwd_test_lock().lock().unwrap();
    let _cwd_guard = CurrentDirGuard::capture();
    let temp = tempfile::tempdir().unwrap();
    fs::write(
        temp.path().join(".ee.toml"),
        r#"
[keymap]
inherit_defaults = true

[[keymap.unbind]]
mode = "normal"
key = "K"

[[keymap.bindings]]
mode = "normal"
key = "H"
action = "request_hover"
"#,
    )
    .unwrap();
    env::set_current_dir(temp.path()).unwrap();

    let mut app = App::from_path(None).unwrap();
    run_ex(&mut app, "keymap");

    let picker = app.picker.as_ref().expect("keymap should open picker");
    let lines = picker.visible_items_range(0, picker.visible_count());
    assert!(
        lines
            .iter()
            .any(|line| { line.contains("[config]") && line.contains("plugin_command:lsp.hover") }),
        "config-bound H → lsp.hover must be tagged [config]: {lines:?}"
    );
    assert!(
        lines.iter().any(|line| line.contains("unbound by config") && line.contains("K")),
        "config-unbound K should be visible: {lines:?}"
    );
}

#[test]
fn agent_sessions_prune_parses() {
    let cli = crate::Cli::try_parse_from([
        "ee",
        "do",
        "agent",
        "sessions",
        "prune",
        "--older-than-days",
        "7",
        "--all",
        "--dry-run",
    ])
    .unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Agent {
                command: crate::AgentCommands::Sessions {
                    command: crate::AgentSessionsCommands::Prune(args)
                }
            }
        }) if args.older_than_days == 7 && args.all && args.dry_run
    ));

    let cli = crate::Cli::try_parse_from(["ee", "do", "agent", "sessions", "prune"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Agent {
                command: crate::AgentCommands::Sessions {
                    command: crate::AgentSessionsCommands::Prune(args)
                }
            }
        }) if args.older_than_days == 30 && !args.all && !args.dry_run
    ));
}

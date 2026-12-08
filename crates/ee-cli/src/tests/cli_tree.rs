use clap::{CommandFactory, Parser};

#[test]
fn canonical_top_level_surface_parses() {
    let cli = crate::Cli::try_parse_from(["ee", "-a"]).unwrap();
    assert!(cli.agent);
    assert!(cli.command.is_none());

    let cli = crate::Cli::try_parse_from(["ee", "agent"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Agent(crate::AgentCliArgs { command: None, prompt, .. }))
            if prompt.is_empty()
    ));

    let cli = crate::Cli::try_parse_from(["ee", "agent", "explain", "the", "diff"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Agent(crate::AgentCliArgs { command: None, prompt, .. }))
            if prompt == ["explain", "the", "diff"]
    ));

    let cli = crate::Cli::try_parse_from(["ee", "agent", "list", "--json"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Agent(crate::AgentCliArgs {
            command: Some(crate::AgentCommands::List(crate::AgentListArgs { json: true, .. })),
            ..
        }))
    ));

    let cli = crate::Cli::try_parse_from([
        "ee",
        "agent",
        "add",
        "demo",
        "--command",
        "demo-agent",
        "--arg",
        "acp",
        "--default",
    ])
    .unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Agent(crate::AgentCliArgs {
            command: Some(crate::AgentCommands::Add(args)),
            ..
        })) if args.id == "demo"
            && args.command == "demo-agent"
            && args.args == ["acp"]
            && args.default
            && !args.local
    ));

    let cli = crate::Cli::try_parse_from(["ee", "agent", "rm", "demo"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Agent(crate::AgentCliArgs {
            command: Some(crate::AgentCommands::Rm(args)),
            ..
        })) if args.id == "demo" && !args.local
    ));

    let cli = crate::Cli::try_parse_from(["ee", "agent", "mcp", "add", "demo", "--command", "srv"])
        .unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Agent(crate::AgentCliArgs {
            command: Some(crate::AgentCommands::Mcp {
                command: crate::AgentMcpCommands::Add(args)
            }),
            ..
        })) if args.id == "demo" && !args.local
    ));

    let cli = crate::Cli::try_parse_from(["ee", "agent", "mcp", "list", "--local"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Agent(crate::AgentCliArgs {
            command: Some(crate::AgentCommands::Mcp {
                command: crate::AgentMcpCommands::List(crate::AgentMcpListArgs { local: true, .. })
            }),
            ..
        }))
    ));

    let cli = crate::Cli::try_parse_from(["ee", "agent", "mcp", "trust", "demo"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Agent(crate::AgentCliArgs {
            command: Some(crate::AgentCommands::Mcp {
                command: crate::AgentMcpCommands::Trust(args)
            }),
            ..
        })) if args.id == "demo"
    ));

    let cli = crate::Cli::try_parse_from(["ee", "agent", "mcp", "trust", "demo", "--unrestricted"])
        .unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Agent(crate::AgentCliArgs {
            command: Some(crate::AgentCommands::Mcp {
                command: crate::AgentMcpCommands::Trust(args)
            }),
            ..
        })) if args.id == "demo" && args.unrestricted
    ));

    let cli = crate::Cli::try_parse_from(["ee", "ask", "--agent", "demo", "summarize"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Ask(crate::AskArgs { agent: Some(agent), prompt, .. }))
            if agent == "demo" && prompt == ["summarize"]
    ));

    let cli = crate::Cli::try_parse_from(["ee", "doctor", "--json"]).unwrap();
    assert!(matches!(cli.command, Some(crate::Commands::Doctor(crate::DoctorArgs { json: true }))));

    let cli = crate::Cli::try_parse_from(["ee", "agent", "serve", "--mcp"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Agent(crate::AgentCliArgs {
            command: Some(crate::AgentCommands::Serve { mcp: true, .. }),
            ..
        }))
    ));

    let cli = crate::Cli::try_parse_from(["ee", "do", "config", "init", "--local"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Config {
                command: crate::ConfigCommands::Init { global: false, local: true }
            }
        })
    ));

    let cli = crate::Cli::try_parse_from(["ee", "trust", "--json"]).unwrap();
    assert!(matches!(cli.command, Some(crate::Commands::Trust { command: None, json: true })));
}

#[test]
fn cli_utility_commands_live_under_do() {
    let cli = crate::Cli::try_parse_from(["ee", "do", "doctor"]).unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do { command: crate::DoCommands::Doctor { .. } })
    ));

    let cli = crate::Cli::try_parse_from(["ee", "do", "config", "show"]).unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Config { command: crate::ConfigCommands::Show { .. } }
        })
    ));

    let cli = crate::Cli::try_parse_from(["ee", "do", "config", "init"]).unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Config {
                command: crate::ConfigCommands::Init { global: false, .. }
            }
        })
    ));

    let cli = crate::Cli::try_parse_from(["ee", "do", "config", "init", "--global"]).unwrap();

    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Config {
                command: crate::ConfigCommands::Init { global: true, .. }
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

    // The profile grant/revoke CLI pair was removed: a trusted workspace
    // auto-follows the safe-read profiles (see `ee trust`).
    assert!(crate::Cli::try_parse_from(["ee", "do", "agent", "trust", "grant"]).is_err());
    assert!(
        crate::Cli::try_parse_from([
            "ee",
            "do",
            "agent",
            "trust",
            "grant",
            "--profile",
            "terminal_readonly",
        ])
        .is_err()
    );
    assert!(
        crate::Cli::try_parse_from([
            "ee",
            "do",
            "agent",
            "trust",
            "revoke",
            "--profile",
            "terminal_readonly",
        ])
        .is_err()
    );

    let cli = crate::Cli::try_parse_from([
        "ee",
        "do",
        "trust",
        "mcp",
        "grant",
        "--server",
        "ee",
        "--unrestricted",
    ])
    .expect("unrestricted is an external trust mode, not a terminal grant");
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Trust {
                command: Some(crate::args::TrustCommands::Mcp {
                    command: crate::McpTrustCommands::Grant { unrestricted: true, .. }
                }),
                ..
            }
        })
    ));
    assert!(
        crate::Cli::try_parse_from([
            "ee",
            "do",
            "trust",
            "mcp",
            "grant",
            "--server",
            "ee",
            "--execute"
        ])
        .is_err(),
        "terminal execute is not an MCP grant flag"
    );
    let cli = crate::Cli::try_parse_from(["ee", "do", "trust", "mcp", "grant", "--server", "ee"])
        .unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Trust {
                json: _,
                command: Some(crate::args::TrustCommands::Mcp {
                    command: crate::McpTrustCommands::Grant { .. }
                })
            }
        })
    ));

    let cli = crate::Cli::try_parse_from([
        "ee", "do", "trust", "mcp", "tools", "--server", "atlas", "--json",
    ])
    .unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Trust {
                json: true,
                command: Some(crate::args::TrustCommands::Mcp {
                        command: crate::McpTrustCommands::Tools { server }
                    }
                )
            }
        }) if server == "atlas"
    ));

    let cli = crate::Cli::try_parse_from([
        "ee",
        "do",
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
            command: crate::DoCommands::Trust {
                json: _,
                command: Some(crate::args::TrustCommands::Mcp {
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
                )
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
        "trust",
        "mcp",
        "grant",
        "--server",
        "atlas",
        "--all-tools",
        "--read",
        "query_graph",
    ])
    .unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Trust {
                json: _,
                command: Some(crate::args::TrustCommands::Mcp {
                        command: crate::McpTrustCommands::Grant { all_tools, read, .. }
                    }
                )
            }
        }) if all_tools && read == vec!["query_graph"]
    ));

    let cli = crate::Cli::try_parse_from([
        "ee",
        "do",
        "trust",
        "mcp",
        "grant",
        "--server",
        "atlas",
        "--all-tools",
        "--write",
        "save_note",
    ])
    .unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Trust {
                json: _,
                command: Some(crate::args::TrustCommands::Mcp {
                    command: crate::McpTrustCommands::Grant { all_tools, write, .. }
                })
            }
        }) if all_tools && write == vec!["save_note"]
    ));

    let cli = crate::Cli::try_parse_from(["ee", "do", "trust", "workspace", "grant"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Trust {
                json: _,
                command: Some(crate::args::TrustCommands::Workspace {
                    command: crate::WorkspaceTrustCommands::Grant
                })
            }
        })
    ));
    assert!(
        crate::Cli::try_parse_from(["ee", "do", "trust", "workspace", "grant", "--execute"])
            .is_err(),
        "terminal authority moved to `ee trust terminal"
    );
    assert!(
        crate::Cli::try_parse_from(["ee", "do", "trust", "workspace", "grant", "--unrestricted"])
            .is_err(),
        "terminal authority moved to `ee trust terminal"
    );

    let cli = crate::Cli::try_parse_from(["ee", "do", "trust", "terminal", "grant"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Trust {
                json: _,
                command: Some(crate::args::TrustCommands::Terminal {
                    command: crate::args::TerminalTrustCommands::Grant { unrestricted: false }
                })
            }
        })
    ));

    let cli =
        crate::Cli::try_parse_from(["ee", "do", "trust", "terminal", "grant", "--unrestricted"])
            .unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Trust {
                json: _,
                command: Some(crate::args::TrustCommands::Terminal {
                    command: crate::args::TerminalTrustCommands::Grant { unrestricted: true }
                })
            }
        })
    ));

    let cli = crate::Cli::try_parse_from(["ee", "do", "trust", "terminal", "status"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Trust {
                json: _,
                command: Some(crate::args::TrustCommands::Terminal {
                    command: crate::args::TerminalTrustCommands::Status
                })
            }
        })
    ));

    let cli = crate::Cli::try_parse_from(["ee", "do", "trust", "workspace", "status"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Trust {
                json: _,
                command: Some(crate::args::TrustCommands::Workspace {
                    command: crate::WorkspaceTrustCommands::Status
                })
            }
        })
    ));

    // `--json` is global on `trust` so it parses after every nested status
    // subcommand, not just on the parent.
    let cli = crate::Cli::try_parse_from(["ee", "trust", "workspace", "status", "--json"])
        .expect("global --json after workspace status");
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Trust {
            json: true,
            command: Some(crate::args::TrustCommands::Workspace {
                command: crate::WorkspaceTrustCommands::Status
            })
        })
    ));
    let cli = crate::Cli::try_parse_from(["ee", "trust", "mcp", "status", "--json"])
        .expect("global --json after mcp status");
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Trust {
            json: true,
            command: Some(crate::args::TrustCommands::Mcp {
                command: crate::McpTrustCommands::Status { .. }
            })
        })
    ));

    let cli = crate::Cli::try_parse_from(["ee", "do", "trust", "workspace", "revoke"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Trust {
                json: _,
                command: Some(crate::args::TrustCommands::Workspace {
                    command: crate::WorkspaceTrustCommands::Revoke
                })
            }
        })
    ));
    assert!(
        crate::Cli::try_parse_from(["ee", "do", "trust", "workspace", "revoke", "--execute"])
            .is_err(),
        "terminal authority moved to `ee trust terminal"
    );

    let cli = crate::Cli::try_parse_from(["ee", "do", "trust", "mcp", "grant", "--server", "ee"])
        .unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Trust {
                json: _,
                command: Some(crate::args::TrustCommands::Mcp {
                        command: crate::McpTrustCommands::Grant { server, .. }
                    }
                )
            }
        }) if server == "ee"
    ));
    assert!(
        crate::Cli::try_parse_from(["ee", "do", "trust", "mcp", "grant"]).is_err(),
        "mcp grant requires --server; there is no implicit default"
    );

    let cli = crate::Cli::try_parse_from([
        "ee",
        "do",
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
            command: crate::DoCommands::Trust {
                json: _,
                command: Some(crate::args::TrustCommands::Mcp {
                    command: crate::McpTrustCommands::Grant {
                        transport: crate::McpTrustTransport::Acp,
                        ..
                    }
                })
            }
        })
    ));

    let cli = crate::Cli::try_parse_from(["ee", "do", "trust", "mcp", "revoke", "--server", "ee"])
        .unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Do {
            command: crate::DoCommands::Trust {
                json: _,
                command: Some(crate::args::TrustCommands::Mcp {
                    command: crate::McpTrustCommands::Revoke { .. }
                })
            }
        })
    ));
    assert!(
        crate::Cli::try_parse_from([
            "ee",
            "do",
            "trust",
            "mcp",
            "revoke",
            "--server",
            "ee",
            "--execute"
        ])
        .is_err(),
        "terminal execution is not an MCP revoke flag"
    );
    assert!(
        crate::Cli::try_parse_from(["ee", "do", "trust", "status"]).is_ok(),
        "top-level do trust is the unified status entry"
    );
    assert!(
        crate::Cli::try_parse_from(["ee", "do", "agent", "trust", "status"]).is_err(),
        "the removed agent trust tree stays removed"
    );

    let cli = crate::Cli::try_parse_from([
        "ee",
        "do",
        "agent",
        "mcp",
        "add",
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

    let cli = crate::Cli::try_parse_from(["ee", "do", "agent", "mcp", "rm", "demo"]).unwrap();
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
fn clap_tree_places_trust_at_top_level_and_completions_include_it() {
    let mut cmd = crate::Cli::command();
    let do_cmd = cmd.find_subcommand("do").expect("do command");
    let trust = do_cmd.find_subcommand("trust").expect("top-level do trust");
    let names = trust.get_subcommands().map(|c| c.get_name()).collect::<Vec<_>>();
    assert_eq!(names, ["status", "workspace", "terminal", "mcp"]);
    let agent = do_cmd.find_subcommand("agent").expect("agent command");
    assert!(agent.find_subcommand("trust").is_none(), "trust left the agent tree");

    let mut completions = Vec::new();
    clap_complete::generate(clap_complete::Shell::Bash, &mut cmd, "ee", &mut completions);
    let completions = String::from_utf8(completions).expect("utf-8 completions");
    assert!(completions.contains("trust"), "completions regenerate from the clap tree");
}

#[test]
fn trust_json_positions_and_tool_override_combinations_parse() {
    for source in [
        vec!["ee", "trust", "--json", "mcp", "tools", "--server", "atlas"],
        vec!["ee", "trust", "mcp", "tools", "--server", "atlas", "--json"],
    ] {
        let cli = crate::Cli::try_parse_from(source).unwrap();
        assert!(matches!(
            cli.command,
            Some(crate::Commands::Trust {
                json: true,
                command: Some(crate::args::TrustCommands::Mcp {
                    command: crate::McpTrustCommands::Tools { server }
                })
            }) if server == "atlas"
        ));
    }

    let cli = crate::Cli::try_parse_from(["ee", "trust", "terminal", "status", "--json"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Trust {
            json: true,
            command: Some(crate::args::TrustCommands::Terminal {
                command: crate::args::TerminalTrustCommands::Status
            })
        })
    ));
    let cli = crate::Cli::try_parse_from(["ee", "trust", "status", "--json"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Trust {
            json: true,
            command: Some(crate::args::TrustCommands::Status)
        })
    ));

    for source in [
        vec!["ee", "do", "trust", "workspace", "status", "--json"],
        vec!["ee", "do", "trust", "terminal", "status", "--json"],
        vec!["ee", "do", "trust", "mcp", "status", "--json"],
    ] {
        let cli = crate::Cli::try_parse_from(source).unwrap();
        assert!(matches!(
            cli.command,
            Some(crate::Commands::Do { command: crate::DoCommands::Trust { json: true, .. } })
        ));
    }

    let cli = crate::Cli::try_parse_from([
        "ee",
        "agent",
        "mcp",
        "trust",
        "atlas",
        "--all-tools",
        "--write",
        "foo",
        "--delete",
        "bar",
        "--execute-tool",
        "baz",
    ])
    .unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Agent(crate::AgentCliArgs {
            command: Some(crate::AgentCommands::Mcp {
                command: crate::AgentMcpCommands::Trust(args)
            }),
            ..
        })) if args.id == "atlas"
            && args.all_tools
            && args.write == ["foo"]
            && args.delete == ["bar"]
            && args.execute_tool == ["baz"]
    ));
}

#[test]
fn legacy_config_setup_is_hidden_and_agent_prompt_override_parses() {
    let mut cmd = crate::Cli::command();
    let do_cmd = cmd.find_subcommand_mut("do").expect("do command");
    let config = do_cmd.find_subcommand_mut("config").expect("config command");
    let help = config.render_long_help().to_string();
    assert!(
        !help.lines().any(|line| line.trim_start().starts_with("setup")),
        "hidden setup must not render in `ee do config --help`: {help}"
    );

    let cli = crate::Cli::try_parse_from(["ee", "agent", "--", "test", "--flag"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Agent(crate::AgentCliArgs { command: None, prompt, .. }))
            if prompt == ["test", "--flag"]
    ));
}

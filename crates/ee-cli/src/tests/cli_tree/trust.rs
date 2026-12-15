use clap::{CommandFactory, Parser};

#[test]
fn canonical_top_level_trust_surface_parses() {
    let cli = crate::Cli::try_parse_from(["ee", "trust", "--json"]).unwrap();
    assert!(matches!(cli.command, Some(crate::Commands::Trust { command: None, json: true })));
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
fn trust_commands_parse_under_do() {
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
}

#[test]
fn trust_json_positions_parse() {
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
}

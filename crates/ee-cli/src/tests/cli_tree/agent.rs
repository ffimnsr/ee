use clap::Parser;

#[test]
fn canonical_top_level_agent_surface_parses() {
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

    for alias in ["list", "ls"] {
        let cli = crate::Cli::try_parse_from(["ee", "agent", alias, "--json"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(crate::Commands::Agent(crate::AgentCliArgs {
                command: Some(crate::AgentCommands::List(crate::AgentListArgs { json: true, .. })),
                ..
            }))
        ));
    }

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

    for alias in ["rm", "delete"] {
        let cli = crate::Cli::try_parse_from(["ee", "agent", alias, "demo"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(crate::Commands::Agent(crate::AgentCliArgs {
                command: Some(crate::AgentCommands::Rm(args)),
                ..
            })) if args.id == "demo" && !args.local
        ));
    }

    let cli = crate::Cli::try_parse_from(["ee", "agent", "test", "demo", "--json"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Agent(crate::AgentCliArgs {
            command: Some(crate::AgentCommands::Test(crate::args::AgentTestArgs {
                json: true,
                ..
            })),
            ..
        }))
    ));

    let cli = crate::Cli::try_parse_from(["ee", "agent", "setup"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Agent(crate::AgentCliArgs {
            command: Some(crate::AgentCommands::Setup(args)),
            ..
        })) if !args.local && args.user_scope()
    ));

    let cli = crate::Cli::try_parse_from(["ee", "agent", "setup", "--local"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Agent(crate::AgentCliArgs {
            command: Some(crate::AgentCommands::Setup(args)),
            ..
        })) if args.local && !args.user_scope()
    ));

    let cli = crate::Cli::try_parse_from(["ee", "agent", "setup", "--global"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Agent(crate::AgentCliArgs {
            command: Some(crate::AgentCommands::Setup(args)),
            ..
        })) if args.user && args.user_scope()
    ));

    let cli = crate::Cli::try_parse_from(["ee", "agent", "serve", "--mcp"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Agent(crate::AgentCliArgs {
            command: Some(crate::AgentCommands::Serve { mcp: true, .. }),
            ..
        }))
    ));

    let cli = crate::Cli::try_parse_from(["ee", "ask", "--agent", "demo", "summarize"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Ask(crate::AskArgs { agent: Some(agent), prompt, .. }))
            if agent == "demo" && prompt == ["summarize"]
    ));
}

#[test]
fn agent_mcp_commands_and_aliases_parse() {
    let cli = crate::Cli::try_parse_from([
        "ee",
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
        Some(crate::Commands::Agent(crate::AgentCliArgs {
            command: Some(crate::AgentCommands::Mcp {
                command: crate::AgentMcpCommands::Add(args)
            }),
            ..
        })) if args.id == "demo" && args.command.as_deref() == Some("demo-server")
    ));

    for alias in ["list", "ls"] {
        let cli = crate::Cli::try_parse_from(["ee", "agent", "mcp", alias, "--local"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(crate::Commands::Agent(crate::AgentCliArgs {
                command: Some(crate::AgentCommands::Mcp {
                    command: crate::AgentMcpCommands::List(crate::AgentMcpListArgs {
                        local: true,
                        ..
                    })
                }),
                ..
            }))
        ));
    }

    for alias in ["rm", "delete"] {
        let cli = crate::Cli::try_parse_from(["ee", "agent", "mcp", alias, "demo"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(crate::Commands::Agent(crate::AgentCliArgs {
                command: Some(crate::AgentCommands::Mcp {
                    command: crate::AgentMcpCommands::Rm(args)
                }),
                ..
            })) if args.id == "demo"
        ));
    }

    let cli = crate::Cli::try_parse_from(["ee", "agent", "mcp", "setup"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Agent(crate::AgentCliArgs {
            command: Some(crate::AgentCommands::Mcp {
                command: crate::AgentMcpCommands::Setup(args)
            }),
            ..
        })) if !args.local && args.user_scope()
    ));

    let cli = crate::Cli::try_parse_from(["ee", "agent", "mcp", "setup", "--local"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Agent(crate::AgentCliArgs {
            command: Some(crate::AgentCommands::Mcp {
                command: crate::AgentMcpCommands::Setup(args)
            }),
            ..
        })) if args.local && !args.user_scope()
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

    let cli =
        crate::Cli::try_parse_from(["ee", "agent", "mcp", "trust", "demo", "--transport", "acp"])
            .unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Agent(crate::AgentCliArgs {
            command: Some(crate::AgentCommands::Mcp {
                command: crate::AgentMcpCommands::Trust(args)
            }),
            ..
        })) if args.transport == crate::McpTrustTransport::Acp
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

    let cli = crate::Cli::try_parse_from(["ee", "agent", "mcp", "revoke", "demo"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Agent(crate::AgentCliArgs {
            command: Some(crate::AgentCommands::Mcp {
                command: crate::AgentMcpCommands::Revoke(args)
            }),
            ..
        })) if args.id == "demo"
    ));

    let cli =
        crate::Cli::try_parse_from(["ee", "agent", "mcp", "inspect", "demo", "--json"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Agent(crate::AgentCliArgs {
            command: Some(crate::AgentCommands::Mcp {
                command: crate::AgentMcpCommands::Inspect(args)
            }),
            ..
        })) if args.id == "demo" && args.json
    ));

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
fn agent_sessions_memory_and_harness_parse() {
    for alias in ["list", "ls"] {
        let cli = crate::Cli::try_parse_from(["ee", "agent", "sessions", alias, "--json"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(crate::Commands::Agent(crate::AgentCliArgs {
                command: Some(crate::AgentCommands::Sessions {
                    command: crate::AgentSessionsCommands::List(
                        crate::args::AgentSessionsListArgs { json: true, .. }
                    )
                }),
                ..
            }))
        ));
    }

    for alias in ["delete", "rm"] {
        let cli =
            crate::Cli::try_parse_from(["ee", "agent", "sessions", alias, "abc", "--yes"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(crate::Commands::Agent(crate::AgentCliArgs {
                command: Some(crate::AgentCommands::Sessions {
                    command: crate::AgentSessionsCommands::Delete(args)
                }),
                ..
            })) if args.session == "abc" && args.yes
        ));
    }

    let cli = crate::Cli::try_parse_from([
        "ee",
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
        Some(crate::Commands::Agent(crate::AgentCliArgs {
            command: Some(crate::AgentCommands::Sessions {
                command: crate::AgentSessionsCommands::Prune(args)
            }),
            ..
        })) if args.older_than_days == 7 && args.all && args.dry_run
    ));

    let cli = crate::Cli::try_parse_from(["ee", "agent", "memory", "list", "--json"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Agent(crate::AgentCliArgs {
            command: Some(crate::AgentCommands::Memory {
                command: crate::args::AgentMemoryCommands::List(_)
            }),
            ..
        }))
    ));

    let cli =
        crate::Cli::try_parse_from(["ee", "agent", "harness", "improve", "--prompt", "do it"])
            .unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Agent(crate::AgentCliArgs {
            command: Some(crate::AgentCommands::Harness {
                command: crate::HarnessCommands::Improve(_)
            }),
            ..
        }))
    ));
}

#[test]
fn agent_harness_improve_reflection_options_parse() {
    let cli = crate::Cli::try_parse_from([
        "ee",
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
        Some(crate::Commands::Agent(crate::AgentCliArgs {
            command: Some(crate::AgentCommands::Harness {
                command: crate::HarnessCommands::Improve(args)
            }),
            ..
        })) if args.k == 2
            && args.dry_run
            && args.mode == crate::HarnessModeArg::Sequential
    ));

    let cli = crate::Cli::try_parse_from([
        "ee",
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
        Some(crate::Commands::Agent(crate::AgentCliArgs {
            command: Some(crate::AgentCommands::Harness {
                command: crate::HarnessCommands::Improve(args)
            }),
            ..
        })) if args.reflection == crate::args::ReflectionChoiceArg::Decline
            && !args.no_reflect
    ));

    let cli = crate::Cli::try_parse_from([
        "ee",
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
        Some(crate::Commands::Agent(crate::AgentCliArgs {
            command: Some(crate::AgentCommands::Harness {
                command: crate::HarnessCommands::Improve(args)
            }),
            ..
        })) if args.no_reflect
            && args.reflection == crate::args::ReflectionChoiceArg::Accept
    ));
    assert!(
        crate::Cli::try_parse_from([
            "ee",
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
}

#[test]
fn agent_harness_adopt_and_sweep_parse() {
    let cli = crate::Cli::try_parse_from([
        "ee",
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
        Some(crate::Commands::Agent(crate::AgentCliArgs {
            command: Some(crate::AgentCommands::Harness {
                command: crate::HarnessCommands::Adopt(args)
            }),
            ..
        })) if args.run_root.as_deref() == Some(std::path::Path::new("/tmp/run"))
            && args.dry_run
            && args.include_memories
            && !args.yes
    ));
    assert!(
        crate::Cli::try_parse_from([
            "ee",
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
        Some(crate::Commands::Agent(crate::AgentCliArgs {
            command: Some(crate::AgentCommands::Harness {
                command: crate::HarnessCommands::Sweep(args)
            }),
            ..
        })) if args.k == 2
            && args.mode == crate::HarnessModeArg::Sequential
            && args.workers == 3
            && args.no_reflect
            && args.dry_run
            && args.library_root.as_deref() == Some(std::path::Path::new("/tmp/lib"))
    ));
}

#[test]
fn removed_agent_subcommands_are_not_parsed() {
    let cli = crate::Cli::try_parse_from(["ee", "agent", "shell"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Agent(crate::AgentCliArgs { command: None, prompt, .. }))
            if prompt == ["shell"]
    ));

    let cli = crate::Cli::try_parse_from(["ee", "agent", "serve-mcp"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Agent(crate::AgentCliArgs { command: None, prompt, .. }))
            if prompt == ["serve-mcp"]
    ));
}

#[test]
fn agent_prompt_override_parses() {
    let cli = crate::Cli::try_parse_from(["ee", "agent", "--", "test", "--flag"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Agent(crate::AgentCliArgs { command: None, prompt, .. }))
            if prompt == ["test", "--flag"]
    ));
}

#[test]
fn agent_ralph_subcommand_parses_flags_and_goal() {
    let cli = crate::Cli::try_parse_from([
        "ee",
        "agent",
        "ralph",
        "--max-iterations",
        "8",
        "--stalled",
        "3",
        "--verify",
        "cargo test --quiet",
        "--promise",
        "DONE",
        "--workspace",
        "/tmp/work",
        "--agent",
        "opencode",
        "--permission-mode",
        "rules",
        "--dry-run",
        "--json",
        "fix",
        "all",
        "tests",
    ])
    .unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Agent(crate::AgentCliArgs {
            command: Some(crate::AgentCommands::Ralph(crate::AgentRalphArgs {
                max_iterations: 8,
                stalled: 3,
                verify: Some(verify),
                promise: Some(promise),
                workspace,
                agent: Some(agent),
                permission_mode: Some(permission_mode),
                dry_run: true,
                json: true,
                goal,
                ..
            })),
            ..
        })) if verify == "cargo test --quiet"
            && promise == "DONE"
            && workspace == std::path::Path::new("/tmp/work")
            && agent == "opencode"
            && permission_mode == "rules"
            && goal == ["fix", "all", "tests"]
    ));
}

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

    let cli = crate::Cli::try_parse_from(["ee", "agent", "serve", "--mcp"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Agent(crate::AgentCliArgs {
            command: Some(crate::AgentCommands::Serve { mcp: true, .. }),
            ..
        }))
    ));
}

#[test]
fn do_agent_commands_and_harness_parse() {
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
}

#[test]
fn do_agent_mcp_and_serve_commands_parse() {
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
fn agent_prompt_override_parses() {
    let cli = crate::Cli::try_parse_from(["ee", "agent", "--", "test", "--flag"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(crate::Commands::Agent(crate::AgentCliArgs { command: None, prompt, .. }))
            if prompt == ["test", "--flag"]
    ));
}

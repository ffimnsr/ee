---
id: f8fca381f5afda45bf6a3eaa83ecafe4d0ec26aa5454b80b6fcdea366dc6e448
title: Phase P4 complete: Command-tree unification
topic: issue-patch:agent-mode-trust-unification
scope: project
importance: high
tags:
  - issues
  - agent-mode-trust-unification
  - phase-p4
  - complete
session_id: null
frontend: null
created_at: 2026-12-03T07:33:45Z
updated_at: 2026-12-03T07:33:45Z
source_id: null
links: []
metadata: {}
op_history: "[{\"op\":\"store\",\"at\":\"2026-12-03T07:33:45Z\",\"fields\":[\"body\"]}]"
---
section: Agent Mode Trust Unification and Minimal-Ceremony UX
phase: P4 — Command-tree unification
status: complete
files: args.rs (AgentTrustCommands deleted; TrustCommands gains Workspace/Terminal/Mcp; TerminalTrustCommands; serve/serve-mcp shared help text; sessions help now prune-only), entry.rs (DoCommands::Trust dispatch to overview/workspace/terminal/mcp; agent setup prints alias), workspace_trust/cli.rs (run_terminal_trust), workspace_trust.rs (pub(crate) mod cli), lib.rs re-exports, tests/commands.rs split 1685->800 + NEW tests/cli_tree.rs (902) with clap tree+completions test, wiki/commands.md trust/serve sections
wiring: ee do trust {workspace|terminal|mcp} parses -> entry dispatch -> run_workspace_trust / run_terminal_trust / run_mcp_trust; bare/status -> cmd_trust_overview; agent setup alias -> cmd_config_setup_agent
tests: tests::commands 33 passed; tests::cli_tree 2 passed; trust filter 261 passed single-threaded; clippy -D warnings clean ee-cli+orchestrator; fmt clean
decisions: corrected unfaithful rewrite that turned agent mcp argv into do mcp (3 arrays) and restored trust segment on workspace tests; stale --yolo comments renamed to --all-tools/--unrestricted; fixed misleading required-flag assert message; split pre-existing >1K tests/commands.rs to satisfy file-size rule; completions derive from Cli::command() so regeneration is automatic
next: P5 — mode and permission vocabulary docs
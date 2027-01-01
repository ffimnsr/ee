# Changelog

## Unreleased

### Features

- render rubber-duck critique in the transcript as a titled, collapsible `rubber-duck review` group with markdown headings/bullets per finding, update the running critic notice in place with live activity instead of appending progress rows, and replace that notice on completion so each critique leaves one status line

- add portable `F2`–`F7` agent-pane aliases so legacy terminals can reach actions bound to Insert or `Ctrl+Shift`: `F2` prompt editor (open and accept), `F3` external editor, `F4` collapse selected response group, `F5`/`F6` stash/restore draft, and `F7` newline; active on every platform, with the original bindings unchanged, and render `/keys` as a grouped, width-aware table

- rank rubber-duck `auto` critic candidates by provider advertisement order instead of model-id order: built-in providers put active, tool-capable, reasoning-capable routes with at least 32k context first, prefer 200k+ context, and use output price as the only catalog-wide strength proxy, while the host derives opaque `default` roots from their display-name family; explicit `model:<id>` still overrides

- replace the blocking pre-TUI workspace-trust stdin prompt with an inline `[y]es / [n]o / [s]ession` answer in the agents pane, where `s` trusts only the current process; expand `/mcp` to `trust|inspect|diff|reload|prompt`, consolidate `/permissions` and `/approval` into `/trust rules|approval` and `/export`/`/details` into `/transcript`, keep `/new_thread` as a hidden alias, render `/help` as a searchable grouped picker, show the real agent id in the footer, add trust-gated `${ENV}` expansion to `[agents.servers]` env values, and shrink `config init` to a concise starter with accurate proxy/sandbox defaults and inherited sandbox fields

- unify headless `serve`/`serve-mcp` with the editor: both resolve the same layered `EditorSettings` (including `--config` and `--allow-root` workspace layers), forward protocol, `[mcp.proxy]`, external MCP, references, read-only modes, sandbox, approval, and launch settings, support `session/set_config_option` plus a headless elicitation policy (`--headless-elicitation decline|cancel|accept-defaults`), derive `steering`/`queueing` from built-in prompt-delivery support, and expose `ee_agents_list`, `ee_session_resume`, `ee_session_close`, `ee_session_set_mode`, `ee_session_set_model`, and `ee_session_set_config_option` on the MCP control plane
- fix harness integration: add `--agent <id>` to `improve`/`sweep` (the provider forwards its configured `EE_AGENT_SERVER_ID` from `/harness`), select the advertised writable mode instead of a hardcoded `write`, apply `--improver-effort` through `session/set_config_option`, remove the unenforced `--improver-steps` flag, capture turn `usage_tokens`, and give `sweep` parity flags plus one host per unique task workspace
- make `--config <FILE>` a process-wide override honored by editor startup, `config show`, `doctor`, `serve`, and every agent/MCP/trust command; default `agent`/`mcp` setup to the user layer (`--local` opts out), scan `$PATH`, `~/.cargo/bin`, and the running binary's directory for `ee-agent-*`, share one `AgentDiagnosticsReport` between CLI `doctor` and TUI `/doctor` with a non-zero exit on problems, and expand `ee do agent sessions` with `list`, `inspect`, `export`, `delete`, and `prune`
- polish the Agents TUI: `/reload` applies `[agents.*]`/`[mcp.*]`/`mcp.json` edits to the live host, `/add-dir` reloads the active capable session with the new root, `/agent` opens the server picker while `/model` keeps model selection, `/branch` and `/turn-diff` are provider-owned instead of shadowed, `/tasks` aliases `/ps`, `/keys` shows the real fork binding, and the config template documents every agent table

- fix agent knowledge trust precedence and sharing: trusted user skills and memories now win same-name workspace definitions (the workspace can no longer shadow them), one `ee-agent-protocol` loader supplies `AGENTS.md`/`CLAUDE.md`/root files to both the orchestrator prompt and `ee_project_instructions` with a shared 64 KiB contract, `@skill:`/`@memory:` completion is hidden for external ACP agents, all TUI-local slash commands plus `adopt` are reserved against user templates, and user `middleware.toml` now merges with workspace rules (user conflicts win, workspace may add hints) with `ee do validate`/`ee do doctor` reporting every file and the effective set
- unify the memory surface: `/memory status` now bridges the durable SQLite store with session-note, curated-Markdown, and harness-experience counts, `/memory enable|disable [--user]` applies to the running agent host without restarting `ee`, the stale `runtime-only` notes prompt is corrected to describe the `persist_notes` opt-in, the dead 955-LOC semantic-memory adapter stack is removed, and `ee do agent memory status|list|prune|clear` exposes the same lifecycle headlessly
- make `[agents.rubber_duck]` the single source of truth for the EE-level critic: remove the dead `internal_model_id` backend key (legacy layers now fail closed instead of silently resurrecting an unwired model), keep only `external_agent_id` backed by a configured ACP agent, fix cross-layer merge so a workspace `external_agent_id` cleanly supersedes an inherited user backend, and stop the setup wizard from prompting twice by excluding the built-in `OPENCODE_CRITIC_*`/`OPENROUTER_RUBBER_DUCK_*` inputs from the provider-input flow
- remove the deprecated OpenRouter simple-provider mode so every OpenRouter session runs through the shared orchestrator (modes, model switching, skills, hooks, AGENTS.md, memory, subagents, MCP, session logs, and plugin host), wire the compaction knobs into the orchestrated `CompactionConfig` (`max_input_bytes`, `auto_retained_messages`, `auto_threshold_percent`) and retire the dead `OPENROUTER_COMPACT_MIN_MESSAGES`/`OPENROUTER_ORCHESTRATED` switches, bring OpenRouter to CLI parity with `--print-catalog`, `--print-route`, `--discover-models`, and `--usage`, add the shared `CommandProvider` slash-command wrapper and an OpenRouter `/usage` credit report, auto-derive model/critic families from the committed catalog, and consolidate exponential backoff into `ee_agent_protocol::exponential_backoff`
- move shared provider runtime settings into typed `[agents.servers.<id>]` config: `model`, `base_url`, `compaction_mode`, request timeouts, and retry bounds are validated by `ee do validate`/`ee do config` and passed to built-in providers through the canonical `EE_AGENT_*` contract, while `[agents] worktree_isolation`/`keep_worktrees` and the existing `[agents.approval]` classifier drive the host-global knobs; setup migrates built-in provider env inputs into the typed fields, OpenRouter now reads `.env` for every option, both providers ignore an untrusted workspace `.env` with a warning, and the legacy `agent-opencode.json`/`agent-openrouter.json` files are listed by `ee do doctor` with one deprecation warning per changed file
- make external MCP trust zero-ceremony: `:agents_mcp inspect|diff|trust|reload|prompt` and an `UNTRUSTED` health marker replace the CLI-only trust loop, `:config_reload` rebuilds the MCP host, `mcp add`/`rm` messages stop claiming grants cover only the built-in server, `mcp trust grant` prints the refreshed manifest digest, `revoke --transport` filters external stdio vs streamable HTTP, prompt arguments flow through the TUI and the new orchestrator `list_mcp_prompts`/`get_mcp_prompt` tools, resource/event/prompt primitives enforce the live `descriptor.trust` gate, sanitized tool-name collisions are reported with both originals, stdio failures carry a bounded redacted `stderr:` tail instead of discarding server diagnostics, and MCP elicitation is no longer advertised until a form UI exists
- import MCP servers from a repository-root `.mcp.json` as well as `.agents/mcp.json` and `$XDG_CONFIG_HOME/ee/mcp.json`, with TOML winning inside a directory and `.agents/mcp.json` outranking `.mcp.json`; add `[mcp.servers.<id>].enabled` so a higher layer can disable and a still higher layer re-enable a definition, keep disabled standard-JSON entries visible to `ee do agent mcp list`, decouple `[agents.servers]` and `[mcp.servers]` id namespaces, add a per-agent `mcp_servers` allowlist, expand `${ENV_VAR}` in stdio env and HTTP headers under the workspace trust gate, and fix MCP setup/management UX: quoted wizard args, a `cwd` prompt, `Bearer secret://...` header templates, post-add trust offer, `--prompt-secret`, `ee do agent mcp setup`, source-aware `list`/`rm`, and accurate external-server trust guidance
- unify the built-in `ee` proxy and external MCP routing: `session/load` now attaches the same ACP-native or stdio `ee` proxy entry as `session/new`/`session/resume`; the stdio `ee --mcp-proxy` fallback advertises the full stable toolset (terminal output/wait/kill/release, turn evidence, and fact verification route through the bridge or report `evidence_unavailable`), scopes terminal ownership to the proxy connection instead of a global `"proxy"` session, and no longer cancels in-flight pipelined calls; external stdio/HTTP MCP servers are mediated by the host over ACP when the agent supports it, keeping resolved env/header secrets in the host process and enforcing a forwarded trust manifest's pinned tool names and schema digests; `serve`/`serve-mcp` and `harness` forward `[mcp.servers]` through `RemoteHostConfig`, the external critic forwards the editor's configured servers, and OpenRouter simple mode fails session creation with orchestration guidance instead of silently dropping `mcpServers`
- unify the external MCP runtime: one session-scoped `McpSessionManager` now survives across prompt turns so stdio/HTTP servers spawn once per session instead of once per prompt, ready connections refresh their tool list without re-handshaking, and a changed session server list rebuilds the manager explicitly; the client and every ee MCP server (`EeMcpProxy`, `RemoteMcpServer`, and the orchestrator bridge) accept every standard revision from `2024-11-05` through `2026-07-28`, negotiating modern `server/discover` first with a legacy `initialize` fallback, while a server that only speaks retired HTTP+SSE now fails with explicit migration guidance
- fix ACP v2 streaming parity: server `Diff` translation emits structured `add`/`modify`/`delete` changes with absolute paths and clean git-patch headers, while the host maps v2 diffs back to v1 diff items; v2 `tool_call_content_chunk` appends to the reduced tool call, `terminal_update` output snapshots and UTF-8-safe `terminal_output_chunk` bytes render through the per-terminal transcript fallback, `state_update` running/requires-action surface as host events, whole `user_message`/`agent_message`/`agent_thought` upserts replace or clear the UI transcript through a new `MessageSynced` event, and title-less initial v2 `ToolCallUpdate`s construct with a placeholder title instead of being rejected
- carry v2 turn terminal state faithfully: idle `state_update` transfers end-turn `usage` into the v1-shaped `PromptResponse`, recoverable pause payloads ride `_meta.recoverable` and resurface as `TurnPausedRecoverable`, v2 prompt acceptance validates inbox capacity before emitting user/running updates, steered prompts no longer emit a phantom running state, and each turn emits exactly one idle even when steer waiters settle with it; `UsageUpdate.cost` now prints amount and currency instead of a debug struct
- unify ACP v1/v2 auth and session lifecycle: host connections dispatch the negotiated wire shape for `session/load` (v2 replay resume), `session/list`, `session/delete`, `session/close`, `session/cancel`, `authenticate`/`logout` (v2 `auth/login`/`auth/logout`), and `session/fork`; the server implements `session/delete` and `session/fork`, advertises auth methods on v1 `initialize`, preserves `mcpServers` on v2 replay resume, and fails v1 auth closed on v2 connections; `OrchestratorProvider` advertises and implements `session/fork` with copied conversation/transcript state and routes replay resume through the load path without `EE_CHECKPOINT_DIR`; the TUI lists ACP sessions from `/sessions`, requests provider deletion from `/delete`, uses provider-side `/fork` when advertised, and adds `/login`/`/logout` triggers for advertised auth methods
- unify session config options: `OrchestratorProvider` advertises standard `mode` and `model` `SessionConfigOption`s alongside effort so built-in and external agents share one `/mode` and `/model` path on v1 and v2, v2 `set_config_option` responses convert through `config_options_to_v1`, server-side `config_option_update` renames `configId`/`groupId` and preserves `_meta`, and a mode-less v2 session skips the removed `session/set_mode` instead of failing startup
- fix ACP v2 MCP-over-ACP: register `mcp/connect`, `mcp/message` (request + notification), and `mcp/disconnect` on the v2 client builder so v2 agents regain the ee file/terminal tool route, advertise the elicitation modes the host actually implements on v2 `initialize`, and preserve v2 session baseline and `authMethods` logout capabilities in the v1-shaped state the editor consumes
- auto-negotiate ACP v2 with v1 fallback on every agent connection (the default) while `[agents.servers.<id>].protocol` keeps a case-insensitive `auto`/`v1`/`v2` override, populate the negotiated version for both surfaces, report configured vs negotiated ACP version and capabilities in `/status`, `/doctor`, and the agent picker, and forward the selection through `serve`/`serve-mcp`
- collapse `[agents.sandbox]` and `[agents.terminal_sandbox]` into one host-global `[agents.sandbox]` surface with shared `read`/`network`/`write_paths`/`limits`/`on_unavailable` fields plus `terminal` and `agent_process` scopes; agent-process containment now fails closed when the sandbox backend is unavailable (`deny`/`prompt` abort the launch, `warn` degrades with an explicit warning) instead of silently starting unsandboxed, and the config schema is regenerated
- close terminal sandbox bypasses and extend containment: every prompt-free terminal path (session allow, agent-permission alignment, MCP server grant, `/approval`, trusted grant, classifier) now requires a ready sandbox and marks the dispatch sandboxed, session/alignment auto-resolutions fall back to an explicit prompt when the sandbox is unavailable, remote `serve` headless terminals and editor stdio MCP servers run under the resolved sandbox (fail closed), and `/harness` children inherit the agent-process sandbox
- resolve one canonical workspace root (nearest git root, else canonical directory) for every CLI, TUI, `serve`, rules, MCP, ACP, plugin, and grammar trust lookup, so launching `ee` or `ee do agent serve` from a repository subdirectory reads and writes the same `$state/ee/trust/<hex>.toml` instead of splitting authority across two files; the store now serializes reads and writes behind an advisory lock plus atomic rename and stops persisting `[rules] workspace_enabled` (the `[decision]` section is the only gate)
- gate repo-defined authority on workspace trust: `[agents.servers]`, `[mcp.servers]`, `[agents.references]`, workspace secret references, and `.ee/plugins` tracked by config-layer provenance refuse to launch, resolve, load, or inject on an untrusted workspace with an actionable status, while a trusted workspace activates them; runtime grammar `fetch`/`build` keep `--trust-workspace` as the explicit non-interactive override
- unify terminal execution authority across native ACP v1 `terminal/create`, the built-in `ee_terminal_create` tool, and ACP v2 command permissions on the one workspace terminal grant, never external MCP servers; remove the duplicate built-in `ee do trust mcp grant --server ee --execute|--unrestricted` and `mcp revoke --execute` paths, and make `workspace revoke`, `/trust revoke`, and `/permissions reset confirm` symmetric by clearing decision, terminal authority, persistent rules, MCP grants, and in-editor session trust state
- add in-TUI `/trust [status|grant|revoke|terminal [status|grant|grant --unrestricted|revoke]]` with live plugin, grammar, MCP, rule, and terminal reload; prompt for a startup decision only when the workspace defines repo servers, references, MCP servers, secret refs, or plugins, re-evaluate on mid-session repository switches with a one-time banner, and add `ee do trust terminal status` plus shared effective-authority output across `ee do trust`, `/permissions list`, and `/permissions test`
- add one agent-mode vocabulary across the bridge, pane, and status: built-in `ask`/`plan` share the read-only tool policy (plan only adds planning), `write` is the only built-in writable mode, custom ids are read-only only when listed in `agents.read_only_modes`, unclassified advertised ids fail closed for trusted writes and terminal, an explicit empty list opts every advertised mode into trusted auto-approval, and `ee do trust`, `/permissions`, and `/status` print the active mode classification and its source
- make `ee do trust terminal grant|revoke` the single terminal-authority path by removing the duplicate `ee do trust workspace grant --execute|--unrestricted` flags, and route every auto-approved terminal dispatch (trusted terminal grant, MCP server grant, classifier, autopilot, bypass, persistent allow) through one sandbox-readiness helper so `on_unavailable = "deny"` fails closed and `"prompt"` falls back to explicit approval instead of spawning unsandboxed
- make `/archive` a session picker listing every open and archived session: choosing an open row focuses it, choosing an archived row restores it, and `/archive save` archives the current session; `/archive list`, `/archive restore <N>`, and `/archive export <N>` remain for direct access
- move agent trust to the top-level `ee do trust` command tree (`workspace`, `terminal`, `mcp`, and bare/`status` unified status), remove the `ee do agent trust` subtree, and keep `ee do agent setup` as a printed alias of `ee do config setup agent`; `serve` and `serve-mcp` share one control-plane help template that states the editor/MCP-driver difference, and the agent sessions help now states prune-only
- document the five agent-mode permission axes plus the in-editor `/approval` switch in one vocabulary table (`wiki/agent-trust.md`), state that the approval classifier is a shortcut inside a mode rather than a mode, and surface the mapping in `--permission-mode` help, `/mode` and `/approval` help, config schema descriptions, and the OpenCode/OpenRouter setup manifests
- add `ee do trust` (also `ee do trust status`): one status command across every host-local trust store — workspace decision, terminal execution grants, safe-read profiles (auto-followed or explicit), built-in and external MCP grants with a stale-config flag, sandbox backend and policy, approval classifier, and configured read-only modes — each line ending with the exact command that changes it; reintroduces the top-level entry point (the earlier temporary alias removal kept `ee do trust workspace|mcp` as detailed views, which stay)
- consolidate the three host-local trust stores into one unified owner-only document per workspace, `$state/ee/trust/<hex>.toml`, with three separated sections behind one `schema_version = 1` line: `[decision]` (workspace decision and terminal grants), `[rules]` (persistent rules), and `[mcp]` (server grants); the first access migrates pre-unification documents in place and removes the `workspace-trust/` and `mcp-trust/` legacy paths, a section write never disturbs the other sections, corrupt or wrong-identity documents still fail closed, and the internal `App::workspace_trust_store()` accessor is renamed `rules_trust_store()` to end the name collision with `WorkspaceTrustStore` (the decision view)
- unify agent trust into minimal ceremony: a `trusted` workspace decision now auto-carries the application-owned safe-read bundles (`mcp_safe_read`, `git_readonly`, `terminal_readonly`) and the built-in `ee` MCP manifest as effective-only rules that withdraw with the decision — the `ee do trust grant|revoke --profile` CLI pair is removed, `[mcp.proxy]` stays default-on with agents mode, and the first native terminal prompt gains `Always: terminal commands in this workspace`, persisting the simple terminal opt-in on the workspace trust document; external whole-server MCP grants rename `--yolo` to `--all-tools` and terminal-unrestricted grants rename `--yolo` to `--unrestricted` (one flag, one meaning); consumed MCP server grants — stored or auto-followed — now require a non-read-only session and canonical in-workspace write targets, so ask/plan keep writes, executes, protected paths, and oversized content on the explicit approval path; `ee do agent setup` ends with a trust summary
- add durable agent transcript history: every live and archived session now writes an owner-only, byte-rotated JSONL journal under `$XDG_DATA_HOME/ee/agent-sessions/transcripts/`, the 1,500-item live and 200-line stderr trims are removed, `agent-sessions.json` keeps only registry metadata (plus a full fallback when the journal write fails), a torn final journal line is repaired before the next append, restore keeps the journal authoritative by ignoring the bounded load replay until the next user turn, archived sessions survive restart and restore through `/archive list` / `/archive restore <N>`, and `/delete` removes the session journal
- turn the provider durable session log on by default under `$XDG_DATA_HOME/ee/agent-sessions/session-log` with `EE_SESSION_LOG_DISABLE=1` and `EE_SESSION_LOG_DURABLE=false` opt-outs; explicit `EE_SESSION_LOG_DIR` still wins, and the existing 2,000-line / 50 KiB inline tool-output bound keeps the overflow recoverable from that log
- add `ee do agent sessions prune [--older-than-days N] [--all] [--dry-run]`: stale transcript archives and provider session logs are removed while live session ids from the client registry are protected, symlinks are skipped, and a dry run reports the same candidates without deleting
- harden workspace terminal execution trust: prompt-free native `terminal/create` now also requires a bare `PATH`-resolved executable and path-like argv operands that resolve inside the primary workspace root; explicit-path executables, external or traversal operands, ambiguous option-embedded paths, and shell-wrapper operands fall back to approval, while in-workspace relative and absolute operands still auto-run (still best-effort, not a sandbox)
- reuse the shared `ee-sandbox` process-tree monitor and limit policy in the plugin runtime while keeping plugin platform samplers, Windows job objects, and termination reasons compatible
- add OS sandboxing for prompt-free workspace terminal commands: Linux uses non-setuid `bwrap` and macOS uses `sandbox-exec`, with broad reads, workspace-only writes plus explicit grants, read-only `.git`, private `/tmp`, masked `/run`, network deny by default, per-command process isolation, `on_unavailable = "prompt" | "deny"`, and optional resource limits; `ee do trust workspace status` and `ee do doctor` report the backend and policy
- add opt-in ACP v2 agent-process containment through `[agents.sandbox] mode = "workspace-write"`, so commands the agent runs itself inherit workspace filesystem limits while model network access remains available
- add workspace terminal execution trust: `ee do trust terminal grant` stores a separate host-local opt-in on the workspace trust document (schema v2, v1 documents read as not granted), `ee do trust terminal revoke` removes only that opt-in, and `ee do trust workspace status` reports it; a granted trusted workspace auto-spawns native ACP v1 `terminal/create` only for simple commands with a primary-workspace cwd, no shell syntax/wrappers/leading assignments, no loader or path environment overrides, and a non-read-only agent mode, while safeguards, persistent denies, mandatory confirms, extra roots, external cwds, MCP terminal tools, and ACP v2 command permissions keep their existing approval paths; simple shell command text such as `mk lf` now normalizes to executable + argv for profile matching and persistent command trust
- add standard MCP JSON import: `.agents/mcp.json` in each workspace config directory and `$XDG_CONFIG_HOME/ee/mcp.json` now load the ecosystem `mcpServers` shape (local `command`/`args`/`env`, remote `url`/`headers`, optional `transport`/`type`, `disabled`), merge before the matching `.ee.toml` so explicit `[mcp.servers.<id>]` entries win on duplicate ids, keep workspace `secret://` provenance, resolve relative `cwd` against the workspace or ee config directory, skip HTTP+SSE and malformed entries per server, and report the imported files in `ee do doctor`
- remove the temporary top-level `ee do trust` and `ee do mcp trust` aliases; workspace trust and MCP trust now live only under `ee do trust workspace` and `ee do trust mcp`
- add MCP server trust: one host-local, workspace-trust-gated grant now covers the pinned `ee` MCP read tools and every workspace write tool in the stable manifest (edits, content-bearing writes, filesystem create/copy/move/delete, and workspace-memory mutations) across stdio and ACP, with `ee do trust mcp grant|revoke|status`, a `Trust MCP server (pinned tools)` approval option, manifest/schema pinning, cross-transport isolation, automatic inertness when workspace trust is revoked, and prompt-free dispatch for every covered tool once granted; terminal execution is a separate explicit opt-in (`ee do trust mcp grant --execute` or `Trust MCP server + terminal (run commands)`) that extends the grant with `ee_terminal_create` for validated argv, while external-network tools remain outside server trust and content writes stay bounded by the workspace write safety maxima

- add external MCP server trust for configured stdio and Streamable HTTP servers: `ee do trust mcp tools --server <id> [--json]` starts one server under a bounded runtime, lists exact tool names plus canonical schema digests and display-only annotations, then `ee do trust mcp grant --server <id>` pins exact `--read`/`--create`/`--write`/`--delete`/`--execute-tool` names or `--yolo` pins the current advertised list as `any` with `--read` overrides; grants bind workspace identity, server id, transport fingerprint, exact tool name, schema digest, category, and manifest digest, flow to ee-spawned agents as `_meta.ee.mcp_trust`, are verified against the live `tools/list`, and stay inert for untrusted workspaces, config repoints, schema drift, new or removed tools, and revoked grants; Ask/Plan run only read pins, write tiers and `any` need Write mode, execute needs its explicit pin plus Write mode, SSE/OAuth/resources stay out of scope, external ACP agents remain agent-owned, status/revoke report or remove external grants per server or execute pin, and trust remains a pinned authority grant rather than a sandbox
- add system clipboard integration (Vim `clipboard=unnamedplus` parity): plain `y`/`d`/`Y`, operators, and visual yanks now mirror to the OS clipboard and `p` reads it back, backed by `arboard` (X11, Wayland with `data-control`, macOS, Windows) with a tmux/screen-safe OSC 52 fallback for SSH and containers; new `clipboard` (default `unnamedplus`; opt out with `unnamed` or `off`), `clipboard_backend` (`auto`/`arboard`/`osc52`), `clipboard_osc52_max_bytes` (16 KiB raw cap), and `clipboard_wait_on_exit` (bounded 2 s) options, all settable via `:set` and the `EE_CLIPBOARD`/`EE_CLIPBOARD_BACKEND` overrides; explicit `"+`/`"*` are unchanged and failures surface one status message per failure streak. This changes default behaviour for existing users: plain yank/delete now reach the system clipboard
- extend `show_visible_whitespace` (`:set list`) with hardcoded vim `listchars`-style markers: `·` space, `→` tab, `╎` leading whitespace, `•` trailing whitespace, `␣` non-breaking space, `↵` end of line, and `<`/`>` at clipped left/right edges when wrapping is off; the marker pass now expands tabs to their `tab_width` stop itself, so marker cells keep the source line's display columns and the cursor no longer drifts on tab-indented lines, and tab expansion starts from the absolute scroll column so tab stops stay correct after a horizontal scroll
- add indent guides (vim-indent-guides / helix style) to the buffer pane: a vertical rule at each indent level of a line, drawn only where the row already has a leading-whitespace cell so empty lines stay empty and no cell is invented; the block planner reads at most the configured cap of rows beyond the fold-aware rendered rows on each side, so a function longer than the cap is detected without scanning the buffer; `indent_guides` (default `false`) enables the feature, `indent_guides_max_lines` (default `300`, `0` = unlimited) is the safety cap that keeps huge functions quiet, and `:set indentguides` / `:set indent_guides_max_lines=N` toggle both at runtime

- align bridge approvals with the agent's own ACP permission prompt: an `Allow once` / `Allow always` (or their reject counterparts) covers the matching `fs/write_text_file` / `terminal/create` request without a second prompt, keyed by ee-validated path+content or validated argv and never by agent display text; the permission prompt shows `ee verified` facts (canonical path, size, sha256 prefix, argv) or an unverifiable-payload note; `[agents.approval] alignment = "heuristic"` (host-global config only) also lets an opaque payload cover the next matching operation of the same class, `off` disables alignment, and `/permissions` reports exact/heuristic/would-resolve counters
- add a built-in read-only command allowlist (`safe_read` profile): in a trusted workspace, `ls`, `cat`, `head`, `tail`, `wc`, `stat`, `file`, `du`, `tree`, file, `find`/`fd`, `diff`/`cmp`, checksums, `sort`/`uniq`/`cut`/`comm`, `grep`/`rg`, read-only `git` inspection (`status`, `diff`, `log`, `show`, `blame`, `ls-files`, `ls-tree`, `rev-parse`, `describe`, `shortlog`, `name-rev`, `grep`, `check-ignore`, `count-objects`, `branch`, `tag -l`, `stash list`, `worktree list`), local package inventory (`npm/yarn/pnpm list`), and system info auto-allow without an approval prompt or persistent rule; per-command flag allowlists reject unknown or mutating flags, path operands must stay inside the canonical workspace, and traversal widening (recursive grep, hidden/ignored-file search flags, symlink follow, `rev:path` operands, `git cat-file`, checksum `--check`) is excluded, while persisted profile grants keep precedence
- replace time-bounded persistent approvals with `Allow always`: eligible terminal, write, MCP, and network-read prompts in a trusted workspace preview one workspace-wide pattern (exact argv or selected token prefix, write path prefix, exact MCP invocation, exact read-only host) and persist it with no expiry and no use budget; identical matchers reuse the existing rule, mandatory-confirm operations still refuse reusable grants, and revoking workspace trust makes stored always-allow rules inert
- add vault-backed MCP secrets: `ee do config setup mcp` stores prompted env/header values in the encrypted secrets store and writes only `secret://` references; stdio `env` resolves exact references, HTTP `headers` resolve exact references or one embedded token (`Bearer secret://<name>`), all under the same workspace trust gate and with fail-closed per-server skipping shown as failed pane entries
- add workspace trust for workspace-scoped `secret://` references: agent setup writes references straight into `.ee.toml`, ee asks once per workspace (keyed to the opened file's git root) on first open, listing agent and MCP reference locations, `ee do trust workspace grant|revoke|status` manages the host-local decision, and undecided or untrusted workspaces fail closed before reading any secret value
- add incremental runtime grammar builds: build stamps (pin + rev + staged source mtimes) skip recompiling unchanged grammars; rev-pinned git fetches skip the network fetch when the staged checkout already matches (`mk install` no longer rebuilds daily)
- split runtime grammar packaging: the default release now ships only `rust`, `toml`, and `yaml` (single source of truth in `scripts/runtime-default-languages.txt`), while the full grammar set ships as a checksum-verified, cosign-signed per-target `ee-language-pack-<version>-<target>.tar.gz`; `ee do runtime install <language>` (or `--all`, `--pack <file> --sha256 <hex>`) unpacks a prebuilt grammar into the user runtime root with no C compiler, Rust toolchain, cargo registry, or git checkout, records it in `.language-pack-installed`, and `ee do runtime health` prints the install command when a grammar is missing; `mk install` now rebuilds only the default grammars and prunes stale ones while preserving recorded pack installs
- beautify `ee do runtime fetch/build` output: short source refs (`crate:tree-sitter-ruby@0.23.1`, `github:owner/repo@<sha>`), `--verbose`/`-v` prints full staged/output paths, ANSI colors for labels when stdout is a tty
- add language catalog parity (sourced from the upstream zed editor docs): 36 git-pinned tree-sitter grammars and 18 bundled LSP servers generated from `zed-industries/zed` docs/src/languages
- add `filenames` + `globs` detection dimensions to `LanguageDefinition` with glob > basename > extension precedence; makefile, docker, and just now detect by filename/glob
- add external formatters: `[formatters.<id>]` definitions + `[languages.<id>].formatter` attachments with `external`/`language_server`/`none` dispatch; stdin/stdout runner with timeout + output cap (`docs/upgrades/external-formatters.md`)
- add format/checks on save: `format_on_save` (global + per-language), `code_actions_on_save` kinds auto-applied before save (`context.only` passthrough), and wire `trim_trailing_whitespace` into the save snapshot
- `:wq`/`:x` now fully exit once a deferred format-on-save pipeline completes; failed deferred saves clear the quit request and keep the session

### Fixes

- split an agent turn into one response group per agent response: once an assistant message answers a group, the next thought or tool call opens a new group, so expanding a completed turn shows only that response's reasoning and tool detail; every group in the turn collapses together when it ends, and message-id lookups stay within the current turn so providers that reuse ids never merge a new response into an older group

- stop re-rendering the whole agent transcript on every scroll event: the renderer caches each thread's maximum scroll offset, scroll input reuses it, and transcript or visibility changes invalidate the cache, keeping long live sessions responsive

- keep mouse-wheel and keyboard scrolling smooth while the transcript is pinned to the bottom: the first upward step now starts from the rendered bottom row instead of a stale `scroll` offset, so expanding a response or tool group no longer causes a multi-response jump

- format expanded tool-call detail as labelled `input:` / `output:` sections with pretty-printed, structurally redacted JSON, configured secret-value redaction, a 16 KiB per-section cap, and preformatted rendering that preserves JSON indentation; input and output rows use distinct colors

- organize `/status` into a sectioned table: session identity and runtime/config fields render through the same width-aware notice table as `/keys`, while the footer keeps a short `status: <session> · <agent> · <connection>` line

- render agent replies and thoughts with real paragraph gaps and GitHub-style tables: blank source lines now produce a visible blank row instead of only a copy-time flag, and pipe tables render as width-aware boxed tables with left/center/right column alignment, wrapped cells, and inline markers stripped

- resolve durable workspace memory through the shared `ee` user state directory, so macOS no longer reports `availability=Unavailable` because `dirs::state_dir()` is absent; editor state and the SQLite store now share one `ee-paths` fallback chain
- recover agent sessions whose registry record was lost: the transcript journal repopulates `/archive list`, failed restores stay archived instead of being dropped by the next registry write, `/archive export <N>` writes a redacted Markdown copy without reconnecting, the registry stays owner-only, and test builds without an injected state base no longer overwrite the real `agent-sessions.json`
- keep the agent session registry intact when ee exits without opening the agents pane, write it through an owner-only atomic rename, and log registry write failures instead of losing them silently
- keep search-match highlighting aligned on lines the whitespace pass rewrote: matches are now located in the source line and painted through the display-column annotation overlay, instead of assuming the rendered spans are byte-identical to the line after tab expansion and visible-whitespace marker substitution
- expand tabs with the configured `tab_width` everywhere instead of a hardcoded 4: cursor placement, mouse hit-testing, horizontal scroll slicing, annotation and swift-motion overlays, and the `goto_column`/`goto_first_nonwhitespace`/swift-jump gestures all agree with the rendered tab stops again, and `goto_column` carries the resolved `tab_width` to the backend so it maps display columns back to bytes with tab stops instead of treating tabs as zero-width
- make the color-column and visual-selection overlays measure display width instead of character counts, so wide glyphs are painted whole and the highlight does not drift on CJK lines
- place the command-line and picker-search cursors by display width instead of byte length, so the caret stays with the text after wide glyphs

- keep pre-existing persisted agent transcripts readable after the approval-preview field was added: permission items without a `preview` member restore as unverifiable instead of silently failing the whole workspace record parse
- escape control characters in the ee-verified permission summary (write paths, terminal tokens) so a crafted in-workspace path cannot move the terminal cursor or forge extra summary fields in the prompt, transcript, or transcript export
- reject values that only embed `secret://` in agent env and MCP stdio env instead of passing the unresolved template to the child process; exact references and MCP header templates are unchanged
- retire a lower-layer MCP server when a higher-priority layer declares a different transport, even if that layer's patch is incomplete, instead of leaving the old transport effective
- surface skipped agent launches (workspace trust, missing store, unresolved secret) in `:doctor` and the status line, mirroring the MCP failed-server pane entries
- print the exact `ee do secrets delete <name>` commands for the vault entries a removed MCP server leaves behind, and stop `expect`-ing on agent setup secret names
- cut YAML render-path syntax cost ~19x at the top of file and 2-3x at depth (26.7 ms to 1.4-14.7 ms for a 200-line window on a 5,000-line fixture, all within the 16.7 ms frame budget): the context collection end is bounded (parse still starts at document start), the highlight walk only visits segments a capture can overlap, and match/capture budgets plus query scans are scoped to the requested window rows — which also fixes deep YAML windows silently rendering without spans once prefix captures consumed the budget

- runtime build/fetch now skip per-grammar failures instead of aborting the whole run: each failure is logged with language + stage + reason, remaining grammars still build, command exits 0
- defer swift grammar: tree-sitter-swift is codegen-only (no `src/parser.c` in the repo), recorded in the catalog and manifest
- fix multi-grammar repo dialect selection: tree-sitter.json manifests now win over the repo-root parser shortcut, so helm builds `go-template-helm` (`tree_sitter_helm`) instead of the root `go-template` grammar
- add `scripts/language-catalog/sync.sh` + `generate.py` pipeline emitting `references/language-catalog.json` and checked-in Rust catalogs
- add runtime catalog validation tests for git-pinned grammar sources and detection data

## 0.11.30 - 2027-01-01

### Features

- parallelize MCP-over-ACP and add ephemeral bridge file cache (`6a2d61f1`)
- add off-UI bridge read worker and turn-scoped read cache (`dde9be78`)
- add outer fresh-context Ralph loop and /ralph slash command (`87493dff`)
- add headless ee agent ralph subcommand (`85102417`)
- add staged pressure compaction for root and subagent turns (`6d78540c`)
- add ee-diff engine and interactive two-way diff viewer (`e26c2430`)
- add diff staging, ref picker, and three-way merge workspace (`7e98feff`)
- add standalone diff and merge CLI with Git tool integration (`24a1b9b1`)


### Fixes

- unblock search on rope leaf boundaries and duplicate plugin paths (`67058c8a`)
- group failed edit attempts per loop iteration (`d747858a`)
- auto-allow expired approval prompts with countdown (`4e624ca3`)
- move LSP status items into right-edge hover panel (`a030a538`)
- route formatter and progress statuses into hover panel (`1631800c`)
- eliminate agent-mode context bloat, duplicate logging, and replay bugs (`78a81a28`)
- eliminate context bloat, duplicate planes, and cache invalidation (`6bd45ab7`)
- prevent cache churn, duplicate reminders, and transcript bloat (`ea75a4e1`)
- close inner-loop gaps across resume, guided turns, and mid-turn compaction (`6905dc02`)
- disable stop gate in host approval dispatch test (`492ad8c5`)
- update chat area clock to local (`b5f2f174`)
- update assertion due to change in StopGate (`0fca2192`)
- treat existing paths and directories as paths in ee diff (`883081fb`)
- render diff lines past the default 256-line request window (`11ac249d`)
- populate diff sidebar with revision range changed files (`0b072e70`)
- preserve diff layout while switching sidebar files (`f489293a`)
- eliminate VLF scroll flicker, editor loading placeholders, and slow VLF exit (`28fa4983`)
- restrict h/j/k/l coalescing to explicit repeat event (`17752fcb`)
- update expected ops (`bee88774`)


### Documentation

- add agent harness improvements and ephemeral read cache plan to ISSUES.md (`73272047`)
- add git diff viewer and 3-way merge tool plan to ISSUES.md (`20c8c5ed`)


### Tests

- eliminate parallel-load races in long-line and agent-pane tests (`443dd629`)
- wait for turn readiness in remaining agent-pane transcript tests (`c18c98e2`)
- wait for post-resume terminal evidence in live openrouter resume test (`075d8e68`)
- eliminate async shell output race in PTY attach revision test (`060fcf67`)


### Maintenance

- trim core render, runtime-loader, lsp, and rpc hot paths (`4537d700`)
- update wiki submodule (`8eaf0ae2`)
- eliminate cursor movement lag on long lines and VLF buffers (`ec835346`)
- optimize editor redraw loop, rope updates, gutter, VLF motions, and render pipeline (`b9a171b5`)
- add release rollback and default install, split pre-commit and pre-push hooks (`ced43a12`)


## 0.11.29 - 2027-01-01

### Features

- parallelize MCP-over-ACP and add ephemeral bridge file cache (`6a2d61f1`)
- add off-UI bridge read worker and turn-scoped read cache (`dde9be78`)
- add outer fresh-context Ralph loop and /ralph slash command (`87493dff`)
- add headless ee agent ralph subcommand (`85102417`)
- add staged pressure compaction for root and subagent turns (`6d78540c`)
- add ee-diff engine and interactive two-way diff viewer (`e26c2430`)
- add diff staging, ref picker, and three-way merge workspace (`7e98feff`)
- add standalone diff and merge CLI with Git tool integration (`24a1b9b1`)


### Fixes

- unblock search on rope leaf boundaries and duplicate plugin paths (`67058c8a`)
- group failed edit attempts per loop iteration (`d747858a`)
- auto-allow expired approval prompts with countdown (`4e624ca3`)
- move LSP status items into right-edge hover panel (`a030a538`)
- route formatter and progress statuses into hover panel (`1631800c`)
- eliminate agent-mode context bloat, duplicate logging, and replay bugs (`78a81a28`)
- eliminate context bloat, duplicate planes, and cache invalidation (`6bd45ab7`)
- prevent cache churn, duplicate reminders, and transcript bloat (`ea75a4e1`)
- close inner-loop gaps across resume, guided turns, and mid-turn compaction (`6905dc02`)
- disable stop gate in host approval dispatch test (`492ad8c5`)
- update chat area clock to local (`b5f2f174`)
- update assertion due to change in StopGate (`0fca2192`)
- treat existing paths and directories as paths in ee diff (`883081fb`)
- render diff lines past the default 256-line request window (`11ac249d`)
- populate diff sidebar with revision range changed files (`0b072e70`)
- preserve diff layout while switching sidebar files (`f489293a`)
- eliminate VLF scroll flicker, editor loading placeholders, and slow VLF exit (`28fa4983`)
- restrict h/j/k/l coalescing to explicit repeat event (`17752fcb`)
- update expected ops (`bee88774`)


### Documentation

- add agent harness improvements and ephemeral read cache plan to ISSUES.md (`73272047`)
- add git diff viewer and 3-way merge tool plan to ISSUES.md (`20c8c5ed`)


### Tests

- eliminate parallel-load races in long-line and agent-pane tests (`443dd629`)


### Maintenance

- trim core render, runtime-loader, lsp, and rpc hot paths (`4537d700`)
- update wiki submodule (`8eaf0ae2`)
- eliminate cursor movement lag on long lines and VLF buffers (`ec835346`)
- optimize editor redraw loop, rope updates, gutter, VLF motions, and render pipeline (`b9a171b5`)


## 0.11.28 - 2026-12-31

### Features

- parallelize MCP-over-ACP and add ephemeral bridge file cache (`6a2d61f1`)
- add off-UI bridge read worker and turn-scoped read cache (`dde9be78`)
- add outer fresh-context Ralph loop and /ralph slash command (`87493dff`)
- add headless ee agent ralph subcommand (`85102417`)
- add staged pressure compaction for root and subagent turns (`6d78540c`)
- add ee-diff engine and interactive two-way diff viewer (`e26c2430`)
- add diff staging, ref picker, and three-way merge workspace (`7e98feff`)
- add standalone diff and merge CLI with Git tool integration (`24a1b9b1`)


### Fixes

- unblock search on rope leaf boundaries and duplicate plugin paths (`67058c8a`)
- group failed edit attempts per loop iteration (`d747858a`)
- auto-allow expired approval prompts with countdown (`4e624ca3`)
- move LSP status items into right-edge hover panel (`a030a538`)
- route formatter and progress statuses into hover panel (`1631800c`)
- eliminate agent-mode context bloat, duplicate logging, and replay bugs (`78a81a28`)
- eliminate context bloat, duplicate planes, and cache invalidation (`6bd45ab7`)
- prevent cache churn, duplicate reminders, and transcript bloat (`ea75a4e1`)
- close inner-loop gaps across resume, guided turns, and mid-turn compaction (`6905dc02`)
- disable stop gate in host approval dispatch test (`492ad8c5`)
- update chat area clock to local (`b5f2f174`)
- update assertion due to change in StopGate (`0fca2192`)
- treat existing paths and directories as paths in ee diff (`883081fb`)
- render diff lines past the default 256-line request window (`11ac249d`)
- populate diff sidebar with revision range changed files (`0b072e70`)
- preserve diff layout while switching sidebar files (`f489293a`)
- eliminate VLF scroll flicker, editor loading placeholders, and slow VLF exit (`28fa4983`)
- restrict h/j/k/l coalescing to explicit repeat event (`17752fcb`)
- update expected ops (`bee88774`)


### Documentation

- add agent harness improvements and ephemeral read cache plan to ISSUES.md (`73272047`)
- add git diff viewer and 3-way merge tool plan to ISSUES.md (`20c8c5ed`)


### Maintenance

- trim core render, runtime-loader, lsp, and rpc hot paths (`4537d700`)
- update wiki submodule (`8eaf0ae2`)
- eliminate cursor movement lag on long lines and VLF buffers (`ec835346`)
- optimize editor redraw loop, rope updates, gutter, VLF motions, and render pipeline (`b9a171b5`)


## 0.11.27 - 2026-12-21

### Features

- bind Ctrl-P to file picker and move thread cycling to Ctrl-> / Ctrl-< (`33bd5798`)
- send multiline prompt with Ctrl-Enter in prompt editor (`1617f12b`)
- report MCP trust state in agent mcp list (`470c7c43`)


### Fixes

- resolve tgx live-session failures across web, terminal, sandbox, MCP (`49627651`)
- restore agent mention completion for skills, memories, and refs (`fa5440a5`)
- replace /queue toast with prompt-queue picker modal (`3edb4dcf`)
- refresh live agent sessions when MCP trust changes (`bd3558f6`)
- dedupe validation checks and label automatic validation (`c8f41e0d`)
- wire plugin config and plugin lifecycle controls (`a250636c`)
- report sync save failures and retain startup plugin events (`721c20bc`)
- speed up live pane and wait-dominated tests (`81b785dc`)


### Tests

- speed up slow runtime loader and derive UI tests (`34cd36af`)


### CI

- update live agent-pane test filters after rename (`77bb8b4d`)


### Maintenance

- rename phase-numbered tests to descriptive names (`45144466`)


## 0.11.26 - 2026-12-20

### Features

- add persistent PTY terminals and read-only live attach (`4ef77313`)
- add editable terminal attach and terminal cleanup (`3e764224`)


### Fixes

- sync agent read/search buffers and line-bound tune pruning (`2bda1816`)
- repair agent tool evidence, read/search, and wait timeouts (`d9424c16`)
- render tool content as output section (`e69cb108`)


### Documentation

- add persistent PTY terminal session plan (`718ea62d`)


### Maintenance

- remove dead_code and too_many_arguments lint allows (`fa75dabf`)


## 0.11.25 - 2026-12-19

### Features

- update rubber duck gaps (`eb1d1994`)


### Fixes

- wire subagent admission, structured handoff, and root reconciliation (`e64aec39`)
- stabilize provider adapter recovery tests under CI load (`f41a3b00`)


### Tests

- update to clearly lock the config in userspace (`a91bdb87`)


## 0.11.24 - 2026-12-17

### Features

- add turn changes dialog, diff overlay, and hover stats (`51f61f85`)
- implement ACP v2 elicitation (`9d1c8c65`)
- implement full ACP v2 cancellation (`2ead14a8`)


### Fixes

- honor platform data and config dirs in installers and runtime lookup (`b6658322`)


## 0.11.23 - 2026-12-17

### Features

- add default keyless web search pool (`ffcaf513`)


### Fixes

- eliminate transcript render freezes on huge tool output (`f2fd33f0`)
- eliminate transcript render freezes on huge tool output (`edab2707`)
- bound structured tool output and preserve prompt context on truncation (`a7f19aba`)


### Tests

- update existing test failure (`24c76373`)


## 0.11.22 - 2026-12-16

### Features

- compact agent status bar with hover floating details (`a8137a57`)


### Fixes

- report OpenCode model context limit and session usage (`b79ce899`)
- make session compaction preserve tool evidence and actually shrink model context (`7e0d9d83`)
- use streaming/session headers for compaction, persist summary across reload, and surface v2 errors (`d36970ae`)


### CI

- re-enable pinned macos-15 aarch64 release builder (`53901b30`)


## 0.11.21 - 2026-12-16

### Features

- add trust store changes (`8ea6ee79`)
- unify agent-mode trust and permission ceremony (`6a090f73`)
- harden session persistence (`18727732`)
- unify trust, approval, sandbox, and mode authority (`41e13ba2`)
- unify trust, approval, sandbox, and mode authority (`ad338bb3`)
- redesign web frontend around Fitts's Law UX (`75080929`)
- improve web frontend UI (`8fd9bcb1`)
- canonicalize workspace trust store and gate repo authority (`27dd761f`)
- unify permission evaluation, alignment, and mode enforcement (`1aa8ffee`)
- unify fail-closed sandboxing across terminal, remote, and MCP (`61e9df55`)
- unify ACP v1/v2 lifecycle and streaming parity (`c1bc8786`)
- unify MCP runtime, discovery, and external trust UX (`dd0594b6`)
- consolidate provider runtime and critic configuration (`d9301436`)
- unify memory lifecycle and knowledge trust boundaries (`74dfd72e`)
- unify remote host, harness, CLI/TUI parity, and UX polish (`0a88630f`)
- unify errors (`622afe24`)
- implement unification of gaps found (`d23c6c9e`)
- close remaining u8.4 acp, mcp, provider, memory, and serve seams (`5ad85138`)
- deliver zero-config onboarding and flattened agent CLI (`8eefbf0f`)
- close phase u10 audit items and split oversized modules (`2742d501`)
- close phase u10 audit items and split oversized modules (`9ca5bfed`)
- update doc check errors and store vault agents (`c2da335e`)
- close phase u11 audit and add annotation-driven mcp trust (`8f5ca71d`)
- unbounded read-only rubber-duck critique with rich context and resilient parsing (`0e483173`)
- unify rubber-duck config and critic routing (`ba958079`)
- add rubber-duck shorthands, live routing, and compact findings (`e17a3414`)
- make rubber duck fully client-owned over ACP (`cf4de938`)
- update macos host binding secret (`e14078dd`)
- mouse text selection with highlight and yank (`aedf40fe`)
- body-only selection with reflowed copy (`16da90d5`)
- body-only selection with reflowed copy (`bf064ba4`)
- rank rubber duck auto models by provider capability and price (`32963db5`)
- add portable function-key aliases for agent actions (`c4690c09`)
- render /keys as a grouped, aligned table (`2ddd74ab`)
- split response groups per agent response (`c9054480`)


### Fixes

- render agent thoughts and final responses as markdown (`96d7b21e`)
- close phase U12 trust, session, and UX gaps (`d88bf693`)
- resolve workspace store through shared state paths (`59a4174c`)
- render paragraph gaps and markdown tables (`fc3a407a`)
- render /status as a sectioned table (`678f6afe`)
- format expanded tool-call input and output (`3b86b018`)
- treat /dev/null as a discard sink across every guard (`bfcd21d3`)
- narrow device-sink grants and gate linux tests (`907288ba`)
- scroll from the rendered bottom when pinned (`8fdad7dc`)
- keep reused message ids inside their own turn (`c1c039af`)
- render rubber-duck findings and progress cleanly (`6f902cd3`)
- harden rubber-duck critic reliability and add /rubber-duck fix (`7b30b1a5`)
- organize and highlight ee doctor output (`e9b6b2d0`)


### Documentation

- add agent-mode trust unification and minimal-ceremony UX section (`1796f391`)
- update wiki on unified trust (`954b4b7d`)
- add agent mode full unification roadmap to ISSUES.md (`4d7785f6`)
- add Part 2 (Phases U8-U9) unification closure and OOTB UX roadmap (`d016f3d1`)
- add phase u10 audit closure items and reset part 2.1 criteria (`9f82bd0a`)
- add phase u11 post-u10 audit closure items (`963cee46`)
- add u11.4 external mcp hint classification and unrestricted trust (`aceda067`)
- add phase u12 concrete post-u11 closure checklist (`67f121ff`)
- add Part 3 unified zero-config rubber duck overhaul plan (`ea6192c3`)
- enforce single rubber-duck invariant in ISSUES.md Part 3 (`d2a48bec`)
- enforce single unconstrained rubber-duck plan in ISSUES.md Part 3 (`7bc3157a`)
- add Phase U16 pure-ACP client rubber-duck plan to ISSUES.md (`94725e8e`)
- add Phase U16 pure-ACP client rubber-duck plan to ISSUES.md (`9658a38a`)
- add phased CLI subcommand restructure plan (`54c466a8`)


### Tests

- serialize state-dir env override and clarify storage paths (`cdc28fea`)
- fix failing tests (`217c1a25`)


### CI

- update build targets as CI build wasm32 example (`99b0ebc1`)


### Maintenance

- cleanup artifacts (`6608d711`)
- cache the transcript scroll bound (`5619aa43`)
- split CLI args, dispatch, and cli_tree tests (`caf4f631`)
- promote root CLI commands and remove do tree (`9978599c`)
- group root help and finish command-tree migration (`03a4a7c9`)
- migrate CI, installer, scripts, and docs to root command tree (`66fea1db`)


### Other Changes

- update task yaml (`04922291`)


## 0.11.20 - 2026-12-02

### Features

- allow exact mk lf in workspace-trusted safe read (`f22f2a8`)
- add ACP v2 client tool continuity behind per-agent opt-in (`4d8bb7c`)
- import standard mcpServers JSON from workspace and user config (`8991678`)
- add explicit workspace terminal execution grant (`c74f74f`)
- persist full session transcripts, archives, and prune (`21ee436`)
- hardening terminal (`1b1235d`)
- sandbox terminal and agent processes on Linux and macOS (`ad26955`)
- add provider-scoped /usage command to ee-agent-opencode (`5873330`)
- show session model and reasoning effort in pane (`9b3355f`)
- add read-on-demand @ref file mentions (`5206357`)
- auto-run trusted sandboxed commands and honor classifier approval (`f7d8542`)
- add unrestricted terminal execution grant (`3554e19`)
- unify trust CLI and add MCP server management (`ff5b2e2`)
- add mcp yolo trust (`1cc2927`)
- cache classifier verdicts and preview write diffs (`fed0fe6`)
- run inv/dom proposers and probe rollouts concurrently (`edbfc7a`)
- update harness and fix hint on harness end (`7b195ff`)
- add harness status update on chat area (`f30dcf3`)
- add external MCP server trust for stdio and streamable HTTP (`7f60eca`)


### Fixes

- open mention picker for bare @ completion (`3a38e92`)
- bind Ctrl-W to delete previous word in composer (`e266210`)
- keep failed turns retryable while the connection is alive (`c8a73b4`)
- keep failed turns retryable while the connection is alive (`2294682`)
- unify yolo terminal gates and tighten sandbox env (`73ff97b`)
- toggle only clicked tool detail on mouse click (`ab7a1a9`)
- tap the host event pump instead of stealing its receiver (`8bf798f`)
- answer child approvals by ACP request id (`24cbb84`)
- stream progress lines before the child exits (`f959808`)
- collapse turn system notices with response groups (`b35e9be`)
- regenerate checked-in config schema (`b0df9fd`)
- resolve nested skill script references during adopt (`e77f829`)
- wait for reconnect restore before asserting (`7a4ff0b`)


### Documentation

- add artifact for subagents ACP (`337fedd`)
- add external agent support trust (`a0689b4`)


### CI

- run all-features tests and pin test workspaces (`0743d17`)
- disable macOS runners pending hosted arm64 capacity (`b6c80f4`)


### Maintenance

- remove top-level trust and mcp aliases (`19eba4e`)
- remove backup from commits (`f4285d1`)


### Other Changes

- update release to have no verify flag (`8ffc4e5`)


## 0.11.19 - 2026-11-25

### Fixes

- retry grammar fetches and shallow-clone rev pins (`6e888cc`)
- repair vlf overlay pager intra-doc links (`35c5dab`)


### CI

- make prebuilt language pack optional (`a597776`)


### Maintenance

- split modules above 1600 loc (`bb18985`)


## 0.11.18 - 2026-11-25

### Fixes

- retry grammar fetches and shallow-clone rev pins (`6e888cc`)


### CI

- make prebuilt language pack optional (`a597776`)


### Maintenance

- split modules above 1600 loc (`bb18985`)


## 0.11.17 - 2026-11-25

### Features

- recursive harness improvement loop (`041f896`)
- improve harness hardening (`12a4e02`)
- ship core runtime grammars and prebuilt language packs (`95716fa`)
- close part 11.2 parity gaps (`f0bb0ec`)
- add fuzzy picker to agent setup and openrouter model selection (`aaa2967`)
- add tool approval classifier (`fedc709`)
- add runtime model picker to agents pane (`f8c335a`)
- update workspace memory and removed docs/upgrade (`8392c85`)
- derive reasoning effort from model catalogs (`1524c53`)
- add pinned MCP server trust grants (`a4336c3`)
- add explicit MCP terminal execution trust (`c120b97`)
- allow agent notes and facts in read-only session modes (`7626604`)


### Fixes

- make mk install use only default grammars (`9ea28d8`)
- unblock docs and macOS tempdir test (`636c1a0`)
- improve setup UX and fix workspace trust warning (`47fcf58`)
- scope setup model choices per surface and add fuzzy picker (`489a514`)
- resolve real ee cli for /harness child process (`79ac73a`)
- close adopt test and reflect library-root gaps (`29f2be2`)
- on bugs on keymap and toast (`8cb4945`)
- collapse restored transcript response groups, including late replay chunks (`ac2d7c4`)
- complete advertised config aliases in slash completion (`dc65464`)
- complete MCP server trust coverage (`0580f52`)


### Documentation

- add plan harness for evolving harness (`3f8f57e`)
- add parity docs for harness (`899ba5a`)
- add MCP tool inventory with drift coverage (`08f22db`)
- update and tick finished items (`72033da`)


### Tests

- isolate host workspace trust from local state (`953693b`)
- isolate render tests from checkout workspace config (`0e32958`)
- give backend syntax renders a test-only time budget (`32c28d4`)
- widen custom LSP startup wait under suite load (`1a3e64c`)


### CI

- pin toolchains and reduce cache duplication (`f1f232b`)


### Other Changes

- add skill for improving the agent mode on ee (`a0b6261`)


## 0.11.16 - 2026-11-25

### Features

- recursive harness improvement loop (`041f896`)
- improve harness hardening (`12a4e02`)
- ship core runtime grammars and prebuilt language packs (`95716fa`)
- close part 11.2 parity gaps (`f0bb0ec`)
- add fuzzy picker to agent setup and openrouter model selection (`aaa2967`)
- add tool approval classifier (`fedc709`)
- add runtime model picker to agents pane (`f8c335a`)
- update workspace memory and removed docs/upgrade (`8392c85`)
- derive reasoning effort from model catalogs (`1524c53`)
- add pinned MCP server trust grants (`a4336c3`)
- add explicit MCP terminal execution trust (`c120b97`)
- allow agent notes and facts in read-only session modes (`7626604`)


### Fixes

- make mk install use only default grammars (`9ea28d8`)
- unblock docs and macOS tempdir test (`636c1a0`)
- improve setup UX and fix workspace trust warning (`47fcf58`)
- scope setup model choices per surface and add fuzzy picker (`489a514`)
- resolve real ee cli for /harness child process (`79ac73a`)
- close adopt test and reflect library-root gaps (`29f2be2`)
- on bugs on keymap and toast (`8cb4945`)
- collapse restored transcript response groups, including late replay chunks (`ac2d7c4`)
- complete advertised config aliases in slash completion (`dc65464`)
- complete MCP server trust coverage (`0580f52`)


### Documentation

- add plan harness for evolving harness (`3f8f57e`)
- add parity docs for harness (`899ba5a`)
- add MCP tool inventory with drift coverage (`08f22db`)
- update and tick finished items (`72033da`)


### Tests

- isolate host workspace trust from local state (`953693b`)
- isolate render tests from checkout workspace config (`0e32958`)
- give backend syntax renders a test-only time budget (`32c28d4`)


### CI

- pin toolchains and reduce cache duplication (`f1f232b`)


### Other Changes

- add skill for improving the agent mode on ee (`a0b6261`)


## 0.11.15 - 2026-11-25

### Features

- recursive harness improvement loop (`041f896`)
- improve harness hardening (`12a4e02`)
- ship core runtime grammars and prebuilt language packs (`95716fa`)
- close part 11.2 parity gaps (`f0bb0ec`)
- add fuzzy picker to agent setup and openrouter model selection (`aaa2967`)
- add tool approval classifier (`fedc709`)
- add runtime model picker to agents pane (`f8c335a`)
- update workspace memory and removed docs/upgrade (`8392c85`)
- derive reasoning effort from model catalogs (`1524c53`)
- add pinned MCP server trust grants (`a4336c3`)
- add explicit MCP terminal execution trust (`c120b97`)
- allow agent notes and facts in read-only session modes (`7626604`)


### Fixes

- make mk install use only default grammars (`9ea28d8`)
- unblock docs and macOS tempdir test (`636c1a0`)
- improve setup UX and fix workspace trust warning (`47fcf58`)
- scope setup model choices per surface and add fuzzy picker (`489a514`)
- resolve real ee cli for /harness child process (`79ac73a`)
- close adopt test and reflect library-root gaps (`29f2be2`)
- on bugs on keymap and toast (`8cb4945`)
- collapse restored transcript response groups, including late replay chunks (`ac2d7c4`)
- complete advertised config aliases in slash completion (`dc65464`)
- complete MCP server trust coverage (`0580f52`)


### Documentation

- add plan harness for evolving harness (`3f8f57e`)
- add parity docs for harness (`899ba5a`)
- add MCP tool inventory with drift coverage (`08f22db`)
- update and tick finished items (`72033da`)


### Tests

- isolate host workspace trust from local state (`953693b`)


### CI

- pin toolchains and reduce cache duplication (`f1f232b`)


### Other Changes

- add skill for improving the agent mode on ee (`a0b6261`)


## 0.11.14 - 2026-11-21

### Features

- auto-apply trusted-workspace writes inside the trust root (`ca0ded3`)
- skip trusted-write auto-approval in read-only agent modes (`0b6daa6`)
- improve contract on agent mode (`107685b`)
- implement limits on agents (`767b1ff`)
- update for stable prompt and runtime (`28b848f`)
- add tool guidance (`7e72e2e`)
- add workspace prompt context and mode policy (`eca7a58`)
- add MCP prompt plane and DSH-shaped compaction checkpoint (`ad658fc`)
- unify global instructions, runtime deltas, and compaction funnel (`33401b9`)
- add append-only session log, stop gate, and checkpoint branch (`029ba67`)
- add guidance on all tests (`714620e`)
- add durable logs on agents (`e5fd190`)
- add prompt cache breakpoints, mid-turn instructions, multimodal offload (`d8fa76e`)
- add worktree isolation, background terminals, timeout tiers (`6f57f8b`)
- add skill catalog, resumable subagents, approval classifier (`95fc0ce`)
- update openrouter and opencode agent (`da93d41`)
- opencode/openrouter calling parity gaps 4-5 (`05679b0`)
- match opencode prompt-cache and tool-control calling behavior (`111158c`)
- complete opencode/openrouter calling parity gaps 8-10 (`b4e226d`)
- add sampling knobs, deep-merged provider options, phase timeouts (`a403786`)
- add fix for bounded calls (`da4f186`)
- add loop summary, streaming tool deltas, hosted tool continuation (`057bc1c`)
- add provider compaction, agent config files, and usage probe (`fcc0715`)
- land opencode/openrouter prompt-payload and catalog parity gaps (`2e33ab0`)
- complete opencode/openrouter calling-parity part 6 (`8be1fb6`)
- wire session affinity, continuation, and capability gates (`c8868ba`)
- complete Part 8 parity improvements (`712cdc3`)
- fork/branch from specific assistant response + agent_fork_selected_response keymap action (`effb9b2`)
- add deterministic record/replay harness for provider transports (`f573e45`)
- update the agent revert (`e66c1fb`)
- add compact tool for agents to execute (`24fc8ad`)
- add user-defined agents, commands, and prompt attachments (`f5fb79d`)
- add file-backed memory entries under .agents/memories (`961719f`)
- add memory entry create, update, and delete tools (`8c96613`)
- add external read approval, session transfer, usage stats, and references (`f77d09f`)
- remote agent (`13a7b27`)


### Fixes

- gaps on agents have been fixed (`9e93d47`)
- complete harness gaps and enable agents by default (`6c155bb`)
- complete approval classifier audit trail and ISSUES ticks (`3f51793`)
- compact on overflow and make bounded tool output observable (`8653757`)
- close part 7 slice r3 correctness findings (`02e1493`)
- gate hosted tool replay on the producing route (`f3b71a8`)
- audit and close the part 7 reported findings (`1c9b999`)
- update failing tests (`4caa304`)
- config schema drift (`c6bde31`)
- isolate agent permission state and route /model through advertised config (`2b54a15`)
- canonicalize paths on macOS and repair doc links (`974e579`)
- dedupe terminal turn events and rename ee-cli snapshots (`2e86708`)
- run trusted agent terminals in the app workspace (`1477615`)
- stop mk install from re-cloning every grammar (`09f1fce`)
- enforce resource limits on macOS (`8999e41`)
- pass rusage buffer directly to proc_pid_rusage (`013cf49`)
- convert mach ticks to seconds for macOS CPU limits (`2efca4d`)
- keep final response summary out of chat transcript (`0986c9f`)
- clear inherited git env for worktree commands (`b685a3b`)


### Documentation

- parity to dsh (`9c7e30b`)
- add wiki changes (`1b65a77`)
- update issues for parity gaps (`e047f91`)
- update with divergence audit (`431bb08`)
- add new findings for disparity (`ce7c8f8`)
- add implementation for remote connection (`455bb2f`)


### Maintenance

- align agent crate names with ee-agent-* convention (`a76380f`)
- split oversized provider and orchestrator files (`d7f6f7a`)
- split fast dev profile from manual debug profile (`88d1625`)
- compile ee-cli editor code once (`de668aa`)
- link system libgit2/sqlite locally, vendor in CI/release (`9927fc5`)
- increase job runner (`bba3827`)
- drop aws-lc from the MCP HTTP client (`0dab6e5`)


### Other Changes

- update workflow for release (`80b95a7`)
- update scripts (`a41c8dc`)
- update hooks for git (`c7851bf`)
- sync the mk runner and ci for test (`c8296cd`)
- update vault with agents (`4e824cb`)
- update task builder (`e60b316`)
- update task runner (`869f852`)


## 0.11.13 - 2026-11-21

### Features

- auto-apply trusted-workspace writes inside the trust root (`ca0ded3`)
- skip trusted-write auto-approval in read-only agent modes (`0b6daa6`)
- improve contract on agent mode (`107685b`)
- implement limits on agents (`767b1ff`)
- update for stable prompt and runtime (`28b848f`)
- add tool guidance (`7e72e2e`)
- add workspace prompt context and mode policy (`eca7a58`)
- add MCP prompt plane and DSH-shaped compaction checkpoint (`ad658fc`)
- unify global instructions, runtime deltas, and compaction funnel (`33401b9`)
- add append-only session log, stop gate, and checkpoint branch (`029ba67`)
- add guidance on all tests (`714620e`)
- add durable logs on agents (`e5fd190`)
- add prompt cache breakpoints, mid-turn instructions, multimodal offload (`d8fa76e`)
- add worktree isolation, background terminals, timeout tiers (`6f57f8b`)
- add skill catalog, resumable subagents, approval classifier (`95fc0ce`)
- update openrouter and opencode agent (`da93d41`)
- opencode/openrouter calling parity gaps 4-5 (`05679b0`)
- match opencode prompt-cache and tool-control calling behavior (`111158c`)
- complete opencode/openrouter calling parity gaps 8-10 (`b4e226d`)
- add sampling knobs, deep-merged provider options, phase timeouts (`a403786`)
- add fix for bounded calls (`da4f186`)
- add loop summary, streaming tool deltas, hosted tool continuation (`057bc1c`)
- add provider compaction, agent config files, and usage probe (`fcc0715`)
- land opencode/openrouter prompt-payload and catalog parity gaps (`2e33ab0`)
- complete opencode/openrouter calling-parity part 6 (`8be1fb6`)
- wire session affinity, continuation, and capability gates (`c8868ba`)
- complete Part 8 parity improvements (`712cdc3`)
- fork/branch from specific assistant response + agent_fork_selected_response keymap action (`effb9b2`)
- add deterministic record/replay harness for provider transports (`f573e45`)
- update the agent revert (`e66c1fb`)
- add compact tool for agents to execute (`24fc8ad`)
- add user-defined agents, commands, and prompt attachments (`f5fb79d`)
- add file-backed memory entries under .agents/memories (`961719f`)
- add memory entry create, update, and delete tools (`8c96613`)
- add external read approval, session transfer, usage stats, and references (`f77d09f`)
- remote agent (`13a7b27`)


### Fixes

- gaps on agents have been fixed (`9e93d47`)
- complete harness gaps and enable agents by default (`6c155bb`)
- complete approval classifier audit trail and ISSUES ticks (`3f51793`)
- compact on overflow and make bounded tool output observable (`8653757`)
- close part 7 slice r3 correctness findings (`02e1493`)
- gate hosted tool replay on the producing route (`f3b71a8`)
- audit and close the part 7 reported findings (`1c9b999`)
- update failing tests (`4caa304`)
- config schema drift (`c6bde31`)
- isolate agent permission state and route /model through advertised config (`2b54a15`)
- canonicalize paths on macOS and repair doc links (`974e579`)
- dedupe terminal turn events and rename ee-cli snapshots (`2e86708`)
- run trusted agent terminals in the app workspace (`1477615`)
- stop mk install from re-cloning every grammar (`09f1fce`)
- enforce resource limits on macOS (`8999e41`)
- pass rusage buffer directly to proc_pid_rusage (`013cf49`)
- convert mach ticks to seconds for macOS CPU limits (`2efca4d`)
- keep final response summary out of chat transcript (`0986c9f`)


### Documentation

- parity to dsh (`9c7e30b`)
- add wiki changes (`1b65a77`)
- update issues for parity gaps (`e047f91`)
- update with divergence audit (`431bb08`)
- add new findings for disparity (`ce7c8f8`)
- add implementation for remote connection (`455bb2f`)


### Maintenance

- align agent crate names with ee-agent-* convention (`a76380f`)
- split oversized provider and orchestrator files (`d7f6f7a`)
- split fast dev profile from manual debug profile (`88d1625`)
- compile ee-cli editor code once (`de668aa`)
- link system libgit2/sqlite locally, vendor in CI/release (`9927fc5`)
- increase job runner (`bba3827`)
- drop aws-lc from the MCP HTTP client (`0dab6e5`)


### Other Changes

- update workflow for release (`80b95a7`)
- update scripts (`a41c8dc`)
- update hooks for git (`c7851bf`)
- sync the mk runner and ci for test (`c8296cd`)
- update vault with agents (`4e824cb`)
- update task builder (`e60b316`)
- update task runner (`869f852`)


## 0.11.12 - 2026-11-10

### Features

- add system clipboard integration (`69d301a`)
- implement contracts for cordis style plugin system (`eb5cd02`)
- implement plugin loader and lifecycle (`fed54bb`)
- apply plugin system on editor and expose editor services (`8a551fb`)
- add v2 plugin contribution registry (`0af86e8`)
- migrate LSP plugin to v2 runtime (`a69c057`)
- add v2 agent plugin host and agent.* services (`87acab1`)
- add native sandbox and capability-gated wasm transport (`cdfb599`)
- cut over to the v2 plugin system (`d8b10f0`)
- route frontend ui events to the owning plugin (`e8f2a35`)
- replace bundled plugins on reinstall and add mk uninstall (`4117d98`)


### Fixes

- deliver v2 status updates and contribution removals (`d821d82`)
- keep native plugins alive under seccomp and reset wasm budgets (`ca778c6`)
- wait for the full frame batch in acp harnesses (`e1e6134`)


### Documentation

- add document for upgrading to cordis style plugin system (`3556376`)


### CI

- install mold in lint and docs jobs (`926dba1`)
- gate all-features tests to manual runs and tolerate platform build failures (`2c16c1c`)
- pin the fuzz target triple to the runner host (`9b20226`)


### Maintenance

- link with mold and trim debug info (`d20e30d`)


## 0.11.11 - 2026-10-16

### Features

- centralized the logs to proper userspace dir (`dd21d4fc`)
- add support for markdown and yaml folds and extend engine (`25c5a854`)
- update rope api (`12452154`)
- update rope and xi-lib (`9c165ce0`)
- hardening vlf path (`714d3576`)
- unify vlf and rope store path (`c723b6d7`)
- add opencode agent (`52a60bcf`)
- opencode update for parity (`992a8fad`)
- update the line payload to bytes (`67ab5f52`)
- update vlf quick render (`9db46d60`)
- fix warning on incomplete agent server (`124b74a2`)
- update agents display (`c21c59c2`)
- add install on completions and fixes (`c320eefb`)
- add new agent editing features (`77d92981`)
- add mcp config setup (`7a77fe2b`)
- add formatter and proper setup of mcp (`3fd40624`)
- add update to language catalog (`266a0d16`)
- update language catalog and fixes for it (`464e39b6`)
- enable memory recall for agents (`d017e325`)
- add guidance to regex search (`a601eb63`)
- add line wrap on prompt editor (`6116ef24`)
- update agent composer key (`6172af02`)
- update rubber duck mode setup (`2e1b75ae`)
- add ACP v2 spec impl (`ec0e618a`)
- add proper keymaps and fix undo list (`cf1c8949`)
- update on agent trust settings and workspace trust (`42d8d37d`)
- add safe command list for agents (`b910a0f9`)
- update approval flow for external agents, reduce friction (`b6d6467b`)
- optimize the loading and ingesting of texts (`4eae13ea`)
- update githooks and fix ci problem (`18e87713`)
- update pre commit and fix doc warning (`743fe89a`)
- update macos pump pass (`ef357139`)
- update the warnings and error (`b412bba6`)


### Fixes

- git diff on ee editor (`2676fbd8`)
- failure due to the classic parallel-suite ETXTBSY race (`c45ebf10`)
- add macos fix for test (`f4b4c54c`)
- visual block delete (`0bef0e50`)
- pump events for macos (`1f6a023f`)
- keep mcp-over-acp logical connections alive across rmcp negotiation (`9d9ae635`)


### Tests

- add fixes to all ci tests + doc + fuzz (`ebc1700c`)


### Maintenance

- update githooks (`2ae70a0f`)


## 0.11.10 - 2026-09-22

### Features

- add new keybindings for vim mode (`3bcd3064`)
- add visual keybindings from vim (`32ad1893`)
- add command line vim keys (`06aa1a87`)
- add insert mode new key bindings (`baa78d6d`)
- add vt100 test and insta test (`61758dd8`)
- add vt100 for testing (`91ce1ea7`)
- update the goto and some test that causes hang (`7efaa36e`)


### Fixes

- initial line wrap fixes (`3037e523`)
- sample message test keys revoked (`fc42add6`)
- test on reindent flaky (`7e188a12`)
- test race on cancel notif (`9e904470`)


### Tests

- update test errors (`06a0a665`)


### Maintenance

- update install script to properly setup the completions (`8b2fc0d2`)
- rename Zed-branded artifacts to neutral catalog names (`builtin_catalog_generated.rs`, `bundled_catalog_generated.rs`, `scripts/language-catalog/`, `references/language-catalog.json`, `docs/upgrades/language-catalog.md`); manifest key `zed_ref` to `source_ref`


## 0.11.9 - 2026-09-08

### Features

- update the code folding and some bugs that were found along it (`1932a877`)
- do initial patch on vlf for scrolling backwards (`4f06d064`)
- make web context enabled by default (`1295418b`)
- fix flaky tests and update router (`1594a357`)
- update and split multiple monotonic files to smaller files (`c50ec210`)
- update the markdown symbol test (`1f515ceb`)


### Tests

- update and fix offending test (`1f259342`)
- fix the markdown symbols test (`068d0ed3`)
- fix the missing test grammars (`a3d4f80c`)


## 0.11.8 - 2026-09-03

### Fixes

- update phase 6 very flaky regression on very slow CI macos runners (`6353920d`)


## 0.11.7 - 2026-09-03

### Features

- parallel agent sessions (`50484ac`)
- add rubber duck mode improvements (`ea1d6ca`)
- add agent registry for agent config (`45f09b5`)
- add workspace persistent memory (`1f9b896`)
- add macos fix for linker (`a36a7f7`)
- fix lots of test for macos (`24e33b3`)
- bump package versions and update release script to not dupe steps (`6d5fc97`)


### Fixes

- macos test errors and config warnings on incomplete servers (`b37d9ba`)
- unit tests and macos CI tests (`6cc34bb`)
- cache tests that has errors (`bcce7b3`)
- macos 20 second deadline on one test (`355c7cc`)
- second update for fixing the macos cache bug (`6c81d4e`)
- third update for macos CI error (`74595ef`)
- fourth update on macos CI errors (`97c1047`)


### Tests

- fix the offending macos temp dir failures (`cd54bbf`)


## 0.11.6 - 2026-09-03

### Features

- parallel agent sessions (`50484ac`)
- add rubber duck mode improvements (`ea1d6ca`)
- add agent registry for agent config (`45f09b5`)
- add workspace persistent memory (`1f9b896`)
- add macos fix for linker (`a36a7f7`)
- fix lots of test for macos (`24e33b3`)


### Fixes

- macos test errors and config warnings on incomplete servers (`b37d9ba`)
- unit tests and macos CI tests (`6cc34bb`)
- cache tests that has errors (`bcce7b3`)
- macos 20 second deadline on one test (`355c7cc`)
- second update for fixing the macos cache bug (`6c81d4e`)
- third update for macos CI error (`74595ef`)
- fourth update on macos CI errors (`97c1047`)


### Tests

- fix the offending macos temp dir failures (`cd54bbf`)


## 0.11.5 - 2026-08-29

### Features

- speed up the loading of files (`27c38f83`)
- update the restore session and fix tests (`08cda124`)
- add missing gaps on tools (`30495b75`)
- enhanced the deny/confirm on trust manager (`fd0d32ef`)
- update the versions and issues.md (`93fea855`)


### Tests

- flaky test updates (`b65cb947`)


### Maintenance

- install script avoids text file busy (`c7303e6a`)
- update cargo toml for libgit (`91f3122d`)


## 0.11.4 - 2026-08-29

### Features

- speed up the loading of files (`27c38f83`)
- update the restore session and fix tests (`08cda124`)
- add missing gaps on tools (`30495b75`)
- enhanced the deny/confirm on trust manager (`fd0d32ef`)


### Tests

- flaky test updates (`b65cb947`)


### Maintenance

- install script avoids text file busy (`c7303e6a`)


## 0.11.3 - 2026-08-28

### Features

- update criterion to 0.8.2 and some deps to vendored ssl (`58d107be`)
- add browser run and more option for search internet context (`fb0ee3b0`)
- add fixes to gap on acp agentic loop (`ae5416ee`)


### Fixes

- lint problem on the web browser agent (`e232ae5a`)
- resume turn terminal bug (`48c06cd5`)


### Maintenance

- update toml from 0.8 to 1.1.4 (`6cb61603`)


## 0.11.2 - 2026-08-24

### Fixes

- ci failures caused by git fixture and scala scm (`88d13a39`)
- update agent flaky test (`aba9327c`)


## 0.11.1 - 2026-08-24

### Features

- update source for doc test (`c845bfb8`)


### Fixes

- remaining docs test on rust source (`fca45138`)


## 0.11.0 - 2026-08-24

### Features

- refactor app monolithic test to module (`a01bd1cd`)
- modularize runtime_loader (`7220ac51`)
- modularize event context (`3f818a09`)
- remove the restoration of session upon launching editor (`29fb9da3`)
- add logs dir on doctor subcommand (`1f10bab0`)
- fix the terminal runner (`54cdcff1`)
- add fixes to tests and runtime loader (`b8088306`)
- add new query dirs (`96b9b4af`)
- fix queries and do doctor ouput (`a32ba1d9`)
- fix the ci error problems (`39614b13`)
- add full ACP and MCP to ee editor (`aeb164e9`)
- complete the ACP agents mode (`21746010`)
- update gap on agent enter (`37289854`)
- cleanup and follow ACP spec (`73612515`)
- add llm agents (`56b47fe9`)
- add new orchestration framework (`9c052d57`)
- update agent tui and default to orchestrator (`656a5a37`)
- add new issues and agent slash command (`73c23086`)
- add compact and secrets (`d1da779e`)
- update the toolset of agent (`35793c95`)
- add trust settings to agent mode (`54be5a20`)
- stabilize the agents tui (`856830dd`)
- add sse streaming to openrouter (`f249c1ce`)
- update orchestrator and terminal timeout (`1caef1b6`)
- harden mcp and agent services making it resilient (`6aab7661`)
- second pass for resilence of agent (`d1c71828`)
- add new mcp tools (`d071cd07`)
- add config init subcommand (`293a9027`)
- update install script to install openrouter agent (`a9ed44b2`)
- add profile trust (`d93ec8ef`)
- update orchestrator tool policy (`98d86608`)
- add proper color on footer (`1abb279d`)
- update tools manifest and replayable llm harness (`cbad0572`)
- add evidence gated completion for tasks (`e8be3cbc`)
- add task aware context planning (`15fb93ae`)
- add auditable write transactions (`8622e96f`)
- add command intelligence and targeted tests (`1f3df6c2`)
- improve subagent delegation (`acf5527e`)
- privacy observability redaction (`99148389`)
- add proper set modes (`09c2c380`)
- add missing commands on agents tui (`cc62df94`)
- add approval slash command (`befd9703`)
- add new context slash command (`eb8b4f24`)
- add missing slash commands (`3eff340d`)
- update clipboard lint warning (`df96034f`)
- update provider ask to read and deps (`5b3d6e0e`)
- add auto-compact when agent is working (`6974c75c`)
- update autocompact to run on agent loop only (`aeb048e0`)
- update malformed tools retry (`a034ecde`)
- update state and add toast (`85fcd254`)
- add new setup agent and fixes on the toast (`5b37dc1d`)


### Fixes

- modify xi-lsp-plugin and fix errors (`f70fc6f4`)
- update the bug on status and git commands that causes git lock (`3e1ed342`)
- handle macos and lint errors (`440861a5`)
- lint errors and macos build (`1c2dffe7`)


### Documentation

- update issues for new todos (`1a8f3365`)


### Tests

- update failing test and modify deps (`49c011aa`)


### Maintenance

- add task runner update (`0177db8c`)


## 0.10.1 - 2026-07-08

### Features

- update fuzz runner version (`66b7cb71`)
- add config set, get and show (`5db963dd`)
- update fuzz release bump version (`cfde588f`)
- update release.sh and slight rebump of version (`b39c6ee8`)


## 0.10.0 - 2026-07-08

### Features

- update fuzz runner version (`66b7cb71`)
- add config set, get and show (`5db963dd`)
- update fuzz release bump version (`cfde588f`)


## 0.9.0 - 2026-07-08

### Features

- add auto indent and smart indent fallback (`53097f68`)
- fix the error cause by parallel runs race cond (`0d824935`)
- add privilege call for save error (`359b44cf`)


### Tests

- update test and fuzz failures (`cccc8f7c`)


## 0.8.10 - 2026-06-27

### Features

- add plugins command (`73364d8`)
- add logs and edit_config command (`8ce7a9f`)
- add keymap binding for tab (`d6a5c83`)


### Fixes

- flaky tests and language subcommand (`0103ad7`)


### Tests

- update branch related test errors (`b03ab30`)


## 0.8.9 - 2026-06-27

### Features

- add plugins command (`73364d8`)
- add logs and edit_config command (`8ce7a9f`)
- add keymap binding for tab (`d6a5c83`)


### Fixes

- flaky tests and language subcommand (`0103ad7`)


## 0.8.8 - 2026-05-20

### Features

- add git hash and build profile on version (`2491f180`)
- move runtime-fetch under runtime scope (`f9e9c156`)
- add reflow command and move some commands to backend to thin frontend (`a98359bb`)
- add wiki submodule and add keybindings to PgUp and PgDown (`6c4e7e73`)
- add plugin loading with lsp-plugin but with hiccup on initial loading times (`53641391`)
- add more wiki docs and create schema to check drift (`f62c73c4`)
- update linux plugin loader due to seccomp (`9ea9a1bd`)
- add lsp and grammars section on config (`f8bdf23f`)


## 0.8.7 - 2026-05-19

### Features

- update prefix keymaps with hints (`9c21c4d3`)
- centralized the UI and syntax color to theme file (`d68a9cda`)
- centralize command metadata for command palette upgrade (`dc4cc108`)


### Fixes

- sanitize and normalize line endings on paste (`9fb76665`)


### Tests

- update the flaky test on ci linux (`d30e86e1`)


## 0.8.6 - 2026-05-19

### CI

- update macos bash bug as its old and can't process bash v4 args (`e9eba0c6`)


### Maintenance

- remove fuzz from quality gates (`bdf4aa25`)


## 0.8.5 - 2026-05-19

### Features

- update the runtime loading due to linux-musl bug (`287a402b`)


## 0.8.4 - 2026-05-18

### Features

- rename crates to be able to publish to crates.io (`5c88a9a7`)
- add head and tail commands under `do file` (`d68b2087`)
- update the picker UI (`ec14b8bc`)
- update tree-sitter runtime grammar loading (`ff3354d2`)
- update working area padding to gutter (`8a5b0513`)
- bump version and release script (`68527a22`)
- update docs and cargo lock (`4da124a0`)


### Fixes

- update crlf and utf-8 bom reads on vlf mode (`e337db09`)
- update the text loading problems on large file buffers (`3becc307`)


### Documentation

- update README and add quick start (`7286f695`)
- add metadata docs to cargo for publish (`9cd1bc6e`)


### Maintenance

- update cargo lock file (`dee7d370`)


## 0.8.3 - 2026-05-18

### Features

- rename crates to be able to publish to crates.io (`5c88a9a7`)
- add head and tail commands under `do file` (`d68b2087`)
- update the picker UI (`ec14b8bc`)
- update tree-sitter runtime grammar loading (`ff3354d2`)
- update working area padding to gutter (`8a5b0513`)


### Fixes

- update crlf and utf-8 bom reads on vlf mode (`e337db09`)
- update the text loading problems on large file buffers (`3becc307`)


### Documentation

- update README and add quick start (`7286f695`)
- add metadata docs to cargo for publish (`9cd1bc6e`)


### Maintenance

- update cargo lock file (`dee7d370`)


## 0.8.2 - 2026-05-15

### Features

- fix code docs (`562381da`)


## 0.8.1 - 2026-05-15

### CI

- fix ci and release workflow plus bugs (`1862d141`)


## 0.8.0 - 2026-05-15

### Features

- add xi editor workspace (`cdf38231`)
- add ee-tui and format all code (`06260864`)
- add fixes to backend and xi-core (`ebf27aad`)
- remove xi-trace and xi-lang (`1853022e`)
- P1 RPC/LSP modernization (`d07c5d05`)
- implement L105–L110 (viewport, table-driven input, async RPC, unicode-width) (`05a07c11`)
- multi-buffer manager, splits, and plugin update coalescing (`560a5b0b`)
- add command ranges, history, completion, and pickers (`38d13c9a`)
- add quickfix/location-list views and safe file workflow (`f85d099e`)
- add display ergonomics and fold management (`321426f6`)
- update the xi-* crates to align to rule on boundary (`810fbf86`)
- add symbol outline and workspace symbol picker in ee-tui (`800c10b9`)
- add visual-mode selection highlight in ee-tui renderer (`e1ef8ffd`)
- add CLI argument parsing and subcommands (`b482ebf1`)
- modularize app commands and deduplicate LineBreak table (`e7748f58`)
- update the rope engine (`df9021e1`)
- add backend syntax spans, annotations, and rope CRDT merge fixes (`280e131e`)
- add githooks and format (`860eb912`)
- plugin runtime modernization with wasm support and error handling improvements (`d071b61a`)
- update fuzz targets (`c0f3363f`)
- expand tui workflow support (`d97651a5`)
- add backend-owned command and selection flows (`4c16d15e`)
- update unicode to 15.1 and changes on commands in ee (`aa87ab7b`)
- improve line cache and core file explorer (`336973fd`)
- add normal-mode performance budgets, fixtures, and metrics (`bbf58baa`)
- implement ConstrainedNormal transition mode with feature gates and status (`0886c2cf`)
- wire VLF store into file open path (`c8db06ae`)
- sparse VLF rendering with loading rows (`22cde337`)
- add backend protocol for VLF viewport requests (`dd799d95`)
- update the normal loading path and add performance changes (`c58236c1`)
- update the first paint performance (`f352d210`)
- fix problems in vlf and syntax highlighting (`cd7afda5`)
- update the handling of very long lines (`e8ab09e9`)
- add proptest on xi-rope crdt (`3e6d54d1`)
- add additional proptest for delta application and invariants (`8d494757`)
- complete the initial commands and re-arrange keymaps (`0adc95e0`)
- alot of bug fixes and add sequence keys (`d35a09d9`)
- add tabular like alignment (`b4e93ad9`)
- update the core policy and set proper constraint (`f7c9866c`)
- fix flaky test for swift motion (`f804c095`)
- lighten the load on normal/constrained mode (`ef5f11dc`)
- implement streaming save for VLF documents (`66df7151`)
- async cancellable reindent + ConstrainedNormal backing evaluation (`c5f77085`)
- update the vlf saving path (`f775fe12`)
- update the rope slice struct (`4591ffbc`)
- add write streaming apis (`c442e641`)
- update the clippy errors and make default stable (`e327b7e9`)
- optimize line jump to end (`f2efc60b`)
- migrate from syntect to full tree-sitter (`bb577959`)
- update bench and issues (`e0d9a55f`)
- add the vlf writing path (`076e7b04`)
- update new_view rpc and its perf (`dedb246b`)
- update the saving flow to avoid race (`8e177bd1`)
- update config file hierarchy (`1866f973`)
- update vlf connection to edit (`c026cfdd`)
- update the vlf editing overlay and make vlf faster (`f3ed4c9b`)
- update release script and unignore the changelog (`a7dc4c0c`)


### Fixes

- harden xi-rope tree invariants (`7c4841bd`)
- polish xi-rope audit follow-ups (`44d902f7`)
- lint errors and ci (`f8823a27`)
- use std::sync::mpsc for channels within tokio runtime context (`5a335196`)
- update large files movement (`3068a77a`)
- update test and clippy for test errors (`6bfcb9de`)
- update the bug causing errors on very large files (`1d3c0441`)
- update line_cache to pre-parse to accomodate vlf (`1d51620c`)
- update ci and fix macos bugs (`74bd9e8a`)
- update saving to poll properly to fix a flaky test (`1fe80652`)


### Documentation

- update the ISSUES.md (`0bb6b111`)
- update issues for steps to implement and wire VLF write and full tree-sitter (`9db83b85`)
- update README (`adfe7768`)


### Tests

- add register paste test coverage and fix clippy warnings (`748891d7`)


### CI

- add GitHub Actions CI workflow (`dd42d903`)
- fix fuzz errors (`46d77d3d`)
- add release workflow and install scripts (`ad9b7a2d`)


### Maintenance

- reorganize workspace into crates (`2b2f4695`)
- flatten workspace layout (`660102fd`)
- workspace-wide protocol cleanup (`b4e2c38c`)
- modernize xi-rpc, lsp-lib, and plugin infrastructure (`85434f0f`)
- complete quality improvements and feature implementations (`f94f10df`)
- refactor and remove deprecated interval methods (`c5bf6073`)
- move ee-tui to ee-cli (`c7d6427e`)

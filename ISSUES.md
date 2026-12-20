# Persistent PTY terminal sessions for ee agents

Status: planned
Scope: agent terminal capability in `ee` editor, ACP v1/v2 agent sessions, MCP proxy, prompt guidance, and staged editor UX.

## Locked decisions

- Keep existing command-mode tools unchanged: `ee_terminal_create`, `ee_terminal_output`, `ee_terminal_output_since`, `ee_terminal_wait`, `ee_terminal_wait_long`, `ee_terminal_kill`, `ee_terminal_release`.
- Add PTY-backed interactive sessions through a new tool family: `ee_terminal_open`, `ee_terminal_list`, `ee_terminal_input`, `ee_terminal_resize`, `ee_terminal_screen`, `ee_terminal_wait_activity`.
- Default shell: `$SHELL` when set and valid; fallback `/bin/sh`. No implicit login shell.
- Defaults/caps: 8 terminals per owner, 1 MiB retained raw output, 1000 scrollback rows, 64 KiB input per call, `120x30` default size; clamp cols `20..=400`, rows `5..=200`.
- Existing workspace terminal execution grant covers `ee_terminal_open` and its subsequent `ee_terminal_input` calls. No new config key. No per-keystroke input prompt after the owning session is approved. External MCP servers never inherit this grant; read-only modes remain denied; sandbox policy still applies.
- Interactive sessions survive agent turns, steps, and turn cancellation while the editor/session is alive. They are killed/reaped on explicit `kill`/`release`, `/stop`, `/discard`, session close, MCP proxy connection close, or editor shutdown. They do not survive editor restart/session resume (durable host supervisor is out of scope).
- Human UI comes after agent tools: `/terminals` listing first; read-only live screen attach next; editable human input deferred.

## Tool contract

| Tool | Kind | Approval / trust | Contract |
|---|---|---|---|
| `ee_terminal_open` | Execute | Workspace terminal grant covers; otherwise explicit approval | Spawn PTY session. Optional `command` (default `$SHELL` -> `/bin/sh`), `args`, `cwd`, `env`, `cols`, `rows`, `name`. Direct argv executable, not shell command text. Returns `terminal_id`. |
| `ee_terminal_list` | Read | No approval | List owned command and PTY terminals: id, kind, name, command, args, cwd, running, exit status, elapsed, last activity, output totals/truncated, PTY cols/rows. |
| `ee_terminal_input` | Execute | Covered by owning approved interactive session; blocked in read-only modes | Write bounded raw UTF-8 bytes to owned PTY. Max 64 KiB/call. Reject non-PTY, closed, released, or foreign-owner terminal. |
| `ee_terminal_resize` | Write | No extra prompt after session approval; blocked in read-only modes | Resize owned PTY, clamp cols/rows, update PTY size and revision. |
| `ee_terminal_screen` | Read | No approval | Return bounded rendered screen snapshot: visible text, cursor, cols/rows, alternate-screen flag, revision, running, exit status. Raw history stays in `output`/`output_since`. |
| `ee_terminal_wait_activity` | Read | No approval | Wait bounded timeout for raw output sequence advance, screen revision advance, process exit, or timeout. Avoids busy polling in agent loop. |

Existing tools operate on both kinds:
- `ee_terminal_output`, `ee_terminal_output_since`: bounded raw output/chunks.
- `ee_terminal_wait`, `ee_terminal_wait_long`: wait for process exit; for a PTY shell this is shell exit, not prompt return.
- `ee_terminal_kill`: terminate process group/session; retain output until release.
- `ee_terminal_release`: kill if still running and drop host resources/output.

## Architecture and invariants

- Add `portable-pty` as a workspace dependency and `ee-cli` dependency (optional under `agents` feature if supported). Reuse existing `vt100` workspace crate for screen state.
- Split near-1K files before adding behavior:
  - `crates/ee-cli/src/app/agent_bridge/terminal.rs` (987 LOC) -> `terminal/{mod,registry,output,command,pty,tests}.rs`
  - `crates/ee-cli/src/app/agent_bridge/pump.rs` (992 LOC) -> extract terminal/proxy handlers into sibling module(s)
  - `crates/ee-mcp/src/proxy/all_tools.rs` (807 LOC) and `dispatch.rs` (797 LOC) -> extract terminal schemas/dispatch into sibling modules before adding six tools
  - `crates/ee-agent-host/src/mcp_over_acp/tools.rs` (922 LOC), `crates/ee-cli/src/app/agents_mcp/socket_backend.rs` -> watch LOC and split terminal methods into new modules if needed
- Unified registry: `AgentTerminalTrack` holds common metadata plus `TerminalBackend::{Command, Pty}`. Command backend keeps existing persistent shell and per-command process behavior.
- PTY session owns:
  - PTY master/writer and child waiter/reaper; process-group/session kill.
  - Bounded raw output ring (1 MiB) with monotonic sequence numbers and `TerminalOutputStream::Pty` (or documented mapping) for chunk records.
  - `vt100::Parser` with bounded scrollback (1000 rows), visible-screen snapshot, monotonic revision.
  - `watch`/`Notify` notifications for output/activity/exit waiters.
  - Serialized writer mutex for input; resize path; `last_activity` timestamp.
- Sandbox: spawn PTY child using existing bwrap/seatbelt direct argv under `[agents.sandbox.terminal]`. Preserve cwd/env validation, reserved env names, secret handling, and `mode`/`on_unavailable` policy. No silent unsandboxed fallback; reject open with typed error when policy denies.
- Ownership: fix existing MCP proxy scope mismatch before persistent sessions. Current MCP terminal ownership uses transient MCP connection scope (`proxy-N` / `ee-mcp:...:0`) while UI `/terminals` and `/stop` use ACP thread session id. Map/model owner identity so tool calls, UI listing/stopping, and cleanup use the same stable owner scope; enforce cross-session isolation.
- Lifecycle cleanup: release terminals on `ProxyConnectionClosed`, MCP disconnect, ACP session close/discard, app shutdown, and explicit tool calls. Never leak child processes or reader threads. Keep interactive sessions across normal turn cancel.
- Monitoring: agent uses `ee_terminal_list` to rediscover sessions after steps/compaction; `ee_terminal_screen` for rendered state; `ee_terminal_wait_activity` for prompt/output/exit waits; `output_since` for raw incremental logs. Extend background exit notices where the orchestrator can observe terminal IDs; otherwise list/wait tools are source of truth. Do not count interactive session output as validation evidence.

## Work plan

### Phase 0 — Contract and module refactor

- [x] P0.1 Lock new DTO/request names and typed terminal errors (`terminal_not_owned`, `terminal_not_found` or existing invalid-params mapping, `terminal_kind_mismatch`, `terminal_limit_reached`) and update docs/tests expectations.
- [x] P0.2 Split `crates/ee-cli/src/app/agent_bridge/terminal.rs` into `terminal/{mod,registry,output,command,pty,tests}.rs` without behavior changes.
- [x] P0.3 Extract terminal-related pump handling from `crates/ee-cli/src/app/agent_bridge/pump.rs` into a sibling submodule; update module declarations and tests.
- [x] P0.4 Extract terminal tool schemas and dispatch from `crates/ee-mcp/src/proxy/all_tools.rs` and `crates/ee-mcp/src/proxy/dispatch.rs` into sibling terminal modules; keep existing tools byte-compatible in behavior.
- [x] P0.5 Add `portable-pty` to workspace/`ee-cli` dependencies; verify `vt100` is usable from production modules, not just tests. Confirm `cargo check`/feature-gated build (`agents`) still works.

### Phase 1 — Core PTY session backend

- [x] P1.1 Add `TerminalKind::{Command, Pty}`, shared metadata (`name`, `cols`, `rows`, `last_activity_at`, output revision), and `TerminalBackend::{Command, Pty}` to registry.
- [x] P1.2 Implement `PtySession` spawn:
  - Resolve shell from `$SHELL` fallback `/bin/sh`; allow optional direct executable + argv override; reject invalid env names/reserved names; apply host env safety rules same as command terminals; set `TERM=xterm-256color` when absent.
  - Allocate PTY with default `120x30`; clamp `cols 20..=400`, `rows 5..=200`.
  - Wrap argv with existing bwrap/seatbelt direct command construction; apply `[agents.sandbox.terminal]` mode/read/network/write paths/limits; fail closed when policy requires unavailable sandbox.
- [x] P1.3 Implement PTY I/O:
  - Reader thread feeds bounded raw ring with sequence numbers and `vt100::Parser` with 1000-row scrollback; update screen revision and last activity; notify waiters.
  - Writer path accepts bounded UTF-8 raw bytes (max 64 KiB/call), handles closed/broken pipe errors, serializes writes.
  - Resize path updates PTY master window size and state revision.
  - Child wait/reap thread records exit code/signal; kill/release kills process group/session and reaps; release drops retained output.
- [x] P1.4 Implement registry operations:
  - `open_pty`, `list_owned`, `input`, `resize`, `screen`, `wait_activity`; extend existing `output`, `output_snapshot`, `wait_for_exit`, `kill`, `release`.
  - Enforce owner checks on every operation, kind checks for PTY-only tools, 8-terminal cap per owner, bounded list/screen/output, threshold/error behavior.
  - Preserve existing command-mode behavior (persistent shell pool, per-command spawn, validation hooks).
- [x] P1.5 Add PTY unit tests in new terminal modules:
  - shell spawn, echo/input, prompt/output, screen rendering, ANSI/UTF-8, alternate screen basics, resize, wait_activity change/timeout/exit, Ctrl-C via input, kill shell + child process group, release, exit status, output_since, cap enforcement, env rejection, sandbox unavailable/denied path, multiple concurrent sessions, owner isolation, no zombies/leaks.

### Phase 2 — MCP tool surface, governance, and approval/trust

- [x] P2.1 Add DTOs in `crates/ee-mcp/src/proxy/types.rs` for `TerminalListResult`, terminal summary, `TerminalInputResult`, `TerminalResizeResult`, `TerminalScreenResult`, `TerminalWaitActivityResult`; include kind/name/dimensions/revision fields with bounded sizes.
- [x] P2.2 Extend `EeProxyBackend` in `crates/ee-mcp/src/proxy/backend.rs` with new methods (defaults fail closed where appropriate); implement them in `crates/ee-cli/src/app/agents_mcp/socket_backend.rs`, `crates/ee-agent-host/src/mcp_over_acp/tools.rs`, and test/scripted/deny backends.
- [x] P2.3 Add schemas/descriptions in extracted terminal tool module:
  - `ee_terminal_open`, `ee_terminal_list`, `ee_terminal_input`, `ee_terminal_resize`, `ee_terminal_screen`, `ee_terminal_wait_activity`.
  - Validate args strictly: nonempty ids, input byte cap, cols/rows ranges, optional timeout `1..=300000` ms, PTY-only constraints, no unknown fields where appropriate.
- [x] P2.4 Add governance/classification:
  - Add names to `STABLE_TOOL_NAMES` and `tool_governance.rs`; required capability `terminal`; side effects/approvals as contract; redaction `TERMINAL_REDACTION`; output caps and error classes.
  - Update `crates/ee-mcp/src/classify.rs` mappings and tests.
  - Bump `EE_TOOL_SCHEMA_VERSION` from 7 to 8; regenerate `crates/ee-mcp/tests/fixtures/ee_tools_manifest-v8.json`; update `manifest_snapshot_matches_versioned_contract`; update `docs/MCP_TOOLS.md` and `README.md` tool mapping/docs.
  - Ensure critic read-only filter excludes all terminal capability tools.
- [x] P2.5 Trust/approval integration:
  - Update `crates/ee-cli/src/app/agent_bridge/app_terminal_trust.rs`: treat `ee_terminal_open` as built-in terminal invocation alongside `ee_terminal_create`; workspace terminal execution grant covers open (simple-command and unrestricted paths per existing workspace trust rules; cwd/env/sandbox gates preserved).
  - Update `crates/ee-cli/src/policy/mcp_server_trust.rs` builtin execute pin validation and pinned execution/unrestricted tool lists to allow `ee_terminal_open` under terminal execution authority; never allow external MCP grant inheritance.
  - Add internal `ProxyToolCall`/approval handling for opening PTY sessions and PTY input/resize; input is authorized by owning interactive session + workspace terminal authority, no per-keystroke prompt; read-only modes deny open/input/resize and execute actions.
  - Update `pump.rs`/`bridge_ui.rs`/approval/action-log tests and `tests/trust_matrix.rs`, `tests/agent_bridge/terminal_tests.rs`, `policy/mcp_server_trust_tests.rs`.

### Phase 3 — ACP v2 host/CLI routing, ownership, and cleanup

- [x] P3.1 Add internal host/client request variants for PTY open/input/resize/screen/list/wait_activity in `crates/ee-agent-host/src/inbound.rs` and `ee-agent-host/src/mcp_over_acp/tools.rs`; map them through `ClientRequestHandler` capability checks and `BridgeUiHandler` in `crates/ee-cli/src/app/agent_bridge/bridge_ui.rs`.
- [x] P3.2 Extend CLI proxy wire call types in `crates/ee-cli/src/app/agents_mcp/proxy_calls.rs`, `proxy_server.rs`, and `socket_backend.rs`; add response handling in `pump.rs` terminal proxy submodule; keep command-mode tool paths unchanged.
- [x] P3.3 Unify terminal owner identity:
  - Map MCP proxy scope to stable agent/session owner where available; ensure every create/list/input/resize/screen/wait/kill/release call uses owner checks with same identity.
  - Make `/terminals` and `/stop` resolve MCP-created terminals (`app/agent_pane/app_commands.rs`, `format.rs`) and isolate sessions sharing an agent process.
  - Cleanup hook on `ProxyConnectionClosed`/MCP disconnect/session close/discard/shutdown kills PTY sessions and releases readers/children; preserve sessions across normal turns/cancel.
- [x] P3.4 Add v2 routing tests:
  - ACP-native MCP path and stdio fallback both advertise and execute new tools; `tools/protocol.rs` still hides native removed methods; `provider_adapter/tests/v2_tests.rs` expected tool lists updated.
  - Host/CLI tests for open/list/input/resize/screen/wait_activity, invalid args, non-owned terminal, kind mismatch, read-only denial, workspace grant auto-dispatch, turn-cancel survival, proxy-close cleanup, app-shutdown kill_all.
  - Ensure `mcp_cargo_check` and validation composites still use `ee_terminal_create` command mode.

### Phase 4 — Orchestrator prompts, monitoring, evidence, and docs

- [x] P4.1 Update `crates/ee-agent-orchestrator/src/prompt/tool_guidance.rs` (and related prompt sections/tests):
  - Command mode: existing `ee_terminal_create`, wait/output, release guidance for validation.
  - Interactive sessions: use `ee_terminal_open`, `ee_terminal_list` after compaction/turns, `ee_terminal_input` for keystrokes, `ee_terminal_screen` for rendered state, `ee_terminal_wait_activity` for prompt/output waits; leave running when returning later; release only when finished; no busy-poll loops.
  - Explicitly forbid treating PTY session output as validation evidence; validation remains command mode/`cargo_check`.
- [x] P4.2 Update background job integration where orchestrator can observe terminal IDs: poll exit state for sessions, inject one bounded exit notice, do not kill persistent sessions on turn cancel; preserve `/discard`/session-cancel cleanup for one-shot jobs as appropriate. If MCP-created IDs are not observable, rely on list/wait tools and document that.
- [x] P4.3 Update evidence classification/stop gate (`evidence_classification.rs`, `stop_gate.rs`) so `ee_terminal_open`/`input`/`screen`/`wait_activity` never fabricate validation records; add regression tests.
- [x] P4.4 Update docs:
  - `README.md` terminal/MCP proxy contract and v2 mapping table.
  - `docs/MCP_TOOLS.md` terminal section with new tools and scopes.
  - Terminal/session lifecycle and security notes (workspace grant covers interactive open/input; cleanup rules; no editor-restart persistence).
- [x] P4.5 Update prompt/v2 snapshot and guidance tests across orchestrator and docs fixtures.

### Phase 5 — Human UX (read-only first)

- [x] P5.1 Extend `/terminals` output to list all owned terminal kinds with id, name, kind, running/exited, cwd, elapsed, cols/rows, output totals/tail; ensure owner mapping works for v2 MCP sessions.
- [x] P5.2 Add read-only live screen attach command (e.g. `/terminal attach <id>` or `/terminal <id>`):
  - Render current `vt100` screen snapshot in a dedicated pane/scratch view using existing `ratatui`/`vt100` stack.
  - Refresh on screen revision notification; bounded refresh; detach key returns to pane; no input forwarded to PTY.
  - Show terminal id/name/status/cursor; handle exited/released sessions gracefully.
- [x] P5.3 Add UI tests with fake terminal sessions and screen snapshots; verify no UI blocking and clean detach/cleanup.
- [ ] P5.4 Deferred follow-up (separate issue): optional editable attach with explicit toggle, input routing, resize events, and human/agent interleaving policy.

## Validation and acceptance

- [x] Multiple concurrent PTY sessions have unique IDs, independent outputs/screens/exit states; `ee_terminal_list` returns deterministic bounded list.
- [x] Input reaches PTY; screen snapshot reflects prompts/echo/ANSI/UTF-8; resize updates dimensions; Ctrl-C interrupts foreground command while shell remains usable; shell exit propagates status.
- [x] Running session can be left across turns; later `list`/`screen`/`input`/`wait_activity` work; turn cancel does not kill it.
- [x] `kill` stops process group; `release` kills if needed and drops resources; session close/proxy close/discard/shutdown leaves no child processes or zombies.
- [x] Owner isolation: foreign session, cross-session, and released terminal operations fail; non-PTY input/resize/screen fails closed; caps enforced.
- [x] Existing workspace terminal grant covers `ee_terminal_open` and subsequent input without per-input prompts; read-only modes deny execution; external MCP servers cannot inherit grant; secrets/reserved env rejected.
- [x] Sandbox policy applies to PTY spawn; unavailable sandbox obeys configured fail-closed behavior.
- [x] ACP v2 works through both ACP-native MCP and stdio fallback; native removed tools stay hidden; existing command-mode tools and validation/cargo check behavior unchanged.
- [x] MCP schema version 8 manifest snapshot and docs updated; all relevant unit/integration tests, `cargo fmt --all -- --check`, clippy with `-D warnings`, and `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --workspace` pass.
- [x] No `ee-config.schema.json` change required (no new config keys); if a later implementation adds config, regenerate schema and run config schema test per `AGENTS.md`.
- [x] No file exceeds 1,000 LOC; new modules and tests stay cohesive; all terminal tests run under repo test/mem-guard rules with `--quiet`.

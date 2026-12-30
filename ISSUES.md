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
- [x] P5.4 Deferred follow-up (separate issue): optional editable attach with explicit toggle, input routing, resize events, and human/agent interleaving policy.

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

---

# Live session transcript issues — tgx session-7

Source: `/home/pastel/Projects/tgx` live session `session-7` transcript. Found 55 non-completed tool calls plus web lifecycle failures. Items below cover every failure and notable friction observed. Severity is impact on agent productivity; all unchecked until fixed and tested.

## P0 — Blocking failures

### LS-001 Sandbox blocks network for agent terminal commands
- [x] Default `[agents.sandbox.terminal]` network to `allow` so agent terminal calls can reach the network without host config; keep explicit `network = "deny"` supported.
- [x] Update default doc comment in `crates/ee-cli/src/config/raw.rs` (`network`: currently documents `deny` default), regenerate `schemas/ee-config.schema.json`, update `crates/ee-cli/src/config/tests/agents.rs` and docs.
- [x] Evidence: `cargo search iced --limit 5` exit 101 (`Could not resolve host: crates.io`); `curl -I https://crates.io` exit 6 DNS failure.
- [x] Root cause: `TerminalSandboxSettings::default()` in `crates/ee-cli/src/config/agents_settings.rs` sets `network: NetworkAccess::Deny`; user config had no override. Agent process default already allows network.
- [x] Add regression test: default terminal sandbox policy allows network; explicit `deny` still applies.

### LS-002 Pending tool approval stalls entire MCP connection and causes timeout cascade
- [x] Make MCP proxy tool dispatch non-blocking so one pending approval cannot block later tool calls.
- [x] Fix `HostProxyBackend::call_with_timeout` (`crates/ee-agent-host/src/mcp_over_acp/backend.rs`) blocking the MCP serve thread up to 120s; use async oneshot/timeout or offload blocking host round trips.
- [x] Fix `EeMcpProxy::call_tool` (`crates/ee-mcp/src/proxy/mod.rs`) executing synchronous `dispatch_tool` inside `std::future::ready(...)` on the serve thread.
- [x] Fix `SocketProxyBackend` (`crates/ee-cli/src/app/agents_mcp/socket_backend.rs`) holding a mutex across a blocking socket round trip; pipeline/multiplex requests or make calls concurrent.
- [x] Evidence: two `ee_web_search` calls timed out 30s; then `ee_terminal_create` x3, `ee_terminal_list` x2, `ee_terminal_release` x2, `ee_create_directory` x2, `ee_read_text_file` x6, `ee_workspace_roots` x2, `ee_list_directory` x1 timed out 15s/30s in bursts.
- [x] Root cause: web calls entered a pending approval state while blocking the MCP serve thread; all later MCP calls queued behind the blocked thread and hit orchestrator timeouts.
- [x] Add regression test: one tool call waiting on approval while a concurrent `ee_workspace_roots`/`ee_read_text_file` call succeeds without waiting.
- [x] Prune/resolve pending approvals promptly when the caller times out or cancels.

### LS-003 Web context execution blocks the editor UI thread
- [x] Move `dispatch_web_call` search/fetch/browser execution off the App main thread in `crates/ee-cli/src/app/agent_bridge/app_web.rs`.
- [x] Post result/lifecycle/source metadata back to the UI event loop after background completion; preserve cancellation and reply semantics.
- [x] Evidence: `dispatch_web_call` uses `TokioBuilder::new_current_thread().enable_all().build().block_on(...)` for search, fetch, and browser run; approved web calls freeze the App event loop for network duration/retries, causing other tool timeouts.
- [x] Add test proving a slow web context call does not block unrelated tool handling/UI updates.

### LS-004 Web context requires per-host network approval by default
- [x] Default-allow read-only web context external network calls for trusted workspace agent calls, or preapprove the keyless search provider hosts by default, while keeping explicit deny rules/config.
- [x] Update network approval path (`crates/ee-cli/src/app/agent_bridge/app_approval.rs`, `app_trust.rs`): `ApprovalKind::Network` is currently always forced through confirmation even in bypass/trusted modes.
- [x] Evidence: `web/search` lifecycle status `approval required` for `mcp.exa.ai` (2x), `web/json` `approval required` for `crates.io`; default `preapproved_hosts` is empty in `crates/ee-agent-host/src/web_context/defaults.rs`.
- [x] Root cause: keyless provider search calls require host approval before any network request; unapproved requests block waiting for user decision and time out.
- [x] Add tests: default/trusted workspace web search/fetch succeeds without approval; explicit deny still blocks.

### LS-005 Browser Run failures hide missing configuration as `web_disabled`
- [x] Add distinct typed error code/message for missing Browser Run configuration (e.g. `browser_run_not_configured`) instead of reusing `web_disabled: web context is disabled`.
- [x] Provide keyless fallback when Cloudflare account id/API token are absent: serve `content`, `markdown`, `links`, `json` (best-effort `scrape`) through the existing fetch/HTML pipeline; keep Cloudflare optional for JS-rendered pages/screenshot.
- [x] Update tool descriptions and agent guidance so plain JSON/text fetches prefer `ee_fetch_url`.
- [x] Evidence: `ee_browser_run_json` failed 4x with `client request handler failed: web_disabled: web context is disabled`; web lifecycle `web/json` showed `approval required` then `web_disabled` 4x.
- [x] Root cause: `crates/ee-agent-host/src/web_context/service.rs` returns `WebContextErrorCode::WebDisabled` when `browser_run_account_id` or `browser_run_api_token` is missing, conflating unconfigured Browser Run with disabled web context.
- [x] Add tests: default config browser JSON works via fallback or returns actionable configuration error; never reports `web_disabled` when web context is enabled.

## P1 — Tool reliability and operator friction

### LS-006 Terminal limit 8 reached repeatedly; completed terminals not reaped
- [x] Raise terminal caps (`MAX_TERMINALS_PER_OWNER = 8` in `crates/ee-cli/src/app/agent_bridge/terminal/mod.rs`; `MAX_TERMINAL_LIST_RESULTS = 8` in `crates/ee-mcp/src/proxy/types.rs`).
- [x] Auto-reap or LRU-evict exited idle command terminals on create instead of failing with `terminal_limit_reached`; add idle TTL/cleanup for abandoned command terminals.
- [x] Ensure timed-out/cancelled/rejected terminal create requests do not leave registry slots consumed.
- [x] Evidence: `ee_terminal_create` failed 15x with `terminal_limit_reached: terminal limit of 8 reached for this owner`.
- [x] Root cause: completed command terminals stay active until explicit `ee_terminal_release`; queued/timed-out calls led to eight retained terminals per owner.
- [x] Add regression test covering more than 8 sequential/parallel create+release cycles without limit errors.

### LS-007 Proxy terminal ownership ambiguous when multiple sessions share an agent
- [x] Make MCP proxy terminal ownership session-explicit: include session identity in proxy server/connection scope from `session/new` (`crates/ee-agent-host/src/connection/sessions.rs`, `crates/ee-agent-host/src/mcp_over_acp/registry.rs`), or add deterministic fallback to the unique active/focused thread.
- [x] Ensure ownership mapping survives reconnects/restores and clears only on real session/proxy close.
- [x] Evidence: 6x `terminal_not_owned: proxy connection has no unambiguous owning session` (`ee_terminal_create` x5, `ee_terminal_list` x1).
- [x] Root cause: `resolve_proxy_terminal_owner` in `crates/ee-cli/src/app/agent_bridge/pump/terminal.rs` resolves scope by agent id; tgx had multiple open `opencode` sessions (`session-1/4/6/7`) and running state was not unique, so resolution failed closed.
- [x] Add multi-session regression test (multiple open sessions sharing one agent; terminal list/create resolves to correct owner).

### LS-008 Safeguard parser falsely denies benign command substitution in shell wrapper
- [x] Fix `crates/ee-cli/src/policy/safeguards.rs` nested shell parsing: treat `$()`/backtick substitutions as opaque segments and continue scanning instead of aborting.
- [x] Only classify parse ambiguity as `guarded_shell_parse_failure` when a guarded command (`rm`/`rmdir`/`rd`/`remove-item`/shell wrappers as applicable) is involved; do not deny all nested shell parse errors unconditionally.
- [x] Preserve existing denials: `rm -rf "$TARGET"` and `bash -lc 'X=$(...); rm -rf /'` must still be blocked.
- [x] Evidence: `bash -lc "SRC=$(ls -d ~/.cargo/registry/src/*/grammers-client-0.9.0); rg -n ... | head"` denied by `builtin.v1.guarded-shell-parse-failure`.
- [x] Root cause: `inspect_commands` maps any `Err(_)` from nested `parse_script` to the guard denial, and nested parsing rejects `$`/backticks based on `command_guarded`, which treats shell wrappers as guarded.
- [x] Add tests for benign command substitution allowed and dangerous variants still denied.

### LS-009 Tool timeout budget mismatch for web/browser calls
- [x] Align orchestrator MCP/tool timeouts with web context timeout and browser retry counts: MCP default is 30s (`DEFAULT_MCP_REQUEST_TIMEOUT_MS`), web request timeout default is 30s, Browser Run retries can exceed both, fast local read timeout is 15s.
- [x] Add per-tool timeout extension for web/browser tools (like terminal wait) or bound retries/request timeout so configured work is not killed by the transport timeout.
- [x] Evidence: `timeout: MCP call "ee_web_search" timed out after 30s`; `timeout: tool ee_read_text_file timed out after 30s`; `timeout: tool ee_workspace_roots timed out after 15s`.
- [x] Root cause: timeout values collide with expected request duration and retry budgets; compounded by LS-002 blocking.
- [x] Add tests locking per-tool timeout expectations.

## P2 — Secondary failures and UX polish

### LS-010 External MCP `atlas` trust denied with opaque error
- [x] Improve external MCP trust failure to include actionable grant commands (`ee agent mcp trust atlas` / `/mcp trust atlas`) and surface a first-use trust prompt in the UI.
- [x] Decide whether trusted workspaces should auto-grant workspace-declared external MCP servers; otherwise keep explicit host grant and document required step.
- [x] Evidence: `mcp server "atlas" unavailable: ... mcp trust denied: external server "atlas" has no host-pinned trust manifest (jsonrpc code -32603), when send discover request`.
- [x] Root cause: `crates/ee-agent-host/src/mcp_over_acp/external.rs` fails closed before spawning when no host-pinned trust manifest exists; `.agents/mcp.json` declares `atlas` but no grant existed for tgx.
- [x] Add test for error hint/trust prompt path.

### LS-011 `ee_search_text` argument schema mismatch (`pattern` vs `query`)
- [x] Accept `pattern` as an alias for `query` in `ee_search_text` dispatch (`crates/ee-mcp/src/proxy/dispatch.rs`), or align naming/documentation with `ee_search_text_regex` to prevent model confusion.
- [x] Evidence: `ee_search_text` failed with `invalid_arguments: missing required argument: query` when caller passed `{"pattern": "tdesktop"}`.
- [x] Add validation test for alias/accepted arguments.

### LS-012 Unknown tool `ee_git_log` lacked helpful recovery
- [x] Add bounded read-only `ee_git_log` tool (or improve unknown-tool error to suggest valid git tools: `ee_git_status`, `ee_git_diff`, `ee_git_diff_staged`, `ee_git_diff_file`).
- [x] Evidence: `ee_git_log` failed with `backend: unknown tool: ee_git_log`; no `ee_git_log` exists in manifest.
- [x] Add schema/dispatch/tests if adding the tool.

### LS-013 `ee_read_text_file` errors on start line beyond EOF
- [x] Clamp out-of-range start line to an empty/partial result with explicit metadata instead of returning invalid params when the file is shorter than requested.
- [x] Evidence: `ee_read_text_file` on `ISSUES.md` with line 150 failed: `invalid params: start line 150 is beyond the end of the file (133 lines)`.
- [x] Root cause: `crates/ee-cli/src/app/agent_bridge/read.rs` rejects line starts past EOF.
- [x] Add tests for beyond-EOF reads.

### LS-014 Terminal sandbox login-shell noise on every command
- [x] Reduce noisy per-command output from sandboxed login shells: `stty: 'standard input': Inappropriate ioctl for device` and `gpg-connect-agent ... /home/pastel/.gnupg/... Read-only file system`.
- [x] Consider setting a sandbox-local writable `GNUPGHOME`/XDG path or avoiding login-shell profile execution for command-mode terminals; keep secret/home protections intact.
- [x] Evidence: every `bash -lc` terminal output included stty and gpg-connect-agent errors (exit code still 0).
- [x] Root cause: sandbox home is read-only and command-mode terminal has no tty while `bash -lc` runs host shell startup snippets.
- [x] Add test covering clean stdout/stderr or documented filtering behavior.

---

# Agent mode harness improvements & ephemeral read cache

Status: planned
Scope: read-only file caching, MCP-over-ACP concurrency, off-UI bridge read/search execution, and orchestrator `ToolResultCache` hardening across `ee-cli`, `ee-agent-host`, `ee-mcp`, and `ee-agent-orchestrator`.

## Audit findings

1. **Dead & hazardous `ToolResultCache` in `ee-agent-orchestrator`**:
   - `crates/ee-agent-orchestrator/src/tool_cache.rs` implements `ToolResultCache` and `crates/ee-agent-orchestrator/src/tools/executor.rs:83-86` exposes `ToolExecutor::with_cache`, but it is never wired in production (`crates/ee-agent-orchestrator/src/loop_engine/mod.rs:298-312` leaves `cache: None`; only unit tests in `tool_cache.rs:492` call `with_cache`).
   - Wiring `ToolResultCache` as-is has five concrete defects:
     1. **Volatile tools classified as `SideEffectClass::Read`**: `crates/ee-mcp/src/classify.rs:64-86` marks `ee_terminal_output`, `ee_terminal_screen`, `ee_terminal_list`, `ee_terminal_wait`, `ee_terminal_wait_activity`, `ee_get_diagnostics`, `ee_diagnostics`, `ee_git_status`, `ee_recall_workspace_facts`, `ee_read_workspace_fact`, and `ee_list_workspace_facts` as `Read`. Blanket caching of `Read` tools would serve stale terminal, git, diagnostic, or memory output.
     2. **`SideEffectClass::Execute` never invalidates cache**: `crates/ee-agent-orchestrator/src/tools/executor.rs:335-340` only invalidates on `SideEffectClass::Write`. Shell commands (`cargo fmt`, `git checkout`, `rm`, `sed -i`, build scripts) would leave cached reads stale.
     3. **Inverted eviction queue bug**: `crates/ee-agent-orchestrator/src/tool_cache.rs:176` runs `self.order.retain(|key| !self.entries.contains_key(key) || matches(key))`, which retains removed keys and drops surviving keys from the FIFO eviction queue.
     4. **Exact-argument keys miss windowed reads**: sequential slices (`line=1, limit=200` then `line=201, limit=200`) miss exact-arg caching and re-scan disk from line 1 via `read_disk_text_window` (`crates/ee-cli/src/app/agent_bridge/read.rs:335-384`).
     5. **Unbounded memory & narrow coverage**: `DEFAULT_CACHE_MAX_ENTRIES = 256` × `BRIDGE_READ_MAX_BYTES` (1 MiB) allows up to 256 MiB per turn with no byte cap, and covers only built-in orchestrator agents (not external ACP agents or stdio MCP callers).
   - Note: `prune_redundant_readonly_tool_outputs` (`crates/ee-agent-orchestrator/src/compaction/pipeline.rs:183-189`) already elides duplicate read outputs from the LLM prompt projection, so orchestrator-level tool caching reduces IPC/execution latency rather than prompt tokens.
2. **MCP-over-ACP read serialization bottleneck**:
   - `AcpBridgeTransport::send` (`crates/ee-agent-orchestrator/src/mcp/acp_transport.rs:127-153`) awaits `bridge.mcp_message(...).await?` directly inside `Transport::send(&mut self)`.
   - Because `rmcp` serializes `send()` calls on the transport sink, parallel read waves from `ParallelToolRunner` (`crates/ee-agent-orchestrator/src/parallel_tools.rs:152-168`) serialize one-by-one even though the host `proxy_executor` (`crates/ee-agent-host/src/mcp_over_acp/mod.rs:174-206`) already runs proxy jobs concurrently in a `JoinSet`.
3. **Synchronous UI-thread disk reads, searches, and canonicalization**:
   - `pump_bridge_requests` (`crates/ee-cli/src/app/agent_bridge/pump.rs:26-66`, 64 msgs/tick cap, currently 904 LOC) executes `bridge_read_file`, `proxy_read_buffer`, `proxy_search_files*`, `proxy_search_text*`, `proxy_list_directory*`, and `proxy_git_*` synchronously on the editor UI thread.
   - Each read/check repeats `std::fs::canonicalize` across workspace roots and open buffers, `read_disk_text_window` re-opens and scans from line 1 on every windowed read, `current_text_revision` (`crates/ee-cli/src/app/agent_bridge/app_validation.rs:556`) re-reads and re-hashes unchanged files, and `collect_text_matches` (`crates/ee-cli/src/app/agent_bridge/app_search.rs:426-541`) walks and reads the workspace synchronously on the UI thread.
4. **Blocking `std::sync::mpsc::recv_timeout` in `HostProxyBackend`**:
   - `HostProxyBackend::call_with_timeout` (`crates/ee-agent-host/src/mcp_over_acp/backend.rs:29-78`) blocks a `spawn_blocking` thread per proxy call for up to 120s (`MCP_OVER_ACP_APPROVAL_TIMEOUT`) instead of awaiting an async `oneshot`.
5. **No in-flight read coalescing (singleflight)**:
   - Concurrent read waves or fan-out subagents (`researcher`/`code_reader`) requesting the same file trigger redundant parallel disk reads and line scans.
6. **Bug in `proxy_search_files` (`include_hidden_ignored = false`)**:
   - `crates/ee-cli/src/app/agent_bridge/app_search.rs:194-256` initializes `visible_by_root = Vec::new()` when `include_hidden_ignored == false`, then loops `for (root, visible) in &visible_by_root`. As a result, default `ee_search_files` skips the disk walk completely (lines 217–225 are unreachable) and only returns open buffers.

## Architecture and invariants

- **Two-layer ephemeral cache**:
  - **Layer A — Host/bridge stat-validated ephemeral file cache** (`crates/ee-cli/src/app/agent_bridge/read_cache.rs`): byte-bounded LRU (16–32 MiB cap, 30–60s idle TTL, skip files > `BRIDGE_READ_MAX_BYTES` / binary / VLF), keyed by canonical path. Stores `Arc<CachedFile { content, line_offsets, revision_id, dev, ino, len, mtime, inserted_at }>`.
    - Open buffers always win first (`read_open_buffer_window`); cache only serves unopened or pristine partial files.
    - Every lookup validates one `stat()` tuple `(dev, ino, len, mtime)` so external edits, shell commands, git operations, and subagent writes never return stale bytes.
    - Windowed reads (`line`/`limit`) become O(1) slices via `line_offsets`; `current_text_revision` and `evidence_revision_for_paths` reuse cached FNV-1a `revision_id`.
    - Serves all callers: built-in orchestrator, subagents, external ACP agents, and stdio MCP clients.
  - **Layer B — Orchestrator turn-scoped read cache** (`crates/ee-agent-orchestrator/src/tool_cache.rs`): skips redundant ACP JSON-RPC hops inside a single turn (including parent + read-only subagents).
    - Strict explicit **cacheability allowlist** (only pure file/tree read tools: `read_file`, `ee_read_text_file`, `ee_read_buffer`, `ee_list_directory`, `ee_list_directory_all`, `ee_search_files`, `ee_search_files_all`, `ee_search_text`, `ee_search_text_regex`, `ee_search_text_in_files`). Volatile `SideEffectClass::Read` tools (`ee_terminal_*`, `ee_get_diagnostics`, `ee_diagnostics`, `ee_git_*`, `ee_recall_*`, `ee_read_workspace_fact`, `ee_list_workspace_facts`, `ee_web_*`, `ee_fetch_url`, `ee_browser_*`) are never cached.
    - Any successful `SideEffectClass::Execute` (or mutating external tool) clears the entire turn cache; `SideEffectClass::Write` invalidates overlapping canonical paths.
    - Bounded by both entry cap and total byte budget (e.g., 8–16 MiB), and dropped at turn end.
- **File-size discipline**: `crates/ee-cli/src/app/agent_bridge/pump.rs` is 904 LOC. Isolate new cache state and background read/search worker dispatch in sibling modules (`read_cache.rs`, `pump/read_worker.rs`) so no modified file exceeds 1,000 LOC.
- **Backend/frontend boundary**: preserve `RULE.md` boundaries; open editor buffers remain authoritative over disk/cache; permission/scope/external-read checks still run before serving any cached bytes.

## Work plan

### Phase 0 — Correctness bug fixes and cache safety prerequisites

- [x] P0.1 Fix `proxy_search_files` in `crates/ee-cli/src/app/agent_bridge/app_search.rs:194-256` so `include_hidden_ignored == false` walks `roots` instead of iterating empty `visible_by_root`; add regression test proving unopened disk files match under default `ee_search_files`.
- [x] P0.2 Fix `ToolResultCache::invalidate_path` inverted queue retention in `crates/ee-agent-orchestrator/src/tool_cache.rs:176` (`self.order.retain(|key| self.entries.contains_key(key))`); add regression test verifying FIFO eviction remains accurate after path invalidation.
- [x] P0.3 Introduce explicit tool cacheability classification (`CacheableRead` vs non-cacheable/volatile) in `ee-agent-orchestrator` tool definitions and MCP tool policy so volatile `SideEffectClass::Read` tools (`ee_terminal_*`, `ee_git_*`, `ee_*diagnostics*`, `ee_recall_*`, `ee_read_workspace_fact`, `ee_list_workspace_facts`, `ee_web_*`, `ee_fetch_url`, `ee_browser_*`) can never enter the tool cache; add classification tests.

### Phase 1 — Parallel MCP-over-ACP and non-blocking host proxy

- [x] P1.1 Refactor `AcpBridgeTransport::send` (`crates/ee-agent-orchestrator/src/mcp/acp_transport.rs:127-153`) to spawn concurrent `bridge.mcp_message(...)` tasks and deliver tagged `JsonRpcMessage::response(result, id)` (or JSON-RPC error on transport failure) to `replies` without blocking subsequent `send()` calls; track spawned tasks and abort cleanly on transport drop/close.
- [x] P1.2 Replace blocking `std::sync::mpsc::recv_timeout` in `HostProxyBackend::call_with_timeout` (`crates/ee-agent-host/src/mcp_over_acp/backend.rs:29-78`) with async `tokio::sync::oneshot` + `tokio::time::timeout` (and async dispatch path where needed) so pending approvals or slow calls stop pinning `spawn_blocking` threads up to 120s.
- [x] P1.3 Add end-to-end concurrency tests verifying a `ParallelToolRunner` read wave over `AcpBridgeTransport` overlaps in-flight `mcp/message` calls, preserves call/id correlation out-of-order, and cleans up cleanly on cancellation/disconnect.

### Phase 2 — Layer A: Host/bridge stat-validated ephemeral file cache

- [x] P2.1 Create `crates/ee-cli/src/app/agent_bridge/read_cache.rs` with byte-bounded LRU `EphemeralFileCache` (default 16–32 MiB cap, 30–60s idle TTL, skip files > `BRIDGE_READ_MAX_BYTES` / non-UTF-8 / VLF) storing `Arc<CachedFile { content, line_offsets, revision_id, dev, ino, len, mtime, inserted_at }>` keyed by canonical path.
- [x] P2.2 Wire `EphemeralFileCache` into `bridge_read_file` (`crates/ee-cli/src/app/agent_bridge/read.rs`), `proxy_read_buffer` (`crates/ee-cli/src/app/agent_bridge/app_proxy.rs`), and `current_text_revision` (`crates/ee-cli/src/app/agent_bridge/app_validation.rs`): keep open buffers authoritative first (`read_open_buffer_window`), validate `(dev, ino, len, mtime)` via `stat()` on cache lookup, serve O(1) line-window slices from `line_offsets`, and reuse cached FNV-1a `revision_id`.
- [x] P2.3 Invalidate or clear `EphemeralFileCache` on bridge writes/filesystem mutations, workspace root changes, and idle TTL expiration; add unit tests covering cache hit, stat invalidation on external edit/replace, open-buffer precedence over cache, windowed slice parity with `read_disk_text_window`, beyond-EOF clamping, and byte-budget LRU eviction.

### Phase 3 — Off-UI read/search worker and singleflight coalescing

- [x] P3.1 Extract read/search/git proxy dispatch from `crates/ee-cli/src/app/agent_bridge/pump.rs` into sibling worker module(s) (e.g., `pump/read_worker.rs`): keep scope/external-read checks and dirty/fully-cached open-buffer snapshots on the UI thread, and execute unopened disk reads (`bridge_read_file`, `proxy_read_buffer`), directory listings (`proxy_list_directory*`), file/text searches (`proxy_search_files*`, `proxy_search_text*`), and git read proxies (`proxy_git_*`) on a bounded background worker pool sharing `EphemeralFileCache`.
- [x] P3.2 Cache canonical workspace roots and open-buffer canonical path sets per snapshot/generation to eliminate repeated `std::fs::canonicalize` syscalls during bridge reads and workspace walks.
- [x] P3.3 Add singleflight in-flight read coalescing keyed by canonical path inside the read worker / `EphemeralFileCache` so simultaneous requests for the same unopened file perform one disk read + line-offset index build instead of N.
- [x] P3.4 Add regression tests proving slow workspace searches and disk reads do not block UI ticks, dirty open buffers still override disk/cache in searches and reads, and concurrent identical reads coalesce to a single disk read.

### Phase 4 — Layer B: Orchestrator turn-scoped read cache

- [x] P4.1 Harden `ToolResultCache` (`crates/ee-agent-orchestrator/src/tool_cache.rs`): add total byte cap (default 8–16 MiB) alongside `max_entries`, normalize path scopes canonically before insert/invalidation, and preserve FIFO/LRU ordering cleanly.
- [x] P4.2 Update `ToolExecutor::execute` (`crates/ee-agent-orchestrator/src/tools/executor.rs:263-341`): consult and populate `ToolResultCache` only for tools explicitly marked cacheable (Phase 0 allowlist); clear entire cache on any successful `SideEffectClass::Execute` (or mutating external tool); keep canonical path invalidation on `SideEffectClass::Write`.
- [x] P4.3 Wire one turn-scoped `Arc<Mutex<ToolResultCache>>` in `LoopEngine::new` (`crates/ee-agent-orchestrator/src/loop_engine/mod.rs`) and share it with read-only child subagents (`researcher` / `code_reader`) spawned via `SubagentManager` (`crates/ee-agent-orchestrator/src/subagents/manager.rs`), dropping it at turn end; verify no conflict with `prune_redundant_readonly_tool_outputs` (`compaction/pipeline.rs`).
- [x] P4.4 Add orchestrator unit and integration tests covering: cacheable read hit skipping `ClientBridge`/MCP IPC, volatile reads (`ee_terminal_output`, `ee_git_status`, `ee_diagnostics`) bypassing cache, `Write` invalidating overlapping canonical paths, `Execute` clearing the entire cache, byte-cap eviction, and parent/subagent shared hits cleared on the next turn.

### Phase 5 — Benchmarks, verification, and documentation

- [x] P5.1 Add targeted timing/regression tests or benchmarks verifying windowed read scaling (O(1) slice on cached file), parallel MCP-over-ACP read concurrency speedup, and singleflight read deduplication.
- [x] P5.2 Update relevant architecture/tool documentation (`README.md` / `docs/MCP_TOOLS.md`) if cache behavior, concurrency, or read semantics are documented there.

## Validation and acceptance

- [x] `ee_search_files` (default `include_hidden_ignored = false`) returns matching unopened disk files in addition to open buffers.
- [x] Parallel `ParallelToolRunner` read waves over MCP-over-ACP execute concurrently without `AcpBridgeTransport::send` head-of-line blocking, and `HostProxyBackend` does not pin blocking threads across slow approvals.
- [x] Unopened read-only files served through `EphemeralFileCache` match disk bytes identically, automatically miss and reload when `(dev, ino, len, mtime)` changes externally, never override dirty open editor buffers, respect all read-scope/external-directory approval gates, and stay within configured byte and TTL caps.
- [x] Bridge disk reads, workspace searches, and git reads execute off the editor UI thread without stalling UI ticks, and concurrent identical reads coalesce via singleflight.
- [x] Orchestrator `ToolResultCache` caches only allowlisted pure read tools, clears on `SideEffectClass::Execute`, invalidates overlapping canonical paths on `SideEffectClass::Write`, respects byte + entry caps, and drops at turn end.
- [x] No modified file exceeds 1,000 LOC; `cargo fmt --all -- --check`, clippy with `-D warnings`, `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --workspace`, and targeted quiet mem-guarded tests pass.

---

# Git diff viewer and 3-way merge tool

Status: planned
Scope: native TUI Git diff viewer, interactive hunk/line staging, 3-way merge tool built on top of `ee` (`xi-core-lib` + `ee-cli`), shared pure-Rust `ee-diff` crate, and first-class `git difftool` / `git mergetool` integration.

## Locked decisions

- Build diff/merge panes natively on top of `ee` (`xi-core-lib` views): editable target panes (`WORKTREE` right pane, `RESULT` bottom merge pane) are real `xi-core-lib` buffers with full Vim/ee motions, Insert/Visual modes, atomic undo/redo, tree-sitter syntax highlighting, and LSP diagnostics; reference panes (`HEAD`, `INDEX`, `OURS`, `BASE`, `THEIRS`) are read-only `xi-core-lib` views with frontend-resolved language IDs so tree-sitter stays strictly backend-owned per `RULE.md`.
- Extract pure diff, 3-way merge, conflict-marker parsing, and `git2` staging/index operations into a frontend-agnostic workspace crate `crates/ee-diff` (zero `ratatui`/`crossterm` dependencies) so `ee-cli` and `ee-web-frontend` can share the engine.
- Must work cleanly as both `git difftool` (single-file and `--dir-diff` / `-d` directory-pair modes) and `git mergetool` (`trustExitCode = true`: exit `0` only on resolved save, exit `1` on `:cq` / unresolved abort).
- Pure `git2` index-blob patching for file/hunk/line staging and unstaging (no shelling out to `git apply --cached`); hunk revert edits the live `xi-core-lib` buffer so `u` cleanly undoes it.
- Keep existing `WindowLayout` invariants untouched by hosting diff/merge workspaces as `TabKind::{Editor, Diff, Merge}` in `TabManager`.
- Split `crates/ee-cli/src/git.rs` (currently 898 LOC) before adding new Git/diff/merge behavior so every file stays well under 1,000 LOC.

## Architecture and invariants

- **Crate boundary (`RULE.md`)**:
  - `crates/ee-diff`: 2-way aligned diff engine (`similar` Histogram/Patience/Myers, virtual filler rows, context folds, bounded intra-line word/char spans), 3-way merge engine (`git2` stage 1/2/3 loader + diff3/zdiff3/standard marker fallback, conflict hunk graph, live `result_range` anchor updates), and `git2` repository/tree/index/hunk-staging operations.
  - `crates/xi-core-lib`: authoritative document text, revisions, undo/redo, backend tree-sitter syntax scopes, LSP diagnostics, and save semantics for all diff/merge buffer views.
  - `crates/ee-cli`: `TabKind::{Diff, Merge}`, `Mode::{Diff, Merge}`, synchronized virtual scroll (`vscroll` + optional `hscroll`), responsive layouts (wide side-by-side / `3+1` merge, medium `2+1`, narrow unified / inline conflict lens), theme diff/merge tokens blended under backend syntax foregrounds, CLI subcommands (`ee diff`, `ee merge`, `ee config git-tools`), and off-UI diff/git worker thread.
- **Git difftool & mergetool contract**:
  - `git difftool`: `ee diff --tool --path "$MERGED" "$LOCAL" "$REMOTE"` handles `/dev/null` (add/delete), temp read-only blobs vs writable worktree files, `--path` language/title resolution, `--dir-diff` directory-tree walks (following symlinks on `$REMOTE`), exit `0` on normal quit and `1` on `:cq` abort.
  - `git mergetool`: `ee merge --base "$BASE" --local "$LOCAL" --remote "$REMOTE" --output "$MERGED"` (plus 4-arg and 3-arg positional forms) handles missing/empty `$BASE` (add/add), delete/modify conflicts, preserves line endings and file mode on `$MERGED`, blocks `:w`/`:wq` when unresolved conflicts or stray conflict markers remain (unless `:wq!`), exits `0` on resolved save and `1` on `:cq` / quit-without-save.
  - Non-TTY guard: fail fast with exit code `2` and actionable stderr message if invoked interactively without a terminal.
- **Performance & safety**:
  - Run `git2` reads and diff alignment on a bounded background worker thread with generation cancellation so UI ticks never block.
  - Guard files exceeding `diff.max_file_bytes` (default 5 MiB) or `CONSTRAINED_GIT_REFRESH_MAX_LINES` (50,000 lines) with an explicit summary card; skip intra-line word diff on lines `> 2048` bytes.
  - Handle binary files, renames, mode changes, submodules, non-UTF-8 files (fail closed to read-only lossy preview, disable hunk staging), external disk modifications, and protected/secret path redaction when launched from Agents `/changes`.

## Work plan

### Phase 0 — `git.rs` split and `crates/ee-diff` pure engine

- [ ] P0.1 Split `crates/ee-cli/src/git.rs` (898 LOC) into cohesive submodules or migrate pure repository/status/diff helpers into new workspace crate `crates/ee-diff` without changing existing gutter sign, blame, or `:gdiff` behavior.
- [ ] P0.2 Implement 2-way `AlignedDiff` engine in `crates/ee-diff`: `Histogram`/`Patience`/`Myers` selection, `WhitespaceMode`, `AlignedRow::{Pair, LeftOnly, RightOnly, ContextFold}`, `AlignedHunk`, and bounded intra-line word/char `InlineSpan` calculation (skip lines `> 2048` bytes).
- [ ] P0.3 Implement 3-way `MergeSession` model in `crates/ee-diff`: `git2` index stage 1/2/3 (`BASE`/`OURS`/`THEIRS`) loader, fallback parser for standard + `diff3`/`zdiff3` conflict markers, `ConflictHunk` resolution (`Ours`, `Theirs`, `BothOursFirst`, `BothTheirsFirst`, `Base`, `Custom`), live `result_range` line-delta tracking, and stray conflict-marker scanner.
- [ ] P0.4 Add comprehensive unit tests in `crates/ee-diff` covering aligned filler rows, context fold expansion, inline word spans, CRLF/LF preservation, empty files, add/add, delete/modify, diff3/zdiff3 markers, and anchor shifts after manual edits.

### Phase 1 — Interactive 2-way Diff Viewer MVP (`ee-cli`)

- [ ] P1.1 Introduce `TabKind::{Editor, Diff, Merge}` in `crates/ee-cli/src/window.rs` (preserving existing `WindowLayout` behavior) and `Mode::{Diff, Merge}` (`DIF`/`MRG`) in `crates/ee-cli/src/app/state.rs`.
- [ ] P1.2 Add calibrated diff/merge background tokens to `crates/ee-cli/src/theme.rs` (`BG_DIFF_ADD`, `BG_DIFF_ADD_WORD`, `BG_DIFF_DEL`, `BG_DIFF_DEL_WORD`, `BG_DIFF_MOD`, `BG_DIFF_FILLER`, `BG_DIFF_FOLD`, `BG_MERGE_*`) with contrast tests against `BG_APP` and syntax foregrounds.
- [ ] P1.3 Implement `DiffWorkspace` backed by read-only `xi-core-lib` left view + live editable `xi-core-lib` right view (both syntax-highlighted via backend tree-sitter), synchronized virtual scroll (`vscroll`/`hscroll`), side-by-side (`≥ 110` cols) and unified (`v` toggle or `< 110` cols) renderers in `crates/ee-cli/src/ui/diff_view.rs`.
- [ ] P1.4 Wire diff navigation & editing keys (`j`/`k`, `]c`/`[c`, `za`/`zR`/`zM`, `v`, `w`, `H`, `/`, `i` to drop into `ee` Insert mode on right pane with live debounced re-diff) and add `insta` render snapshot tests.

### Phase 2 — File Tree Sidebar, Ref Picker, and Pure-`git2` Hunk/Line Staging

- [ ] P2.1 Implement pure-`git2` staging/unstaging operations in `crates/ee-diff`: stage/unstage whole file, stage/unstage single hunk, and stage/unstage Visual-selected line ranges by patching index blobs in memory and updating `git2::IndexEntry` (preserving executable mode; no `git apply` subprocess).
- [ ] P2.2 Add collapsible Changed Files sidebar (`Conflicts`, `Staged`, `Unstaged`, `Untracked` groups with status badges and `+N/-M` stats), `]f`/`[f`/`f` navigation, `s`/`u`/`S`/`U` staging, and undoable `X` hunk revert on the live right buffer.
- [ ] P2.3 Add off-UI background worker for `git2` status/blob reads and diff alignment with generation-based cancellation, plus large-file/binary/rename/mode/CRLF summary handling.
- [ ] P2.4 Add Diff Target / Ref Picker overlay (`T`: Working Tree, Staged, All Changes, `HEAD~1..HEAD`, branch merge-base `main...HEAD`, commit log picker, two files) and wire `:Gdiff [rev]`, `:Gdiff --staged`, `:Gdiff --raw`, and `:Gstatus`.
- [ ] P2.5 Add integration tests with temporary Git repositories verifying file/hunk/line staging, unstaging, undoable revert, renames, binary deltas, and non-blocking worker refresh.

### Phase 3 — 3-Way Git Merge Tool (`ee-cli`)

- [ ] P3.1 Implement `MergeWorkspace` backed by read-only `xi-core-lib` reference views (`OURS`, `BASE`, `THEIRS`) and live editable `xi-core-lib` `RESULT` buffer (preserving tree-sitter highlighting, LSP diagnostics, and native undo/redo).
- [ ] P3.2 Implement `crates/ee-cli/src/ui/merge_view.rs` with synchronized 3-top + 1-bottom (`3+1`), compact 2-top + 1-bottom (`2+1`, `b` toggles `BASE`), and narrow Inline Conflict Lens (`V` cycles) layouts, conflict lens banners, resolved badges, and collapsible conflict-file drawer (`F`).
- [ ] P3.3 Wire conflict navigation & resolution hotkeys (`]x`/`[x`, `1`/`co` Ours, `2`/`ct` Theirs, `3`/`cb` Both O+T, `4`/`cB` Both T+O, `0`/`ca` Base, `r` Reset, `i` manual edit in `RESULT`, `u`/`Ctrl-r` atomic undo/redo).
- [ ] P3.4 Implement save/abort guards (`:w`/`:wq` blocks when unresolved conflicts or stray `<<<<<<<`/`=======`/`>>>>>>>` markers remain unless `:wq!`; `:cq` aborts without writing) and `:Gmerge [path]` in-editor command.
- [ ] P3.5 Add unit and render tests covering 3-way conflict resolution, atomic undo of picks, manual edit anchor tracking, missing `$BASE` (add/add), delete/modify conflicts, and unresolved save guard.

### Phase 4 — Standalone CLI (`ee diff`, `ee merge`) & `git difftool` / `git mergetool` Integration

- [ ] P4.1 Add `ee diff` subcommand in `crates/ee-cli/src/args/` and `crates/ee-cli/src/entry.rs`: working tree, `--staged`/`--cached`, `<rev>` / `<revA>..<revB>` / `<revA>...<revB>`, `--no-index <LEFT> <RIGHT>`, `--tool [--path <MERGED>] <LOCAL> <REMOTE>`, `--unified`/`--side-by-side`, and non-TTY guard.
- [ ] P4.2 Support `git difftool` single-file edge cases (`/dev/null` added/deleted files, temp read-only blobs vs live worktree target, `--path "$MERGED"` title & language detection) and `git difftool --dir-diff` (`-d`) directory-pair walks (following symlinks on `$REMOTE` so edits save back to the worktree).
- [ ] P4.3 Add `ee merge` subcommand in `crates/ee-cli/src/args/` and `crates/ee-cli/src/entry.rs`: repo conflict auto-discovery (`ee merge`), single-file (`ee merge <FILE>`), explicit flags (`--base`, `--local`, `--remote`, `--output`), 4-arg and 3-arg positional mergetool forms, and strict `trustExitCode` exit codes (`0` on resolved save, `1` on `:cq` / quit-without-save, `2` on non-TTY/usage error).
- [ ] P4.4 Add `ee config git-tools [--print | --install [--global | --local]]` helper to print or configure `[diff] tool = ee`, `[difftool "ee"]`, `[merge] tool = ee`, and `[mergetool "ee"]` (`trustExitCode = true`) in Git config, plus `ee doctor` visibility.
- [ ] P4.5 Add end-to-end integration tests running real `git difftool`, `git difftool --dir-diff`, and `git mergetool` flows (using scripted/headless TUI driver in temp repos) verifying exit codes `0`/`1`, resolved `$MERGED` output, preserved permissions/line endings, and untouched worktree on `:cq` abort.

### Phase 5 — Config Schema, Mouse, Agent `/changes` Bridge, and Verification

- [ ] P5.1 Add `[diff]` and `[merge]` config sections under `crates/ee-cli/src/config/` (`layout`, `algorithm`, `context_lines`, `inline_diff`, `whitespace`, `sync_horizontal_scroll`, `sidebar_open`, `max_file_bytes`, `show_base`, `auto_advance_conflict`, `guard_conflict_markers`); regenerate `schemas/ee-config.schema.json` and pass `checked_in_config_schema_is_current`.
- [ ] P5.2 Add mouse support (sidebar file click, synced scroll wheel, conflict banner chip clicks, fold-band click-to-expand, border drag resize) and narrow-terminal breakpoint tests.
- [ ] P5.3 Wire `/changes` → `D` handoff in `crates/ee-cli/src/ui/turn_changes.rs` so Agents TUI turn diffs can open in full side-by-side Diff View while preserving `is_protected_relative_path` and secret redaction.
- [ ] P5.4 Update docs (`README.md` CLI/Git difftool & mergetool setup guide, keybindings, config reference) and run final quality gates (`cargo fmt --all -- --check`, clippy `-D warnings`, `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --workspace`, targeted quiet mem-guarded tests).

## Validation and acceptance

- [ ] `ee diff` works standalone for working tree, `--staged`, commit/branch ranges, `--no-index` files/directories, and in-editor via `:Gdiff` / `:Gstatus` with synced side-by-side and unified layouts, backend tree-sitter syntax highlighting, and intra-line word diffs.
- [ ] Pure-`git2` file, hunk, and Visual-line staging/unstaging and undoable hunk revert match Git index state accurately without shelling out to `git`.
- [ ] `ee merge` and `:Gmerge` load `OURS`/`BASE`/`THEIRS` from Git index stages (or marker fallback), render `3+1`/`2+1`/Inline layouts over a live editable `xi-core-lib` `RESULT` buffer with LSP diagnostics and atomic undoable resolution picks, and block accidental saves with unresolved conflicts or stray markers.
- [ ] Configuring Git with `diff.tool = ee` and `merge.tool = ee` (`trustExitCode = true`) works cleanly for `git difftool`, `git difftool --dir-diff`, and `git mergetool` — including `/dev/null` add/delete, missing `$BASE`, delete/modify, exit `0` on resolved save, and exit `1` on `:cq` abort.
- [ ] `ee config git-tools --print` and `--install` configure Git cleanly; `[diff]`/`[merge]` config schema is current (`checked_in_config_schema_is_current`).
- [ ] No modified or created file exceeds 1,000 LOC; `crates/ee-diff` remains frontend-agnostic per `RULE.md`; `cargo fmt --all -- --check`, clippy with `-D warnings`, `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --workspace`, and mem-guarded quiet tests pass.

# ISSUES

## Agent Mode Gate Unification — Remaining Gaps (2026-12-03)

Goal: finish the agent-mode trust unification so there is one authority model, one durable-permit model, and one effective-status report. The remaining friction is not missing capability; it is overlapping gates, split stores, and status/docs that describe a model the code no longer follows.

What already landed (verified in source): top-level `ee do trust`; one workspace trust document with `[decision]`, `[rules]`, and `[mcp]` sections; auto-followed safe-read profiles and built-in `ee` MCP manifest on a `trusted` workspace; first-use terminal-execution prompt option; `--unrestricted` / `--all-tools` flag renames; owner-only host-local stores.

What still hurts: a second hidden allow-always store for ACP permission prompts; first-open trust only appears when workspace secret references exist; `/approval` covers only bridge prompts and can auto-answer side effects on an undecided workspace; `ee do trust` does not show all effective authority and gives one wrong built-in MCP hint; duplicate terminal-grant CLI paths; mode and rule vocabularies still overlap; sandbox fallback differs across auto-approved paths; docs claim a single trust vocabulary that does not exist.

Rules for this section:

- Workspace trust remains the outer gate for prompt-free authority, workspace secret references, and every durable permit. Untrusted or undecided workspaces never gain prompt-free side effects.
- Built-in safeguards, protected paths, mandatory confirms, persistent/session deny precedence, terminal sandbox defaults, owner-only store modes, and fail-closed non-interactive behavior stay unchanged.
- No durable permit may be created that is not listed, revocable, and cleared by the documented reset surface.
- External ACP agents still own their tool execution. ee must not claim enforcement it does not have; whatever it does enforce or remember must be visible.
- One concept gets one name and one precedence rule. The UI, CLI, and docs must describe the same model.
- External MCP pins and unrestricted terminal remain explicit opt-ins; this section does not widen authority.
- Every touched code file stays below 1,000 LOC. Prefer focused modules over extending already-large bridge/status files.

Phases:

### Phase G0 — Contract and documentation truth

- [x] **Finding:** `wiki/agent-trust.md` says in-editor approval prompts write the same document as the CLI and that there is "no second trust vocabulary", and says external ACP agents are out of scope with "no ee grant enforced there". The code now persists ACP `AllowAlways` to a global `agent-permissions.json` and enforces `[agents.permissions]` for external-agent `session/request_permission` calls.
  **Why:** the trust page is the contract users and future agents rely on. A page that describes a single-store model while a second persistent authority store exists hides the most important gate from review.
  **Fix:** update `wiki/agent-trust.md` with the actual two-path model: host bridge authority vs agent-owned ACP permission authority. State exactly what the ACP permission broker persists, its scope, and what ee can and cannot enforce for external agents. Remove the "external agents out of scope" claim where permission handling now exists, and keep it only for MCP-server ownership and command enforcement.
  **Evidence:** `wiki/agent-trust.md` L278-311; `crates/ee-agent-orchestrator/src/permission_rules.rs`; `crates/ee-agent-host/src/permission.rs`; `crates/ee-cli/src/app/agent_pane/app_host.rs`.

- [x] **Finding:** the public README/help does not explain that bridge "Allow always", ACP permission "Always", `/permissions` rules, `[agents.permissions]`, and `/approval` are different mechanisms with different scopes.
  **Why:** users cannot choose the right option because the same words ("allow", "always", "permissions", "approval") mean different things on different prompt types.
  **Fix:** add one short table to the trust page and one line to the in-editor help: mechanism, scope, store, revoke surface, and whether workspace trust gates it. Link the table from `/permissions` and `/approval` help text instead of duplicating prose.
  **Acceptance:** a documentation grep finds no claim of a single permit store, a single approval mode, or external-agent enforcement that the code does not perform.

### Phase G1 — One effective-authority report

- [x] **Finding:** `ee do trust` collects only the workspace decision, rules store, and MCP store. It cannot show global `agent-permissions.json`, effective `[agents.permissions]`, `[agents] remote_permission_mode`, `[agents.approval] alignment`, or per-session `/approval`. `/permissions` shows the rules store, MCP grants, external read roots, and alignment counters, but not the workspace decision, terminal grants, or the ACP saved-allow store.
  **Why:** "what is the agent allowed to do here and why" still requires two surfaces, and one hidden permit store is invisible on both. That is the core usability failure the prior unification was meant to remove.
  **Fix:** introduce one `effective_authority` collector (a small module with a bounded serializable report) used by both `trust_status_cmd` and the `/permissions` summary. Include: decision, terminal grants, effective (including auto-followed) built-in MCP grant, external grants and drift, configured `[agents.permissions]`, saved ACP allow rules with scope, alignment mode, classifier state per configured agent, remote permission mode, terminal/process sandbox policy and backend readiness. Session-local `/approval` is shown in the pane only, with an explicit "session-only, not persisted" label.
  **Tests:** fresh/trusted/drifted/revoked workspaces; trusted workspace with zero stored MCP grants; ACP saved rules present/absent; classifier configured in a server env vs shell env; no secrets, paths, or command arguments beyond the redacted fields already exposed.

- [x] **Finding:** on a `trusted` workspace with no stored built-in MCP grant, `ee do trust` prints `mcp server grants: (none)` and tells the user to run `ee do trust mcp grant --server ee`, even though `builtin_auto_follow_grants` already supplies the built-in manifest. The current test fixture seeds an explicit builtin grant, so the zero-grant trusted case is untested.
  **Why:** the status is supposed to show effective authority, not stored rows. Telling a user to grant something already active creates ceremony and distrust in the report.
  **Fix:** merge auto-followed built-in grants into the status collector with a clear `origin=builtin (auto-followed)` marker, and only print the builtin grant guidance when the workspace is trusted and the effective grant is genuinely missing. Add a regression test for trusted + zero stored grants.
  **Evidence:** `crates/ee-cli/src/trust_status_cmd.rs`; `crates/ee-cli/src/app/agent_bridge/app_auto_follow.rs`; test `trusted_workspace_reports_profiles_terminal_and_both_grant_kinds`.

- [x] **Finding:** the status classifier line reads `EE_APPROVAL_CLASSIFIER` from the process environment. Agent setup writes classifier settings into the server env, so status can report `off` while an agent runs with `auto`.
  **Why:** the report is misleading exactly where it matters: the user is trying to confirm whether approval shortcuts are active.
  **Fix:** resolve classifier state from each configured agent server's effective environment, report per agent when values differ, and fall back to the process environment only when no server entry exists. Do not read secret values.
  **Tests:** server-env `auto`; process-env-only `auto`; conflicting per-server values; unset.

### Phase G2 — One durable allow-always model for ACP permissions

- [x] **Finding:** ACP `session/request_permission` `AllowAlways` persists to `$XDG_CONFIG_HOME/ee/agent-permissions.json` through `PermissionRules::remember_allow`. The rule carries only `action`, `resource`, and `effect`; it has no workspace or agent identity, is not gated by the workspace trust decision, is not shown by `/permissions` or `ee do trust`, and is not cleared by `/permissions reset`. Bridge "Allow always" instead writes the workspace trust document and is workspace-scoped, trusted-gated, listed, and reset.
  **Why:** two identical user choices create different authority. The hidden store is global across every workspace and every agent, survives reset, and can be applied before the UI. That defeats the single-permit-model goal and is the highest-risk remaining gate.
  **Fix:** make ACP saved allows a first-class workspace-scoped permit in the unified trust document, keyed by workspace identity, agent id, tool/action, resource, and schema/identity version, with the same trusted-workspace gate as every other durable permit. New `AllowAlways` decisions require a trusted workspace; otherwise the prompt offers only once/session/deny. Add list, inspect, revoke, reset, and status coverage through the shared report. For the existing global file, do not silently re-apply unscoped rules: import it once as disabled legacy rows with a visible notice, and require re-approval in a workspace.
  **Tests:** trusted vs undecided save behavior; cross-workspace isolation; per-agent isolation; revoke and reset; migration of a legacy file produces disabled/visible rows, not active authority; deny precedence unchanged; no secret or raw argument leakage in status.

- [x] **Finding:** the ACP permission engine and the host bridge engine use different rule precedence. Host policy is deny-first across safeguards, persistent/session denies, then mandatory confirm, then allows. ACP `PermissionRules` is last-match-wins within configured rules and only gives configured deny precedence over saved allow. A per-agent `ToolPolicy.permission_rules` overlay adds a third rule shape.
  **Why:** the same-looking config words (`allow`, `ask`, `deny`) produce different outcomes depending on whether a tool is host-bridged or agent-owned. Users cannot reason about a deny that an earlier allow can override.
  **Fix:** define one shared precedence in the trust contract: explicit deny always wins; mandatory confirm next; then allow layers; no later rule may re-enable a denied identity. Apply it to both host policy and ACP configured/saved rules; keep the per-agent overlay deny-only and label it as an overlay, not a full engine. If external-agent compatibility requires last-match semantics, expose that as an explicitly named ACP mode rather than an implicit difference.
  **Tests:** deny-after-allow, allow-after-deny, saved allow vs configured deny, per-agent overlay deny vs host allow, mandatory confirm vs every allow source.

### Phase G3 — First-open workspace trust decision

- [x] **Finding:** `ensure_workspace_secret_trust` returns early when `workspace_secret_references(config)` is empty. A normal repository without workspace-layer `secret://` references never sees the first-open trust prompt. The workspace stays `undecided`, so every write and terminal request prompts until the user discovers `ee do trust workspace grant` in the CLI. The existing test explicitly asserts this silence.
  **Why:** workspace trust is the one decision the minimal-ceremony model is built around, but the only path that asks for it is a secret-resolution edge case. This makes "zero CLI commands" false for most repositories.
  **Fix:** when agents are enabled and no decision is recorded, ask once per workspace whether to trust it, independent of secret references. The prompt must explain both effects: secret references resolve only when trusted, and trust is what enables application-owned auto-follow and always-allow options; declining records `untrusted` so it is not re-asked. Non-interactive runs stay silent and fail closed with the existing CLI guidance. Add a pane banner with the same choice when the terminal prompt is unavailable.
  **Tests:** agents disabled = no prompt; agents enabled with no secret refs = one prompt; decline records untrusted and does not re-ask; trusted/untrusted = no prompt; non-interactive stays non-interactive; no store access before the answer; first-use terminal option appears only after trust.

### Phase G4 — Approval scope and workspace-gate semantics

- [x] **Finding:** `/approval default|autopilot|bypass` is consulted only in `request_bridge_approval`. Agent-owned ACP `session/request_permission` prompts go through `present_permission` and the permission broker, which never read `approval_modes`. A user who enables `bypass` still receives agent permission prompts, while the help says it auto-answers prompts inside the current mode.
  **Why:** the control appears global but is scoped to one of two prompt types. That is the most visible "multiple gates" symptom in daily use.
  **Fix:** make the scope explicit and consistent in code and UI. Rename the in-editor surface to "host tool approvals" (or equivalent) and state that ACP permission prompts are controlled by `[agents.permissions]` and saved allows. Do not silently auto-answer unvalidated external-agent tool calls: ee cannot verify their effects. If unified behavior is later required, add a separate, explicit switch with a documented risk boundary.
  **Tests:** `/approval bypass` does not suppress ACP permission prompts; help text states the scope; `/permissions` report names both prompt types and their controls.

- [x] **Finding:** bridge `autopilot` and `bypass` can auto-answer write and terminal prompts on an `undecided` or `untrusted` workspace because `tool_approval_mode_allows` does not check `workspace_trusted()`. `wiki/agent-trust.md` says workspace trust is the outer gate for every row, and the bypass confirmation says workspace validation remains enforced.
  **Why:** the word "untrusted" implies no prompt-free side effects, but an independent session switch can create them. Whether this is intended consent or an accident, the code and docs currently disagree.
  **Fix:** decide and encode one rule. Preferred: `autopilot` and `bypass` degrade to `default` when the workspace is not `trusted`, with a visible notice explaining why; the user must trust the workspace first. If the independent-consent behavior is kept instead, change the docs and confirmation text so "untrusted" never claims a stronger guarantee than it has.
  **Tests:** untrusted/undecided + autopilot/bypass = prompts or explicit denial, never silent dispatch; trusted + modes behave as today; bypass still cannot skip mandatory confirms, safeguards, unknown operations, or network prompts; confirmation text matches behavior.

### Phase G5 — CLI and sandbox consistency

- [x] **Finding:** two CLI paths write the same terminal authority: `ee do trust workspace grant --execute|--unrestricted` and `ee do trust terminal grant|revoke`. Status guidance advertises only the workspace form. Help text calls `terminal` the dedicated opt-in while `workspace` also grants it.
  **Why:** duplicate paths force users to guess which is canonical, and future behavior changes risk fixing one path and missing the other.
  **Fix:** keep one canonical path. Preferred: `ee do trust terminal grant|revoke` owns terminal authority; `ee do trust workspace grant` owns only the trust decision. Remove the duplicate flags (no compatibility shim per the upgrade policy) and update status guidance, docs, completions, and tests. The underlying store fields stay unchanged, so no data migration is needed.
  **Tests:** clap tree rejects the removed flags; status guidance names the canonical command; grant/revoke/status round-trip; revoke clears both simple and unrestricted strength; workspace grant no longer changes terminal authority.

- [x] **Finding:** with `on_unavailable = "prompt"`, `/approval autopilot|bypass` and MCP server-grant auto-dispatch can resolve without a sandbox and spawn unsandboxed when the terminal backend is unavailable. `auto_sandbox_ready` is stored in `auto_sandboxed` but not enforced on those paths. Trusted-grant and classifier paths do check readiness, and `on_unavailable = "deny"` blocks at the top of the request. This contradicts the wiki's "no silent unsandboxed run".
  **Why:** the same "auto-approved terminal" concept has different containment depending on which gate approved it. A user enabling bypass or a pinned MCP grant may believe the sandbox default still applies.
  **Fix:** introduce one `terminal_auto_dispatch_allowed(prompt)` helper used by every auto-resolution path. When sandbox mode is not `off` and the backend/spec is unavailable: `on_unavailable = "deny"` denies; `"prompt"` falls through to the explicit approval prompt. No auto path may spawn unsandboxed because readiness was merely recorded. Persistent-allow dispatch should use the same helper rather than hardcoding sandboxed=true and erroring.
  **Tests:** matrix of {trusted grant, MCP server grant, classifier, autopilot, bypass, persistent allow} × {backend available, backend unavailable} × {on_unavailable prompt, deny, sandbox off}; no auto path spawns unsandboxed on unavailable+prompt; deny fails closed; off still permits unsandboxed by explicit configuration.

### Phase G6 — Mode and rule vocabulary consolidation

- [x] **Finding:** `ask` and `plan` have identical tool policy in `mode_policy`; plan only adds planning behavior. `agents.read_only_modes` is a separate name list defaulting to `ask`/`plan`, and custom or external agent mode ids not in the list count as non-read-only. A provider that names its read-only mode `review` or `readonly` silently gets trusted write and terminal auto-approval unless the user edits config.
  **Why:** "read-only" is inferred from a configurable string set, not from a capability contract, so the same semantic mode can be treated as writable across providers.
  **Fix:** derive trusted auto-approval eligibility from a single per-session capability descriptor where the provider supports one, and keep `read_only_modes` only as an explicit override. When the active mode id is not in the known set, show it in status and keep trusted auto-approval fail-closed for writes/terminal until the mode is classified. Document that ask and plan share tool policy and differ only in planning behavior.
  **Tests:** known ask/plan/write; custom unknown mode fails closed; explicit override admits a custom read-only mode; status lists the active mode classification and its source.

- [x] **Finding:** the mode surface is still described in multiple places with overlapping names: ACP session modes, `agents.read_only_modes`, headless `--permission-mode`, orchestrator `ApprovalMode`, `EE_APPROVAL_CLASSIFIER`, and in-editor `/approval`. The prior mapping table helps, but the code has no single vocabulary type.
  **Why:** each new provider or feature adds another string set, and users must translate between them manually.
  **Fix:** keep the documented mapping but add a small shared vocabulary module or typed enum where practical, and make the effective-authority report name the active source for each axis. Avoid renaming user-facing remote values in this phase; map them explicitly.
  **Acceptance:** every axis has one canonical name in status output, one documented effect, and no help text that implies it covers another axis.

Acceptance:

- `ee do trust` and `/permissions` answer the same "what is effective, where does it come from, and how do I revoke it" question for both host-bridge and ACP-permission paths.
- No durable permit exists outside the unified store model, and every durable permit is listed, revocable, and cleared by reset/migration rules.
- Opening any repository with agents enabled produces one trust decision opportunity; declining is remembered; non-interactive behavior remains fail-closed.
- `/approval` has one documented scope and cannot silently contradict the workspace trust decision.
- No duplicate CLI path grants the same terminal authority, and every auto-approved terminal path honors the sandbox-unavailable policy.
- Docs, help text, status output, and code agree on store scope, precedence, and what external agents can enforce.
- Targeted suites pass, including the new matrix tests; full-package gates run manually before handoff; every touched file stays below 1,000 LOC.

Deferred boundaries:

- An ee MCP gateway that can enforce grants for external ACP agents' own MCP servers; unchanged from the external MCP trust section.
- Applying `/approval` to unvalidated external-agent tool calls. This needs a capability/validation model first; silently auto-answering those prompts would widen authority.
- A graphical trust dashboard; the unified text report remains the initial surface.
- Renaming headless `--permission-mode` values; map and document them in this section instead.
- Windows/WSL sandbox parity.

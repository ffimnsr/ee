# Parallel agent sessions and Rubber Duck policy

## One Rubber Duck

EE has exactly one Rubber Duck. It exists for critic/review second opinions and
is configured in one place:

```toml
[agents.rubber_duck]
enabled = true
target = "auto" # auto | agent:<id> | model:<id>
# timeout_ms = 90000
```

- `auto` prefers a contrasting model on the active provider when that provider
  advertises `/rubber-duck`. Otherwise it falls back to another configured
  agent, sorted by id for determinism.
- `agent:<id>` routes only to another configured ACP agent. The active provider
  runs no in-process critic.
- `model:<id>` routes only to a contrasting model on the active provider.
- `enabled = false` removes the command and route entirely.

The host resolves this selection before every invocation. There is never a
simultaneous "built-in critic" and "external critic": whichever route wins is
the only critic for that request. The host translates first-party provider
selection into the canonical `EE_CRITIC_ENABLED`, `EE_CRITIC_MODEL`, and
optional `EE_CRITIC_TIMEOUT_MS` environment contract. Provider-prefixed
critic variables such as `OPENCODE_CRITIC_MODEL`, `OPENCODE_RUBBER_DUCK_MODE`,
and `OPENROUTER_RUBBER_DUCK_*` are retired and ignored.

## Unconstrained read-only review

Critique intentionally has no artificial limits:

- no maximum tool calls, loop iterations, or model calls;
- no per-session call cap;
- no response, reasoning, finding-count, field-length, citation-count, or
  synthesis-size cap;
- no forced 60 s / 90 s timeout. `timeout_ms` is optional, and `None` means no
  cutoff.

The remaining boundaries are safety and honesty, not throughput:

- strictly read-only tools and policy: no writes, edits, terminal execution,
  delegation, or nested critique;
- schema validation plus evidence citations limited to files, tools, or context
  scopes actually observed;
- user cancellation through `cancel`;
- optional user-configured timeout.

Internal critics receive real review context: changed files, git diff excerpt,
diagnostic summaries, task graph/plan state, and a recent conversation summary.
The host-owned external critic receives that context plus redacted staged and
unstaged diffs and recent user/assistant turns.

## Routing and revision checks

`/rubber-duck` with no arguments auto-targets the uncommitted diff when the
working tree is dirty, and the active plan or last assistant response when it is
clean. Explicit shorthands are:

- `/rubber-duck diff [question]` — review implementation changes;
- `/rubber-duck plan [question]` — review the plan;
- `/rubber-duck status` — show the one resolved route, target, timeout, and any
  unavailable reason;
- `/rubber-duck use auto|off|agent:<id>|model:<id>` — session-local override;
- `/rubber-duck <question>` — review the question against observed context.

`/status` also carries a compact `critic:<route>` token. A running external
review is tied to a diff/changed-file revision snapshot. If the workspace
changes mid-review, verified findings are still rendered with a visible
`[stale: workspace changed during review]` warning; they never claim current
validation and never block completion by themselves.

## Root ownership

Critic findings are advisory evidence. The root model remains sole decision
owner: it accepts, rejects, or defers each material finding, records why, and
is the only actor allowed to write. A critic finding is never completion
evidence or approval. The host renders the full verified report in the thread
next to the root synthesis so users can inspect every finding and citation.

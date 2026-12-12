---
id: d0b7e818cdecc4f48eef80b80fbd2e4a
label: fix: workspace memory availability on macOS via shared ee-paths
source_type: error_resolved
session_id: 2b14eb61e8dcee627d705a8b1153234ce10d6209ee3df63eee2fff08613e5c84
agent_id: null
content_type: text/plain
identity_kind: artifact_label
identity_value: fix: workspace memory availability on macOS via shared ee-paths
repo_fingerprints:
  - repo_fp_fcf5e9faa924857e
created_at: 2026-12-12T01:33:50.498192Z
---
# Workspace memory availability on macOS — root cause and fix

## Root cause
`WorkspaceMemory::new` used `dirs::state_dir()`, which returns `None` on macOS (`dirs-6.0.0/src/mac.rs`). `WorkspaceMemoryHostState::build` therefore marked the store `Unavailable`; `ee agent memory status` printed `enabled=true · availability=Unavailable` because `enabled` is derived from `availability != Disabled`. All production configs pass `database_path: None`, so macOS never opened the store.

## Changes
- Added `crates/ee-paths` (`ee-paths`) with `user_state_dir()`: `XDG_STATE_HOME` -> `dirs::state_dir()` -> `dirs::data_local_dir()` -> `dirs::data_dir()`, then join `ee`. Unit tests cover precedence and the macOS fallback.
- `xi-core-lib`: removed `src/paths.rs`; `pub use ee_paths::user_state_dir;` keeps `xi_core_lib::user_state_dir` unchanged.
- `ee-agent-memory`: `WorkspaceMemory::new` now resolves `workspace-memory.sqlite3` via `ee_paths::user_state_dir()`. Moved `usage`/`total_usage`/`enforce_quota` into `store_usage.rs`, keeping `store.rs` at 976 LOC (was 1019).
- Added `crates/ee-agent-memory/tests/paths.rs` verifying `WorkspaceMemory::new` creates the database under `$XDG_STATE_HOME/ee` without an explicit path.
- ISSUES P5.1 added/ticked; CHANGELOG Fixes bullet added.

## Validation
- `cargo test --quiet -p ee-paths` -> 6 passed
- `cargo test --quiet -p ee-agent-memory` -> 22 passed
- `cargo check --quiet -p ee-agent-host -p ee-xi-lsp-lib -p ee-cli` -> pass
- `cargo clippy --quiet -p ee-paths -p ee-agent-memory -p ee-xi-core-lib --all-targets -- -D warnings` -> pass
- `cargo fmt --all -- --check` -> pass
- `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --workspace --quiet` -> pass
- macOS smoke: `cargo run --quiet -p ee-cli -- agent memory status` -> `availability=Available`

## Result
macOS now uses `~/Library/Application Support/ee/workspace-memory.sqlite3`; Linux keeps `$XDG_STATE_HOME/ee/workspace-memory.sqlite3` (or `~/.local/state/ee`).

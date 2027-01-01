#!/usr/bin/env bash

set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
pre_commit_path="$repo_root/.githooks/pre-commit"
pre_push_path="$repo_root/.githooks/pre-push"

shim_dir="$(mktemp -d)"
trap 'rm -rf "$shim_dir"' EXIT
printf '#!/usr/bin/env bash\nexit 0\n' >"$shim_dir/atlas"
chmod +x "$shim_dir/atlas"

capture_docs_check_call() {
    (
        set -euo pipefail
        source "$pre_commit_path"

        cargo() {
            printf '%s\n' "$*"
        }

        run_docs_check
    )
}

docs_output="$(capture_docs_check_call)"
[[ "$docs_output" == "[pre-commit] docs check"* ]]
[[ "$docs_output" == *"doc --workspace --all-features --no-deps --locked"* ]]

# pre-commit runs format, workspace-wide clippy, and workspace docs ONLY (never tests).
(
    set -euo pipefail
    source "$pre_commit_path"

    cargo() {
        printf 'CALL: %s\n' "$*"
    }

    export PATH="$shim_dir:$PATH"

    out="$(ATLAS_PRE_COMMIT_FULL=1 main)"
    [[ "$out" == *"CALL: fmt --all --check"* ]]
    [[ "$out" == *"CALL: clippy --workspace --all-targets --all-features --locked -- -D warnings"* ]]
    [[ "$out" != *"+stable"* ]]
    [[ "$out" == *"CALL: doc --workspace --all-features --no-deps --locked"* ]]
    [[ "$out" != *"CALL: test"* ]]
)

# pre-push runs the state-gated workspace test suite once, records the pass,
# skips on a repeat push for the same tree, and skips ref-deletion pushes.
(
    set -euo pipefail
    source "$pre_push_path"

    cargo() {
        printf 'CALL: %s\n' "$*"
    }

    state_file="$(mktemp)"
    trap 'rm -f "$state_file"' EXIT
    export EE_PRE_COMMIT_STATE_FILE="$state_file"
    export PATH="$shim_dir:$PATH"

    first="$(printf 'refs/heads/master 1111111111111111111111111111111111111111 refs/heads/master 0000000000000000000000000000000000000000\n' | main)"
    [[ "$first" == *"CALL: test --quiet --workspace --all-features --locked"* ]]
    [[ "$first" == *"tests passed; state recorded in target/.githooks-state"* ]]

    second="$(printf 'refs/heads/master 1111111111111111111111111111111111111111 refs/heads/master 0000000000000000000000000000000000000000\n' | main)"
    [[ "$second" == *"tests skipped: workspace test suite already passed for this tree"* ]]
    [[ "$second" != *"CALL: test"* ]]

    # Deletion-only push never runs tests even with a fresh empty state file.
    : >"$state_file"
    delete_only="$(printf '(delete) 0000000000000000000000000000000000000000 refs/heads/old 1111111111111111111111111111111111111111\n' | main)"
    [[ "$delete_only" == *"ref deletion only; skipping workspace tests"* ]]
    [[ "$delete_only" != *"CALL: test"* ]]
)

(
    set -euo pipefail
    unset RUSTC_WRAPPER
    PATH="$shim_dir:$PATH"
    source "$pre_commit_path"
    [[ "${CARGO_INCREMENTAL:-}" == "0" ]]
)

# sccache wiring: enabled when installed, skipped for an explicit wrapper or
# EE_DISABLE_SCCACHE=1.
sccache_dir="$shim_dir/sccache-bin"
mkdir -p "$sccache_dir"
printf '#!/usr/bin/env bash\nexit 0\n' >"$sccache_dir/sccache"
chmod +x "$sccache_dir/sccache"

(
    set -euo pipefail
    unset RUSTC_WRAPPER
    PATH="$sccache_dir:$PATH"
    source "$pre_commit_path"
    [[ "${RUSTC_WRAPPER:-}" == "sccache" ]]
)

(
    set -euo pipefail
    source "$pre_commit_path"
    unset RUSTC_WRAPPER
    PATH="$shim_dir"
    githooks_enable_sccache
    [[ -z "${RUSTC_WRAPPER:-}" ]]
)

(
    set -euo pipefail
    source "$pre_commit_path"
    export RUSTC_WRAPPER=my-wrapper
    PATH="$shim_dir"
    githooks_enable_sccache
    [[ "${RUSTC_WRAPPER:-}" == "my-wrapper" ]]
)

(
    set -euo pipefail
    source "$pre_commit_path"
    unset RUSTC_WRAPPER
    export EE_DISABLE_SCCACHE=1
    PATH="$sccache_dir"
    githooks_enable_sccache
    [[ -z "${RUSTC_WRAPPER:-}" ]]
)

# State-gated test cache: canonical command + record/match roundtrip.
(
    set -euo pipefail
    source "$pre_push_path"

    state_file="$(mktemp)"
    trap 'rm -f "$state_file"' EXIT
    export EE_PRE_COMMIT_STATE_FILE="$state_file"

    canonical="$(githooks_test_cmd)"
    [[ "$canonical" == "cargo test --quiet --workspace --all-features --locked" ]]
    [[ "$(githooks_state_file)" == "$state_file" ]]

    key="$(githooks_compute_key)"
    [[ -n "$key" ]]

    # No state yet: mismatch, then record, then match.
    ! githooks_state_matches "$canonical" "$key"
    githooks_record_pass "$canonical" "$key"
    githooks_state_matches "$canonical" "$key"

    # A different command or key never matches the recorded pass.
    ! githooks_state_matches "cargo test --quiet --workspace" "$key"
    ! githooks_state_matches "$canonical" "$key"-

    # Key is deterministic for the same tree.
    [[ "$(githooks_compute_key)" == "$key" ]]
)

printf 'pre-commit and pre-push hook tests passed\n'

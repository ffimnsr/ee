#!/usr/bin/env bash
# Shared githooks helpers: test-command canonicalization and the state-gated
# test cache. Sourced by .githooks/pre-commit and .githooks/record-tests-pass;
# functions only, nothing runs on source.
#
# State design: the full workspace test suite is expensive, so it only runs
# when the testable source tree changed since the last recorded pass. The
# state is a content hash over everything a workspace test can depend on
# (tracked plus non-ignored untracked files under `crates/`, the workspace
# manifest, and Cargo.lock), paired with the exact canonical test command.
# README/docs edits do not invalidate the state, and "staged but not yet
# committed" never matters: only file contents do.

# The one source of truth for what "full workspace test" means. The
# pre-commit hook runs exactly this when the state is stale;
# `.githooks/record-tests-pass` records a pass after an outside run, so tests
# run once per tree change no matter who ran them first.
githooks_test_cmd() {
    printf '%s\n' 'cargo test --quiet --workspace --all-features --locked'
}

# Route hook builds through sccache when it is installed. An explicit
# RUSTC_WRAPPER wins, and EE_DISABLE_SCCACHE=1 bypasses the cache entirely.
githooks_enable_sccache() {
    if [ "${EE_DISABLE_SCCACHE:-0}" = "1" ]; then
        return 0
    fi
    if [ -z "${RUSTC_WRAPPER:-}" ] && command -v sccache >/dev/null 2>&1; then
        export RUSTC_WRAPPER=sccache
    fi
}

# State file lives inside target/ (gitignored): `cargo clean` wipes it too,
# forcing a fresh test run.
githooks_state_file() {
    if [ -n "${EE_PRE_COMMIT_STATE_FILE:-}" ]; then
        printf '%s\n' "${EE_PRE_COMMIT_STATE_FILE}"
        return 0
    fi
    printf '%s\n' "$(git rev-parse --show-toplevel)/target/.githooks-state"
}

# Content hash of the test scope: every tracked path under crates/ plus the
# workspace manifest and Cargo.lock, then non-ignored untracked files in the
# same scope (new modules). Output is "<path> <sha256>" lines piped into the
# final digest, so renames and deletions also change the key.
githooks_key_scope() {
    {
        git ls-files -z -- crates Cargo.toml Cargo.lock
        git ls-files -o --exclude-standard -z -- crates Cargo.toml Cargo.lock
    } | sort -z -u | tr '\0' '\n' | while IFS= read -r _f; do
        [ -f "${_f}" ] || continue
        printf '%s ' "${_f}"
        githooks_sha256_file "${_f}"
    done
}

githooks_compute_key() {
    githooks_key_scope | githooks_sha256_stdin
}

githooks_sha256_file() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1"
    else
        shasum -a 256 "$1"
    fi | cut -d' ' -f1
}

githooks_sha256_stdin() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum
    else
        shasum -a 256
    fi | cut -d' ' -f1
}

# Exit 0 when the state file records a pass of exactly $1 with key $2.
githooks_state_matches() {
    local _cmd _key _file
    _cmd="$1"
    _key="$2"
    _file="$(githooks_state_file)"
    [ -f "${_file}" ] || return 1
    [ "$(sed -n 's/^command=//p' "${_file}")" = "${_cmd}" ] || return 1
    [ "$(sed -n 's/^key=//p' "${_file}")" = "${_key}" ] || return 1
}

# Atomically record a pass of $1 (command) with key $2.
githooks_record_pass() {
    local _cmd _key _file _dir _tmp
    _cmd="$1"
    _key="$2"
    _file="$(githooks_state_file)"
    _dir="$(dirname "${_file}")"
    mkdir -p "${_dir}"
    _tmp="${_file}.tmp.$$"
    {
        printf 'command=%s\n' "${_cmd}"
        printf 'key=%s\n' "${_key}"
        printf 'when=%s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ 2>/dev/null || date -u)"
    } >"${_tmp}"
    mv -f "${_tmp}" "${_file}"
}

# Prints the recorded pass timestamp; exit 1 when there is no state.
githooks_state_when() {
    local _file
    _file="$(githooks_state_file)"
    [ -f "${_file}" ] || return 1
    sed -n 's/^when=//p' "${_file}"
}

# Run the canonical workspace test suite unless the state file already records
# a pass for the current tree. Wraps real cargo invocations in the memory guard
# script when present while keeping shell-function stubs testable.
githooks_run_workspace_tests() {
    local _label _test_cmd _state_key _root _memguard
    _label="${1:-githooks}"
    _test_cmd="$(githooks_test_cmd)"
    _state_key="$(githooks_compute_key)"

    if githooks_state_matches "${_test_cmd}" "${_state_key}"; then
        echo "[${_label}] tests skipped: workspace test suite already passed for this tree"
        return 0
    fi

    echo "[${_label}] run workspace test suite (${_test_cmd})"
    _root="$(git rev-parse --show-toplevel)"
    _memguard="${_root}/scripts/run-tests-memguard.sh"
    if [[ "$(type -t cargo 2>/dev/null || true)" == "file" && -x "${_memguard}" ]]; then
        # Intentional word splitting: canonical command is stored as arguments.
        # shellcheck disable=SC2086
        "${_memguard}" ${_test_cmd}
    else
        # Intentional word splitting: canonical command is stored as arguments.
        # shellcheck disable=SC2086
        ${_test_cmd}
    fi
    githooks_record_pass "${_test_cmd}" "${_state_key}"
    echo "[${_label}] tests passed; state recorded in target/.githooks-state"
}
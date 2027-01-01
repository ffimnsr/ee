#!/usr/bin/env bash

set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
release_script="$repo_root/scripts/release.sh"

make_fixture_repo() {
    local root="$1"
    local work="$root/work"
    local origin="$root/origin.git"
    local shims="$root/shims"
    local log="$root/calls.log"

    mkdir -p "$work/crates/ee-cli" "$work/scripts" "$work/.githooks/lib" "$shims"
    git init --bare -q "$origin"
    git init -q "$work"
    git -C "$work" config user.name "Test User"
    git -C "$work" config user.email "test@example.invalid"
    git -C "$work" config core.hooksPath .githooks
    git -C "$work" remote add origin "$origin"

    cp "$repo_root/scripts/release.sh" "$work/scripts/release.sh"
    cp "$repo_root/.githooks/pre-commit" "$work/.githooks/pre-commit"
    cp "$repo_root/.githooks/pre-push" "$work/.githooks/pre-push"
    cp "$repo_root/.githooks/lib/githooks.sh" "$work/.githooks/lib/githooks.sh"
    chmod +x "$work/scripts/release.sh" "$work/.githooks/pre-commit" "$work/.githooks/pre-push"

    cat >"$work/Cargo.toml" <<'EOF'
[workspace]
members = ["crates/ee-cli"]

[workspace.dependencies]
ee-cli = { path = "crates/ee-cli", version = "0.1.0" }
EOF

    cat >"$work/crates/ee-cli/Cargo.toml" <<'EOF'
[package]
name = "ee-cli"
version = "0.1.0"
edition = "2021"
EOF

    printf 'version = 4\n' >"$work/Cargo.lock"
    printf 'target/\n' >"$work/.gitignore"
    printf '# Changelog\n\n## 0.1.0 - 2026-01-01\n\n### Features\n\n- initial (`0000000`)\n' >"$work/CHANGELOG.md"
    printf 'rust\n' >"$work/scripts/runtime-default-languages.txt"

    cat >"$work/scripts/build-runtime.sh" <<EOF
#!/usr/bin/env bash
set -euo pipefail
printf 'BUILD_RUNTIME: %s\n' "\$*" >>"$log"
[[ "\${FAIL_BUILD_RUNTIME:-0}" != "1" ]]
EOF

    cat >"$work/scripts/install-tree-sitter-runtime.sh" <<EOF
#!/usr/bin/env bash
set -euo pipefail
printf 'INSTALL_RUNTIME: %s\n' "\$*" >>"$log"
EOF

    cat >"$work/scripts/install-plugins.sh" <<EOF
#!/usr/bin/env bash
set -euo pipefail
printf 'INSTALL_PLUGINS: %s\n' "\$*" >>"$log"
EOF
    chmod +x "$work/scripts/build-runtime.sh" "$work/scripts/install-tree-sitter-runtime.sh" "$work/scripts/install-plugins.sh"

    cat >"$shims/cargo" <<EOF
#!/usr/bin/env bash
set -euo pipefail
printf 'CARGO: %s\n' "\$*" >>"$log"
if [[ "\${1:-}" == "clippy" && "\${FAIL_CLIPPY:-0}" == "1" ]]; then
    exit 1
fi
if [[ "\${1:-}" == "test" && "\${FAIL_TEST:-0}" == "1" ]]; then
    exit 1
fi
if [[ "\${1:-}" == "build" ]]; then
    mkdir -p target/release
    for b in ee ee-agent-openrouter ee-agent-opencode xi-lsp-plugin; do
        printf '#!/bin/sh\necho "%s"\n' "\$b" >"target/release/\$b"
        chmod +x "target/release/\$b"
    done
fi
EOF
    chmod +x "$shims/cargo"

    printf '#!/usr/bin/env bash\nexit 0\n' >"$shims/atlas"
    chmod +x "$shims/atlas"

    git -C "$work" add .
    git -C "$work" commit --no-verify -q -m "feat: initial commit"
    git -C "$work" tag -a v0.1.0 -m "release: v0.1.0"
    git -C "$work" push --no-verify -q origin HEAD v0.1.0
    printf 'hello\n' >"$work/crates/ee-cli/note.txt"
    git -C "$work" add crates/ee-cli/note.txt
    git -C "$work" commit --no-verify -q -m "fix: sample change"
}

assert_version_is() {
    local work="$1"
    local expected="$2"
    grep -Fq "version = \"$expected\"" "$work/crates/ee-cli/Cargo.toml"
    grep -Fq "version = \"$expected\"" "$work/Cargo.toml"
}

# 1. Rollback when pre-commit fails (before commit): bumped files reset cleanly.
(
    tmp="$(mktemp -d)"
    trap 'rm -rf "$tmp"' EXIT
    make_fixture_repo "$tmp"
    work="$tmp/work"
    orig_head="$(git -C "$work" rev-parse HEAD)"

    if (cd "$work" && PATH="$tmp/shims:$PATH" EE_DISABLE_SCCACHE=1 EE_RELEASE_BIN_DIR="$tmp/bin" FAIL_CLIPPY=1 bash scripts/release.sh --patch); then
        echo "expected release to fail on clippy" >&2
        exit 1
    fi

    [[ "$(git -C "$work" rev-parse HEAD)" == "$orig_head" ]]
    [[ -z "$(git -C "$work" status --porcelain)" ]]
    assert_version_is "$work" "0.1.0"
    ! git -C "$work" rev-parse --verify refs/tags/v0.1.1 >/dev/null 2>&1
)

# 2. Rollback when tests fail (after commit): commit and bumped files reset cleanly.
(
    tmp="$(mktemp -d)"
    trap 'rm -rf "$tmp"' EXIT
    make_fixture_repo "$tmp"
    work="$tmp/work"
    orig_head="$(git -C "$work" rev-parse HEAD)"

    if (cd "$work" && PATH="$tmp/shims:$PATH" EE_DISABLE_SCCACHE=1 EE_RELEASE_BIN_DIR="$tmp/bin" FAIL_TEST=1 bash scripts/release.sh --patch); then
        echo "expected release to fail on tests" >&2
        exit 1
    fi

    [[ "$(git -C "$work" rev-parse HEAD)" == "$orig_head" ]]
    [[ -z "$(git -C "$work" status --porcelain)" ]]
    assert_version_is "$work" "0.1.0"
    ! git -C "$work" rev-parse --verify refs/tags/v0.1.1 >/dev/null 2>&1
    [[ ! -e "$tmp/bin/ee" ]]
)

# 3. Rollback when runtime verification fails (after commit): commit & files reset.
(
    tmp="$(mktemp -d)"
    trap 'rm -rf "$tmp"' EXIT
    make_fixture_repo "$tmp"
    work="$tmp/work"
    orig_head="$(git -C "$work" rev-parse HEAD)"

    if (cd "$work" && PATH="$tmp/shims:$PATH" EE_DISABLE_SCCACHE=1 EE_RELEASE_BIN_DIR="$tmp/bin" FAIL_BUILD_RUNTIME=1 bash scripts/release.sh --patch); then
        echo "expected release to fail on build-runtime" >&2
        exit 1
    fi

    [[ "$(git -C "$work" rev-parse HEAD)" == "$orig_head" ]]
    [[ -z "$(git -C "$work" status --porcelain)" ]]
    assert_version_is "$work" "0.1.0"
    ! git -C "$work" rev-parse --verify refs/tags/v0.1.1 >/dev/null 2>&1
)

# 4. Rollback when git push fails (after commit & tag): tag, commit, and files reset.
(
    tmp="$(mktemp -d)"
    trap 'rm -rf "$tmp"' EXIT
    make_fixture_repo "$tmp"
    work="$tmp/work"
    orig_head="$(git -C "$work" rev-parse HEAD)"
    # Make origin reject pushes by pointing origin at a nonexistent path after tag check
    # via a failing pre-receive hook on the bare remote.
    cat >"$tmp/origin.git/hooks/pre-receive" <<'EOF'
#!/usr/bin/env bash
exit 1
EOF
    chmod +x "$tmp/origin.git/hooks/pre-receive"

    if (cd "$work" && PATH="$tmp/shims:$PATH" EE_DISABLE_SCCACHE=1 EE_RELEASE_BIN_DIR="$tmp/bin" bash scripts/release.sh --patch); then
        echo "expected release to fail on rejected push" >&2
        exit 1
    fi

    [[ "$(git -C "$work" rev-parse HEAD)" == "$orig_head" ]]
    [[ -z "$(git -C "$work" status --porcelain)" ]]
    assert_version_is "$work" "0.1.0"
    ! git -C "$work" rev-parse --verify refs/tags/v0.1.1 >/dev/null 2>&1
    [[ ! -e "$tmp/bin/ee" ]]
)

# 5. Normal release: tests run ONCE (pre-push skips), release build runs ONCE,
#    runtime reuses --ee-bin, and default install copies binaries to local/bin.
(
    tmp="$(mktemp -d)"
    trap 'rm -rf "$tmp"' EXIT
    make_fixture_repo "$tmp"
    work="$tmp/work"

    (cd "$work" && PATH="$tmp/shims:$PATH" EE_DISABLE_SCCACHE=1 EE_RELEASE_BIN_DIR="$tmp/bin" bash scripts/release.sh --patch)

    assert_version_is "$work" "0.1.1"
    git -C "$work" rev-parse --verify refs/tags/v0.1.1 >/dev/null 2>&1
    git --git-dir="$tmp/origin.git" rev-parse --verify refs/tags/v0.1.1 >/dev/null 2>&1

    test_runs="$(grep -c '^CARGO: test ' "$tmp/calls.log")"
    build_runs="$(grep -c '^CARGO: build --release ' "$tmp/calls.log")"
    check_runs="$(grep -c '^CARGO: check ' "$tmp/calls.log" || true)"
    [[ "$test_runs" -eq 1 ]]
    [[ "$build_runs" -eq 1 ]]
    [[ "$check_runs" -eq 0 ]]
    grep -Fq 'BUILD_RUNTIME: --ee-bin target/release/ee' "$tmp/calls.log"
    grep -Fq 'INSTALL_RUNTIME: --ee-bin target/release/ee' "$tmp/calls.log"
    grep -Fq 'INSTALL_PLUGINS: --force --binary-path target/release/xi-lsp-plugin' "$tmp/calls.log"
    [[ -x "$tmp/bin/ee" ]]
    [[ -x "$tmp/bin/ee-agent-openrouter" ]]
    [[ -x "$tmp/bin/ee-agent-opencode" ]]
)

# 5. --no-verify skips fmt, clippy, docs, tests, and build-runtime verification,
#    while still bumping, pushing, and installing latest binaries to local/bin.
(
    tmp="$(mktemp -d)"
    trap 'rm -rf "$tmp"' EXIT
    make_fixture_repo "$tmp"
    work="$tmp/work"

    (cd "$work" && PATH="$tmp/shims:$PATH" EE_DISABLE_SCCACHE=1 EE_RELEASE_BIN_DIR="$tmp/bin" FAIL_CLIPPY=1 FAIL_TEST=1 FAIL_BUILD_RUNTIME=1 bash scripts/release.sh --patch --no-verify)

    assert_version_is "$work" "0.1.1"
    git --git-dir="$tmp/origin.git" rev-parse --verify refs/tags/v0.1.1 >/dev/null 2>&1
    ! grep -q '^CARGO: fmt ' "$tmp/calls.log"
    ! grep -q '^CARGO: clippy ' "$tmp/calls.log"
    ! grep -q '^CARGO: doc ' "$tmp/calls.log"
    ! grep -q '^CARGO: test ' "$tmp/calls.log"
    ! grep -q '^BUILD_RUNTIME:' "$tmp/calls.log"
    [[ "$(grep -c '^CARGO: build --release ' "$tmp/calls.log")" -eq 1 ]]
    [[ -x "$tmp/bin/ee" ]]
    [[ -x "$tmp/bin/ee-agent-openrouter" ]]
    [[ -x "$tmp/bin/ee-agent-opencode" ]]
)

printf 'release script tests passed\n'

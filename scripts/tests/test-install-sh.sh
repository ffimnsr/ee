#!/usr/bin/env bash

set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
script_path="$repo_root/install.sh"
tmpdir="$(mktemp -d)"
trap 'rm -rf "$tmpdir"' EXIT

package_root="$tmpdir/ee-x86_64-unknown-linux-musl"
mkdir -p "$package_root/share/ee/queries/rust"
mkdir -p "$package_root/share/ee/plugins/xi-lsp-plugin/bin"
mkdir -p "$package_root/share/ee/grammars"

cat >"$package_root/ee" <<'EOF'
#!/bin/sh
exit 0
EOF
chmod +x "$package_root/ee"
cat >"$package_root/ee-agent-openrouter" <<'EOF'
#!/bin/sh
exit 0
EOF
chmod +x "$package_root/ee-agent-openrouter"

cat >"$package_root/README.md" <<'EOF'
# ee
EOF
cat >"$package_root/LICENSE" <<'EOF'
license
EOF
cat >"$package_root/LICENSE-APACHE" <<'EOF'
apache
EOF
cat >"$package_root/share/ee/queries/rust/indents.scm" <<'EOF'
((block) @indent)
EOF
cat >"$package_root/share/ee/plugins/xi-lsp-plugin/manifest.toml" <<'EOF'
manifest_version = 2
name = "xi-lsp-plugin"
version = "0.0.0"
api = "ee-plugin/2"
targets = ["editor"]
kind = "native"
entry = "bin/xi-lsp-plugin"
EOF
cat >"$package_root/share/ee/plugins/xi-lsp-plugin/bin/xi-lsp-plugin" <<'EOF'
#!/bin/sh
exit 0
EOF
chmod +x "$package_root/share/ee/plugins/xi-lsp-plugin/bin/xi-lsp-plugin"

tarball="$tmpdir/ee-x86_64-unknown-linux-musl.tar.gz"
(
  cd "$tmpdir"
  tar -czf "$tarball" "$(basename "$package_root")"
)

bin_dir="$tmpdir/bin"
bin_dir_without_agent="$tmpdir/bin-without-agent"
runtime_dir="$tmpdir/runtime"
plugin_dir="$tmpdir/plugins"
doc_dir="$tmpdir/doc"
license_dir="$tmpdir/licenses"

output="$({
  EE_INSTALL_LOCAL_PACKAGE="$tarball" \
    sh "$script_path" \
      --arch x86_64-unknown-linux-musl \
      --bin-dir "$bin_dir" \
      --runtime-dir "$runtime_dir" \
      --plugin-dir "$plugin_dir" \
      --doc-dir "$doc_dir" \
      --license-dir "$license_dir" \
      --sudo true
})"

[[ -f "$bin_dir/ee" ]]
[[ -f "$bin_dir/ee-agent-openrouter" ]]
[[ -f "$runtime_dir/queries/rust/indents.scm" ]]
[[ ! -e "$runtime_dir/plugins" ]]
[[ -f "$plugin_dir/xi-lsp-plugin/manifest.toml" ]]
[[ -f "$plugin_dir/xi-lsp-plugin/bin/xi-lsp-plugin" ]]
[[ -f "$doc_dir/ee/README.md" ]]
[[ -f "$license_dir/ee/LICENSE" ]]
[[ -f "$license_dir/ee/LICENSE-APACHE" ]]
[[ "$output" == *"Installed ee-agent-openrouter to $bin_dir"* ]]
[[ "$output" == *"Installed tree-sitter runtime to $runtime_dir"* ]]
[[ "$output" == *"Installed bundled plugins to $plugin_dir"* ]]

platform_home="$tmpdir/platform-home"
mkdir -p "$platform_home"
platform_output="$({
  unset XDG_DATA_HOME XDG_CONFIG_HOME
  HOME="$platform_home" \
    EE_INSTALL_LOCAL_PACKAGE="$tarball" \
    sh "$script_path" \
      --arch x86_64-unknown-linux-musl \
      --bin-dir "$bin_dir" \
      --sudo true
})"
if [ "$(uname -s)" = "Darwin" ]; then
  platform_data_home="$platform_home/Library/Application Support"
  platform_config_home="$platform_home/Library/Application Support"
else
  platform_data_home="$platform_home/.local/share"
  platform_config_home="$platform_home/.config"
fi
[[ -f "$platform_data_home/ee/queries/rust/indents.scm" ]]
[[ -f "$platform_config_home/ee/plugins/xi-lsp-plugin/manifest.toml" ]]
if [ "$(uname -s)" != "Darwin" ]; then
  [[ ! -e "$platform_data_home/ee/plugins" ]]
fi
[[ -f "$platform_data_home/doc/ee/README.md" ]]
[[ -f "$platform_data_home/licenses/ee/LICENSE" ]]
[[ "$platform_output" == *"Installed tree-sitter runtime to $platform_data_home/ee"* ]]
[[ "$platform_output" == *"Installed bundled plugins to $platform_config_home/ee/plugins"* ]]

EE_INSTALL_LOCAL_PACKAGE="$tarball" \
  sh "$script_path" \
    --arch x86_64-unknown-linux-musl \
    --bin-dir "$bin_dir_without_agent" \
    --runtime-dir "$runtime_dir" \
    --plugin-dir "$plugin_dir" \
    --doc-dir "$doc_dir" \
    --license-dir "$license_dir" \
    --without-openrouter-agent \
    --sudo true >/dev/null
[[ ! -e "$bin_dir_without_agent/ee-agent-openrouter" ]]

# A reinstall replaces bundle-owned plugin directories, so stale files from an
# older plugin layout cannot survive, while user-added plugins stay untouched.
printf 'legacy\n' >"$plugin_dir/xi-lsp-plugin/stale-v1-artifact"
mkdir -p "$plugin_dir/user-plugin"
printf 'keep\n' >"$plugin_dir/user-plugin/keep.txt"
# Older installers also copied bundled plugins into the runtime tree; a
# reinstall must clear that stale copy without touching user plugins there.
mkdir -p "$runtime_dir/plugins/xi-lsp-plugin"
printf 'legacy\n' >"$runtime_dir/plugins/xi-lsp-plugin/stale-runtime-artifact"
mkdir -p "$runtime_dir/plugins/user-extra"
printf 'keep\n' >"$runtime_dir/plugins/user-extra/keep.txt"

EE_INSTALL_LOCAL_PACKAGE="$tarball" \
  sh "$script_path" \
    --arch x86_64-unknown-linux-musl \
    --bin-dir "$bin_dir_without_agent" \
    --runtime-dir "$runtime_dir" \
    --plugin-dir "$plugin_dir" \
    --doc-dir "$doc_dir" \
    --license-dir "$license_dir" \
    --without-openrouter-agent \
    --sudo true >/dev/null
[[ ! -e "$plugin_dir/xi-lsp-plugin/stale-v1-artifact" ]]
[[ -f "$plugin_dir/xi-lsp-plugin/manifest.toml" ]]
[[ -f "$plugin_dir/xi-lsp-plugin/bin/xi-lsp-plugin" ]]
[[ -f "$plugin_dir/user-plugin/keep.txt" ]]
[[ ! -e "$runtime_dir/plugins/xi-lsp-plugin" ]]
[[ -f "$runtime_dir/plugins/user-extra/keep.txt" ]]

# ── plugin manifest validation ──────────────────────────────────────────────
invalid_root="$tmpdir/ee-invalid-plugin"
mkdir -p "$invalid_root/share/ee/plugins/old-plugin/bin"
cp "$package_root/ee" "$invalid_root/ee"
cp "$package_root/ee-agent-openrouter" "$invalid_root/ee-agent-openrouter"
legacy_manifest_version=1
cat >"$invalid_root/share/ee/plugins/old-plugin/manifest.toml" <<EOF
manifest_version = ${legacy_manifest_version}
name = "old-plugin"
version = "0.0.0"
exec_path = "./bin/old-plugin"
EOF
cat >"$invalid_root/share/ee/plugins/old-plugin/bin/old-plugin" <<'EOF'
#!/bin/sh
exit 0
EOF
chmod +x "$invalid_root/share/ee/plugins/old-plugin/bin/old-plugin"
invalid_tarball="$tmpdir/ee-invalid-plugin.tar.gz"
(
  cd "$tmpdir"
  tar -czf "$invalid_tarball" "$(basename "$invalid_root")"
)
if EE_INSTALL_LOCAL_PACKAGE="$invalid_tarball" \
  sh "$script_path" \
    --arch x86_64-unknown-linux-musl \
    --bin-dir "$tmpdir/invalid-bin" \
    --runtime-dir "$tmpdir/invalid-runtime" \
    --plugin-dir "$tmpdir/invalid-plugins" \
    --doc-dir "$tmpdir/invalid-doc" \
    --license-dir "$tmpdir/invalid-licenses" \
    --sudo true >"$tmpdir/invalid-output" 2>&1; then
  echo 'install.sh accepted a v1 plugin manifest' >&2
  exit 1
fi
grep -qF 'expected manifest_version = 2' "$tmpdir/invalid-output"

# ── completions wiring ──────────────────────────────────────────────────────
grep -qF '"${_ee}" completions fish' "$script_path"
! grep -qF '"${_ee}" do completions' "$script_path"
grep -qF "Run 'ee completions <shell>' manually." "$script_path"
! grep -qF "Run 'ee do completions <shell>' manually." "$script_path"

# Exercise the shipped rc-file helper in isolation: the legacy eval line must
# be replaced, and repeated runs must not duplicate the eval line.
installer_fn="$(sed -n '/^install_rc_completions() {/,/^}$/p' "$script_path")"
[[ -n "$installer_fn" ]] || { echo 'failed to extract install_rc_completions'; exit 1; }
need_cmd() { :; }
eval "$installer_fn"

rc_legacy="$tmpdir/bashrc-legacy"
cat >"$rc_legacy" <<'EOF'
export PATH="$HOME/.local/bin:$PATH"
eval "$(ee do completions bash)"
EOF

repair_output="$(install_rc_completions "$rc_legacy" bash)"
[[ "$repair_output" == *"Replaced legacy completions line in $rc_legacy"* ]]
[[ "$repair_output" == *"Added completions eval to $rc_legacy"* ]]
! grep -qF 'ee do completions' "$rc_legacy"
grep -qxF 'eval "$(ee completions bash)"' "$rc_legacy"
grep -qxF 'export PATH="$HOME/.local/bin:$PATH"' "$rc_legacy"

rc_fresh="$tmpdir/zshrc-fresh"
printf 'alias ll="ls -la"\n' >"$rc_fresh"
install_rc_completions "$rc_fresh" zsh >/dev/null
grep -qxF 'eval "$(ee completions zsh)"' "$rc_fresh"

install_rc_completions "$rc_fresh" zsh >/dev/null
install_rc_completions "$rc_legacy" bash >/dev/null
[[ "$(grep -cF 'eval "$(ee completions ' "$rc_fresh" || true)" -eq 1 ]]
[[ "$(grep -cF 'eval "$(ee completions ' "$rc_legacy" || true)" -eq 1 ]]

printf 'install.sh script passed\n'

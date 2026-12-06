#!/usr/bin/env bash
# Verifies that local sccache wiring stays opt-in and falls back cleanly.
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
wrapper="$repo_root/scripts/sccache-rustc.sh"
bash_path="$(command -v bash)"

tmp_dir="$(mktemp -d)"
trap 'rm -rf "$tmp_dir"' EXIT

mkdir -p "$tmp_dir/bin" "$tmp_dir/no-sccache"
ln -s "$bash_path" "$tmp_dir/no-sccache/bash"

printf '#!/usr/bin/env bash\nprintf "sccache:%%s\\n" "$*" > "$EE_TEST_LOG"\nexit 0\n' \
    >"$tmp_dir/bin/sccache"
printf '#!/usr/bin/env bash\nprintf "rustc:%%s\\n" "$*" > "$EE_TEST_LOG"\nexit 0\n' \
    >"$tmp_dir/bin/rustc"
chmod +x "$tmp_dir/bin/sccache" "$tmp_dir/bin/rustc"

log_file="$tmp_dir/calls.log"

# sccache wins when installed.
EE_TEST_LOG="$log_file" PATH="$tmp_dir/bin:$PATH" "$wrapper" rustc --version
[[ "$(cat "$log_file")" == "sccache:rustc --version" ]]

# Without sccache the wrapper execs the compiler directly.
rm -f "$log_file"
EE_TEST_LOG="$log_file" PATH="$tmp_dir/no-sccache" "$wrapper" "$tmp_dir/bin/rustc" --version
[[ "$(cat "$log_file")" == "rustc:--version" ]]

# The kill switch bypasses an installed sccache.
rm -f "$log_file"
EE_TEST_LOG="$log_file" EE_DISABLE_SCCACHE=1 PATH="$tmp_dir/bin:$PATH" \
    "$wrapper" rustc --version
[[ "$(cat "$log_file")" == "rustc:--version" ]]

# mk wiring points every compiling task at the wrapper by absolute path.
# trybuild runs cargo from target/tests/trybuild/<crate>/, so a relative
# RUSTC_WRAPPER exported from tasks.yaml cannot be resolved from that cwd.
if grep -q '^  RUSTC_WRAPPER:' "$repo_root/tasks.yaml"; then
    printf 'tasks.yaml must not export RUSTC_WRAPPER; prefix compiling commands instead\n' >&2
    exit 1
fi
grep -q 'RUSTC_WRAPPER="\$PWD/scripts/sccache-rustc.sh" cargo ' "$repo_root/tasks.yaml"
[[ -x "$wrapper" ]]

# The wrapper path mk uses must work after a nested build changes cwd.
rm -f "$log_file"
(cd "$tmp_dir" && EE_TEST_LOG="$log_file" PATH="$tmp_dir/bin:$PATH" \
    "$repo_root/scripts/sccache-rustc.sh" rustc --version)
[[ "$(cat "$log_file")" == "sccache:rustc --version" ]]

if command -v mk >/dev/null 2>&1; then
    (cd "$repo_root" && mk validate >/dev/null)
fi

printf 'sccache wiring test passed\n'

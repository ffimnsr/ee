#!/usr/bin/env bash

set -euo pipefail

usage() {
  cat <<'EOF'
Usage: scripts/install-plugins.sh [options]

Install bundled plugins into the user config plugin directory so cargo-installed
or locally-built `ee` can discover them without bundled release layout. The
default directory is `$XDG_CONFIG_HOME/ee/plugins`, else
`~/Library/Application Support/ee/plugins` on macOS or `~/.config/ee/plugins`
elsewhere.

Options:
  --plugin-dir DIR     Directory that will receive installed plugins.
  --manifest-path FILE Plugin manifest source path.
  --binary-path FILE   Prebuilt plugin binary source path. Skips cargo build.
  --debug              Build plugin with debug profile instead of release.
  --force              Remove the plugin's previous install directory first,
                       so stale files from an older plugin layout cannot
                       survive a reinstall. Sibling plugins are untouched.
  -h, --help           Show this help.

Examples:
  scripts/install-plugins.sh
  scripts/install-plugins.sh --debug
  scripts/install-plugins.sh --force
  scripts/install-plugins.sh --plugin-dir /custom/ee/plugins
EOF
}

install_file_atomically() {
  local source_path="$1"
  local destination_path="$2"
  local mode="$3"
  local staged_path

  staged_path="$(mktemp "${destination_path}.tmp.XXXXXX")"
  if ! cp -- "$source_path" "$staged_path"; then
    rm -f -- "$staged_path"
    return 1
  fi
  if ! chmod "$mode" "$staged_path"; then
    rm -f -- "$staged_path"
    return 1
  fi
  if ! mv -f -- "$staged_path" "$destination_path"; then
    rm -f -- "$staged_path"
    return 1
  fi
}

manifest_value() {
  local manifest_path="$1" key="$2"
  sed -n "s/^[[:space:]]*${key}[[:space:]]*=[[:space:]]*//p" "$manifest_path" | head -n 1 | tr -d '"'
}

validate_manifest_v2() {
  local manifest_path="$1" version
  version="$(manifest_value "$manifest_path" manifest_version | tr -d '[:space:]')"
  if [[ "$version" != "2" ]]; then
    printf 'error: unsupported plugin manifest at %s: expected manifest_version = 2\n' \
      "$manifest_path" >&2
    exit 1
  fi
}

# `--force` deletes `$plugin_dir/$plugin_name`, so the name has to be a plain
# single path segment and the entry a relative path that cannot escape it.
validate_plugin_paths() {
  local name="$1" entry="$2"

  if [[ -z "$name" || "$name" == "." || "$name" == ".." || "$name" == */* ]]; then
    printf 'error: invalid plugin name %q: must be a single path segment\n' "$name" >&2
    exit 1
  fi
  if [[ -z "$entry" || "$entry" == /* || "$entry" == ../* || "$entry" == */../* || "$entry" == */.. ]]; then
    printf 'error: invalid plugin entry %q: must stay inside the plugin directory\n' "$entry" >&2
    exit 1
  fi
}

resolve_config_home() {
  if [[ -n "${XDG_CONFIG_HOME:-}" ]]; then
    printf '%s\n' "$XDG_CONFIG_HOME"
  elif [[ "$(uname -s)" == "Darwin" ]]; then
    printf '%s\n' "$HOME/Library/Application Support"
  else
    printf '%s\n' "$HOME/.config"
  fi
}

main() {
  local repo_root
  repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
  local config_home
  config_home="$(resolve_config_home)"
  local plugin_dir="$config_home/ee/plugins"
  local manifest_path="$repo_root/crates/xi-lsp-lib/manifest.toml"
  local binary_path=""
  local profile="release"
  local force=0

  while (($# > 0)); do
    case "$1" in
      --plugin-dir)
        plugin_dir="$2"
        shift 2
        ;;
      --manifest-path)
        manifest_path="$2"
        shift 2
        ;;
      --binary-path)
        binary_path="$2"
        shift 2
        ;;
      --debug)
        profile="debug"
        shift
        ;;
      --force)
        force=1
        shift
        ;;
      -h|--help)
        usage
        exit 0
        ;;
      *)
        printf 'error: unknown option: %s\n' "$1" >&2
        exit 1
        ;;
    esac
  done

  if [[ ! -f "$manifest_path" ]]; then
    printf 'error: plugin manifest not found: %s\n' "$manifest_path" >&2
    exit 1
  fi

  validate_manifest_v2 "$manifest_path"

  local plugin_name plugin_kind plugin_entry
  plugin_name="$(manifest_value "$manifest_path" name)"
  plugin_kind="$(manifest_value "$manifest_path" kind)"
  plugin_entry="$(manifest_value "$manifest_path" entry)"
  if [[ -z "$plugin_name" || -z "$plugin_kind" || -z "$plugin_entry" ]]; then
    printf 'error: manifest is missing name, kind, or entry: %s\n' "$manifest_path" >&2
    exit 1
  fi
  validate_plugin_paths "$plugin_name" "$plugin_entry"

  if [[ -z "$binary_path" ]]; then
    local cargo_cmd=(cargo build -p ee-xi-lsp-lib --bin xi-lsp-plugin)
    if [[ "$profile" == "release" ]]; then
      cargo_cmd+=(--release)
    fi
    (
      cd "$repo_root"
      "${cargo_cmd[@]}"
    )
    binary_path="${CARGO_TARGET_DIR:-$repo_root/target}/$profile/xi-lsp-plugin${EXE_SUFFIX:-}"
  fi

  if [[ ! -f "$binary_path" ]]; then
    printf 'error: plugin binary not found: %s\n' "$binary_path" >&2
    exit 1
  fi

  local install_dir="$plugin_dir/$plugin_name"
  local entry_path="$install_dir/$plugin_entry"
  if ((force)) && [[ -e "$install_dir" ]]; then
    rm -rf -- "$install_dir"
    printf 'removed previous installation at %s\n' "$install_dir"
  fi
  mkdir -p "$(dirname "$entry_path")"
  install_file_atomically "$manifest_path" "$install_dir/manifest.toml" 0644
  if [[ "$plugin_kind" == "wasm" ]]; then
    if [[ "$plugin_entry" != *.wasm ]]; then
      printf 'error: wasm entry must end in .wasm: %s\n' "$plugin_entry" >&2
      exit 1
    fi
    install_file_atomically "$binary_path" "$entry_path" 0644
  else
    install_file_atomically "$binary_path" "$entry_path" 0755
  fi

  printf 'bundled plugins installed at %s\n' "$plugin_dir"
  printf 'installed plugin: %s\n' "$plugin_name"
}

main "$@"
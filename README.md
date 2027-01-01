# ee-editor

[![CI](https://github.com/ffimnsr/ee/actions/workflows/ci.yml/badge.svg)](https://github.com/ffimnsr/ee/actions/workflows/ci.yml) [![License](https://img.shields.io/badge/license-Apache%202.0-blue.svg)](LICENSE)

`ee` is a fast terminal-first editor written in Rust for editing large files, language-aware text, and plugin-driven workflows. It combines a reusable backend core with a polished `ee-cli` terminal UI, tree-sitter parsing, and RPC/plugin extensibility.

![ee screenshot](docs/assets/screenshot.png)

## Quick start

Install release build with bundled runtime:

```sh
curl -fsSL https://raw.githubusercontent.com/ffimnsr/ee/main/install.sh | sh
```

Install development build from source:

```sh
cargo install --path crates/ee-cli
```

Open a file:

```sh
ee path/to/file
```

## What makes ee special?

- **Fast and responsive**: backend edits, parsing, and rendering are designed to avoid stalls, even for very large buffers.
- **Large-file friendly**: persistent rope storage, streaming workflows, and efficient buffer operations make gigabyte-scale files practical.
- **Terminal-first UI**: `ee` uses `ratatui` and `crossterm` to deliver a polished terminal editing experience.
- **Reusable Rust core**: `xi-core-lib` is frontend-agnostic and can be reused by multiple UIs.
- **Tree-sitter powered**: syntax parsing, highlighting, and language-aware features are based on tree-sitter grammars.
- **LSP and plugin integration**: `xi-lsp-lib` and RPC-based plugin support enable diagnostics, completions, and external tooling.
- **Extensible backend architecture**: the editor core communicates over JSON/RPC, making integrations language-agnostic and easier to evolve.

## Repository layout

- `crates/ee-cli`: terminal frontend and user interface for `ee`
- `crates/xi-core-lib`: shared editor core, language support, async runtime glue, and text model APIs
- `crates/xi-core`: original xi backend adapter crate
- `crates/xi-lsp-lib`: LSP integration and language service support
- `crates/xi-plugin-lib`: plugin RPC helpers
- `crates/xi-plugin-derive`: derive macros for plugin-related types
- `crates/xi-rope`: rope text storage implementation
- `crates/xi-rpc`: RPC layer for backend/frontend communication
- `crates/xi-unicode`: unicode support utilities
- `fuzz`: fuzzing targets and artifacts

## Install

### From source

The easiest way to install locally from this repository is:

```sh
cargo install --path crates/ee-cli --locked
```

`cargo install` is development-oriented. It installs the `ee` binary, but it does not stage a bundled runtime next to the executable. For tree-sitter grammars and queries, build runtime assets separately and point `EE_RUNTIME_DIR` at them.

Once installed, run the editor with:

```sh
ee <path/to/file>
```

### Official installer

This repository includes a Unix installer at `install.sh` that downloads and installs a release binary from GitHub.

Installer also installs bundled tree-sitter runtime assets into XDG data dir and bundled plugins into XDG config plugin dir by default.

#### Install with scpr

```sh
scpr install ee
```

#### Install with curl

```sh
curl -fsSL https://raw.githubusercontent.com/ffimnsr/ee/main/install.sh | sh
```

#### Install with wget

```sh
wget -qO- https://raw.githubusercontent.com/ffimnsr/ee/main/install.sh | sh
```

If you prefer to inspect the script first, download it explicitly and run it locally:

```sh
curl -fsSL -o install.sh https://raw.githubusercontent.com/ffimnsr/ee/main/install.sh
sh install.sh
```

Default install targets on Linux:

- binary: `~/.local/bin/ee`
- tree-sitter runtime: `~/.local/share/ee`
- bundled plugins: `~/.config/ee/plugins`

On macOS the runtime and plugin targets use the platform application-support
directory: `~/Library/Application Support/ee` and
`~/Library/Application Support/ee/plugins`. A non-empty `XDG_DATA_HOME` or
`XDG_CONFIG_HOME` overrides those bases on every platform.

Override paths with `--bin-dir`, `--runtime-dir`, and `--plugin-dir`.

Installer and `mk install` include OpenRouter ACP agent by default. It does nothing until configured with an OpenRouter API key. Skip it from release installation with:

```sh
sh install.sh --without-openrouter-agent
```

The installer supports `bash`, `zsh`, and `fish` completions and installs the binary into `~/.local/bin` by default.

The runtime directory uses the same platform data root as `ee` itself, so installed grammars are visible immediately after installation.

`mk install` is the developer bootstrap: it rebuilds only the default runtime
grammars (`rust`, `toml`, `yaml` from `scripts/runtime-default-languages.txt`)
and prunes stale full-runtime grammars. Grammars installed with
`ee runtime install <language>` are recorded and preserved; reinstall them
with `ee runtime install --all` after an `mk install` if the marker is removed.

If `~/.local/bin` is not on your `PATH`, add it to your shell profile:

```sh
export PATH="$HOME/.local/bin:$PATH"
```

### Requirements

- Rust `1.95` or newer
- Unix-like shell for `install.sh`
- `cargo` toolchain for local development and builds
- `libgit2` 1.9.x and SQLite 3.34.1+ development files with `pkg-config` for
  local builds. Local builds link the system libraries; CI and release builds
  pass the `vendored` feature (`cargo build -p ee-cli --features agents,vendored`)
  to bundle them for portable artifacts.
- `mold` linker on Linux x86_64. The checked-in `.cargo/config.toml` passes
  `-fuse-ld=mold`; install it with your package manager (`pacman -S mold`,
  `apt-get install mold`). CI installs it with `rui314/setup-mold`.

## Build and run

### Build the workspace

```sh
cargo build --workspace
```

### Build the release binary

```sh
cargo build --workspace --release
```

### Run `ee` directly from source

```sh
cargo run -p ee-cli -- <path/to/file>
```

## Usage

Open a file for editing:

```sh
ee samples/sample.txt
```

Create or open a new file:

```sh
ee new-file.rs
```

Run the bundled terminal frontend from source:

```sh
cargo run -p ee-cli -- <path/to/file>
```

### Canonical command surface

The root command surface has 12 commands grouped into three areas:

**Agent & AI**

- `ee agent [PROMPT...]` — open the agents TUI, or run a one-shot prompt when
  prompt text or piped stdin is present (`ee -a` opens the TUI directly)
- `ee ask [--agent ID] "..."` — explicit one-shot prompt; pipe stdin to add context
- `ee trust [status] [--json]` — workspace, terminal, and MCP trust overview
  (`ee trust workspace|terminal ...` manages those grants)
- `ee secrets set|get|list|rm|reset|status` — manage the host-bound encrypted
  secrets store

**Editor & Workspace**

- `ee config init|show|get|set|validate|schema` — manage config layers, validate
  config files, and generate or check the config schema
- `ee config git-tools [--print | --install [--global | --local]]` — print or
  install the `git difftool` / `git mergetool` configuration for `ee`
- `ee diff [OPTIONS] [PATH|REV]...` — open the native diff viewer for the
  working tree, index, revisions, file pairs, or `git difftool` invocations
- `ee merge [OPTIONS] [PATH]...` — resolve three-way conflicts in a live result
  buffer, standalone or as a `git mergetool`
- `ee runtime [--file FILE] [--language LANGUAGE] [--injection-language TEXT]` —
  show runtime resolution and manage grammar assets (`runtime languages`,
  `runtime fetch`, `runtime build`, `runtime install`)
- `ee plugins list|validate|schema` — inspect and validate installed plugins
- `ee file line-check|head|tail` — fast file inspection utilities

**Diagnostics & Shell**

- `ee doctor [--json]` — diagnostics; JSON exits non-zero on problems
- `ee completions <SHELL> [--install]` — generate or install shell completions

```sh
# Agent and MCP management
ee agent setup [--local] [--advanced]
ee agent list|ls [--json]
ee agent add ID --command BIN [--arg ...] [--env K=V] [--default] [--local]
ee agent rm ID [--local]
ee agent test ID [--json]
ee agent mcp add ID --command/--url ... [--local]
ee agent mcp list|ls [--user|--local] [--json]
ee agent mcp rm ID [--local]
ee agent mcp setup [--local]
ee agent mcp trust ID [--transport ...] [--all-tools|--read ...]
ee agent mcp revoke ID [--transport ...]
ee agent mcp inspect ID [--json]
ee agent serve [--mcp]        # remote control plane, or MCP control plane

# Config and runtime
ee config get lsp.servers.rust.command          # effective merged config
ee config get --user lsp.servers.rust.command   # user layer only
ee config set indent_size 4                     # user layer (default)
ee config validate --config ~/.config/ee/config.toml
ee config schema check
ee config git-tools --print                      # Git difftool/mergetool snippet
ee config git-tools --install --global          # install into ~/.gitconfig
ee runtime languages --file path/to/file.rs
ee runtime install python

ee diff                                         # working-tree changes
ee diff --staged                                # index vs HEAD
ee diff HEAD~1..HEAD                            # commit range
ee diff --no-index left.txt right.txt           # two files or directories
ee merge                                        # auto-resolve repo conflicts
ee merge path/to/conflicted.txt

ee doctor [--json]
ee completions bash
```

Agent and MCP writes target the user config layer by default; `--local` selects the workspace `.ee.toml` instead. `config get` reads the effective merged config unless `--user`/`--global` or `--local` picks one layer, and `config set` defaults to the user layer. Use `--` before file names that collide with a command, for example `ee -- doctor`.

## Git diff viewer and merge tool

`ee` ships a native TUI Git diff viewer, interactive hunk/line staging,
three-way merge tool, and first-class `git difftool` / `git mergetool` support.
Reference panes (`HEAD`, `INDEX`, `OURS`, `BASE`, `THEIRS`) are read-only
`xi-core-lib` views; editable target panes (worktree diff side and merge
`RESULT`) are live buffers with Vim/ee motions, Insert/Visual modes, atomic
undo/redo, tree-sitter syntax highlighting, and LSP diagnostics. Diff and merge
alignment runs in the frontend-agnostic `crates/ee-diff` engine on a bounded
worker thread.

### Standalone CLI

```sh
ee diff                              # working tree (changed-files sidebar)
ee diff .                            # scope working-tree changes to this directory
ee diff --staged .                   # or --cached: HEAD vs index under this directory
ee diff --staged                     # or --cached: HEAD vs index
ee diff HEAD~1..HEAD                 # revA..revB
ee diff HEAD~1..HEAD src/            # range restricted to one directory
ee diff main...feature               # merge-base vs feature
ee diff --no-index left.txt right.txt
ee diff --no-index left-dir right-dir
ee diff --unified file.rs             # force unified layout
ee diff --side-by-side file.rs        # force side-by-side layout

ee merge                             # first conflicted file in this repo
ee merge path/to/conflicted.txt      # one file
ee merge --base BASE --local LOCAL --remote REMOTE --output MERGED
ee merge LOCAL REMOTE MERGED         # 3-arg mergetool form (no base)
ee merge LOCAL BASE REMOTE MERGED    # 4-arg mergetool form
```

`ee diff --tool [--path MERGED] LOCAL REMOTE` is the `git difftool` entry
point: it handles `/dev/null` for added/deleted files, read-only temp blobs vs
an editable live worktree target, and directory pairs from
`git difftool --dir-diff`. Directory and deleted-file path arguments are
recognized as paths before revision parsing, so `ee diff .` works without
escapes or `--no-index`. The **Changed** sidebar lists every file in a commit,
branch range, merge-base, or directory comparison; click a file or press
`]f` / `[f` to select and load it. Exits `0` on normal quit, `1` on `:cq`, and
`2` on usage errors or when stdin/stdout is not a TTY (errors print one
`error: ee diff (...)` line). `ee merge` exits `0` only after
a resolved save, `1` on `:cq` or quit without a resolved save, and `2` on
usage/non-TTY errors. `wq`/`w` refuse unresolved conflicts or stray conflict
markers unless forced with `wq!`/`w!`.

In-editor commands: `:diffview` (active file vs HEAD), `:Gdiff [--staged]
[--raw] [REV]`, `:Gstatus` (changed-files sidebar), and `:Gmerge [PATH]`.
Agents `/changes` opens the read-only diff overlay; pressing `D` from the
dialog or overlay opens the selected file in the full side-by-side Diff View
(protected paths stay withheld and secret values are redacted).

### `git difftool` and `git mergetool` setup

Install the Git configuration with one command:

```sh
ee config git-tools --install            # global (~/.gitconfig)
ee config git-tools --install --local    # current repository config
ee config git-tools --print              # inspect the snippet first
```

Equivalent `.gitconfig` snippet:

```ini
[diff]
	tool = ee
[difftool]
	trustExitCode = true
[difftool "ee"]
	cmd = ee diff --tool --path "$MERGED" "$LOCAL" "$REMOTE"
[merge]
	tool = ee
[mergetool "ee"]
	cmd = ee merge --base "$BASE" --local "$LOCAL" --remote "$REMOTE" --output "$MERGED"
	trustExitCode = true
```

`ee` must be on `PATH` for these commands. `git difftool` trusts tool exit
status through the global `difftool.trustExitCode = true` key, while
`git mergetool` uses `mergetool.ee.trustExitCode = true` so an unresolved
`:cq` or quit-without-save aborts with exit `1`. `git difftool --dir-diff`
(`-d`) compares the two directory trees and saves right-side edits through
symlinks back into the worktree. `ee doctor` reports whether the Git tools are
configured.

### Keybindings

Diff view (`TabKind::Diff` / `Mode::Diff`):

| Key | Action |
|---|---|
| `j`/`k`, `↓`/`↑` | move cursor row |
| `h`/`l`, `←`/`→` | horizontal scroll (synced when `diff.sync_horizontal_scroll = true`) |
| `]c` / `[c` | next/previous hunk |
| `]f` / `[f` | next/previous changed file in sidebar |
| `za` / `zR` / `zM` | toggle fold / expand all folds / collapse all folds |
| `v` | toggle side-by-side ↔ unified |
| `V` | toggle Visual selection for line staging |
| `w` | cycle whitespace comparison mode |
| `H` | toggle intra-line word/char highlights |
| `f` | toggle changed-files sidebar |
| `s` / `u` | stage / unstage hunk or selected lines |
| `S` / `U` | stage / unstage whole file |
| `X` | revert change hunk(s) in the live worktree buffer (undoable with `u`) |
| `T` | diff target picker |
| `/` | search within the diff |
| `i` | edit the live right/worktree pane in Insert mode |
| `:` / `Esc` / `Ctrl-c` | command mode / cancel pending key / cancel |

Merge view (`TabKind::Merge` / `Mode::Merge`):

| Key | Action |
|---|---|
| `j`/`k`, `↓`/`↑` | move cursor |
| `1` / `2` / `3` / `4` / `0` | resolve conflict: Ours / Theirs / Both (ours first) / Both (theirs first) / Base |
| `co` / `ct` / `cb` / `cB` / `ca` | same resolution picks as `1`/`2`/`3`/`4`/`0` |
| `r` | restore local conflict hunk |
| `]x` / `[x` | next / previous conflict |
| `i` | edit `RESULT` in Insert mode |
| `u` / `Ctrl-r` | undo / redo |
| `V` | cycle layout: `3+1` → `2+1` → inline |
| `b` | toggle BASE pane (in `3+1`/`2+1`) |
| `F` | toggle conflict file drawer |
| `h`/`l`, `←`/`→` | horizontal scroll |
| `:w` / `:wq` | save (blocked if unresolved conflicts or stray markers unless `!`) |
| `:cq` | abort with exit code `1` |

Mouse is supported in both views: sidebar file click, synced scroll wheel,
fold-band click to expand, border drag resize, merge header conflict chips,
and drawer file rows.

### Diff and merge configuration

```toml
[diff]
layout = "auto"              # auto | side_by_side | unified
algorithm = "histogram"      # histogram | patience | myers
context_lines = 3
inline_diff = true
whitespace = "exact"         # exact | ignore_changes | ignore_all
sync_horizontal_scroll = true
sidebar_open = true
max_file_bytes = 5242880     # 5 MiB

[merge]
layout = "3+1"               # 3+1 | 2+1 | inline
show_base = true
auto_advance_conflict = false
guard_conflict_markers = true
```

`auto` diff layout uses side-by-side at 110 columns or wider and unified below
that; the merge file drawer hides below 78 columns. Files larger than
`diff.max_file_bytes` or 50,000 lines render a summary card instead of a diff.
Binary and non-UTF-8 files render a lossy read-only preview with staging
disabled; intra-line word diffs are skipped on lines longer than 2048 bytes.
See [wiki/config.md](wiki/config.md) for the full schema.

## Runtime assets

Runtime grammar lookup uses this precedence:

- `EE_RUNTIME_DIR` for explicit bundled-runtime override
- bundled release layout relative to the executable: `<prefix>/share/ee/` on Linux/macOS, `<install_dir>/runtime/` on Windows
- user overlay at `$XDG_DATA_HOME/ee/` when set, else `dirs::data_dir()/ee/` (`~/.local/share/ee` on Linux, `~/Library/Application Support/ee` on macOS)
- optional workspace overlay at `<workspace>/.ee/` when caller explicitly enables trusted workspace runtime roots

Bundled runtime is treated as read-only. Bundled and user/workspace overlays all use the same on-disk contract:

- `grammars/` for compiled parser libraries
- `queries/<language>/` for `.scm` query files
- bundled `indents.scm` assets currently ship for `rust`, `json`, and `python`

Query overlays merge deterministically in bundled, then user, then workspace order for each language and query kind.

### Development runtime flow

Development builds use fetched runtime assets, not vendored parser sources in this repository. Build the runtime package with:

```sh
scripts/build-runtime.sh --output-root target/runtime-package
```

The lower-level commands stay available when you want to inspect each step explicitly:

```sh
ee runtime fetch --all
ee runtime build --all
```

For test-focused local setup, install runtime into the user runtime directory
(`$XDG_DATA_HOME/ee`, else `~/.local/share/ee` on Linux or
`~/Library/Application Support/ee` on macOS) with:

```sh
scripts/install-tree-sitter-runtime.sh
```

That installs the default runtime languages (`rust`, `toml`, `yaml`). Pass
`--all` or `--language <id>` to install more grammars locally; the release
language pack is the no-toolchain path. `--clean-grammars` prunes stale grammar
libraries while preserving those recorded by `ee runtime install`.

Install bundled plugins into the user config plugin directory
(`$XDG_CONFIG_HOME/ee/plugins`, else `~/.config/ee/plugins` on Linux or
`~/Library/Application Support/ee/plugins` on macOS) with:

```sh
scripts/install-plugins.sh
```

To build runtime and run tests in one step:

```sh
scripts/install-tree-sitter-runtime.sh -- cargo test -p ee-cli
```

Then point the editor at that runtime:

```sh
EE_RUNTIME_DIR="$PWD/target/runtime-package" cargo run -p ee-cli -- path/to/file.rs
```

`scripts/build-runtime.sh` drives `ee runtime fetch` and `ee runtime build` against the merged ee language configuration, fetches grammar crate sources into a staging directory, then writes a runtime tree containing `grammars/` and `queries/`.

That packaged query tree includes upstream standard queries plus ee-owned bundled runtime queries such as `runtime/queries/rust/indents.scm`, `runtime/queries/json/indents.scm`, and `runtime/queries/python/indents.scm`. `scripts/install-tree-sitter-runtime.sh` installs same built query assets because it delegates to `scripts/build-runtime.sh`.

New runtime languages should be described in runtime language metadata with a grammar crate name and exact crate version. Runtime fetch now resolves those crates through a temporary cargo manifest, so adding a language no longer requires editing workspace `Cargo.toml` just to stage grammar sources.

### Release runtime packaging

Release artifacts should build runtime assets first:

```sh
# Default package: rust, toml, yaml from scripts/runtime-default-languages.txt
scripts/build-runtime.sh --output-root target/runtime-package

# Full grammar set for the downloadable language pack
scripts/build-runtime.sh --all --output-root target/runtime-all
python3 scripts/language-pack.py build \
  --runtime-root target/runtime-all \
  --output ee-language-pack.tar.gz \
  --version 0.11.14 \
  --target x86_64-unknown-linux-musl
```

Archive the default runtime tree next to the release binary as:

- `share/ee/` on Linux and macOS
- `runtime/` on Windows

The official installer copies that bundled runtime tree into the resolved bundled runtime root instead of downloading grammars on first launch.

The default runtime intentionally ships only `rust`, `toml`, and `yaml`. The
complete grammar set is published per target as
`ee-language-pack-<version>-<target>.tar.gz`; install another language without
a C compiler, Rust toolchain, cargo registry, or git checkout:

```sh
ee runtime install python
ee runtime install --all
```

The CLI verifies the published SHA-256 before unpacking. Cosign signature bundles
are attached to each pack for manual verification with `cosign verify-blob`.
For offline or mirrored packs use `--pack <file> --sha256 <hex>`; mirrors can set
`EE_LANGUAGE_PACK_BASE_URL` (HTTPS only). Building from source remains available
with `ee runtime fetch/build --language <language>`. The queries directory
still contains the full bundled query corpus, so installing a grammar does not
need a query download.

## Configuration

### Formatter config

Formatter config mirrors LSP: shared definitions under `[formatters.<id>]`, attached to languages through `[languages.<id>].formatter`.

```toml
[formatters.shfmt]
command = "shfmt"
args = ["-"]
timeout_ms = 5000
max_output_bytes = 8388608

[languages.shell]
formatter = "shfmt"   # one formatter can serve many languages

[languages.markdown]
formatter = false     # disable formatting
```

External formatters read the buffer text on stdin and write formatted text to stdout. Missing binaries, timeouts, and oversized/non-UTF-8 output fail closed with a status item; the buffer is never touched on failure. Attaching an undefined formatter id warns and drops the attachment. With no attachment, `format` keeps using LSP `textDocument/formatting`.

### Format / checks on save

```toml
format_on_save = true            # global default (false)

[languages.shell]
format_on_save = true            # per-language override
code_actions_on_save = ["source.fixAll"]
```

With `format_on_save`, saving runs the language's formatter (external or LSP) first and writes once the edits settle; a bounded wait falls back to saving unformatted with a status warning. `code_actions_on_save` auto-applies the given LSP code-action kinds (`source.fixAll`, `source.organizeImports`, …) before formatting; the plugin sends `CodeActionParams.context.only` so servers only return matching fixes. `trim_trailing_whitespace` / `insert_final_newline` are applied to the on-disk snapshot, and LSP servers still receive `didSave` (their own on-save checks keep working).

### Clipboard

Plain (prefix-less) `y`/`d`/`Y`, operators, and visual yanks mirror to the OS clipboard like Vim's `clipboard=unnamedplus`, and `p` reads it back. `arboard` is the transport (X11, Wayland with `data-control`, macOS, Windows) with OSC 52 as the SSH/container fallback. Explicit `"+` (system clipboard) and `"*` (primary selection on Linux, system clipboard on macOS/Windows) always work regardless of the setting.

```toml
clipboard = "unnamedplus"          # unnamedplus (default) | unnamed | off
clipboard_backend = "auto"         # auto (default) | arboard | osc52
clipboard_osc52_max_bytes = 16384  # raw pre-base64 cap; larger writes skip + warn
clipboard_wait_on_exit = true      # bounded 2 s wait so a clipboard manager can take ownership
```

- `unnamedplus` mirrors plain operations to the system clipboard; `unnamed` mirrors to the primary selection (`*`); `off` disables mirroring for plain operations only — explicit `"+`/`"*` keep working under every value.
- `auto` uses OSC 52 first over SSH (`SSH_CONNECTION`/`SSH_TTY`/`SSH_CLIENT`) and otherwise `arboard` first with an OSC 52 fallback.
- `EE_CLIPBOARD` and `EE_CLIPBOARD_BACKEND` override the TOML values.
- OSC 52 writes are wrapped for tmux (`TMUX`) and screen (`STY`) and only go to `/dev/tty`, so a headless run never corrupts a frame. Failures surface one status message per failure streak instead of a silent no-op.

`:set clipboard`, `:set clipboard_backend`, `:set clipboard_osc52_max_bytes`, and `:set clipboard_wait_on_exit` change these at runtime (`:set clipboard?` reports the active value).

### Runtime language config

Runtime language configuration lives under `[languages.<id>]`, where `<id>` is the stable runtime language id. Enabled entries need `name`, `file_types`, and a nested `[languages.<id>.grammar]` table with `library`, `symbol`, and exactly one source definition.

Bundled catalog languages may also declare `filenames` (exact basename match, e.g. `Makefile`, `Justfile`, `Dockerfile`) and `globs` (path patterns, e.g. `**/Dockerfile*`). Detection precedence is glob > exact basename > extension. User config layers can set `globs` and `file_types`; the `filenames` dimension is bundled-catalog-only for now.

```toml
[languages.gleam]
name = "Gleam"
file_types = ["gleam"]
scope = "source.gleam"
aliases = ["gleam"]
lsp = ["gleam"]

[languages.gleam.grammar]
library = "tree-sitter-gleam"
symbol = "tree_sitter_gleam"
[languages.gleam.grammar.source.crate]
name = "tree-sitter-gleam"
version = "1.0.0"

[languages.demo_branch]
name = "DemoBranch"
file_types = ["demo-branch"]

[languages.demo_branch.grammar]
library = "tree-sitter-demo"
symbol = "tree_sitter_demo"
[languages.demo_branch.grammar.source.git]
url = "https://github.com/example/tree-sitter-demo"
branch = "main"

[languages.demo_tag]
name = "DemoTag"
file_types = ["demo-tag"]

[languages.demo_tag.grammar]
library = "tree-sitter-demo"
symbol = "tree_sitter_demo"
[languages.demo_tag.grammar.source.git]
url = "https://github.com/example/tree-sitter-demo"
tag = "v1.0.0"

[languages.demo_rev]
name = "DemoRev"
file_types = ["demo-rev"]

[languages.demo_rev.grammar]
library = "tree-sitter-demo"
symbol = "tree_sitter_demo"
[languages.demo_rev.grammar.source.git]
url = "https://github.com/example/tree-sitter-demo"
rev = "33f12ef0f6f2d9f2fcb6f6c2d69b4eb9b6a0b4d2"
```

Use `rev` for reproducible release builds and packaged runtimes. `branch` is best kept for local development where moving heads are acceptable.

Runtime grammar sources compile native code. Workspace `.ee.toml` runtime languages should only be trusted when workspace itself is trusted. Bundled runtime assets stay read-only, user runtime build output stays writable, and one effective runtime language still owns each file type after config merge. LSP server definitions stay canonical under `[lsp.servers.<id>]`, while language attachments live under `[languages.<id>].lsp`.

## Language servers

`ee` ships bundled LSP definitions for 49 servers covering the Zed-documented language catalog (Rust, JSON, YAML, TypeScript/JavaScript, Go, Python, Ruby, Terraform, Astro, Dart, Clojure, Elm, Erlang, Julia, Lua/Luau, Nix, OCaml, SML, XML, and more). Add or override servers in ee config TOML with `[lsp.servers.<id>]`, where `<id>` is stable server id sent to `xi-lsp-plugin`. The bundled set is generated from the Zed language docs by `scripts/language-catalog/sync.sh`; the full inventory lives in `references/language-catalog.json`.

Enabled servers require `language_name` and `command`. `extensions` stays supported as legacy extension fallback and server metadata, but preferred routing now lives under `[languages.<id>].lsp`. Optional fields are `args`, `extensions`, `supports_single_file`, `workspace_identifier`, `enabled`, `env`, and `initialization_options`. Defaults are `args = []`, `supports_single_file = true`, `enabled = true`, `env = {}`, and `initialization_options = null`. Extension matching strips a leading `.` from configured extensions; empty extension strings are ignored.

```toml
[lsp.servers.gleam]
language_name = "Gleam"
command = "gleam"
args = ["lsp"]
extensions = ["gleam"]
supports_single_file = false
workspace_identifier = "gleam.toml"
env = { GLEAM_LOG = "info" }

[lsp.servers.rust]
command = "rust-analyzer"
args = ["--stdio"]
workspace_identifier = "Cargo.toml"

[lsp.servers.typescript]
enabled = false

[lsp.servers.dockerfile]
command = "docker-langserver"
args = ["--stdio"]
filenames = ["Dockerfile", "Containerfile"]

[lsp.servers.json]
initialization_options = { provideFormatter = true }

[lsp.servers.eslint]
language_name = "ESLint"
command = "vscode-eslint-language-server"
args = ["--stdio"]

[languages.typescript]
lsp = ["typescript", "eslint"]
```

Config precedence, from lowest to highest, is `/etc/ee/config.toml`, `$XDG_CONFIG_HOME/ee/config.toml` (plus `$XDG_CONFIG_HOME/ee/mcp.json`), legacy `~/.ee.toml` only when XDG config is missing, then ancestor `.ee.toml` files from outermost to innermost, with `.mcp.json` and `.agents/mcp.json` from the same directory merged immediately before that directory's `.ee.toml` (`.agents/mcp.json` outranks `.mcp.json`). `root = true` stops discovery above that config file. Later layers replace scalar fields, replace arrays, shallow-merge `env`, replace `initialization_options`, and `enabled = false` disables that server id (a still higher layer can re-enable it). Standard MCP JSON never overrides an explicit `[mcp.servers.<id>]` entry in the same or a higher layer.

Routing now resolves runtime language id first, then maps `[languages.<id>].lsp` attachments to candidate servers. Exact `filenames` matches such as `Dockerfile`, `Containerfile`, `Justfile`, or `CMakeLists.txt` win before extension fallback. Legacy extension matching remains as fallback when a language has no explicit `lsp` attachment list. Multiple attached servers are allowed. First attached server is primary for interactive pull-style features such as completion, hover, go-to-definition, references, symbols, formatting, and rename. All attached servers still receive document lifecycle sync and can publish diagnostics. Missing executables, disabled attached servers, and workspace-root-only servers opened outside a matching root fail closed with status items instead of blocking editing.

## Agents mode

Agents mode is an optional ACP agent chat plus MCP integration. It is disabled at compile time by default: the `agents` cargo feature must be enabled at build time. At runtime it is enabled by default, but no agent subprocess runs until at least one `[agents.servers.<id>]` entry is configured; set `agents.enabled = false` to opt out entirely. Agent and MCP subprocesses start lazily only after the agents pane opens or an agents command runs. Agent file writes route through existing buffer/edit/save semantics, and agent terminal executions and file writes require an approval path before execution.

ACP v1 wire types come from the official [`agent-client-protocol`](https://crates.io/crates/agent-client-protocol) SDK, re-exported through `crates/ee-agent-protocol` (the only crate allowed to own ACP wire structs). `ee-agent-protocol` adds strict version negotiation (v1 plus the v2 Preview surface), absolute-path and 1-based-line validation, session-update ordering checks, unknown-capability capture for diagnostics, and a typed method registry; unsupported protocol versions, relative paths, and unknown elicitation modes fail closed with JSON-RPC `invalid params` errors.

The host auto-negotiates per agent: it probes ACP v2 first and reconnects on v1 when the agent rejects or downgrades that handshake. `[agents.servers.<id>].protocol` accepts case-insensitive `"auto"` (default), `"v1"`, or `"v2"`; explicit `v1`/`v2` pin one surface and surface negotiation failures instead of falling back. ACP v2 removed the client filesystem and `terminal/*` methods, so the ee MCP server supplies the replacement tools (`ee_read_text_file`, `ee_write_text_file`, `ee_terminal_*`): the session must carry an ACP-native `session.mcp.acp` server or the stdio `ee --mcp-proxy` fallback from `[mcp.proxy]`, and v2 session setup fails closed when the ee proxy is armed but no MCP route can be advertised. On v2 the agent executes commands itself, so workspace safe-read approval is advisory: ee auto-answers only curated simple commands and otherwise prompts or rejects, and a malicious agent that ignores the answer is outside ee's enforcement boundary.

Session lifecycle and auth follow the negotiated surface. `session/load` maps to v2 `session/resume` with `replayFrom: start`, list/delete/close/cancel use the v2 typed shapes, and v2 auth uses `auth/login`/`auth/logout` while v1 keeps `authenticate`/`logout`. `session/fork` is advertised and implemented by the orchestrator provider. In the pane, `/sessions` extends the thread picker with ACP `session/list` rows, `/delete` requests provider deletion when advertised, `/fork` uses provider-side fork unless a response cutoff or cross-agent switch needs a local seed, and `/login`/`/logout` trigger advertised auth methods.

v2 streaming maps onto the same reduced session state: structured diffs become v1 diff items, streamed tool-call content appends, terminal output snapshots and UTF-8 output chunks render in the transcript, whole-message upserts replace or clear by id, and each turn ends with one idle `state_update` carrying end-turn usage or recoverable-pause metadata.

| ACP v1 method (removed in v2) | ee MCP tool on v2 |
|---|---|
| `fs/read_text_file` | `ee_read_text_file` |
| `fs/write_text_file` | `ee_write_text_file` |
| `terminal/create` | `ee_terminal_create` |
| `terminal/output` | `ee_terminal_output` / `ee_terminal_output_since` |
| `terminal/wait_for_exit` | `ee_terminal_wait` / `ee_terminal_wait_long` |
| `terminal/kill` | `ee_terminal_kill` |
| `terminal/release` | `ee_terminal_release` |
| interactive PTY session | `ee_terminal_open` / `ee_terminal_list` / `ee_terminal_input` / `ee_terminal_resize` / `ee_terminal_screen` / `ee_terminal_wait_activity` |

The MCP tools route through the same host handlers as the v1 client methods, so workspace containment, write policy, command approval, and safeguards stay shared.

Agent subprocesses are defined under `[agents.servers.<id>]`; `command` is required, while frontend-only `label`, `args`, `env`, `cwd`, `protocol` (case-insensitive `"auto"` default, or explicit `"v1"`/`"v2"`), and `mcp_servers` are optional. Built-in providers also accept typed runtime fields — `model`, `base_url`, `compaction_mode`, `timeout_ms`, `headers_timeout_ms`, `chunk_timeout_ms`, `retry_max_attempts`, `retry_base_delay_ms`, and `retry_max_delay_ms` — which `ee config validate` checks and the launcher passes through the canonical `EE_AGENT_*` contract; provider-prefixed env stays a fallback. The host-global `[agents] worktree_isolation` and `[agents] keep_worktrees` booleans control provider worktree isolation for every launched agent. Legacy `agent-opencode.json`/`agent-openrouter.json` overlays remain readable but are deprecated: `ee doctor` lists them and the agent warns once per changed file. `mcp_servers` is a per-agent allowlist of configured MCP server ids: omitted forwards every configured server, an explicit empty list forwards none, and the built-in `ee` proxy is always attached. Configure any number of server entries and set `agents.default_agent` for unambiguous no-argument startup. MCP servers are shared configuration under `[mcp.servers.<id>]` with a required `transport` of `"stdio"` (requires `command`) or `"streamable_http"` (requires an `http(s)` `url`; optional `headers` and `timeout_ms`, default 30 000) and an optional `enabled` flag. `[agents.servers]` and `[mcp.servers]` are independent namespaces, so the same id may name an agent and an MCP server.

Standard MCP JSON is also imported from a repository-root `.mcp.json` and `.agents/mcp.json` in workspace directories and from `$XDG_CONFIG_HOME/ee/mcp.json`, using the ecosystem-standard `mcpServers` shape (`command`/`args`/`env` for local servers, `url`/`headers` for remote servers, optional `transport` or `type`). The files are read-only import layers: explicit `[mcp.servers.<id>]` entries win on duplicate ids, `disabled = true` / `enabled = false` marks an entry inactive (a higher layer may re-enable it and `ee agent mcp list` reports it), and HTTP+SSE entries are reported and skipped because ee only implements stdio and streamable HTTP. Stdio `env` and HTTP `headers` values may expand `${ENV_VAR}` from the process environment; workspace-layer templates require a trusted workspace and a missing variable fails that server closed. The MCP client negotiates any standard revision from `2024-11-05` through `2026-07-28` (modern `server/discover` first, legacy `initialize` fallback for older servers). A remote endpoint that only offers the retired HTTP+SSE transport fails with migration guidance instead of silently downgrading; point it at a streamable-HTTP endpoint or a stdio bridge. When an ACP agent advertises `mcp_capabilities.acp`, ee hosts configured external stdio/HTTP MCP servers itself and advertises opaque ACP server ids, so resolved env/header secrets stay in the editor process; granted servers additionally enforce their pinned tool names and schema digests.

In the agent pane, `/mcp` opens the MCP health and browse surface. `tools`, `prompts`, `resources`, and `close` drive the pickers; `reload` rebuilds every MCP host from current config and trust state (`:config_reload` does the same); `inspect <server>`, `diff <server>`, and `trust <server>` compare or re-pin an external server without leaving the TUI; and `prompt <server>/<name> [key=value ...]` loads a namespaced MCP prompt with JSON-or-string arguments into the draft. Health lines mark external servers that have no stored grant as `UNTRUSTED`. The model's `list_mcp_resources`, `read_mcp_resource`, `watch_mcp_event`, `list_mcp_prompts`, and `get_mcp_prompt` tools share the same gate: the built-in `ee` server is always allowed, external servers only while their live trust grant matches. Stdio connection failures carry a bounded, redacted `stderr:` tail instead of discarding the server's startup error.

```toml
[agents]
enabled = true
default_agent = "helper"

[agents.servers.helper]
label = "Local Helper"
command = "ee-helper"
args = ["serve"]

[agents.servers.reviewer]
label = "Review Agent"
command = "review-agent"
args = ["acp"]

[mcp.servers.filesystem]
transport = "stdio"
command = "npx"
args = ["-y", "@modelcontextprotocol/server-filesystem"]

[mcp.servers.remote]
transport = "streamable_http"
url = "https://example.com/mcp"
timeout_ms = 5000
```

Bridge approvals reuse the user's decision on the agent's own ACP permission prompt when ee itself validated the same operation: writes match canonical path plus exact content, terminals match validated argv, and the prompt shows those `ee verified` facts (or an unverifiable-payload note). `[agents.approval] alignment` selects `"exact"` (default), `"heuristic"` (host-global config only; an opaque payload then covers the next matching operation of the same class), or `"off"`; alignment never overrides mandatory-confirm rules or safeguards, and `/trust rules` (alias `/permissions`) reports the alignment counters. Unanswered ACP permission and bridge approval prompts show a live countdown and resolve after `[agents.approval] prompt_timeout_ms` (default `30000`; `0` disables the timeout) with `on_timeout = "allow"` (default, Allow once) or `"deny"` (fail closed opt-in). Hard deny safeguards and policy denials resolve before any prompt and never time out; repository layers may only lengthen/disable the timeout and tighten the action to `"deny"`.

Agents ex commands are lowercase snake_case only: `:agents`, `:agents_close`, and `:agents_layout right|bottom|full`. CamelCase aliases are rejected. Session and configuration actions live in the focused Agents composer as slash commands: `/new [agent_id]` starts and focuses a fresh chat thread; `/quit` closes the pane while keeping sessions running. Without an agent id, the configured default or sole server is used; otherwise the picker opens. Unknown ids are rejected without starting any agent. `Ctrl-K` toggles between the editor and the agents pane from either side in any mode: from the editor it opens the pane (returning to the same mode), from the pane it returns to the editor, closing the full-screen pane or just dropping focus in split layouts (`:agents_layout right|bottom`). In the agents composer `Ctrl-P` opens the same current-directory file picker as the editor and switches to the editor after a file is selected; `Ctrl->` and `Ctrl-<` cycle to the next and previous thread. In the floating multiline prompt editor `Ctrl-Enter` accepts and sends the draft in one step; `Insert`/`F2` accepts without sending and `Esc` cancels. `F8` or `/queue` opens the prompt-queue picker, which marks queued follow-ups and pending steers not yet delivered to the agent and lets you cancel a selected queued follow-up without affecting the rest of the queue.

Distinct agent ids launch isolated connections/processes, including same ACP binary configured twice with different model args or env. Start exact ids with `/new <agent_id>`; use no argument for default/sole server or picker. Active session may change only provider-advertised config through `/config set <config_id> <value>`.

One Rubber Duck is configured in one place, `[agents.rubber_duck]`. It selects exactly one critic route: a contrasting model on the active ACP server (`target = "model:<id>"` or `"auto"`) or another configured ACP agent (`target = "agent:<id>"`). The client executes every route itself over standard ACP: same-provider reviews run in an isolated read-only session with the contrasting model applied through `session/set_config_option`, and cross-provider reviews use a second ACP server. `auto` picks the first advertised contrasting model and otherwise falls back to another configured agent. Providers carry no critic code and never advertise `/rubber-duck`. The client reuses one warm isolated read-only critic connection per agent across ephemeral sessions and streams live progress and tool activity in the status bar. Review is unconstrained and read-only: there is no tool-call, iteration, model-call, finding, field, or response cap; only read-only policy, schema plus observed-evidence verification, cancellation, and an optional user-configured `timeout_ms` bound it. The default `auto` route needs no extra configuration. `/rubber-duck` auto-targets the uncommitted diff when the tree is dirty and the active plan or last assistant response when it is clean; `diff`, `plan`, `status`, and `use auto|off|agent:<id>|model:<id>` are session-local shorthands. `/status` reports the active `critic:<route>`. Critic output stays advisory and never counts as validation evidence; root alone decides and writes. See [agent configuration examples](wiki/config.md#agent-process-examples) and [parallel agent sessions and rubber duck policy](docs/upgrades/parallel-agent-sessions.md).

### Durable agent transcripts and session logs

Agent transcript history is kept outside the workspace, in the platform user
data directory (`$XDG_DATA_HOME/ee/agent-sessions`, or the platform equivalent):

- Every live and archived session gets an owner-only transcript journal under
  `agent-sessions/transcripts/<workspace-digest>/`.
- The journal is append-only and rotates by bytes (`transcript.jsonl` plus
  `segment-*.jsonl`). Rotation never trims or deletes transcript items; old
  segments stay until an explicit prune.
- Bare `/archive` opens a modal list of every open and archived session;
  choosing an open session focuses it and choosing an archived one restores it.
  `/archive save` archives the current session; `/archive list` prints the
  archived list after a restart, and `/archive restore <N>` reconnects the
  session and restores the stored transcript while ignoring the bounded provider
  load replay until the next user turn.
- If a registry record is lost or a reconnect fails, ee recovers the session from
  journal metadata and keeps it in `/archive list`; `/archive export <N>` writes
  a redacted Markdown copy straight from the journal without reconnecting.
- The provider durable session log is on by default under
  `agent-sessions/session-log`. Set `EE_SESSION_LOG_DISABLE=1` or
  `EE_SESSION_LOG_DURABLE=false` to opt out; `EE_SESSION_LOG_DIR` overrides the
  root.
- Large tool results are bounded inline at 2,000 lines / 50 KiB. The full result
  is retained in the session log and the inline result carries the saved path
  and truncation metadata.

Prune stale history with:

```sh
# inspect or move one transcript
ee agent sessions list [--filter TEXT] [--json]
ee agent sessions inspect <session-id>
ee agent sessions export <session-id> [--output FILE]
ee agent sessions delete <session-id> --yes

# prune the rest
ee agent sessions prune --older-than-days 30 --dry-run
ee agent sessions prune --older-than-days 30
```

`--all` removes every inactive entry regardless of age. Live sessions named in
`agent-sessions.json` are always protected, and symlinks are never followed.
Session ids resolve through one merged table: archive ids (`acp:123`) map to
their sanitized provider-log directory (`acp_123`), cross-store prefix
ambiguity is refused with the candidate list, and a corrupt provider JSONL
degrades that row instead of aborting the listing. Exports are written with
`0600` permissions and fall back to the provider log when an archived
transcript is missing.
`/transcript export` (alias `/export`) still writes a redacted Markdown snapshot for sharing or handing off a single transcript.

### Durable workspace memory

Agents mode stores durable workspace facts in one SQLite database under the
platform user state directory (`$XDG_STATE_HOME/ee`, or `~/.local/state/ee`
when unset, on Linux; `~/Library/Application Support/ee` on macOS), keyed by
canonical workspace identity. The store is shared by every thread, session,
agent, and `ee` process for that workspace; transcript content is never stored
there. `/memory status` is the unified inspection surface: it reports the
SQLite facts and quotas plus the adjacent
session-note, curated-Markdown (`.agents/memories`, `$XDG_CONFIG_HOME/ee/memories`),
and harness-experience (`.agents/experience`) stores. Session notes stay
in-memory by default and persist to `agent-notes.json` only when
`agents.workspace_memory.persist_notes = true`.

`/memory enable|disable [--user]` writes the explicit switch to the workspace
`.ee.toml` (or the user config with `--user`) and applies it to the running
agent host immediately; no editor restart is needed. `disable --delete` first
clears the canonical workspace after one-time confirmation and then disables
the store. The same lifecycle is available headlessly:

```sh
ee agent memory status
ee agent memory list --limit 20
ee agent memory list --query parser
ee agent memory prune
ee agent memory clear --yes
```

### ee MCP proxy contract

The editor proxy uses stable `ee_` tool names. Call `ee_tools_manifest` with no arguments first; its versioned, session-cacheable response lists only tools current host supports. Manifest is normative tool reference: each entry includes `inputSchema` (every argument, type, and required field), schema version, `read`/`write`/`execute` side-effect class, approval requirement, transport availability (`stdio` and/or ACP-native `acp`), required host capabilities, output cap kind and maximum, redaction rules, typed error classes, deprecation/replacement metadata, and minimal schema-valid arguments. Existing names and schemas stay compatible. Incompatible argument or result changes require a new tool name. The full in-repo inventory, including the remote-control MCP server, is in [docs/MCP_TOOLS.md](docs/MCP_TOOLS.md).

Read tools do not require approval. Write and execute tools require editor approval unless an existing bounded trust rule permits exact operation. Tool calls with malformed arguments fail as MCP invalid-parameter errors; disabled or unsupported known tools return a tool-level `isError` result. Manifest error classes are `invalid_arguments`, `unsupported_tool`, `permission_denied`, `backend_failure`, `output_truncated`, plus `stale_revision` for writes and `terminal_not_owned`, `terminal_not_found`, `terminal_kind_mismatch`, and `terminal_limit_reached` for terminal operations. Paths must be absolute and inside editor workspace roots. Results are bounded; callers must inspect truncation metadata where provided. Secret-like environment values and keys, credentials, and sensitive diagnostics are rejected or redacted. Keep arguments small and explicit: when an operation needs nested modes or many optional fields, add smaller focused tools instead of extending one complex schema.

Read semantics keep open editor buffers authoritative over disk. Unopened disk reads use a bounded, stat-validated ephemeral file cache keyed by canonical path: every hit revalidates `(dev, ino, len, mtime)`, so external edits, shell commands, git operations, and subagent writes miss immediately; windowed reads slice cached line offsets directly; and identical concurrent disk reads coalesce. The orchestrator additionally keeps one turn-scoped read cache for allowlisted pure read tools only (file, directory, and search reads), shared with delegated subagents (including read-only `researcher`/`code_reader` children so writes invalidate the same cache), dropped at turn end, cleared by successful execute tools, and path-invalidated by writes; terminal, git, diagnostics, workspace-memory, and web reads are never cached. ACP-native MCP-over-ACP dispatches `mcp/message` calls concurrently so parallel read waves overlap instead of serializing on the transport. In v1, `ee_search_files` walks workspace roots by default, so it returns unopened disk files as well as open buffers. See [docs/MCP_TOOLS.md](docs/MCP_TOOLS.md#read-caching-and-concurrency) for the cache bounds and allowlist.

Terminal lifecycle and interactive PTY tools are advertised on both MCP routes. Ownership, read-only mode, sandbox policy, and approval enforcement stay in the editor host; hosts with fewer capabilities must omit unavailable tools from discovery while continuing to expose `ee_tools_manifest`. The built-in orchestrator tracks terminal ids returned by `ee_terminal_create`, `ee_terminal_open`, and `ee_terminal_list`, polls exit state between model steps through the owning route, injects one bounded exit notice, preserves persistent sessions across turn cancellation, and treats interactive PTY output as observation only, never validation evidence.

`crates/ee-mcp/tests/fixtures/ee_tools_manifest-v8.json` is generated directly from manifest data and snapshots tool names, schemas, and policy metadata. `cargo test --quiet -p ee-mcp manifest_snapshot_matches_versioned_contract` detects accidental compatibility changes. Intentionally regenerate only after version review with `cargo test --quiet -p ee-mcp regenerate_manifest_snapshot -- --ignored`. `fuzz/` also contains `ee_mcp_proxy_arguments`, which feeds arbitrary JSON objects into production argument-size validation; run it with `cargo fuzz run ee_mcp_proxy_arguments`.

### Replayable LLM evaluation

`crates/ee-agent-orchestrator/tests/fixtures/replay/v1/tasks.json` contains hermetic, versioned task fixtures for bug fixes, features, refactors, reviews, investigations, multi-file work, stale/dirty/conflicted edits, interruption/recovery, approval/capability denials, and adversarial repository content. Fixtures never materialize a workspace, call a provider, use real time, read user-home state, execute validation commands, or access network. They run only scripted model/tool fakes.

Each replay records a stable SHA-256 trace id, redacted relative workspace snapshot, JSONL event trace, task/validation/recovery/policy score, diff and approval counts, model/tool calls, deterministic latency, tokens, integer micro-USD cost estimate, and counter-only role delegation effectiveness (`useful_findings`, duplicate work, write conflicts, latency, cost). Candidate labels include provider/model, prompt, tool-manifest/schema, policy, routing, and `stdio` or ACP-native MCP transport so evidence cannot mix configurations.

### Privacy-safe harness observability

`TelemetryRecorder` provides separate `telemetry-v1` records for local harness diagnostics. It is disabled by default and memory-only: no network delivery, automatic file persistence, raw prompts, workspace paths/content, session/task ids, tool arguments/output, terminal output, error text, or environment values are accepted by its API. Hosts explicitly call `start_turn`, `record_started`, `record_finished`, and `finish_turn` at model-routing/model-call, tool, approval, retry, recovery, and validation boundaries. Events contain only sequence, monotonic elapsed milliseconds, stage, host-local opaque operation id, safe outcome, optional typed tool failure, and bounded sanitized declared tool name.

`TelemetryAttribution` snapshots validated opaque provider, model, prompt, manifest, schema, policy, routing, and transport version labels at turn start. Secret-like, empty, overlong, or non-identifier labels fail closed before retention. `TelemetrySummary` carries only quality score, latency, approval/tool/model counts, integer micro-USD cost, and a typed failure counter map: `invalid_input`, `policy_denial`, `stale_state`, `timeout`, `transport_failure`, `unavailable_capability`, or `internal_error`. Cancellation remains an outcome, not a failure bucket.

`TelemetryConfig` is user control: `enabled`, `max_turns`, `max_events_per_turn`, and `max_bytes_per_turn`. Completed turns use deterministic bounded retention; event or byte overflow marks record `truncated` with `dropped_events`; `clear` removes all active and retained local records. `export_jsonl` returns stable redacted JSONL only—caller chooses whether and where to write it. Failed turns may link a versioned lowercase-snake-case `ReplayFixtureCandidate` and host-redacted opaque `RedactedEvidenceRef`s. Success records reject those links. This makes evidence useful for replay triage without claiming reproduction proof or retaining sensitive payloads.

### Subagent delegation quality controls

Root agent owns delegation selection, final synthesis, and final write decisions. Call `DelegationPreflight::assess` before child dispatch with root-provided expected information gain, token and integer-cost budget, depth, work key, and intended absolute write scope. It rejects low-value work, duplicate work keys, recursion or aggregate-budget excess, definite conflict risk, relative scopes, and overlapping accepted scopes. Existing runtime policy still enforces delegate depth, per-turn subagent budget, cancellation propagation, scoped tools, and deterministic quarantine; preflight never bypasses those controls.

Parallel children require independent work keys and one accepted write owner per file or module. Root must route all actual edits through existing approval and write-transaction gates; a child report is evidence, not permission to mutate workspace state.

Verifier-capable roles return `SubagentReport` schema version `1`: each `SubagentFinding` has a key, claim, `observed` or `inference` kind, cited file/tool evidence, confidence, rejected alternatives, and recommended next action. `SubagentReportVerifier` rejects empty or uncited claims and citations absent from observed child execution; only its `VerifiedSubagentReport` proof can enter `reconcile_reports`. Reconciliation groups findings by key; contradictory claims keep `RootSynthesis.ready_for_plan` false until root adds explicit cited `RootResolution`. No automatic winner exists.

`DelegationEffectiveness` stays counter-only and role-keyed. Evaluation/replay score output records useful findings, duplicate work, conflicts, latency, and estimated cost. `quality_impact(role)` reports `improved`, `neutral`, or `degraded` from those facts; it never stores prompts, paths, summaries, or hidden reasoning.

`baseline.json` defines required-fixture regression thresholds. CI runs `cargo test --quiet -p ee-agent-orchestrator --features test-utils evaluation`; failures name fixture, score delta, and redacted trace reference. Before changing a default model, prompt, route, tool, or policy behavior, run this gate, review every failing fixture, then deliberately update versioned fixture/baseline evidence. No default change may rely on subjective comparison alone.

### Evidence-gated completion and validation

`ee-agent-orchestrator` never treats model text or reflection prose as proof that work completed. `FinalResponse.completion` is one of `verified`, `partially_verified`, `blocked`, or `unverified`, derived only from `CompletionEvidence` and selected `ValidationRecord`s. Host-supplied evidence wins when present; otherwise the runtime derives the same evidence from the tool execution log used by the stop gate. A `verified` changed turn requires matching current-revision evidence IDs for changed-file inventory, post-write diagnostics, final diff review, and one selected passing validation result. Final summaries cite these IDs in `evidence:`; `can_finish` is false for every other state.

`ValidationRecord` returns structured evidence: `evidence_id`, command, tool, outcome, exit status, elapsed milliseconds, affected tests, diagnostics delta, output-truncation flag, skip reason, revision, selection, denial status, detail, and source task. Validation that cannot run remains `partially_verified` with an exact blocker and safe next step. Failed, stale, or denied evidence is `blocked`; missing evidence is `unverified`.

`ValidationPlanner::plan_with_context` combines changed files, graph-resolved changed symbols, workspace validation configuration, declared project tasks, and registered tools. Unknown tools never enter a plan. Keep validation tools narrow: if arguments need many modes, nested objects, or optional branches, split operation into smaller focused tools instead of growing one complex schema.

### Targeted validation and command intelligence

Workspace-declared validation commands use schema version `1`: `DeclaredValidationCommand { task, metadata }`. `task` supplies registered `tool_name`, display `command`, JSON-object `arguments`, optional `file_extensions`, and optional resolved `symbols`. `metadata` requires stable `command_id` and declares `scope` (`targeted` or `workspace`), prerequisite command ids, approval class (`policy` or `host`), and bounded stable `test_ids`. Empty ids, self-prerequisites, unavailable tools, and `host` metadata paired with a tool lacking `host_approval` never enter a plan.

Planner selects targeted file/symbol checks first. Workspace checks become `after_focused_pass` escalations whenever a focused command exists; they run only after every earlier focused command and every explicit prerequisite passes. Missing or failed prerequisites create bounded skipped evidence with `missing_dependency`; no broad command is dispatched. This makes escalation explicit, ordered, and bounded rather than a speculative full-suite fallback.

`ValidationResult` is structured command evidence: stable command id, outcome, typed failure (`command_failed`, `timeout`, `cancelled`, `policy_denied`, `missing_dependency`, `unavailable_environment`, or `invalid_arguments`), exit status, elapsed milliseconds, test ids, diagnostics delta, attempt count, retry reasons, escalation, redaction flag, output-truncation flag, and bounded output. Output is secret-redacted then capped at `8192` bytes. Only explicitly classified transient tool failures (`backend` and `timeout`) retry, under `RetryPolicy.max_retries`; policy denial, malformed arguments, and cancellation never retry.

Every generated validation command executes through `ToolExecutor`; schema validation, workspace/shell scope rules, policy allow-lists, host approval, cancellation, timeout, budget, and output caps therefore remain mandatory. Do not generate shell strings or bypass executor policy from validation metadata.

### Auditable write transactions

Hosts record a `WriteTransaction` for each mutation sequence and pass it through `StrategicInput.write_transaction`. Transaction evidence is serializable and includes transaction id, absolute changed paths, expected source revisions, preview summaries, approval outcome, per-path apply result, post-write path and workspace revisions, diagnostics delta, final diff, selected `ValidationRecord`, terminal state, and rollback safety evidence.

`WriteTransaction` enforces fixed order: `read revision → preview → approval → apply → diagnostics → final diff → selected validation → terminal state`. Every stage after apply must match post-write workspace revision. Stale, duplicate, missing, ambiguous, or conflicting revisions block sequence with structured error code such as `stale_revision`, `ambiguous_revision`, `partial_apply`, or `diagnostic_regression`. Dirty user or unknown-owned buffers fail closed before apply; no automatic repair or replay runs after conflict, denial, partial apply, interruption, or diagnostics regression.

Only blocked or unverified transactions may request rollback. `prepare_rollback` requires explicit approval, exact current post-write workspace revision, proof no later user edits exist, and every applied path marked agent-owned. `record_rollback` rechecks revision before recording completion. When a transaction accompanies strategic completion, it can only constrain a pre-existing verified completion claim; incomplete, blocked, interrupted, or rolled-back transaction evidence changes that claim to `unverified` or `blocked` and adds `transaction:<id>` provenance.

### Task-aware context planning

`ContextPlanner` accepts only bounded host-supplied `ContextCandidate`s. It selects fresh project instructions, active selections, dirty buffers, diagnostics, git diffs, symbol neighbors, tests, related config/docs, memory, terminal output, and external-tool output in that fixed priority order. It never performs broad repository reads. `ContextPlannerConfig` caps item count, excerpt characters, and estimated tokens; omitted candidates identify `stale_revision`, `token_budget`, `item_limit`, or `duplicate`, so caller can explicitly drill down later.

Every `PlannedContextItem` records source, source-local canonical id, freshness revision, source-specific trust class, estimated token cost, selection reason, and truncation reason. `ContextTrustClass` keeps `repository_content`, `terminal_output`, `external_tool_output`, and `user_provided` separate. Only `system_policy` becomes a system message; repository, terminal, and external data always enter model requests as `ToolOutputUntrusted`, where injection guard labels and delimiters apply.

`ContextPlanCache` only returns plans with identical task id, session, policy, workspace, buffer, diagnostics, graph, checkout, and candidate revisions. Call `invalidate(ContextInvalidation::Write | BufferRevision | DiagnosticsRevision | GraphRevision | CheckoutRevision | PolicyChanged | SessionEnded)` after matching host state changes. No stale plan may survive a write, editor revision, diagnostics refresh, graph refresh, checkout, policy change, or session end.

### Workspace agent trust

The ee MCP proxy is enabled by default with agents mode; set
`[mcp.proxy] enabled = false` to opt out.

A `trusted` workspace decision now carries the application-owned safe-read
authority automatically: the `mcp_safe_read`, `git_readonly`, and
`terminal_readonly` bundles (`ee_*` safe-read tools on stdio and ACP routes,
exact workspace-root Git read commands, and direct `pwd`/`ls`/`cat <one
workspace file>` inspection) plus the built-in `ee` MCP manifest (reads in
every mode, writes only when the session is not read-only). The profile CLI
pair was removed: the auto-follow rules are effective-only, never persisted,
and disappear with the decision. Explicit rules, safeguards, protected paths,
and mandatory confirms still win, and agents should still prefer
`ee_list_directory`, `ee_read_text_file`, and `ee_search_*` when available.

One canonical root backs every lookup: the nearest git root, otherwise the
canonical directory. The TUI, CLI, `serve`, rules, MCP, ACP, plugin, and
grammar paths all use it, so `ee` launched from a repository subdirectory
shares the same `$state/ee/trust/<hex>.toml` document. The document is
read-modify-written behind an advisory lock plus atomic rename, and no longer
stores `workspace_enabled`; the `[decision]` section is the one gate.

Repo-defined `[agents.servers]`, `[mcp.servers]`, `[agents.references]`,
workspace secret references, and `.ee/plugins` stay blocked until the
workspace is trusted. Startup prompts only when those inputs exist; a plain
`ee <file>` loads without a decision prompt. In the agent pane,
`/trust [status|grant|revoke|terminal [status|grant|revoke]]` applies live,
and a mid-session repository switch re-evaluates trust with a one-time banner.
Both revoke paths are symmetric: decision → untrusted, terminal authority,
persistent rules, MCP grants, and session trust choices all clear.

The full layered trust model — which grant lives in which host-local store,
what always wins over a grant, and the sandbox defaults — is documented once
in [`wiki/agent-trust.md`](wiki/agent-trust.md); `ee trust` prints the
whole picture for the current workspace.

### Workspace terminal execution trust

Plain workspace trust never authorizes arbitrary command execution. To let an agent run normal terminal commands in a trusted workspace without an approval prompt, add the separate explicit opt-in:

```sh
cd /path/to/workspace
ee trust terminal grant            # simple terminal execution
ee trust terminal grant --unrestricted  # unrestricted terminal execution
ee trust terminal revoke           # remove either terminal opt-in
ee trust workspace status
```

The first native terminal request in a trusted, writable-mode session also
prompts once with `Always: terminal commands in this workspace`; answering
it persists the simple terminal opt-in on the same host-local document.

The opt-in is stored on the same owner-only, host-local workspace trust
document and is inert unless the workspace decision is `trusted`; revoking
workspace trust clears it. `terminal grant` auto-spawns only simple executable +
argv commands with a bare `PATH` name, a canonical cwd and path-like
operands inside the primary workspace root, a classified writable agent mode
(built-in `write`; built-in `ask`/`plan` and any id listed in
`agents.read_only_modes` stay explicit, and unclassified advertised ids fail
closed), and no loader/path environment override; a leading `cd <absolute workspace directory> &&` is
normalized for eligibility. `terminal grant --unrestricted` relaxes only the command-shape checks:
any native ACP v1 terminal text auto-runs behind built-in safeguards,
persistent/session denies, mandatory confirms, and the terminal sandbox.
With `[agents.sandbox.terminal].mode = "off"`, yolo commands run
unsandboxed; do not combine the two unless you accept arbitrary command
execution with your account.

Neither grant is a sandbox by itself: accepted commands run with your user
account. The same workspace authority covers native ACP v1 terminal requests,
the built-in `ee_terminal_create` command tool, `ee_terminal_open` interactive
PTY sessions (default `$SHELL` fallback `/bin/sh` and direct-argv commands
within the primary workspace), and subsequent `ee_terminal_input` / `resize`
calls for the owning approved session without per-keystroke prompts; ACP v2
agent-owned command permissions use the same grant. Read-only modes deny
terminal open/input/resize, and external MCP servers never inherit the
grant. Interactive sessions survive turns and turn cancellation while the
editor session lives, and are killed/released on explicit kill/release,
`/stop`, `/discard`, session close, MCP proxy disconnect, editor shutdown, or
last terminal-manager drop, which also reaps pooled shells and sandbox wrapper
children; they do not survive editor restart or session resume. The built-in
orchestrator tracks terminal ids returned by `ee_terminal_create`,
`ee_terminal_open`, and `ee_terminal_list`, polls exit state between steps
through the owning native or MCP route, injects one bounded exit notice, and
re-discovers lost ids with `ee_terminal_list`; interactive PTY output is never
validation evidence. Humans can inspect owned terminals with `/terminals`
(id, name, kind, state, geometry, elapsed, cwd, redacted output totals and
tail) and `/terminal attach <id>` (or `/terminal <id>`), which renders the live
`vt100` screen snapshot, refreshes on screen/exit notifications, starts
read-only, shows id/name/status/cursor, forwards no input, and detaches with Esc
or q; `/terminal list` and `/terminal detach` mirror those actions. Editable
attach is explicit opt-in via `/terminal attach <id> edit`, `/terminal edit
<id>`, or `Ctrl+]` inside the overlay. Editable mode routes keys and bounded
pastes to the PTY, forwards editor resize events into the PTY viewport, and
shares the session with agent `ee_terminal_input` writes serialized per call
through one writer mutex; neither side locks the other out, and the overlay
shows the shared input state. `Ctrl+]` locks back to read-only, and PTY exit,
release, or unavailability locks edit mode automatically while preserving the
last snapshot; run `Ctrl+]` then Esc/q to detach from edit mode. Exact
eligibility rules and the full command-shape conditions are documented in
[`wiki/agent-trust.md`](wiki/agent-trust.md).

Built-in orchestrator agents (`ee-agent-opencode` and
`ee-agent-openrouter`) can also use the opt-in approval classifier
(`EE_APPROVAL_CLASSIFIER=auto`). It is an approval shortcut inside the active
mode, not a mode of its own; safeguards, persistent denies, and `ask`/`plan`
modes always win. Its exact limits are in the
[vocabulary table](wiki/agent-trust.md#4-mode-and-permission-vocabulary).

### Workspace terminal sandbox

Prompt-free terminal commands can additionally run inside an OS sandbox. Linux uses a non-setuid `bwrap`; macOS uses Seatbelt through `sandbox-exec`. The default mode is `granted`: commands auto-allowed by the workspace terminal execution grant are sandboxed, user-approved commands stay on their explicit path, and `mode = "all"` sandboxes every native terminal request.

```toml
[agents.sandbox]
read = "broad"            # broad | workspace
network = "allow"         # allow | deny
on_unavailable = "prompt" # prompt | deny | warn
write_paths = []

[agents.sandbox.limits]
wall_seconds = 1800

[agents.sandbox.terminal]
mode = "granted"          # off | granted | all

[agents.sandbox.agent_process]
mode = "workspace-write"  # off | workspace-write
network = "allow"         # agents need model calls
on_unavailable = "deny"   # fail the launch; "warn" runs explicitly unsandboxed
```

The baseline profile reads broadly, writes only inside the workspace plus
granted paths and a per-command temp directory, keeps workspace `.git`
read-only, masks host `/run` and IPC sockets, and allows network by default;
set `network = "deny"` to isolate commands from the network. Sandbox `HOME`,
temp, `GNUPGHOME`, and XDG cache/config/data/state directories point at the
per-command temp tree; host `CARGO_HOME` and `RUSTUP_HOME` stay read-only when
present so toolchains work. Missing, setuid, or unusable `bwrap` and missing
`sandbox-exec` fall back to the approval prompt by default, deny with
`on_unavailable = "deny"`, or run with an explicit warning when
`on_unavailable = "warn"`; there is no silent unsandboxed run. Remote
`serve` headless terminals use the same terminal policy and fail closed when
the backend is unavailable. `ee trust workspace status` and
`ee doctor` report backend capability and effective policy.

For ACP v2, enable `[agents.sandbox.agent_process] mode = "workspace-write"`
to confine the agent subprocess itself and host-spawned helper processes
(filesystem containment only; network stays available for model calls). The
same policy covers stdio external MCP servers spawned by the editor. A
configured sandbox with an unavailable backend fails closed: agent launches
fail, and only `on_unavailable = "warn"` degrades explicitly to an
unsandboxed run with a warning. Without this opt-in, ACP v2 command
permissions remain on the curated `safe_read`/ask path with no OS
containment claim.

The sandbox is terminal/agent-process scoped, not an account boundary. It
does not cover language servers, proc macros, tasks, plugins, the regular
terminal, or commands you run later. Per-command process details,
`HOME`/`CARGO_HOME` forwarding, Ubuntu AppArmor guidance, and scope
boundaries are documented in [`wiki/agent-trust.md`](wiki/agent-trust.md).

### MCP server trust

One explicit trust decision can cover the pinned tool surface of the built-in `ee` MCP server instead of approving each MCP write prompt:

```sh
ee agent mcp trust ee
ee agent mcp trust ee --transport stdio
ee trust status
ee agent mcp revoke ee
```

`<id>` is required for both trust and revoke: the command never infers a
server or trusts every configured MCP server. `--transport all` (the
default) means both stdio and ACP for the built-in `ee` server; external
servers infer their transport from config, and `--execute-tool` is rejected
for the built-in server. For the built-in server the grant covers every
pinned read tool plus every workspace write tool in the stable `ee` manifest
on the selected transport, subject to workspace write safety maxima and
built-in safeguards. Terminal authority is separate: the workspace terminal
grant is the only terminal authority, so the built-in `ee_terminal_create`
and `ee_terminal_open` tools never add MCP pins and external servers can never
consume it. The built-in tool inventory is documented in
[`docs/MCP_TOOLS.md`](docs/MCP_TOOLS.md).

External servers are discovered before granting. A bare `trust` call pins the exact advertised names and schema digests and auto-classifies each tool from its MCP annotations:

`ee agent mcp list` reports each configured server's current trust state (`trust=trusted mode=...`, `trust=untrusted`, `trust=stale`, `trust=inert`, or `trust=unavailable`); `--json` adds `trusted`, `trust`, `trust_mode`, `trust_note`, and top-level `workspace_trusted`.

```sh
# Inspect exact names, schema digests, annotation classes, and hints
# (readOnlyHint, destructiveHint, idempotentHint, openWorldHint)
ee agent mcp inspect atlas
ee agent mcp inspect atlas --json

# Bare trust: pin every advertised tool, classified from annotations
# (destructive -> delete; readOnly -> read; explicit non-destructive
#  create -> write_create; other non-destructive writes -> write_modify;
#  unset/ambiguous -> any = Write mode only)
ee agent mcp trust atlas

# Explicit tiers override auto-classification for named tools
# (passing only tiers keeps the exact-pins-only behavior)
ee agent mcp trust atlas \
  --read query_graph --create save_note --write edit_note --delete forget_fact

# Execute needs an explicit per-tool opt-in; annotations never imply execute
ee agent mcp trust atlas --execute-tool run_command

# Unrestricted: trust the canonical transport without per-tool schema pins;
# live tools are still classified by annotations and Ask/Plan still gates
# reads, writes, execute, and [agents.permissions] deny/ask rules
ee agent mcp trust atlas --unrestricted

# Recorded grants and revoke variants
ee trust status
ee agent mcp revoke atlas
```

`--read`/`--create`/`--write`/`--delete`/`--execute-tool` always win for the
tools they name. `--all-tools` pins every advertised tool and accepts those
flags as per-tool overrides; without `--all-tools`, explicit tier flags pin
only the named tools. `--unrestricted` grants stay bound to the canonical transport
fingerprint and workspace trust; a config repoint or revoke drops them.
Unrestricted grants still deny execute and network categories without an
explicit pin, and adjacent MCP resources/prompts stay gated by the same trust.

Execute tiers are granted with `--execute-tool <name>` on an external server
grant; revoking the server grant removes every pinned tool including execute
pins. External grants infer the configured transport; pass
`--transport stdio` or `--transport streamable-http` to select one explicitly
(`ee agent mcp inspect` reports the canonical `streamable_http` spelling),
and `revoke --transport ...` filters the same way. Review `inspect` before
re-running `trust --all-tools` (or `/mcp trust <id>`) to replace stale
pins. Terminal execution is not an MCP server grant: the workspace terminal
authority (`ee trust terminal grant`) covers the built-in
`ee_terminal_create` and `ee_terminal_open` tools and external MCP servers can
never inherit it.

Tier semantics, drift invalidation, the store layout, and the full threat
model (trust is a pinned authority grant, not a sandbox; workspace trust is
the outer gate; permission rules and mandatory safeguards still win;
external ACP agents stay out of scope) are documented once in
[`wiki/agent-trust.md`](wiki/agent-trust.md).

### OpenRouter root and rubber-duck models

`OPENROUTER_MODEL` remains root/default model. The one critic route is configured in `[agents.rubber_duck]`; there are no provider critic variables. The client runs reviews itself over ACP: `auto` picks the first advertised model from a different vendor family, and `model:<id>` applies an advertised catalog id through `session/set_config_option`. Root and critic share the same safe immutable OpenRouter HTTP configuration and account API key, so both models can incur provider billing; the API key never enters registry metadata. An unusable critic never stops the root agent: `/rubber-duck status` reports why the route is unavailable.

```toml
[agents.rubber_duck]
enabled = true
target = "model:openai/gpt-5" # or auto / agent:<id>
# timeout_ms = 90000
```

`auto` picks the first advertised model whose vendor family differs from the root; `model:<id>` must be an advertised catalog id. An unusable critic never stops the root agent.

### LLM session compaction (`/compact`)

Agents advertise slash commands through ACP `available_commands_update`; the pane lists them (name plus description) and Tab cycles them, using each command's advertised input hint as the draft placeholder. `ee-agent-openrouter` and `ee-agent-orchestrator` advertise `/compact`, and the client sends it as a normal `session/prompt` — there is no client-side compaction special case, and the provider owns every history or memory change.

`/compact` asks the configured model for a continuation summary and shrinks long session context:

- **`ee-agent-openrouter`** runs through the same orchestrator compaction pipeline as every other first-party provider. The OpenRouter knobs map onto the orchestrator `compaction` config: `OPENROUTER_COMPACT_MAX_INPUT_BYTES` → `max_input_bytes` (default `65536`), `OPENROUTER_COMPACT_RETAINED_TAIL` → `auto_retained_messages` (default `8`), and `OPENROUTER_AUTO_COMPACT_THRESHOLD_PERCENT` → `auto_threshold_percent` (default `80`; `0` disables). The former simple-provider-only `OPENROUTER_COMPACT_MIN_MESSAGES` knob is removed with simple mode.
- **`ee-agent-orchestrator`** runs deterministic memory compaction first (duplicate merging and low-value decay), builds a provenance-rich context from the task graph, memory, validation facts, and budget, then asks the model (no tools) and stores the summary as `summary:session` memory. Orchestrated turns also compact automatically before the next prompt when estimated context use reaches `auto_threshold_percent`; `auto_retained_messages` keeps a verbatim conversation tail.

Both first-party providers expose the same local introspection surface: `--print-catalog`, `--print-route`, `--list-models [--json]`, `--discover-models`, and `--usage`. OpenRouter's discovered metadata and credit report are display-only network reads performed only on the explicit flag; routing always uses the committed catalog. Both also advertise the same `/usage` slash command; OpenRouter reports its key/credit endpoint.

Security limits: secret-like values are redacted from compaction requests and status text; protected memory (`decision:`, `constraint:`, `validation:` keys) is never deleted by LLM output; compaction input is byte-bounded; compaction calls never expose tools; and the per-turn timeout and cancellation still apply.

## Development

### Formatting

```sh
cargo fmt --all
```

### Linting

```sh
cargo clippy --workspace --all-targets --all-features -- -D warnings
```

### Tests

Run the full workspace suite quietly. This is the canonical command that also gates the pre-commit test cache, so it matches what CI runs:

```sh
cargo test --quiet --workspace --all-features --locked
```

For full workspace coverage with the stable Rust toolchain:

```sh
cargo +stable test --workspace --all-features
```

Targeted runs stay quiet too:

```sh
cargo test --quiet -p ee-cli agent_bridge
```

### Git hooks

Hooks live in `.githooks/` and install with `mk install-githooks`, which sets the local `core.hooksPath` to `.githooks`. Nothing is copied, so edits and pulls take effect on the next commit or push; `mk uninstall-githooks` unsets the config again.

**`pre-commit`** runs on every staged Rust change (format, lint, and docs only — no tests):

- `cargo fmt --all --check`
- `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings`
- rustdoc over the full workspace (`RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps --locked`), so documentation problems surface before CI — including broken links in crates this commit does not touch

**`pre-push`** runs the full workspace test suite, state-gated: it runs once per test-relevant tree change, then skips until file contents under `crates/` (plus `Cargo.toml` and `Cargo.lock`) change again. The state lives in `target/.githooks-state` (gitignored, so it is never committed; `cargo clean` wipes it and forces a fresh run). Ref-deletion pushes skip tests automatically.

To run the whole gate outside a commit or push and record the passed test run so the next `pre-push` skips it:

```sh
mk ci
```

After a manual full-workspace test run, record the pass yourself:

```sh
./.githooks/record-tests-pass
```

### Useful tasks

This repository provides `tasks.yaml` (`mk`) for common development flows:

- `format`: format source with `cargo fmt`
- `lint`: run `cargo clippy` with `-D warnings`
- `test-stable`: run tests with the stable Rust toolchain
- `docs-check`: build docs with rustdoc `-D warnings` (CI docs gate)
- `ci`: full gate (format, lint, docs, tests) and record the test pass
- `install`: install `ee` plus the OpenRouter and OpenCode ACP agents locally
- `install-githooks` / `uninstall-githooks`: manage the git hooks

## Design and architecture

### Frontend / backend separation

`ee` keeps the terminal UI separate from the editor core. The frontend handles input, layout, and rendering, while the backend owns buffer state, edit operations, parsing, and language-aware features.

### Backend-agnostic core

`xi-core-lib` is designed to be reusable without tying it to a specific UI. That makes it possible to build multiple frontends on the same editor runtime.

### Language support

The project uses `tree-sitter` for syntax parsing and language features. There is also first-class support for LSP and completion workflows through `xi-lsp-lib`.

### Plugin and RPC model

The editor core communicates through JSON/RPC messages. This keeps external integrations and plugin extensions language-agnostic and easier to evolve.

## Contributing

Contributions are welcome. Open issues and pull requests on GitHub and follow the repository's existing code style.

## Authors

This fork is maintained by the `ee` project contributors. See [AUTHORS](AUTHORS) for history and acknowledgements.

## License

This project is licensed under the Apache 2.0 [license](LICENSE).


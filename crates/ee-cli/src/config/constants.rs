//! Editor configuration loading for ee.
//!
//! Settings are resolved by merging layers in priority order (lowest first):
//!   1. built-in defaults
//!   2. `/etc/ee/config.toml`
//!   3. `$XDG_CONFIG_HOME/ee/config.toml` or `~/.config/ee/config.toml`
//!   4. fallback `~/.ee.toml` when XDG user config is missing
//!   5. every ancestor `.ee.toml` from outermost to innermost
//!   6. `.editorconfig` (walked up from the open file, per spec)
//!
//! Later layers override earlier ones for any key that is explicitly set.

pub(super) const SYSTEM_CONFIG_PATH: &str = "/etc/ee/config.toml";
// Raw config validation also runs in builds without the optional agents host.
// Keep these synchronized with the public host provider caps.
pub(super) const MAX_EXA_RESULTS: usize = 50;
pub(super) const MAX_TAVILY_RESULTS: usize = 50;
pub(super) const MAX_TAVILY_CHUNKS_PER_SOURCE: usize = 3;
pub(super) const MAX_BRAVE_RESULTS: usize = 20;
pub(super) const MAX_BRAVE_TOKENS: usize = 10_000;
pub(super) const MAX_BRAVE_URLS: usize = 20;
pub(super) const MAX_BRAVE_SNIPPETS: usize = 20;
pub(crate) const LSP_PLUGIN_NAME: &str = "xi-lsp-plugin";

pub(super) const CONFIG_TEMPLATE: &str = r#"# ee configuration
#
# Remove `# ` from settings you want to override. All settings below are
# optional; omitted settings inherit from lower-priority config layers.
#
# root = false
# indent_style = "spaces"
# indent_size = 4
# tab_width = 4
# end_of_line = "lf"
# charset = "utf-8"
# trim_trailing_whitespace = false
# insert_final_newline = false
# format_on_save = false
# auto_indent = true
# smart_indent = true
# number_style = "absolute"
# color_column = 80
# show_visible_whitespace = false
# indent_guides = false
# indent_guides_max_lines = 300
# scroll_offset = 5
# wrap_lines = false
# sign_column = true
# cursor_line = false
# statusline_format = "default"
#
# [lsp.servers.example]
# language_name = "Example"
# command = "example-language-server"
# args = ["--stdio"]
# extensions = ["example"]
# filenames = ["Examplefile"]
# supports_single_file = true
# workspace_identifier = "Example.toml"
# enabled = true
# env = { EXAMPLE_LOG = "info" }
# initialization_options = { diagnostics = { enable = true } }
#
# [languages.example]
# name = "Example"
# file_types = ["example"]
# filenames = ["Examplefile"]
# aliases = ["example-lang"]
# globs = ["*.example"]
# shebangs = ["example"]
# scope = "source.example"
# query_language = "example"
# content_regex = "^example"
# first_line_regex = "^#!.*example"
# injection_regex = "example"
# match_priority = 0
# supported_query_kinds = ["highlights", "injections", "locals", "tags", "textobjects", "indents", "folds", "rainbows"]
# lsp = ["example"]
# enabled = true
#
# [languages.example.grammar]
# library = "tree-sitter-example"
# symbol = "tree_sitter_example"
#
# [languages.example.grammar.source.crate]
# name = "tree-sitter-example"
# version = "1.0.0"
#
# # Instead of `source.crate`, use exactly one Git source reference:
# # [languages.example.grammar.source.git]
# # url = "https://github.com/example/tree-sitter-example"
# # rev = "0123456789abcdef0123456789abcdef01234567"
# # branch = "main"
# # tag = "v1.0.0"
#
# # Per-language formatter dispatch mirrors lsp: define shared formatter
# # commands under [formatters.<id>], then attach per language via
# # [languages.<id>].formatter = "<id>". Set `formatter = false` to disable
# # formatting for a language. External formatters read the buffer on stdin
# # and write formatted text to stdout.
# [formatters.shfmt]
# command = "shfmt"
# args = ["-"]
# timeout_ms = 5000
# max_output_bytes = 8388608
#
# [languages.shell]
# formatter = "shfmt"
#
# [keymap]
# inherit_defaults = true
# sequence_timeout_ms = 500
#
# [[keymap.unbind]]
# mode = "normal"
# key = "q"
# prefix = "space"
#
# [[keymap.bindings]]
# mode = "insert"
# key = "C-s"
# prefix = ""
# action = "save"
#
# [[keymap.sequence_bindings]]
# mode = "normal"
# keys = ["g", "g"]
# action = "goto_start"
# description = "Go to start of file"
#
# [agents]
# enabled = true # on by default; set false to opt out
# default_agent = "assistant"
# max_concurrent_prompts = 4 # per configured agent connection; valid 1..32
# read_only_modes = ["ask", "plan"] # built-in ask/plan are read-only; add provider-specific read-only ids; unclassified ids fail closed; an empty list opts every mode into trusted auto-approval
#
# # Declarative agent-owned permission rules (allow/ask/deny). Explicit deny
# # always wins; repository layers may add deny rules only.
# # [agents.permissions]
# # edit = "ask"
# # bash = { "cargo *" = "allow", "rm *" = "deny" }
#
# # Named read-only reference sources: a local path or a cached git checkout.
# # [agents.references.docs]
# # path = "./docs"
# # [agents.references.guide]
# # repository = "https://github.com/example/guide.git"
# # branch = "main"
#
# # Durable canonical-workspace memory. `/memory enable|disable` writes this
# # table and applies it live; `--user` targets the user config layer.
# # [agents.workspace_memory]
# # enabled = true
# # persist_notes = false
# # max_active_facts = 500
#
# # Shared sandbox policy for prompt-free terminals and agent subprocesses.
# # [agents.sandbox]
# # read = "broad"            # broad | workspace
# # network = "deny"          # deny | allow
# # on_unavailable = "prompt" # prompt | deny | warn
# # write_paths = []
# # [agents.sandbox.terminal]
# # mode = "granted"          # off | granted | all
# # [agents.sandbox.agent_process]
# # mode = "workspace-write"  # off | workspace-write
# # network = "allow"         # agents need model calls
# # on_unavailable = "deny"   # fail the launch; "warn" runs explicitly unsandboxed
#
# # Per-agent ACP protocol. `auto` (default) probes v2 and falls back to v1;
# # `v1`/`v2` pin the surface. ACP v2 is Preview and requires an MCP route for
# # client tools (ACP-native session.mcp.acp or the stdio `ee --mcp-proxy`
# # fallback from [mcp.proxy]).
# # [agents.servers.local]
# # protocol = "auto"
#
# # Optional EE-level rubber duck critic. It runs as one configured external
# # agent server; a provider's own built-in critic is configured separately.
# # [agents.rubber_duck]
# # mode = "manual" # "off", "manual", or "automatic"
# # external_agent_id = "critic-agent" # configured [agents.servers] id
# # max_calls = 2
# # max_context_bytes = 65536
# # max_output_bytes = 32768
# # timeout_ms = 90000
#
# # Web context is disabled by default. Put this only in user-global config;
# # workspace .ee.toml files may disable or tighten it, never enable/widen it.
# # [agents.web_context]
# # enabled = false
# # backend = "searxng" # or "exa", "brave_llm_context", "tavily"
# # endpoint = "https://search.example/search" # required only for SearXNG
# # provider_secret_reference = "secret://web-search-api-key"
# # browser_run_account_id = "0123456789abcdef0123456789abcdef"
# # browser_run_api_token_reference = "secret://cloudflare-browser-run-token"
# # browser_run_max_attempts = 3
# # browser_run_base_delay_ms = 500
# # browser_run_max_delay_ms = 10000
# # hosts = ["search.example"] # optional preapproval; search/fetch/browser grants stay separate
# # [agents.web_context.exa]
# # search_mode = "auto"
# # max_results = 10
# # [agents.web_context.limits]
# # max_response_bytes = 1048576
# # max_text_bytes = 262144
# # max_search_results = 10
# # max_redirects = 3
# # request_timeout_ms = 30000
# # max_concurrent_requests = 2
#
# # Agent local shortcut example. Agent actions only run while Agents TUI owns focus.
# [[keymap.bindings]]
# mode = "agent"
# key = "ctrl+r"
# action = "agent_history_search_reverse"
#
# [agents.servers.assistant]
# command = "agent-command"
# args = ["--stdio"]
# env = { API_KEY = "secret://agent-api-key" }
# cwd = "/path/to/workspace"
#
# Bridge approvals reuse a decision already made on the agent's own ACP
# permission prompt only when ee itself validated the exact operation.
# "heuristic" also lets one decision cover the next matching operation for
# opaque agent payloads; "off" disables alignment. Default: exact.
#
# [agents.approval]
# alignment = "exact"
# classifier = "auto" # off (default) or auto
# classifier_model = "default" # default, rubber_duck, or a registered model id
#
# A `secret://` reference in a workspace `.ee.toml` resolves only after the
# workspace is trusted (`ee do trust workspace grant|revoke|status`); ee asks once on
# first open. User-config references resolve without that decision. Env values
# take exact references only; embedding one inside a longer value is rejected.
#
# User-global env-only entries (env without command) are inert decoration:
# they merge into the server only when a workspace `.ee.toml` supplies the
# command, and drop silently otherwise.
#
# [mcp.proxy]
# enabled = false
#
# [mcp.servers.example]
# transport = "stdio"
# command = "mcp-server"
# args = ["--stdio"]
# env = { EXAMPLE_LOG = "info" }
# cwd = "/path/to/workspace"
#
# MCP secret references follow the same workspace trust rule as agent env:
# stdio `env` accepts exact `secret://<name>` values only, and HTTP `headers`
# accept exact references or one embedded token (`Bearer secret://<name>`).
#
# # For a remote MCP server, replace stdio fields with:
# # [mcp.servers.remote]
# # transport = "streamable_http"
# # url = "https://mcp.example.com/mcp"
# # headers = { Authorization = "Bearer secret://mcp-token" }
# # timeout_ms = 30000
"#;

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

pub(super) const CONFIG_TEMPLATE: &str = r#"# ee configuration — every setting is optional and layered.
# root = false
# indent_style = "spaces"
# indent_size = 4
# wrap_lines = false
# format_on_save = false
#
# [agents]
# enabled = true
# default_agent = "assistant"
#
# [agents.servers.assistant]
# command = "ee-agent-opencode"
# args = []
# env = { OPENCODE_API_KEY = "secret://agent.opencode.OPENCODE_API_KEY" }
#
# [mcp.proxy]
# enabled = true # on by default while agents mode is enabled
#
# [agents.sandbox]
# read = "broad"            # broad | workspace
# network = "deny"          # deny | allow
# on_unavailable = "prompt" # prompt | deny | warn
# [agents.sandbox.terminal] # inherits network/on_unavailable/write_paths
# mode = "granted"          # off | granted | all
# [agents.sandbox.agent_process] # inherits read; defaults network=allow, on_unavailable=deny
# mode = "off"              # set "workspace-write" to sandbox agents
#
# ${VAR} expands in [agents.servers] env at launch; workspace templates require trust.
"#;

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

use super::agent_references::parse_agent_reference;
use super::agent_servers::merge_agent_server;
use super::agents;
use super::agents_settings::{
    AgentsSettings, MAX_AGENT_MAX_CONCURRENT_PROMPTS, MAX_AGENT_REFERENCES, merge_agent_approval,
    merge_sandbox,
};
use super::diff_merge::{DiffSettings, MergeSettings};
use super::discovery::ConfigLayerKind;
use super::init::load_config;
use super::lsp::LspSettings;
use super::mcp::{McpPartialServer, McpServerSettings, McpSettings, merge_mcp_server_onto};
use super::raw::{AgentsToml, EeToml, KeymapToml, McpToml, McpTransportToml, PluginSettingsToml};
use super::rubber_duck::merge_rubber_duck;
use super::workspace_memory::merge_workspace_memory;
use crate::clipboard::{ClipboardBackendKind, ClipboardRouting, DEFAULT_OSC52_MAX_BYTES};
use crate::keymap::{self, KeymapOperation, KeymapSettings, SequenceBinding};
use std::collections::BTreeMap;
#[cfg(any(feature = "agents", test))]
use std::collections::BTreeSet;
use std::path::Path;

use serde_json::Value;
use xi_core_lib::config::Table as XiConfigTable;

// ── Public settings ───────────────────────────────────────────────────────────

/// Line-number display style in the gutter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum NumberStyle {
    /// Hide the line-number gutter entirely.
    None,
    /// Always show the absolute 1-based line number.
    #[default]
    Absolute,
    /// Show distance from cursor; cursor line shows `0`.
    Relative,
    /// Show absolute number on cursor line, relative distance on all others.
    RelativeAbsolute,
}

/// Statusline format variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum StatuslineFormat {
    /// Full statusline: mode, file, modified flag, buffer indicator, position.
    #[default]
    Default,
    /// Minimal: mode + filename + position only (no buffer counter).
    Minimal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum IndentStyle {
    #[default]
    Spaces,
    Tabs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum EndOfLine {
    #[default]
    Lf,
    CrLf,
    Cr,
}

/// Fully resolved editor settings with all defaults applied.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct EditorSettings {
    pub indent_style: IndentStyle,
    /// Number of spaces per indent level (or soft-tab width when `indent_style = spaces`).
    pub indent_size: usize,
    /// Visual width of a hard-tab character.
    pub tab_width: usize,
    pub end_of_line: EndOfLine,
    /// Expected charset, e.g. `"utf-8"`, `"utf-8-bom"`, `"latin1"`.
    pub charset: String,
    pub trim_trailing_whitespace: bool,
    pub insert_final_newline: bool,
    /// Format the buffer (formatter or LSP) before saving.
    pub format_on_save: bool,
    pub auto_indent: bool,
    pub smart_indent: bool,
    // ── Display options ───────────────────────────────────────────────────
    /// How line numbers are displayed in the gutter.
    pub number_style: NumberStyle,
    /// Highlight the column at this position (e.g. 80) when `Some`.  Disabled when `None`.
    pub color_column: Option<usize>,
    /// Show whitespace characters (spaces as `·`, tabs as `→`) in the buffer.
    pub show_visible_whitespace: bool,
    /// Draw indent guides: a vertical rule at each indent level of a line.
    pub indent_guides: bool,
    /// Safety cap for `indent_guides`: a block (function or scope) spanning more
    /// lines than this draws no guides, so huge functions stay quiet.  `0`
    /// disables the cap; rendering also caps the scan at 4096 rows per side.
    pub indent_guides_max_lines: usize,
    /// Minimum number of screen rows to keep between cursor and the top/bottom edge.
    pub scroll_offset: usize,
    /// Soft-wrap long lines instead of truncating at the viewport right edge.
    pub wrap_lines: bool,
    /// Show a sign column to the left of line numbers (used for fold and diagnostic markers).
    pub sign_column: bool,
    /// Highlight the row containing the cursor with a distinct background.
    pub cursor_line: bool,
    /// Statusline layout variant.
    pub statusline_format: StatuslineFormat,
    // ── Clipboard options (frontend only) ─────────────────────────────────
    /// Vim-style `clipboard` routing for plain yank/delete/paste.
    pub clipboard: ClipboardRouting,
    /// Transport preference for the system clipboard.
    pub clipboard_backend: ClipboardBackendKind,
    /// Max raw bytes mirrored through OSC 52, measured before base64.
    pub clipboard_osc52_max_bytes: usize,
    /// Hold the selection briefly on exit so the last yank survives.
    pub clipboard_wait_on_exit: bool,
    /// Effective LSP settings resolved from bundled defaults and ee TOML layers.
    pub lsp: LspSettings,
    /// Resolved keymap overrides layered from `.ee.toml` files.
    pub keymap: KeymapSettings,
    /// Effective agents-mode settings resolved from ee TOML layers.
    pub agents: AgentsSettings,
    /// Effective shared MCP server configuration resolved from ee TOML layers.
    pub mcp: McpSettings,
    /// Effective diff viewer settings from `[diff]`.
    pub diff: DiffSettings,
    /// Effective merge workspace settings from `[merge]`.
    pub merge: MergeSettings,
    /// Effective per-plugin enablement and configuration from `[plugins.<name>]`.
    pub plugins: BTreeMap<String, PluginSettingsToml>,
}

impl Default for EditorSettings {
    fn default() -> Self {
        Self {
            indent_style: IndentStyle::Spaces,
            indent_size: 4,
            tab_width: 4,
            end_of_line: EndOfLine::Lf,
            charset: "utf-8".to_owned(),
            trim_trailing_whitespace: false,
            insert_final_newline: false,
            format_on_save: false,
            auto_indent: true,
            smart_indent: true,
            number_style: NumberStyle::Absolute,
            color_column: None,
            show_visible_whitespace: false,
            indent_guides: false,
            indent_guides_max_lines: 300,
            scroll_offset: 5,
            wrap_lines: false,
            sign_column: true,
            cursor_line: false,
            statusline_format: StatuslineFormat::Default,
            clipboard: ClipboardRouting::default(),
            clipboard_backend: ClipboardBackendKind::default(),
            clipboard_osc52_max_bytes: DEFAULT_OSC52_MAX_BYTES,
            clipboard_wait_on_exit: true,
            lsp: LspSettings::default(),
            keymap: KeymapSettings::default(),
            agents: AgentsSettings::default(),
            mcp: McpSettings::default(),
            diff: DiffSettings::default(),
            merge: MergeSettings::default(),
            plugins: BTreeMap::new(),
        }
    }
}

impl EditorSettings {
    pub(crate) fn to_xi_config_table(&self) -> XiConfigTable {
        let mut table = XiConfigTable::new();
        table.insert("line_ending".into(), Value::String(self.end_of_line.as_xi_string().into()));
        table.insert("tab_size".into(), Value::from(self.indent_size.max(1)));
        table.insert(
            "translate_tabs_to_spaces".into(),
            Value::Bool(matches!(self.indent_style, IndentStyle::Spaces)),
        );
        table.insert("use_tab_stops".into(), Value::Bool(true));
        table.insert("font_face".into(), Value::String(String::from("Noto Mono")));
        table.insert("font_size".into(), Value::from(14.0_f32));
        table.insert("auto_indent".into(), Value::Bool(self.auto_indent));
        table.insert("smart_indent".into(), Value::Bool(self.smart_indent));
        table.insert("scroll_past_end".into(), Value::Bool(false));
        table.insert("wrap_width".into(), Value::from(0));
        table.insert("word_wrap".into(), Value::Bool(self.wrap_lines));
        table.insert("autodetect_whitespace".into(), Value::Bool(true));
        table.insert(
            "surrounding_pairs".into(),
            Value::Array(vec![
                Value::Array(vec![Value::String("\"".into()), Value::String("\"".into())]),
                Value::Array(vec![Value::String("'".into()), Value::String("'".into())]),
                Value::Array(vec![Value::String("{".into()), Value::String("}".into())]),
                Value::Array(vec![Value::String("[".into()), Value::String("]".into())]),
            ]),
        );
        table.insert("save_with_newline".into(), Value::Bool(self.insert_final_newline));
        table.insert("trim_trailing_whitespace".into(), Value::Bool(self.trim_trailing_whitespace));
        table
    }
}

impl EndOfLine {
    fn as_xi_string(self) -> &'static str {
        match self {
            EndOfLine::Lf => "\n",
            EndOfLine::CrLf => "\r\n",
            EndOfLine::Cr => "\r",
        }
    }
}

pub(crate) fn xi_config_tables_for_file(
    file_path: Option<&Path>,
) -> (EditorSettings, XiConfigTable, XiConfigTable) {
    let general = load_config(None);
    let effective = load_config(file_path);
    let general_table = general.to_xi_config_table();
    let effective_table = effective.to_xi_config_table();
    let override_table = diff_xi_config_tables(&general_table, &effective_table);
    (effective, general_table, override_table)
}

pub(crate) fn lsp_config_table_for_file(file_path: Option<&Path>) -> XiConfigTable {
    load_config(file_path).lsp.to_config_table()
}

pub(crate) fn plugins_config_table_for_file(file_path: Option<&Path>) -> XiConfigTable {
    load_config(file_path).plugins_config_table()
}

fn diff_xi_config_tables(base: &XiConfigTable, updated: &XiConfigTable) -> XiConfigTable {
    updated
        .iter()
        .filter_map(|(key, value)| match base.get(key) {
            Some(existing) if existing == value => None,
            _ => Some((key.clone(), value.clone())),
        })
        .collect()
}

/// Apply `EE_CLIPBOARD` / `EE_CLIPBOARD_BACKEND` process-env overrides.
///
/// Env wins over every `.ee.toml` layer. `lookup` is injected so tests can
/// exercise precedence without mutating process-global environment state.
/// Unrecognised values are ignored, matching the tolerant `.ee.toml` parsing.
pub(super) fn apply_clipboard_env(
    settings: &mut EditorSettings,
    lookup: impl Fn(&str) -> Option<String>,
) {
    if let Some(value) = lookup("EE_CLIPBOARD") {
        let (parsed, unknown) = ClipboardRouting::parse(&value);
        for token in unknown {
            eprintln!("ee: warning: unknown EE_CLIPBOARD value `{token}`");
        }
        if let Some(routing) = parsed {
            settings.clipboard = routing;
        }
    }
    if let Some(value) = lookup("EE_CLIPBOARD_BACKEND")
        && let Some(kind) = ClipboardBackendKind::parse(&value)
    {
        settings.clipboard_backend = kind;
    }
}

impl EditorSettings {
    /// Apply any set fields from `patch`, leaving unset fields unchanged.
    pub(super) fn merge_toml(&mut self, patch: &EeToml, kind: ConfigLayerKind) {
        if let Some(s) = &patch.indent_style {
            match s.to_lowercase().as_str() {
                "spaces" | "space" => self.indent_style = IndentStyle::Spaces,
                "tabs" | "tab" => self.indent_style = IndentStyle::Tabs,
                _ => {}
            }
        }
        if let Some(v) = patch.indent_size {
            self.indent_size = v;
        }
        if let Some(v) = patch.tab_width {
            self.tab_width = v;
        }
        if let Some(s) = &patch.end_of_line {
            match s.to_lowercase().as_str() {
                "lf" => self.end_of_line = EndOfLine::Lf,
                "crlf" => self.end_of_line = EndOfLine::CrLf,
                "cr" => self.end_of_line = EndOfLine::Cr,
                _ => {}
            }
        }
        if let Some(v) = &patch.charset {
            self.charset = v.clone();
        }
        if let Some(v) = patch.trim_trailing_whitespace {
            self.trim_trailing_whitespace = v;
        }
        if let Some(v) = patch.insert_final_newline {
            self.insert_final_newline = v;
        }
        if let Some(v) = patch.format_on_save {
            self.format_on_save = v;
        }
        if let Some(v) = patch.auto_indent {
            self.auto_indent = v;
        }
        if let Some(v) = patch.smart_indent {
            self.smart_indent = v;
        }
        if let Some(s) = &patch.number_style {
            match s.to_lowercase().as_str() {
                "none" | "hidden" => self.number_style = NumberStyle::None,
                "absolute" => self.number_style = NumberStyle::Absolute,
                "relative" => self.number_style = NumberStyle::Relative,
                "relative_absolute" | "relativenumber" => {
                    self.number_style = NumberStyle::RelativeAbsolute;
                }
                _ => {}
            }
        }
        if let Some(v) = patch.color_column {
            self.color_column = if v == 0 { None } else { Some(v) };
        }
        if let Some(v) = patch.show_visible_whitespace {
            self.show_visible_whitespace = v;
        }
        if let Some(v) = patch.indent_guides {
            self.indent_guides = v;
        }
        if let Some(v) = patch.indent_guides_max_lines {
            self.indent_guides_max_lines = v;
        }
        if let Some(v) = patch.scroll_offset {
            self.scroll_offset = v;
        }
        if let Some(v) = patch.wrap_lines {
            self.wrap_lines = v;
        }
        if let Some(v) = patch.sign_column {
            self.sign_column = v;
        }
        if let Some(v) = patch.cursor_line {
            self.cursor_line = v;
        }
        if let Some(s) = &patch.statusline_format {
            match s.to_lowercase().as_str() {
                "default" => self.statusline_format = StatuslineFormat::Default,
                "minimal" => self.statusline_format = StatuslineFormat::Minimal,
                _ => {}
            }
        }
        if let Some(value) = &patch.clipboard {
            let (parsed, unknown) = ClipboardRouting::parse(value);
            for token in unknown {
                eprintln!("ee: warning: unknown clipboard value `{token}`");
            }
            // An unrecognised value keeps the current routing instead of
            // silently downgrading it to `off`.
            if let Some(routing) = parsed {
                self.clipboard = routing;
            }
        }
        if let Some(value) = &patch.clipboard_backend {
            match ClipboardBackendKind::parse(value) {
                Some(kind) => self.clipboard_backend = kind,
                None => eprintln!("ee: warning: unknown clipboard_backend `{value}`"),
            }
        }
        if let Some(v) = patch.clipboard_osc52_max_bytes {
            self.clipboard_osc52_max_bytes = v;
        }
        if let Some(v) = patch.clipboard_wait_on_exit {
            self.clipboard_wait_on_exit = v;
        }
        if let Some(keymap) = &patch.keymap {
            self.merge_keymap_toml(keymap);
        }
        if let Some(agents) = &patch.agents {
            self.merge_agents_toml(agents, kind);
        }
        if let Some(mcp) = &patch.mcp {
            self.merge_mcp_toml(mcp, kind);
        }
        if let Some(diff) = &patch.diff {
            self.diff.merge_toml(diff);
        }
        if let Some(merge) = &patch.merge {
            self.merge.merge_toml(merge);
        }
        for (name, patch) in &patch.plugins {
            let plugin = self.plugins.entry(name.clone()).or_default();
            if let Some(enabled) = patch.enabled {
                plugin.enabled = Some(enabled);
            }
            if let Some(config) = &patch.config {
                match &mut plugin.config {
                    Some(existing) => ee_plugin_runtime::config::merge_into(existing, config),
                    None => plugin.config = Some(config.clone()),
                }
            }
        }
    }

    pub(crate) fn plugins_config_table(&self) -> XiConfigTable {
        let mut table = XiConfigTable::new();
        for (name, settings) in &self.plugins {
            let mut entry = serde_json::Map::new();
            if let Some(enabled) = settings.enabled {
                entry.insert(String::from("enabled"), Value::Bool(enabled));
            }
            if let Some(config) = &settings.config {
                entry.insert(String::from("config"), config.clone());
            }
            table.insert(name.clone(), Value::Object(entry));
        }
        table
    }

    fn merge_keymap_toml(&mut self, patch: &KeymapToml) {
        if let Some(inherit_defaults) = patch.inherit_defaults {
            self.keymap.inherit_defaults = inherit_defaults;
        }
        if let Some(sequence_timeout_ms) = patch.sequence_timeout_ms {
            self.keymap.sequence_timeout_ms = sequence_timeout_ms;
        }

        for entry in &patch.unbind {
            match keymap::parse_binding_spec(&entry.mode, &entry.key, entry.prefix.as_deref()) {
                Ok(binding) => self.keymap.operations.push(KeymapOperation::Unbind(binding)),
                Err(err) => {
                    eprintln!(
                        "ee: warning: invalid keymap unbind ({}, {}): {err}",
                        entry.mode, entry.key
                    );
                }
            }
        }

        for entry in &patch.bindings {
            let binding = match keymap::parse_binding_spec(
                &entry.mode,
                &entry.key,
                entry.prefix.as_deref(),
            ) {
                Ok(binding) => binding,
                Err(err) => {
                    eprintln!(
                        "ee: warning: invalid keymap binding ({}, {}): {err}",
                        entry.mode, entry.key
                    );
                    continue;
                }
            };
            let action = match keymap::parse_action_spec(&entry.action) {
                Ok(action) => action,
                Err(err) => {
                    eprintln!(
                        "ee: warning: invalid keymap action ({}, {}): {err}",
                        entry.mode, entry.action
                    );
                    continue;
                }
            };
            self.keymap.operations.push(KeymapOperation::Bind { binding, action });
        }

        for entry in &patch.sequence_bindings {
            let mode = match keymap::parse_binding_mode(&entry.mode) {
                Ok(mode) => mode,
                Err(err) => {
                    eprintln!("ee: warning: invalid keymap sequence mode ({}): {err}", entry.mode);
                    continue;
                }
            };
            let sequence = match keymap::parse_key_sequence_spec(&entry.keys) {
                Ok(sequence) => sequence,
                Err(err) => {
                    eprintln!("ee: warning: invalid keymap sequence ({:?}): {err}", entry.keys);
                    continue;
                }
            };
            let action = match keymap::parse_action_spec(&entry.action) {
                Ok(action) => action,
                Err(err) => {
                    eprintln!(
                        "ee: warning: invalid keymap sequence action ({}, {}): {err}",
                        entry.mode, entry.action
                    );
                    continue;
                }
            };
            let description = entry.description.clone().unwrap_or_else(|| entry.action.clone());
            self.keymap.sequence_bindings.push(SequenceBinding {
                mode,
                sequence,
                action,
                description,
            });
        }
    }

    fn merge_agents_toml(&mut self, patch: &AgentsToml, kind: ConfigLayerKind) {
        if let Some(enabled) = patch.enabled {
            self.agents.enabled = enabled;
        }
        if let Some(default_agent) = &patch.default_agent {
            self.agents.default_agent = Some(default_agent.clone());
        }
        if let Some(limit) = patch.max_concurrent_prompts {
            if (1..=MAX_AGENT_MAX_CONCURRENT_PROMPTS).contains(&limit) {
                self.agents.max_concurrent_prompts = limit;
            } else {
                eprintln!(
                    "ee: warning: agents.max_concurrent_prompts must be between 1 and {MAX_AGENT_MAX_CONCURRENT_PROMPTS}; keeping {}",
                    self.agents.max_concurrent_prompts
                );
            }
        }
        if let Some(modes) = &patch.read_only_modes {
            let requested = modes
                .iter()
                .map(|mode| mode.trim())
                .filter(|mode| !mode.is_empty())
                .map(str::to_owned);
            if kind.is_host_global() {
                // Host-global config owns the whole read-only set.
                self.agents.read_only_modes.clear();
                self.agents.read_only_modes.extend(requested);
            } else {
                // Repository layers may only add read-only modes; removing one
                // would silently widen trusted-write auto-approval.
                self.agents.read_only_modes.extend(requested);
            }
        }
        if let Some(rubber_duck) = &patch.rubber_duck {
            match merge_rubber_duck(&self.agents.rubber_duck, rubber_duck) {
                Ok(resolved) => self.agents.rubber_duck = resolved,
                Err(error) => eprintln!("ee: warning: invalid agents.rubber_duck: {error}"),
            }
        }
        if let Some(workspace_memory) = &patch.workspace_memory {
            merge_workspace_memory(&mut self.agents.workspace_memory, workspace_memory);
        }
        if let Some(sandbox) = &patch.sandbox {
            merge_sandbox(&mut self.agents.sandbox, sandbox, kind);
        }
        if let Some(approval) = &patch.approval {
            merge_agent_approval(&mut self.agents.approval, approval, kind);
        }
        if let Some(mode) = &patch.remote_permission_mode {
            let normalized = mode.trim().to_ascii_lowercase();
            // Repository layers may narrow (`rules`/`deny`) but must never
            // widen the host's posture back to `ask`.
            if kind.is_host_global() || matches!(normalized.as_str(), "rules" | "deny") {
                self.agents.remote_permission_mode = Some(normalized);
            } else {
                eprintln!(
                    "ee: warning: {kind} agents.remote_permission_mode may only narrow to rules or deny; ignoring layer",
                    kind = kind.label()
                );
            }
        }
        if let Some(enabled) = patch.worktree_isolation {
            if kind.is_host_global() {
                self.agents.worktree_isolation = Some(enabled);
            } else {
                eprintln!(
                    "ee: warning: {kind} agents.worktree_isolation is host-global only; ignoring layer",
                    kind = kind.label()
                );
            }
        }
        if let Some(keep) = patch.keep_worktrees {
            if kind.is_host_global() {
                self.agents.keep_worktrees = Some(keep);
            } else {
                eprintln!(
                    "ee: warning: {kind} agents.keep_worktrees is host-global only; ignoring layer",
                    kind = kind.label()
                );
            }
        }
        if let Some(permissions) = &patch.permissions {
            // Host-global config owns the full ruleset. Repository layers may
            // only add deny rules: allowing or asking from a checked-in file
            // would let the repository widen external-agent authority. Deny
            // rules merge on top of host-global rules instead of replacing
            // them, so a repo can never silently drop a host deny or allow.
            if kind.is_host_global() {
                self.agents.permissions = Some(permissions.clone());
            } else if permissions_are_deny_only(permissions) {
                match merge_permission_layers(self.agents.permissions.as_ref(), permissions) {
                    Ok(merged) => self.agents.permissions = Some(merged),
                    Err(error) => eprintln!(
                        "ee: warning: {kind} agents.permissions could not be merged: {error}; keeping host-global rules",
                        kind = kind.label()
                    ),
                }
            } else {
                eprintln!(
                    "ee: warning: {kind} agents.permissions may only deny; ignoring layer",
                    kind = kind.label()
                );
            }
        }
        for (id, server) in &patch.servers {
            if !kind.is_host_global() {
                self.agents.workspace_servers.insert(id.clone());
            }
            let existing = self.agents.servers.get(id);
            match merge_agent_server(id, server, existing, kind) {
                Ok(resolved) => {
                    self.agents.servers.insert(id.clone(), resolved);
                }
                Err(err) => eprintln!("ee: warning: invalid agents server `{id}`: {err}"),
            }
        }
        if let Some(references) = &patch.references {
            for (name, value) in references {
                if !kind.is_host_global() {
                    self.agents.workspace_references.insert(name.clone());
                }
                if !self.agents.references.contains_key(name)
                    && self.agents.references.len() >= MAX_AGENT_REFERENCES
                {
                    eprintln!(
                        "ee: warning: agents.references exceeds {MAX_AGENT_REFERENCES} entries; ignoring `{name}`"
                    );
                    continue;
                }
                match parse_agent_reference(name, value) {
                    Ok(reference) => {
                        self.agents.references.insert(name.clone(), reference);
                    }
                    Err(error) => {
                        eprintln!("ee: warning: invalid agents.references `{name}`: {error}")
                    }
                }
            }
        }
    }

    pub(super) fn finalize_agents(&mut self) {
        // Disabled servers stay merged until every layer has had a chance to
        // re-enable them; drop them once the merged view is final.
        self.mcp.prune_disabled();
        // Server ids that must resolve to a runnable entry; dropping one of
        // these is a real misconfiguration worth warning about.
        let mut referenced = self.agents.default_agent.iter().cloned().collect::<BTreeSet<_>>();
        if let Some(agent_id) = self.agents.rubber_duck.target.agent_id() {
            referenced.insert(agent_id.to_string());
        }
        for id in agents::remove_incomplete_servers(
            self.agents.enabled,
            &referenced,
            &mut self.agents.servers,
        ) {
            eprintln!(
                "ee: warning: invalid agents server `{id}`: agent server command must not be empty"
            );
        }
        #[cfg(any(feature = "agents", test))]
        {
            let agent_ids = self.agents.servers.keys().cloned().collect::<BTreeSet<_>>();
            match self.agents.rubber_duck.resolve_backend_policy(&agent_ids) {
                Ok(resolved) if resolved.unavailable.is_some() => eprintln!(
                    "ee: warning: configured rubber duck backend is unavailable; ordinary agent operation remains enabled"
                ),
                Ok(_) => {}
                Err(error) => eprintln!("ee: warning: invalid agents.rubber_duck: {error}"),
            }
        }
        // Default-on policy: agents mode implies the ee MCP proxy unless the
        // user configured `[mcp.proxy]` explicitly.
        if self.agents.enabled && !self.mcp.proxy_explicit {
            self.mcp.proxy.enabled = true;
        }
    }

    pub(super) fn merge_mcp_toml(&mut self, patch: &McpToml, kind: ConfigLayerKind) {
        if let Some(proxy) = &patch.proxy {
            self.mcp.proxy_explicit = true;
            if let Some(enabled) = proxy.enabled {
                self.mcp.proxy.enabled = enabled;
            }
        }
        for (id, server) in &patch.servers {
            if !kind.is_host_global() {
                self.mcp.workspace_servers.insert(id.clone());
            }
            match server.enabled {
                Some(false) => {
                    self.mcp.disabled.insert(id.clone());
                }
                Some(true) => {
                    self.mcp.disabled.remove(id);
                }
                None => {}
            }
            if let Some(existing) = self.mcp.servers.get(id) {
                let transport_matches = matches!(
                    (existing, server.transport),
                    (McpServerSettings::Stdio { .. }, McpTransportToml::Stdio)
                        | (
                            McpServerSettings::StreamableHttp { .. },
                            McpTransportToml::StreamableHttp
                        )
                );
                if transport_matches {
                    match merge_mcp_server_onto(id, existing.clone(), server, kind) {
                        Ok(resolved) => {
                            self.mcp.servers.insert(id.clone(), resolved);
                            self.mcp.partial.remove(id);
                            continue;
                        }
                        Err(error) => {
                            eprintln!("ee: warning: invalid mcp server `{id}`: {error}");
                            continue;
                        }
                    }
                }
                // A higher-priority layer declaring a different transport
                // redefines the server: the lower layer's resolved entry must
                // not stay effective while this layer is only a partial patch.
                self.mcp.servers.remove(id);
            }
            let mut partial = self
                .mcp
                .partial
                .remove(id)
                .unwrap_or_else(|| McpPartialServer::new(server.transport));
            if let Err(error) = partial.overlay(id, server, kind) {
                eprintln!("ee: warning: invalid mcp server `{id}`: {error}");
                continue;
            }
            if !partial.is_complete() {
                // Split-layer patch waiting for a higher-priority layer to
                // supply the transport-required field; stays inert.
                self.mcp.partial.insert(id.clone(), partial);
                continue;
            }
            match partial.resolve(id) {
                Ok(resolved) => {
                    self.mcp.servers.insert(id.clone(), resolved);
                }
                Err(error) => eprintln!("ee: warning: invalid mcp server `{id}`: {error}"),
            }
        }
    }
}

/// Merges a deny-only repository permission layer onto the accumulated
/// host-global ruleset. Every accepted shape is normalized to the explicit
/// `[{ action, resource, effect }]` array form so host allows/asks survive and
/// the new deny rules still win at evaluation time.
fn merge_permission_layers(existing: Option<&Value>, deny_only: &Value) -> Result<Value, String> {
    let mut entries = Vec::new();
    if let Some(existing) = existing {
        normalize_permission_value(existing, &mut entries)?;
    }
    normalize_permission_value(deny_only, &mut entries)?;
    Ok(Value::Array(entries))
}

fn normalize_permission_value(value: &Value, entries: &mut Vec<Value>) -> Result<(), String> {
    match value {
        Value::String(effect) => {
            entries.push(permission_entry("*", "*", effect));
            Ok(())
        }
        Value::Object(map) => {
            for (action, entry) in map {
                match entry {
                    Value::String(effect) => entries.push(permission_entry(action, "*", effect)),
                    Value::Object(resources) => {
                        for (resource, effect) in resources {
                            let effect = effect.as_str().ok_or_else(|| {
                                format!(
                                    "permission rule {action:?}.{resource:?} must be a string effect"
                                )
                            })?;
                            entries.push(permission_entry(action, resource, effect));
                        }
                    }
                    _ => {
                        return Err(format!(
                            "permission rule {action:?} must be an effect string or a resource table"
                        ));
                    }
                }
            }
            Ok(())
        }
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                let object = item
                    .as_object()
                    .ok_or_else(|| format!("permission rule {index} must be a table"))?;
                let action = object
                    .get("action")
                    .and_then(Value::as_str)
                    .ok_or_else(|| format!("permission rule {index} needs an action"))?;
                let resource = object.get("resource").and_then(Value::as_str).unwrap_or("*");
                let effect = object
                    .get("effect")
                    .and_then(Value::as_str)
                    .ok_or_else(|| format!("permission rule {index} needs an effect"))?;
                entries.push(permission_entry(action, resource, effect));
            }
            Ok(())
        }
        _ => Err(String::from("permission rules must be an effect string, table, or array")),
    }
}

fn permission_entry(action: &str, resource: &str, effect: &str) -> Value {
    serde_json::json!({ "action": action, "resource": resource, "effect": effect })
}

/// Whether a raw `[agents.permissions]` value contains only deny effects.
///
/// Repository layers use this to prevent a checked-in config from granting
/// external agents permission. Unknown shapes return `false` (fail closed).
fn permissions_are_deny_only(value: &Value) -> bool {
    match value {
        Value::String(effect) => effect == "deny",
        Value::Object(map) => map.values().all(|entry| match entry {
            Value::String(effect) => effect == "deny",
            Value::Object(resources) => {
                resources.values().all(|effect| effect.as_str() == Some("deny"))
            }
            _ => false,
        }),
        Value::Array(items) => {
            items.iter().all(|item| item.get("effect").and_then(Value::as_str) == Some("deny"))
        }
        _ => false,
    }
}

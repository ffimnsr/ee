//! Rules-document format: parse, version-upgrade, and serialize the
//! `[rules]` section content of the unified per-workspace trust document.
//! Pure text/TOML transforms; all file IO lives in `store_layout`.

use std::collections::BTreeSet;
use std::time::SystemTime;

use serde::Serialize;

use super::rules::{
    RawAcpPermissionRule, RawCommandRule, RawFilesystemRule, RawMcpReadProfileRule, RawMcpReadRule,
    RawMcpRule, RawNetworkRule, RawProfileRule, RawReadPathRule, RawToolRule, RawWriteRule,
    validate_rule_id,
};
use super::store::{
    CategoryDefaultRule, ManagedTrustDocument, RuleState, ToolDefaultRule, TrustStoreDocument,
};
use super::{FallbackEffect, TrustCategory, TrustRule, TrustStoreError, WorkspaceIdentity};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawRuleTemplate {
    pub(crate) rule_id: String,
    pub(crate) template_id: String,
}

/// Current rules-section schema version; the unified document injects it
/// synthetically when parsing a section, so live sections never carry one.
pub(crate) const TRUST_SCHEMA_VERSION: u64 = 2;
const LEGACY_TRUST_SCHEMA_VERSION: u64 = 1;

const V1_DOCUMENT_KEYS: [&str; 10] = [
    "schema_version",
    "workspace",
    "policy",
    "command_allow",
    "mcp_allow",
    "read_path_allow",
    "mcp_read_allow",
    "mcp_read_profile_allow",
    "profile_allow",
    "write_allow",
];

const DOCUMENT_KEYS: [&str; 18] = [
    "schema_version",
    "workspace",
    "policy",
    "command_rules",
    "mcp_rules",
    "read_path_rules",
    "mcp_read_rules",
    "mcp_read_profile_rules",
    "profile_rules",
    "acp_permission_rules",
    "write_rules",
    "network_rules",
    "filesystem_rules",
    "tool_rules",
    "tool_defaults",
    "category_defaults",
    "rule_templates",
    "rule_states",
];

/// Keys allowed inside the unified document's `[rules]` section: the legacy
/// document shape without the synthetic schema version and workspace identity.
const SECTION_KEYS: [&str; 16] = [
    "policy",
    "command_rules",
    "mcp_rules",
    "read_path_rules",
    "mcp_read_rules",
    "mcp_read_profile_rules",
    "profile_rules",
    "acp_permission_rules",
    "write_rules",
    "network_rules",
    "filesystem_rules",
    "tool_rules",
    "tool_defaults",
    "category_defaults",
    "rule_templates",
    "rule_states",
];

fn parse_toml(text: &str) -> Result<toml::Value, TrustStoreError> {
    toml::from_str(text).map_err(|error| {
        TrustStoreError::ParseFailure(format!("invalid trust store TOML: {error}"))
    })
}

pub(crate) fn document_version(text: &str) -> Result<u64, TrustStoreError> {
    let value = parse_toml(text)?;
    let version = value
        .as_table()
        .and_then(|table| table.get("schema_version"))
        .and_then(toml::Value::as_integer)
        .ok_or_else(|| TrustStoreError::ValidationFailure("missing schema_version".into()))?;
    u64::try_from(version)
        .map_err(|_| TrustStoreError::ValidationFailure("invalid schema_version".into()))
}

pub(crate) fn migrate_v1(
    text: &str,
    expected: WorkspaceIdentity,
) -> Result<ManagedTrustDocument, TrustStoreError> {
    let mut value = parse_toml(text)?;
    let table = value
        .as_table_mut()
        .ok_or_else(|| TrustStoreError::ParseFailure("trust store must be a TOML table".into()))?;
    for key in table.keys() {
        if !V1_DOCUMENT_KEYS.contains(&key.as_str()) {
            return Err(TrustStoreError::ValidationFailure(format!(
                "unknown or mixed version 1 field: {key}"
            )));
        }
    }
    if table.get("schema_version").and_then(toml::Value::as_integer)
        != Some(LEGACY_TRUST_SCHEMA_VERSION as i64)
    {
        return Err(TrustStoreError::UnsupportedSchemaVersion(document_version(text)?));
    }
    for (old, new) in [
        ("command_allow", "command_rules"),
        ("mcp_allow", "mcp_rules"),
        ("read_path_allow", "read_path_rules"),
        ("mcp_read_allow", "mcp_read_rules"),
        ("mcp_read_profile_allow", "mcp_read_profile_rules"),
        ("profile_allow", "profile_rules"),
        ("write_allow", "write_rules"),
    ] {
        if let Some(mut entries) = table.remove(old) {
            let array = entries.as_array_mut().ok_or_else(|| {
                TrustStoreError::ValidationFailure(format!("{old} must be an array of tables"))
            })?;
            for entry in array {
                let entry = entry.as_table_mut().ok_or_else(|| {
                    TrustStoreError::ValidationFailure(format!("{old} must contain tables"))
                })?;
                entry.insert("effect".into(), toml::Value::String("allow".into()));
            }
            table.insert(new.into(), entries);
        }
    }
    let policy = table
        .get_mut("policy")
        .and_then(toml::Value::as_table_mut)
        .ok_or_else(|| TrustStoreError::ValidationFailure("missing [policy] table".into()))?;
    if policy.len() != 1 || !policy.contains_key("workspace_enabled") {
        return Err(TrustStoreError::ValidationFailure(
            "version 1 [policy] must contain exactly workspace_enabled".into(),
        ));
    }
    policy.clear();
    policy.insert("global_default".into(), toml::Value::String("confirm".into()));
    table.insert("schema_version".into(), toml::Value::Integer(TRUST_SCHEMA_VERSION as i64));

    let candidate = toml::to_string(&value).map_err(|error| {
        TrustStoreError::ValidationFailure(format!(
            "cannot serialize migrated trust store: {error}"
        ))
    })?;
    let document = parse_managed_document(&candidate, expected)?;
    Ok(document)
}

pub(crate) fn parse_managed_document(
    text: &str,
    expected: WorkspaceIdentity,
) -> Result<ManagedTrustDocument, TrustStoreError> {
    let value = parse_toml(text)?;
    let table = value
        .as_table()
        .ok_or_else(|| TrustStoreError::ParseFailure("trust store must be a TOML table".into()))?;
    for key in table.keys() {
        if !DOCUMENT_KEYS.contains(&key.as_str()) {
            return Err(TrustStoreError::ValidationFailure(format!(
                "unknown or mixed version 2 field: {key}"
            )));
        }
    }
    let version = document_version(text)?;
    if version != TRUST_SCHEMA_VERSION {
        return Err(TrustStoreError::UnsupportedSchemaVersion(version));
    }
    let workspace_table = table
        .get("workspace")
        .and_then(toml::Value::as_table)
        .ok_or_else(|| TrustStoreError::ValidationFailure("missing [workspace] table".into()))?;
    if workspace_table.len() != 1 || !workspace_table.contains_key("identity") {
        return Err(TrustStoreError::ValidationFailure(
            "[workspace] must contain exactly identity".into(),
        ));
    }
    let identity_text =
        workspace_table.get("identity").and_then(toml::Value::as_str).ok_or_else(|| {
            TrustStoreError::ValidationFailure("workspace.identity must be a string".into())
        })?;
    let identity = WorkspaceIdentity::parse(identity_text).map_err(|error| {
        TrustStoreError::ValidationFailure(format!("invalid workspace identity: {error}"))
    })?;
    if identity != expected {
        return Err(TrustStoreError::IdentityMismatch);
    }
    parse_managed_table(table, expected, true)
}

/// Parses one unified-document `[rules]` section directly, without composing a
/// synthetic legacy envelope. The section never carries its own schema version
/// or workspace identity.
///
/// Older unified documents persisted `workspace_enabled` inside `[rules.policy]`
/// before the gate moved to `[decision]`; accept and ignore it so those stores
/// keep loading. New writes emit only `global_default`.
pub(crate) fn parse_managed_section(
    section: &toml::Value,
    expected: WorkspaceIdentity,
) -> Result<ManagedTrustDocument, TrustStoreError> {
    let table = section.as_table().ok_or_else(|| {
        TrustStoreError::ParseFailure("rules section must be a TOML table".into())
    })?;
    for key in table.keys() {
        if !SECTION_KEYS.contains(&key.as_str()) {
            return Err(TrustStoreError::ValidationFailure(format!(
                "unknown rules-section field: {key}"
            )));
        }
    }
    parse_managed_table(table, expected, true)
}

fn parse_managed_table(
    table: &toml::Table,
    identity: WorkspaceIdentity,
    allow_legacy_workspace_enabled: bool,
) -> Result<ManagedTrustDocument, TrustStoreError> {
    let policy_table = table
        .get("policy")
        .and_then(toml::Value::as_table)
        .ok_or_else(|| TrustStoreError::ValidationFailure("missing [policy] table".into()))?;
    let mut allowed_policy = vec!["global_default"];
    if allow_legacy_workspace_enabled {
        allowed_policy.push("workspace_enabled");
    }
    if policy_table.keys().any(|key| !allowed_policy.contains(&key.as_str()))
        || !policy_table.contains_key("global_default")
    {
        return Err(TrustStoreError::ValidationFailure(
            "[policy] must contain exactly global_default".into(),
        ));
    }
    let global_default: FallbackEffect = policy_table
        .get("global_default")
        .cloned()
        .ok_or_else(|| TrustStoreError::ValidationFailure("missing global_default".into()))?
        .try_into()
        .map_err(|error| TrustStoreError::ValidationFailure(format!("invalid default: {error}")))?;

    let mut rules = Vec::new();
    parse_rules(table, "command_rules", &mut rules, |raw| {
        super::rules::CommandRule::from_raw(raw, identity).map(TrustRule::Command)
    })?;
    parse_rules(table, "mcp_rules", &mut rules, |raw| TrustRule::from_raw_mcp(raw, identity))?;
    parse_rules(table, "read_path_rules", &mut rules, |raw| {
        super::rules::ReadPathRule::from_raw(raw, identity).map(TrustRule::ReadPath)
    })?;
    parse_rules(table, "mcp_read_rules", &mut rules, |raw| {
        super::rules::McpReadRule::from_raw(raw, identity).map(TrustRule::McpRead)
    })?;
    parse_rules(table, "mcp_read_profile_rules", &mut rules, |raw| {
        super::rules::McpReadProfileRule::from_raw(raw, identity).map(TrustRule::McpReadProfile)
    })?;
    parse_rules(table, "profile_rules", &mut rules, |raw| {
        super::rules::ProfileRule::from_raw(raw, identity).map(TrustRule::Profile)
    })?;
    parse_rules(table, "acp_permission_rules", &mut rules, |raw| {
        super::rules::AcpPermissionRule::from_raw(raw, identity).map(TrustRule::AcpPermission)
    })?;
    parse_rules(table, "write_rules", &mut rules, |raw| {
        super::rules::WriteRule::from_raw(raw, identity).map(TrustRule::Write)
    })?;
    parse_rules(table, "network_rules", &mut rules, |raw| {
        super::rules::NetworkRule::from_raw(raw, identity).map(TrustRule::Network)
    })?;
    parse_rules(table, "filesystem_rules", &mut rules, |raw| {
        super::rules::FilesystemRule::from_raw(raw, identity)
            .map(super::rules::FilesystemRule::into_trust_rule)
    })?;
    parse_rules(table, "tool_rules", &mut rules, |raw| {
        super::rules::ToolRule::from_raw(raw, identity).map(super::rules::ToolRule::into_trust_rule)
    })?;

    let mut templated_ids = BTreeSet::new();
    for entry in rule_entries(table, "rule_templates")? {
        let raw: RawRuleTemplate = entry.clone().try_into().map_err(|error| {
            TrustStoreError::ValidationFailure(format!("invalid rule template: {error}"))
        })?;
        validate_rule_id(&raw.rule_id).map_err(TrustStoreError::ValidationFailure)?;
        if raw.template_id.is_empty()
            || raw.template_id.chars().any(char::is_control)
            || !templated_ids.insert(raw.rule_id.clone())
        {
            return Err(TrustStoreError::ValidationFailure(
                "rule template must have unique rule_id and non-empty template_id".into(),
            ));
        }
        let position = rules.iter().position(|rule| rule.id() == raw.rule_id).ok_or_else(|| {
            TrustStoreError::ValidationFailure("rule template references unknown rule id".into())
        })?;
        let rule = rules.remove(position);
        rules.insert(
            position,
            TrustRule::with_template(raw.template_id, rule)
                .map_err(TrustStoreError::ValidationFailure)?,
        );
    }

    let mut ids = BTreeSet::new();
    for rule in &rules {
        validate_rule_id(rule.id()).map_err(TrustStoreError::ValidationFailure)?;
        if !ids.insert(rule.id().to_string()) {
            return Err(TrustStoreError::ValidationFailure("duplicate rule id".into()));
        }
    }

    let mut tool_defaults = Vec::new();
    let mut tools = BTreeSet::new();
    for entry in rule_entries(table, "tool_defaults")? {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct RawToolDefault {
            tool: String,
            effect: FallbackEffect,
        }
        let raw: RawToolDefault = entry.clone().try_into().map_err(|error| {
            TrustStoreError::ValidationFailure(format!("invalid tool default: {error}"))
        })?;
        validate_tool_default(&raw.tool).map_err(TrustStoreError::ValidationFailure)?;
        if !tools.insert(raw.tool.clone()) {
            return Err(TrustStoreError::ValidationFailure(
                "tool default must have unique tool".into(),
            ));
        }
        tool_defaults.push(ToolDefaultRule { tool: raw.tool, effect: raw.effect });
    }
    tool_defaults.sort_by(|left, right| left.tool.cmp(&right.tool));

    let mut category_defaults = Vec::new();
    let mut categories = BTreeSet::new();
    for entry in rule_entries(table, "category_defaults")? {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct RawCategoryDefault {
            category: TrustCategory,
            effect: FallbackEffect,
        }
        let raw: RawCategoryDefault = entry.clone().try_into().map_err(|error| {
            TrustStoreError::ValidationFailure(format!("invalid category default: {error}"))
        })?;
        if matches!(raw.category, TrustCategory::Unknown | TrustCategory::Any)
            || !categories.insert(raw.category)
        {
            return Err(TrustStoreError::ValidationFailure(
                "category default must have unique known category".into(),
            ));
        }
        category_defaults.push(CategoryDefaultRule { category: raw.category, effect: raw.effect });
    }
    category_defaults.sort_by_key(|rule| rule.category);

    let mut rule_states = Vec::new();
    let mut state_ids = BTreeSet::new();
    for entry in rule_entries(table, "rule_states")? {
        let state: RuleState = entry.clone().try_into().map_err(|error| {
            TrustStoreError::ValidationFailure(format!("invalid rule state: {error}"))
        })?;
        validate_rule_id(&state.rule_id).map_err(TrustStoreError::ValidationFailure)?;
        if !state_ids.insert(state.rule_id.clone()) {
            return Err(TrustStoreError::ValidationFailure("duplicate rule state id".into()));
        }
        if !rules.iter().any(|rule| rule.id() == state.rule_id) {
            return Err(TrustStoreError::ValidationFailure(
                "rule state references unknown rule id".into(),
            ));
        }
        if state.created_at.is_empty()
            || state.created_at.len() > 64
            || state.source.is_empty()
            || state.source.len() > 128
            || state.created_at.chars().chain(state.source.chars()).any(char::is_control)
        {
            return Err(TrustStoreError::ValidationFailure(
                "rule state metadata must be bounded and control-free".into(),
            ));
        }
        rule_states.push(state);
    }
    rule_states.sort_by(|left, right| left.rule_id.cmp(&right.rule_id));

    Ok(ManagedTrustDocument {
        document: TrustStoreDocument {
            workspace: identity,
            // The workspace gate is derived from the `[decision]` section at
            // runtime; the rules section never persists it.
            workspace_enabled: false,
            rules,
            tool_defaults,
            category_defaults,
            global_default,
        },
        rule_states,
    })
}

const KNOWN_NATIVE_TOOL_DEFAULTS: [&str; 12] = [
    "terminal",
    "read",
    "write",
    "filesystem",
    "network",
    "fs/read_text_file",
    "fs/write_text_file",
    "fs/write_text_file_batch",
    "fs/create_directory",
    "fs/delete_path",
    "fs/copy_path",
    "fs/move_path",
];

fn validate_tool_default(tool: &str) -> Result<(), String> {
    if KNOWN_NATIVE_TOOL_DEFAULTS.contains(&tool) {
        return Ok(());
    }
    let Some(rest) = tool.strip_prefix("mcp:") else {
        return Err(format!("unknown native tool default: {tool}"));
    };
    let Some((server, mcp_tool)) = rest.split_once(':') else {
        return Err("MCP tool default must use mcp:<server>:<tool>".into());
    };
    if server.is_empty()
        || mcp_tool.is_empty()
        || server.contains(':')
        || mcp_tool.contains(':')
        || server.chars().any(char::is_control)
        || mcp_tool.chars().any(char::is_control)
    {
        return Err("MCP tool default must contain exact non-empty server and tool".into());
    }
    Ok(())
}

fn parse_rules<R, F>(
    table: &toml::Table,
    key: &str,
    rules: &mut Vec<TrustRule>,
    convert: F,
) -> Result<(), TrustStoreError>
where
    R: serde::de::DeserializeOwned,
    F: Fn(R) -> Result<TrustRule, String>,
{
    for entry in rule_entries(table, key)? {
        let raw: R = entry.clone().try_into().map_err(|error| {
            TrustStoreError::ValidationFailure(format!("invalid {key} entry: {error}"))
        })?;
        rules.push(convert(raw).map_err(|error| {
            TrustStoreError::ValidationFailure(format!("invalid {key} entry: {error}"))
        })?);
    }
    Ok(())
}

fn rule_entries<'a>(
    table: &'a toml::Table,
    key: &str,
) -> Result<&'a [toml::Value], TrustStoreError> {
    match table.get(key) {
        None => Ok(&[]),
        Some(toml::Value::Array(entries)) => Ok(entries),
        Some(_) => {
            Err(TrustStoreError::ValidationFailure(format!("{key} must be an array of tables")))
        }
    }
}

// ── Serialization (canonical schema order) ───────────────────────────────────

#[derive(Serialize)]
struct RawDocument {
    policy: RawPolicy,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    command_rules: Vec<RawCommandRule>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    mcp_rules: Vec<RawMcpRule>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    read_path_rules: Vec<RawReadPathRule>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    mcp_read_rules: Vec<RawMcpReadRule>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    mcp_read_profile_rules: Vec<RawMcpReadProfileRule>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    profile_rules: Vec<RawProfileRule>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    acp_permission_rules: Vec<RawAcpPermissionRule>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    write_rules: Vec<RawWriteRule>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    network_rules: Vec<RawNetworkRule>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    filesystem_rules: Vec<RawFilesystemRule>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tool_rules: Vec<RawToolRule>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tool_defaults: Vec<ToolDefaultRule>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    category_defaults: Vec<CategoryDefaultRule>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    rule_templates: Vec<RawRuleTemplate>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    rule_states: Vec<RuleState>,
}

#[derive(Serialize)]
struct RawPolicy {
    global_default: FallbackEffect,
}

/// Serializes the `[rules]` section value directly, with no synthetic schema
/// version or workspace identity envelope.
pub(crate) fn serialize_rules_section(
    managed: &ManagedTrustDocument,
) -> Result<toml::Value, TrustStoreError> {
    serialize_rules_value(&managed.document, managed.rule_states.clone())
}

/// Serializes a managed trust document into the `[rules]` section value.
#[cfg(test)]
pub(crate) fn serialize_rules_section_for(
    document: &TrustStoreDocument,
) -> Result<toml::Value, TrustStoreError> {
    serialize_rules_value(document, Vec::new())
}

fn serialize_rules_value(
    document: &TrustStoreDocument,
    mut rule_states: Vec<RuleState>,
) -> Result<toml::Value, TrustStoreError> {
    let mut command_allow: Vec<RawCommandRule> = Vec::new();
    let mut mcp_allow: Vec<RawMcpRule> = Vec::new();
    let mut read_path_allow: Vec<RawReadPathRule> = Vec::new();
    let mut mcp_read_allow: Vec<RawMcpReadRule> = Vec::new();
    let mut mcp_read_profile_allow: Vec<RawMcpReadProfileRule> = Vec::new();
    let mut profile_allow: Vec<RawProfileRule> = Vec::new();
    let mut acp_permission_rules: Vec<RawAcpPermissionRule> = Vec::new();
    let mut write_allow: Vec<RawWriteRule> = Vec::new();
    let mut network_rules: Vec<RawNetworkRule> = Vec::new();
    let mut filesystem_rules: Vec<RawFilesystemRule> = Vec::new();
    let mut tool_rules: Vec<RawToolRule> = Vec::new();
    let mut rule_templates = Vec::new();
    for rule in &document.rules {
        if let Some(template_id) = rule.template_id() {
            rule_templates.push(RawRuleTemplate {
                rule_id: rule.id().to_string(),
                template_id: template_id.to_string(),
            });
        }
        match rule.untemplated() {
            TrustRule::Command(rule) => command_allow.push(rule.into()),
            TrustRule::Mcp(rule) => mcp_allow.push(rule.into()),
            TrustRule::ReadPath(rule) => read_path_allow.push(rule.into()),
            TrustRule::McpRead(rule) => mcp_read_allow.push(rule.into()),
            TrustRule::McpReadProfile(rule) => mcp_read_profile_allow.push(rule.into()),
            TrustRule::Profile(rule) => profile_allow.push(rule.into()),
            TrustRule::AcpPermission(rule) => acp_permission_rules.push(rule.into()),
            TrustRule::Write(rule) => write_allow.push(rule.into()),
            TrustRule::Network(rule) => network_rules.push(rule.into()),
            TrustRule::McpDeny(rule) => mcp_allow.push(rule.into()),
            TrustRule::Filesystem(rule) => filesystem_rules.push(rule.into()),
            TrustRule::Tool(rule) => tool_rules.push(rule.into()),
            TrustRule::Template { .. } => unreachable!("untemplated rule"),
        }
    }
    command_allow.sort_by(|a, b| a.id.cmp(&b.id));
    mcp_allow.sort_by(|a, b| a.id.cmp(&b.id));
    read_path_allow.sort_by(|a, b| a.id.cmp(&b.id));
    mcp_read_allow.sort_by(|a, b| a.id.cmp(&b.id));
    mcp_read_profile_allow.sort_by(|a, b| a.id.cmp(&b.id));
    profile_allow.sort_by(|a, b| a.id.cmp(&b.id));
    acp_permission_rules.sort_by(|a, b| a.id.cmp(&b.id));
    write_allow.sort_by(|a, b| a.id.cmp(&b.id));
    network_rules.sort_by(|a, b| a.id.cmp(&b.id));
    filesystem_rules.sort_by(|a, b| a.id.cmp(&b.id));
    tool_rules.sort_by(|a, b| a.id.cmp(&b.id));
    let mut tool_defaults = document.tool_defaults.clone();
    tool_defaults.sort_by(|left, right| left.tool.cmp(&right.tool));
    let mut category_defaults = document.category_defaults.clone();
    category_defaults.sort_by_key(|rule| rule.category);
    rule_templates.sort_by(|left, right| left.rule_id.cmp(&right.rule_id));
    rule_states.sort_by(|left, right| left.rule_id.cmp(&right.rule_id));
    let raw = RawDocument {
        policy: RawPolicy { global_default: document.global_default },
        command_rules: command_allow,
        mcp_rules: mcp_allow,
        read_path_rules: read_path_allow,
        mcp_read_rules: mcp_read_allow,
        mcp_read_profile_rules: mcp_read_profile_allow,
        profile_rules: profile_allow,
        acp_permission_rules,
        write_rules: write_allow,
        network_rules,
        filesystem_rules,
        tool_rules,
        tool_defaults,
        category_defaults,
        rule_templates,
        rule_states,
    };
    toml::Value::try_from(&raw).map_err(|error| {
        TrustStoreError::ValidationFailure(format!("cannot serialize trust store: {error}"))
    })
}

/// RFC 3339 timestamp used by rule-state bookkeeping.
pub(crate) fn format_system_time(time: SystemTime) -> String {
    let datetime: chrono::DateTime<chrono::Utc> = time.into();
    datetime.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn section(text: &str) -> toml::Value {
        toml::from_str(text).expect("section TOML")
    }

    #[test]
    fn rules_section_accepts_legacy_workspace_enabled() {
        let workspace = WorkspaceIdentity::from_canonical_root_bytes(b"/legacy-rules-section");
        let document = parse_managed_section(
            &section("[policy]\nglobal_default = \"confirm\"\nworkspace_enabled = false\n"),
            workspace,
        )
        .expect("legacy unified rules section still parses");

        assert_eq!(document.document.global_default, FallbackEffect::Confirm);
        assert!(!document.document.workspace_enabled);
        assert!(document.document.rules.is_empty());
    }

    #[test]
    fn rules_section_rejects_unknown_policy_keys() {
        let workspace = WorkspaceIdentity::from_canonical_root_bytes(b"/unknown-policy-key");
        let result = parse_managed_section(
            &section(
                "[policy]\nglobal_default = \"confirm\"\nworkspace_enabled = false\nunexpected = true\n",
            ),
            workspace,
        );

        assert!(result.is_err(), "unknown policy keys must stay rejected");
    }
}

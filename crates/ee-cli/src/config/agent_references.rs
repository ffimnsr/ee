//! Shared `[agents.references]` settings.
//!
//! Local entries are read in place; remote entries are cloned into a bounded
//! host cache on first use and refreshed on a daily throttle. Reference roots
//! are never write roots.

use std::path::PathBuf;

/// Maximum reference-name length.
pub(super) const MAX_AGENT_REFERENCE_NAME_CHARS: usize = 64;

/// One resolved read-only reference source (`[agents.references]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AgentReferenceSettings {
    /// Absolute or workspace-relative local directory.
    Local(PathBuf),
    /// Remote git repository and optional branch.
    Remote { repository: String, branch: Option<String> },
}

/// Parses one `[agents.references]` entry and validates the name/fields.
pub(crate) fn parse_agent_reference(
    name: &str,
    value: &serde_json::Value,
) -> Result<AgentReferenceSettings, String> {
    let valid_name = !name.is_empty()
        && name.chars().count() <= MAX_AGENT_REFERENCE_NAME_CHARS
        && name.chars().all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
        && name != "."
        && name != "..";
    if !valid_name {
        return Err(format!(
            "reference name {name:?} must be 1-{MAX_AGENT_REFERENCE_NAME_CHARS} ascii letters, digits, '-', '_', or '.'"
        ));
    }
    match value {
        serde_json::Value::String(path) if !path.trim().is_empty() => {
            Ok(AgentReferenceSettings::Local(PathBuf::from(path)))
        }
        serde_json::Value::String(_) => Err(String::from("local reference path must not be empty")),
        serde_json::Value::Object(map) => {
            let repository = map
                .get("repository")
                .and_then(serde_json::Value::as_str)
                .filter(|repository| !repository.trim().is_empty())
                .ok_or_else(|| String::from("remote reference requires a non-empty repository"))?;
            let branch = match map.get("branch") {
                None | Some(serde_json::Value::Null) => None,
                Some(serde_json::Value::String(branch)) => {
                    if branch.trim().is_empty()
                        || branch.starts_with('-')
                        || branch.chars().any(char::is_whitespace)
                    {
                        return Err(String::from(
                            "remote reference branch must be a non-empty git ref without whitespace or a leading '-'",
                        ));
                    }
                    Some(branch.clone())
                }
                Some(_) => return Err(String::from("remote reference branch must be a string")),
            };
            for key in map.keys() {
                if !matches!(key.as_str(), "repository" | "branch") {
                    return Err(format!("unknown remote reference key {key:?}"));
                }
            }
            Ok(AgentReferenceSettings::Remote { repository: repository.to_string(), branch })
        }
        _ => Err(String::from("reference must be a path string or a repository table")),
    }
}

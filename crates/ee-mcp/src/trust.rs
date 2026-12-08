//! Bounded, secret-free identities shared by the MCP trust host and agent.
//!
//! Every helper here produces a digest over already-resolved configuration.
//! Values that can carry secrets (stdio env values, HTTP header values, URL
//! credentials) are never accepted as input; HTTP URLs are hashed whole so a
//! query-embedded token cannot leak into a stored identity.
//!
//! Transport identity forms:
//! - `external-stdio:sha256:<64 lowercase hex>`
//! - `external-http:sha256:<64 lowercase hex>`
//!
//! Tool and manifest digests use `sha256:<64 lowercase hex>`.

use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

/// Maximum tools pinned by one external grant/manifest.
pub const MAX_MANIFEST_TOOLS: usize = 256;

/// Maximum canonical size of one external manifest (names + digests +
/// categories), matching the forwarded `_meta.ee.mcp_trust` cap.
pub const MAX_MANIFEST_BYTES: usize = 64 * 1024;

const STDIO_DOMAIN: &[u8] = b"ee-external-stdio-v1\0";
const HTTP_DOMAIN: &[u8] = b"ee-external-http-v1\0";
const TOOL_SCHEMA_DOMAIN: &[u8] = b"ee-mcp-tool-schema-v1\0";
const MANIFEST_DOMAIN: &[u8] = b"ee-mcp-manifest-v1\0";

/// Trust mode for an external MCP server grant.
///
/// `Pinned` (default) authorizes only the exact tool/schema pins stored in the
/// grant. `Unrestricted` trusts the canonical transport for the current
/// workspace and classifies each live tool from its advertised annotations;
/// workspace trust, read-only session modes, and `[agents.permissions]`
/// deny/ask rules still apply.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalTrustMode {
    /// Exact per-tool schema pins are required.
    #[default]
    Pinned,
    /// Admit live tools with annotation-based classification.
    Unrestricted,
}

impl ExternalTrustMode {
    /// Stable lowercase label used in JSON, status output, and `_meta`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pinned => "pinned",
            Self::Unrestricted => "unrestricted",
        }
    }
}

/// Deterministic trust class derived from MCP tool annotations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolTrustClass {
    /// Read-only tool; safe in Ask/Plan/Write.
    Read,
    /// Non-destructive create tool; Write mode.
    WriteCreate,
    /// Non-destructive modify tool; Write mode.
    WriteModify,
    /// Destructive tool; Write mode.
    Delete,
    /// Unset or ambiguous; conservative Write-only classification.
    Any,
}

impl ToolTrustClass {
    /// Stable lowercase label matching the stored grant categories.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::WriteCreate => "write_create",
            Self::WriteModify => "write_modify",
            Self::Delete => "delete",
            Self::Any => "any",
        }
    }
}

/// Classifies one tool from its MCP annotations.
///
/// The rules are intentionally conservative and deterministic:
/// - `destructiveHint == true` wins even over `readOnlyHint == true`;
/// - `readOnlyHint == true` is read-only;
/// - explicit non-destructive create hints (`idempotent == false`) are
///   `write_create`, other non-destructive writes are `write_modify`;
/// - unset or contradictory annotations stay `any` (Write mode only).
#[must_use]
pub fn classify_tool_annotations(
    read_only: Option<bool>,
    destructive: Option<bool>,
    idempotent: Option<bool>,
) -> ToolTrustClass {
    if destructive == Some(true) {
        return ToolTrustClass::Delete;
    }
    if read_only == Some(true) {
        return ToolTrustClass::Read;
    }
    if read_only == Some(false) && destructive == Some(false) {
        return if idempotent == Some(false) {
            ToolTrustClass::WriteCreate
        } else {
            ToolTrustClass::WriteModify
        };
    }
    ToolTrustClass::Any
}

/// One manifest entry used to compute the bounded manifest digest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ManifestEntry<'a> {
    /// Exact advertised tool name.
    pub name: &'a str,
    /// `tool_schema_digest` form for that tool.
    pub schema_digest: &'a str,
    /// Stored category (`read`, `write_create`, `write_modify`, `delete`,
    /// `execute`, `any`).
    pub category: &'a str,
}

/// Canonical stdio transport fingerprint.
///
/// Hashes the resolved command, argv, resolved working directory, and sorted
/// environment variable *names* only. Values are never read, so env secrets
/// cannot enter the digest.
pub fn stdio_transport_identity(
    command: &Path,
    args: &[String],
    resolved_cwd: Option<&Path>,
    env_names: &[String],
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(STDIO_DOMAIN);
    put_field(&mut hasher, command.as_os_str().as_encoded_bytes());
    put_field(&mut hasher, &(args.len() as u64).to_be_bytes());
    for argument in args {
        put_field(&mut hasher, argument.as_bytes());
    }
    match resolved_cwd {
        Some(cwd) => {
            hasher.update([1u8]);
            put_field(&mut hasher, cwd.as_os_str().as_encoded_bytes());
        }
        None => hasher.update([0u8]),
    }
    let mut names: Vec<&str> = env_names.iter().map(String::as_str).collect();
    names.sort_unstable();
    names.dedup();
    put_field(&mut hasher, &(names.len() as u64).to_be_bytes());
    for name in names {
        put_field(&mut hasher, name.as_bytes());
    }
    format!("external-stdio:sha256:{}", hex_lower(&hasher.finalize()))
}

/// Canonical Streamable HTTP transport fingerprint.
///
/// Hashes the full URL (scheme, host, path, and query) plus sorted
/// case-insensitive header *names*. Header values are never read.
pub fn http_transport_identity(url: &str, header_names: &[String]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(HTTP_DOMAIN);
    put_field(&mut hasher, url.as_bytes());
    let mut names: Vec<String> =
        header_names.iter().map(|name| name.to_ascii_lowercase()).collect();
    names.sort_unstable();
    names.dedup();
    put_field(&mut hasher, &(names.len() as u64).to_be_bytes());
    for name in names {
        put_field(&mut hasher, name.as_bytes());
    }
    format!("external-http:sha256:{}", hex_lower(&hasher.finalize()))
}

/// Digest of one tool input schema over canonical JSON: object keys are
/// recursively sorted, array order is preserved, and no whitespace is emitted.
pub fn tool_schema_digest(input_schema: &Value) -> String {
    let mut canonical = String::new();
    write_canonical_json(input_schema, &mut canonical);
    let mut hasher = Sha256::new();
    hasher.update(TOOL_SCHEMA_DOMAIN);
    hasher.update(canonical.as_bytes());
    format!("sha256:{}", hex_lower(&hasher.finalize()))
}

/// Bounded digest over sorted `(name, schema digest, category)` entries.
///
/// Fails closed when the entry count or canonical manifest size exceeds the
/// caps, or when an entry carries a malformed digest.
pub fn manifest_digest(entries: &[ManifestEntry<'_>]) -> Result<String, String> {
    if entries.len() > MAX_MANIFEST_TOOLS {
        return Err(format!(
            "external manifest has {} tools; the cap is {MAX_MANIFEST_TOOLS}",
            entries.len()
        ));
    }
    let mut sorted: Vec<&ManifestEntry<'_>> = entries.iter().collect();
    sorted.sort_by(|left, right| {
        (left.name, left.schema_digest, left.category).cmp(&(
            right.name,
            right.schema_digest,
            right.category,
        ))
    });
    let mut canonical = String::new();
    for entry in sorted {
        if entry.name.is_empty() || entry.name.chars().any(char::is_control) {
            return Err("external manifest contains an invalid tool name".into());
        }
        if !valid_tool_schema_digest(entry.schema_digest) {
            return Err(format!(
                "external manifest tool {:?} has a malformed schema digest",
                entry.name
            ));
        }
        if entry.category.is_empty() || entry.category.chars().any(char::is_control) {
            return Err("external manifest contains an invalid category".into());
        }
        canonical.push_str(entry.name);
        canonical.push('\0');
        canonical.push_str(entry.schema_digest);
        canonical.push('\0');
        canonical.push_str(entry.category);
        canonical.push('\n');
        if canonical.len() > MAX_MANIFEST_BYTES {
            return Err(format!("external manifest exceeds the {MAX_MANIFEST_BYTES}-byte cap"));
        }
    }
    let mut hasher = Sha256::new();
    hasher.update(MANIFEST_DOMAIN);
    hasher.update((entries.len() as u64).to_be_bytes());
    hasher.update(canonical.as_bytes());
    Ok(format!("sha256:{}", hex_lower(&hasher.finalize())))
}

/// Whether `text` is a well-formed `sha256:<64 lowercase hex>` digest.
pub fn valid_tool_schema_digest(text: &str) -> bool {
    is_sha256_digest(text)
}

/// Whether `text` is a well-formed manifest digest (`sha256:<64 hex>`).
pub fn valid_manifest_digest(text: &str) -> bool {
    is_sha256_digest(text)
}

/// Whether `text` is one of the external transport identity forms.
pub fn is_external_transport_identity(text: &str) -> bool {
    text.strip_prefix("external-stdio:")
        .or_else(|| text.strip_prefix("external-http:"))
        .is_some_and(is_sha256_digest)
}

fn is_sha256_digest(text: &str) -> bool {
    let Some(hex) = text.strip_prefix("sha256:") else {
        return false;
    };
    hex.len() == 64
        && hex.bytes().all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

fn put_field(hasher: &mut Sha256, bytes: &[u8]) {
    hasher.update((bytes.len() as u64).to_be_bytes());
    hasher.update(bytes);
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn write_canonical_json(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(number) => out.push_str(&number.to_string()),
        Value::String(text) => {
            // Serializing a JSON string is always valid and compact.
            out.push_str(&serde_json::to_string(text).expect("JSON string serializes"));
        }
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_canonical_json(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort_unstable();
            for (index, key) in keys.into_iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(key).expect("JSON key serializes"));
                out.push(':');
                write_canonical_json(&map[key], out);
            }
            out.push('}');
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use serde_json::json;

    use super::*;

    fn digest_of(value: Value) -> String {
        tool_schema_digest(&value)
    }

    #[test]
    fn schema_digest_is_stable_under_key_reordering() {
        let first = json!({"type": "object", "properties": {"b": {"type": "string"}, "a": {"type": "number"}}});
        let second = json!({"properties": {"a": {"type": "number"}, "b": {"type": "string"}}, "type": "object"});
        assert_eq!(digest_of(first), digest_of(second));
        assert!(valid_tool_schema_digest(&digest_of(json!({}))));
    }

    #[test]
    fn schema_digest_changes_on_type_and_array_order() {
        let base = json!({"type": "object", "required": ["a", "b"]});
        let reordered = json!({"type": "object", "required": ["b", "a"]});
        let changed = json!({"type": "array", "required": ["a", "b"]});
        assert_ne!(digest_of(base.clone()), digest_of(reordered));
        assert_ne!(digest_of(base), digest_of(changed));
    }

    #[test]
    fn stdio_identity_matches_canonical_inputs_and_changes_per_field() {
        let command = PathBuf::from("/usr/bin/mcp");
        let args = vec!["--serve".to_string(), "atlas".to_string()];
        let cwd = PathBuf::from("/work");
        let env = vec!["ZED".to_string(), "ACCESS_TOKEN".to_string()];
        let base = stdio_transport_identity(&command, &args, Some(&cwd), &env);
        assert!(base.starts_with("external-stdio:sha256:"));
        assert!(is_external_transport_identity(&base));

        let sorted_env = vec!["ACCESS_TOKEN".to_string(), "ZED".to_string()];
        assert_eq!(base, stdio_transport_identity(&command, &args, Some(&cwd), &sorted_env));
        assert_eq!(
            base,
            stdio_transport_identity(
                &command,
                &args,
                Some(&cwd),
                &["ZED".to_string(), "ACCESS_TOKEN".to_string(), "ZED".to_string()]
            ),
            "duplicate env names collapse"
        );

        assert_ne!(
            base,
            stdio_transport_identity(&PathBuf::from("/usr/bin/mcp2"), &args, Some(&cwd), &env)
        );
        assert_ne!(
            base,
            stdio_transport_identity(&command, &["--serve".to_string()], Some(&cwd), &env)
        );
        assert_ne!(base, stdio_transport_identity(&command, &args, None, &env));
        assert_ne!(
            base,
            stdio_transport_identity(&command, &args, Some(&cwd), &["ZED".to_string()])
        );
    }

    #[test]
    fn http_identity_hashes_the_full_url_and_header_names_only() {
        let url = "https://example.com/mcp?token=secret";
        let headers = vec!["Authorization".to_string(), "X-Trace".to_string()];
        let base = http_transport_identity(url, &headers);
        assert!(base.starts_with("external-http:sha256:"));
        assert!(is_external_transport_identity(&base));
        assert!(!base.contains("secret"), "URL content never appears in the identity");
        assert_eq!(
            base,
            http_transport_identity(url, &["x-trace".to_string(), "authorization".to_string()]),
            "header names are case-insensitive"
        );
        assert_ne!(base, http_transport_identity("https://example.com/mcp?token=other", &headers));
        assert_ne!(base, http_transport_identity(url, &["authorization".to_string()]));
        assert_ne!(base, http_transport_identity("https://example.com/mcp", &headers));
    }

    #[test]
    fn malformed_digests_are_rejected() {
        for invalid in [
            "",
            "sha256:",
            "sha256:abc",
            "sha512:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "sha256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
            "sha256:zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz",
        ] {
            assert!(!valid_tool_schema_digest(invalid), "{invalid:?} must be invalid");
            assert!(!valid_manifest_digest(invalid), "{invalid:?} must be invalid");
        }
        assert!(!is_external_transport_identity("external-stdio:sha256:abc"));
        assert!(!is_external_transport_identity("stdio:ee --mcp-proxy"));
        assert!(!is_external_transport_identity(
            "external-stdio:sha512:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        ));
    }

    #[test]
    fn manifest_digest_is_order_independent_and_bounded() {
        let a = ManifestEntry {
            name: "a",
            schema_digest: &digest_of(json!({"type":"object"})),
            category: "read",
        };
        let b = ManifestEntry {
            name: "b",
            schema_digest: &digest_of(json!({"type":"string"})),
            category: "any",
        };
        let first = manifest_digest(&[a, b]).expect("bounded manifest");
        let second = manifest_digest(&[b, a]).expect("bounded manifest");
        assert_eq!(first, second);
        assert!(valid_manifest_digest(&first));

        let bad = ManifestEntry { name: "bad", schema_digest: "sha256:no", category: "read" };
        assert!(manifest_digest(&[bad]).is_err());

        let schema_digest = digest_of(json!({"type":"object"}));
        let too_many = (0..=MAX_MANIFEST_TOOLS)
            .map(|index| {
                let name = format!("tool_{index}");
                ManifestEntry {
                    name: Box::leak(name.into_boxed_str()),
                    schema_digest: &schema_digest,
                    category: "read",
                }
            })
            .collect::<Vec<_>>();
        assert!(manifest_digest(&too_many).is_err(), "tool cap is enforced");

        let huge_name = "x".repeat(MAX_MANIFEST_BYTES);
        let oversized = ManifestEntry {
            name: Box::leak(huge_name.into_boxed_str()),
            schema_digest: &schema_digest,
            category: "read",
        };
        assert!(manifest_digest(&[oversized]).is_err(), "byte cap is enforced");
    }

    #[test]
    fn annotation_classes_are_deterministic_and_conservative() {
        use ToolTrustClass::*;
        assert_eq!(classify_tool_annotations(Some(true), Some(true), None), Delete);
        assert_eq!(classify_tool_annotations(Some(true), None, None), Read);
        assert_eq!(classify_tool_annotations(Some(false), Some(false), Some(false)), WriteCreate);
        assert_eq!(classify_tool_annotations(Some(false), Some(false), Some(true)), WriteModify);
        assert_eq!(classify_tool_annotations(Some(false), Some(false), None), WriteModify);
        assert_eq!(classify_tool_annotations(None, None, None), Any);
        assert_eq!(classify_tool_annotations(None, Some(false), Some(false)), Any);
        assert_eq!(classify_tool_annotations(Some(false), None, Some(false)), Any);
    }

    #[test]
    fn external_trust_mode_serializes_lowercase() {
        assert_eq!(serde_json::to_string(&ExternalTrustMode::Pinned).unwrap(), "\"pinned\"");
        assert_eq!(
            serde_json::to_string(&ExternalTrustMode::Unrestricted).unwrap(),
            "\"unrestricted\""
        );
        assert_eq!(ExternalTrustMode::default(), ExternalTrustMode::Pinned);
    }
}

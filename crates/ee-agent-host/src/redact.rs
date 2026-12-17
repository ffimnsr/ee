//! Secret redaction utilities.
//!
//! Secrets must never reach debug logs, stderr panes, test snapshots, or
//! approval text.  This module owns the shared marker list and value
//! redaction helpers; `ee-cli` delegates its env/header display redaction to
//! it so the policy lives in exactly one place.

/// Secret-like key markers (case-insensitive substring match).
const SECRET_MARKERS: [&str; 6] = ["TOKEN", "KEY", "SECRET", "PASSWORD", "AUTH", "CREDENTIAL"];

/// Whether a key name (environment variable, header, form field) looks
/// secret-like.
#[must_use]
pub fn is_secret_key(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    SECRET_MARKERS.iter().any(|marker| upper.contains(marker))
}

/// Redacts the display form of a key/value pair: secret-like keys always
/// show `***`; other values pass through unchanged.
#[must_use]
pub fn redact_pair(name: &str, value: &str) -> String {
    if is_secret_key(name) { String::from("***") } else { value.to_string() }
}

/// Shortest value worth replacing. Very short values (`1`, `on`) are
/// configuration toggles, not secrets; replacing them would corrupt ordinary
/// output such as status text and tool results.
pub const MIN_REDACTED_VALUE_LEN: usize = 4;

/// Whether one value is specific enough to replace verbatim. Common toggle
/// literals are excluded even when long enough (`true`, `false`, `yes`, ...):
/// a secret-like key with a boolean value is configuration, and replacing the
/// word everywhere would corrupt unrelated output.
#[must_use]
pub fn is_redactable_secret(value: &str) -> bool {
    value.len() >= MIN_REDACTED_VALUE_LEN
        && !matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "true" | "false" | "yes" | "no" | "on" | "off"
        )
}

/// Redacts any occurrence of the given secret values inside `text`.
///
/// Longest values are replaced first so a value that is a substring of
/// another secret cannot leak the longer one.  Partial structured values
/// (e.g. a JSON line containing `"apiToken":"abc123"`) are covered because
/// the raw value itself is replaced wherever it appears. Values shorter than
/// [`MIN_REDACTED_VALUE_LEN`] are ignored so toggles and one-character values
/// cannot corrupt unrelated output.
#[must_use]
pub fn redact_secret_values(text: &str, secrets: &[String]) -> String {
    let values: Vec<&str> =
        secrets.iter().map(String::as_str).filter(|secret| is_redactable_secret(secret)).collect();
    if values.is_empty() {
        return text.to_string();
    }
    let matcher = aho_corasick::AhoCorasick::builder()
        .build(&values)
        .expect("secret values are valid UTF-8 patterns");
    let mut matches = matcher.find_overlapping_iter(text).peekable();
    let mut output = String::with_capacity(text.len());
    let mut cursor = 0usize;
    while let Some(found) = matches.next() {
        let start = found.start();
        let mut end = found.end();
        while let Some(next) = matches.peek() {
            if next.start() >= end {
                break;
            }
            end = end.max(next.end());
            matches.next();
        }
        if start < cursor {
            cursor = cursor.max(end);
            continue;
        }
        output.push_str(&text[cursor..start]);
        output.push_str("***");
        cursor = end;
    }
    output.push_str(&text[cursor..]);
    output
}

/// Redacts common credential forms from untrusted free-form text when exact
/// secret values are unavailable. This conservative pass complements
/// `redact_secret_values`; callers should still apply known-value redaction first.
///
/// Non-secret text keeps its exact whitespace and line endings. Streamed model
/// chunks depend on that: a leading space or trailing newline is part of the
/// message, not formatting to normalize.
#[must_use]
pub fn redact_sensitive_text(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut private_key = false;
    for line in text.split_inclusive('\n') {
        let (content, ending) = split_line_ending(line);
        let trimmed = content.trim();
        if trimmed.starts_with("-----BEGIN ") && trimmed.ends_with(" PRIVATE KEY-----") {
            private_key = true;
            output.push_str("[REDACTED PRIVATE KEY]");
            output.push_str(ending);
            continue;
        }
        if private_key {
            if trimmed.starts_with("-----END ") && trimmed.ends_with(" PRIVATE KEY-----") {
                private_key = false;
            }
            // Preserve line endings so redaction does not collapse surrounding text.
            output.push_str(ending);
            continue;
        }
        output.push_str(&redact_sensitive_line(content));
        output.push_str(ending);
    }
    output
}

fn split_line_ending(line: &str) -> (&str, &str) {
    if let Some(content) = line.strip_suffix("\r\n") {
        (content, "\r\n")
    } else if let Some(content) = line.strip_suffix('\n') {
        (content, "\n")
    } else {
        (line, "")
    }
}

fn redact_sensitive_line(line: &str) -> String {
    let lower_line = line.to_ascii_lowercase();
    let trimmed_lower = lower_line.trim_start();
    if ["authorization:", "proxy-authorization:", "cookie:", "set-cookie:"]
        .iter()
        .any(|prefix| trimmed_lower.starts_with(prefix))
        || [
            "access_token=",
            "refresh_token=",
            "id_token=",
            "api_key=",
            "apikey=",
            "password=",
            "client_secret=",
        ]
        .iter()
        .any(|marker| lower_line.contains(marker))
    {
        return String::from("[REDACTED SECRET-BEARING LINE]");
    }

    for separator in ['=', ':'] {
        if let Some((key, _)) = line.split_once(separator)
            && is_secret_key(key.trim().trim_matches(|character: char| {
                !character.is_alphanumeric() && character != '_' && character != '-'
            }))
        {
            return String::from("[REDACTED SECRET-LIKE ASSIGNMENT]");
        }
    }

    // Keep each word's byte span so every original whitespace run survives
    // redaction. Streamed assistant text relies on exact chunk whitespace.
    let spans = word_spans(line);
    let mut words: Vec<String> = spans.iter().map(|(_, word)| (*word).to_string()).collect();
    for index in 0..words.len() {
        let raw = words[index].trim_matches(|character: char| {
            !(character.is_ascii_alphanumeric() || matches!(character, '_' | '-' | '.'))
        });
        // JSON Web Tokens: three base64url segments, header starts with `eyJ`.
        if raw.starts_with("eyJ") && raw.matches('.').count() == 2 {
            words[index] = String::from("***");
            continue;
        }
        let lower = words[index].to_ascii_lowercase();
        if lower == "bearer" && index + 1 < words.len() {
            words[index + 1] = String::from("***");
            continue;
        }
        let token = words[index]
            .trim_matches(|character: char| !character.is_ascii_alphanumeric() && character != '_')
            .to_ascii_lowercase();
        if ["ghp_", "gho_", "ghu_", "ghs_", "ghr_", "github_pat_", "sk-", "xoxb-", "xoxp-"]
            .iter()
            .any(|prefix| token.starts_with(prefix))
            || (token.starts_with("akia") && token.len() >= 16)
        {
            words[index] = String::from("***");
            continue;
        }
        if let Some(scheme) = lower.find("://") {
            let authority_start = scheme + 3;
            if let Some(at) = words[index][authority_start..].find('@') {
                let at = authority_start + at;
                if words[index][authority_start..at].contains(':') {
                    words[index].replace_range(authority_start..at, "***");
                }
            }
        }
        if is_secret_key(words[index].trim_matches(|character: char| {
            !character.is_alphanumeric() && character != '_' && character != '-'
        })) && index + 2 < words.len()
            && matches!(words[index + 1].to_ascii_lowercase().as_str(), "is" | "was")
        {
            words[index + 2] = String::from("***");
        }
    }
    let mut output = String::with_capacity(line.len());
    let mut cursor = 0;
    for ((start, original), word) in spans.iter().zip(&words) {
        output.push_str(&line[cursor..*start]);
        output.push_str(word);
        cursor = start + original.len();
    }
    output.push_str(&line[cursor..]);
    output
}

fn word_spans(line: &str) -> Vec<(usize, &str)> {
    let mut spans = Vec::new();
    let mut start = None;
    for (index, character) in line.char_indices() {
        if character.is_whitespace() {
            if let Some(start) = start.take() {
                spans.push((start, &line[start..index]));
            }
        } else if start.is_none() {
            start = Some(index);
        }
    }
    if let Some(start) = start {
        spans.push((start, &line[start..]));
    }
    spans
}

/// Recursively redacts JSON values held by secret-like object keys.
///
/// This preserves non-sensitive structure for diagnostics and exports without
/// exposing credentials embedded in protocol payloads.
#[must_use]
pub fn redact_json(value: &serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Array(values) => {
            serde_json::Value::Array(values.iter().map(redact_json).collect())
        }
        serde_json::Value::Object(values) => serde_json::Value::Object(
            values
                .iter()
                .map(|(key, value)| {
                    let value = if is_secret_key(key) {
                        serde_json::Value::String(String::from("***"))
                    } else {
                        redact_json(value)
                    };
                    (key.clone(), value)
                })
                .collect(),
        ),
        _ => value.clone(),
    }
}

/// Redacts header values whose names look secret-like (MCP HTTP diagnostics).
#[must_use]
pub fn redact_headers(
    headers: &std::collections::BTreeMap<String, String>,
) -> Vec<(String, String)> {
    headers.iter().map(|(name, value)| (name.clone(), redact_pair(name, value))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn secret_key_markers_are_case_insensitive() {
        for name in [
            "API_TOKEN",
            "api_token",
            "SECRET_KEY",
            "password",
            "AUTH_TOKEN",
            "AWS_CREDENTIALS",
            "GITHUB_TOKEN",
        ] {
            assert!(is_secret_key(name), "{name} should be secret-like");
        }
        for name in ["EE_AGENT_MODE", "PATH", "HOME", "LANG"] {
            assert!(!is_secret_key(name), "{name} should not be secret-like");
        }
    }

    #[test]
    fn secret_pairs_redact_to_stars() {
        assert_eq!(redact_pair("API_TOKEN", "abc"), "***");
        assert_eq!(redact_pair("PATH", "/usr/bin"), "/usr/bin");
    }

    #[test]
    fn secret_values_are_replaced_everywhere() {
        let text = "using token abc123 and password s3cret in \"abc123\"";
        let redacted = redact_secret_values(text, &["abc123".to_string(), "s3cret".to_string()]);
        assert!(!redacted.contains("abc123"));
        assert!(!redacted.contains("s3cret"));
        assert_eq!(redacted.matches("***").count(), 3);
    }

    #[test]
    fn partial_structured_values_are_redacted() {
        let json = r#"{"apiToken":"secret-xyz","ok":true}"#;
        let redacted = redact_secret_values(json, &["secret-xyz".to_string()]);
        assert_eq!(redacted, r#"{"apiToken":"***","ok":true}"#);
    }

    #[test]
    fn longer_secrets_win_over_substrings() {
        let text = "aabb cc aabbcc";
        let redacted = redact_secret_values(text, &["aabb".to_string(), "aabbcc".to_string()]);
        // The longer value is replaced first; its replacement must not then
        // be re-matched by the shorter one.
        assert_eq!(redacted, "*** cc ***");
    }

    #[test]
    fn short_values_are_not_redacted() {
        let text = String::from("enabled=1 ready=true mode=on token=tok-1234");
        let secrets = vec![
            String::from("1"),
            String::from("true"),
            String::from("on"),
            String::from("tok-1234"),
        ];
        assert_eq!(redact_secret_values(&text, &secrets), "enabled=1 ready=true mode=on token=***");
    }

    #[test]
    fn json_redacts_nested_secret_like_keys() {
        let value = serde_json::json!({
            "token": "top-secret",
            "safe": [
                { "password": "nope" },
                { "nested": { "api_key": "also-secret", "name": "kept" } }
            ]
        });

        assert_eq!(
            redact_json(&value),
            serde_json::json!({
                "token": "***",
                "safe": [
                    { "password": "***" },
                    { "nested": { "api_key": "***", "name": "kept" } }
                ]
            })
        );
    }

    #[test]
    fn headers_redact_secret_like_names_only() {
        let mut headers = BTreeMap::new();
        headers.insert("Authorization".to_string(), "Bearer top-secret".to_string());
        headers.insert("X-Trace-Id".to_string(), "trace-1".to_string());
        let redacted = redact_headers(&headers);
        let map: BTreeMap<String, String> = redacted.into_iter().collect();
        assert_eq!(map.get("Authorization").map(String::as_str), Some("***"));
        assert_eq!(map.get("X-Trace-Id").map(String::as_str), Some("trace-1"));
    }

    #[test]
    fn empty_secret_list_passes_text_through() {
        let text = "no secrets here";
        assert_eq!(redact_secret_values(text, &[]), text);
    }

    #[test]
    fn free_form_redaction_preserves_streamed_whitespace() {
        let text = "User\n  asks \"what can you do?\" —\nsimple answer\t\n\n";
        assert_eq!(redact_sensitive_text(text), text);

        let first = redact_sensitive_text("User");
        let second = redact_sensitive_text(" asks \"what can you do?\"");
        assert_eq!(format!("{first}{second}"), "User asks \"what can you do?\"");
        assert_eq!(redact_sensitive_text("a\r\nb\r\n"), "a\r\nb\r\n");
    }

    #[test]
    fn token_redaction_keeps_surrounding_whitespace() {
        let redacted = redact_sensitive_text("  ghp_1234567890abcdef  ");
        assert!(!redacted.contains("ghp_1234567890abcdef"));
        assert!(redacted.starts_with("  ") && redacted.ends_with("  "), "{redacted:?}");
    }

    #[test]
    fn free_form_redaction_covers_common_credential_shapes() {
        let text = concat!(
            "Authorization: Bearer abc.def.ghi\n",
            "request uses Bearer standalone-token\n",
            "fetch https://alice:password@example.test/data\n",
            "callback https://example.test/?access_token=query-secret\n",
            "Cookie: session=cookie-secret\n",
            "github pat ghp_1234567890abcdef\n",
            "jwt eyJhbGciOiJIUzI1NiJ9.payload.signature\n",
            "API token is prose-secret\n",
            "-----BEGIN PRIVATE KEY-----\n",
            "private-key-material\n",
            "-----END PRIVATE KEY-----\n",
            "ordinary validation text stays"
        );
        let redacted = redact_sensitive_text(text);
        for secret in [
            "abc.def.ghi",
            "standalone-token",
            "alice:password",
            "query-secret",
            "cookie-secret",
            "ghp_1234567890abcdef",
            "eyJhbGciOiJIUzI1NiJ9.payload.signature",
            "prose-secret",
            "private-key-material",
        ] {
            assert!(!redacted.contains(secret), "leaked {secret}");
        }
        assert!(redacted.contains("ordinary validation text stays"));
    }
}

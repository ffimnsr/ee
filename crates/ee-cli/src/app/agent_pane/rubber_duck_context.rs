//! Budgeted, path-normalized review context assembly for Rubber Duck.
//!
//! Guarantees that external critique payloads never exceed
//! `MAX_EXTERNAL_CRITIC_CONTEXT_BYTES`, degrades cleanly outside Git
//! repositories so plan/question reviews still run, and normalizes observed
//! file evidence to repo-relative paths matching the critic prompt contract.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use ee_agent_host::{MAX_EXTERNAL_CRITIC_CONTEXT_BYTES, ReportEvidence};

use super::super::*;
use super::format::critic_context_revision;

const DIFF_TRUNCATED_NOTE: &str = "\n[diff truncated to fit 64 KiB critic context budget; use read-only tools to inspect remaining files]";

fn diff_text(value: &Option<serde_json::Value>) -> Option<&str> {
    value
        .as_ref()
        .and_then(|value| value.get("diff"))
        .and_then(serde_json::Value::as_str)
        .filter(|text| !text.trim().is_empty())
}

impl App {
    #[cfg(test)]
    pub(crate) fn external_critic_context(
        &mut self,
    ) -> Result<(String, ReportEvidence, String, bool), String> {
        self.external_critic_context_with_focus(None)
    }

    pub(super) fn external_critic_context_with_focus(
        &mut self,
        focus: Option<&str>,
    ) -> Result<(String, ReportEvidence, String, bool), String> {
        let roots = self.external_critic_roots()?;
        let (mut review_context, git_available) = match self.proxy_review_context() {
            Ok(value) => (value, true),
            Err(_) => (self.non_git_review_context(), false),
        };
        let files = normalize_changed_files_in_review_context(&mut review_context, &roots);
        let unstaged_diff = if git_available { self.proxy_git_diff().ok() } else { None };
        let staged_diff = if git_available { self.proxy_git_diff_staged().ok() } else { None };
        let diff_present = diff_text(&unstaged_diff).is_some() || diff_text(&staged_diff).is_some();
        let (conversation, plan) = self.external_critic_conversation();
        let revision = critic_context_revision_for_parts(
            &review_context,
            git_available,
            &files,
            &unstaged_diff,
            &staged_diff,
            conversation.as_deref(),
            plan.as_deref(),
        )?;
        let dirty = !files.is_empty() || diff_present;
        let payload = serde_json::json!({
            "review_context": review_context,
            "unstaged_diff": unstaged_diff,
            "staged_diff": staged_diff,
            "conversation": conversation,
            "plan": plan,
            "focus": focus,
        });
        let secrets = self.agents_secret_values();
        let redacted = ee_agent_host::redact::redact_json(&payload);
        let context = serialize_budgeted_critic_context(
            redacted,
            &secrets,
            MAX_EXTERNAL_CRITIC_CONTEXT_BYTES,
        )?;
        let mut observed_evidence = ReportEvidence::default();
        observed_evidence.files =
            files.into_iter().filter(|path| context.contains(path.as_str())).collect();
        if diff_present {
            observed_evidence.contexts.insert("diff".into());
        }
        if conversation.is_some() {
            observed_evidence.contexts.insert("conversation".into());
        }
        if plan.is_some() {
            observed_evidence.contexts.insert("plan".into());
        }
        Ok((context, observed_evidence, revision, dirty))
    }

    /// Cheap revision check for stale-critique detection: skips payload
    /// redaction, budgeting, and document-symbol work while hashing the same
    /// changed-file/diff/conversation/plan snapshot as full context assembly.
    pub(super) fn external_critic_revision(&mut self) -> Result<String, String> {
        let roots = self.external_critic_roots()?;
        let (mut review_context, git_available) = match self.proxy_review_context() {
            Ok(value) => (value, true),
            Err(_) => (self.non_git_review_context(), false),
        };
        let files = normalize_changed_files_in_review_context(&mut review_context, &roots);
        let unstaged_diff = if git_available { self.proxy_git_diff().ok() } else { None };
        let staged_diff = if git_available { self.proxy_git_diff_staged().ok() } else { None };
        let (conversation, plan) = self.external_critic_conversation();
        critic_context_revision_for_parts(
            &review_context,
            git_available,
            &files,
            &unstaged_diff,
            &staged_diff,
            conversation.as_deref(),
            plan.as_deref(),
        )
    }

    fn non_git_review_context(&self) -> serde_json::Value {
        serde_json::json!({
            "changed_files": {
                "files": [],
                "file_limit": 0,
                "total_file_count": 0,
                "omitted_file_count": 0,
                "truncated": false
            },
            "diagnostics": {
                "diagnostics": [],
                "truncated": false,
                "total": 0
            },
            "nearby_symbols": [],
            "symbols_truncated": false,
            "test_suggestions": [],
            "git_repository": false
        })
    }

    fn external_critic_conversation(&self) -> (Option<String>, Option<String>) {
        let Some(active) = self.agents.active_thread_index() else {
            return (None, None);
        };
        let thread = &self.agents.threads[active];
        let last_user = thread.transcript.iter().rev().find_map(|item| match item {
            super::thread_ui::TranscriptItem::Message {
                kind: super::thread_ui::MessageRenderKind::User,
                text,
                ..
            } => Some(text.clone()),
            _ => None,
        });
        let last_assistant = thread
            .completed_assistant_response_groups()
            .into_iter()
            .last()
            .map(|group| thread.assistant_response_text(group))
            .filter(|text| !text.trim().is_empty());
        let plan = if thread.current_plan.is_empty() {
            last_assistant
        } else {
            Some(
                thread
                    .current_plan
                    .iter()
                    .map(|(content, marker)| format!("{marker} {content}"))
                    .collect::<Vec<_>>()
                    .join("\n"),
            )
        };
        (last_user, plan)
    }

    pub(super) fn external_critic_roots(&self) -> Result<Vec<PathBuf>, String> {
        let mut roots =
            vec![std::fs::canonicalize(&self.working_dir).map_err(|error| error.to_string())?];
        for root in &self.agents.additional_workspace_roots {
            roots.push(std::fs::canonicalize(root).map_err(|error| error.to_string())?);
        }
        roots.sort();
        roots.dedup();
        if roots.len() > ee_agent_host::MAX_EXTERNAL_CRITIC_ROOTS {
            roots.truncate(ee_agent_host::MAX_EXTERNAL_CRITIC_ROOTS);
        }
        Ok(roots)
    }
}

/// Normalizes changed file paths in `review_context` to repo-relative `/` paths
/// so the critic sees and cites paths matching `observed_evidence.files`.
fn critic_context_revision_for_parts(
    review_context: &serde_json::Value,
    git_available: bool,
    files: &BTreeSet<String>,
    unstaged_diff: &Option<serde_json::Value>,
    staged_diff: &Option<serde_json::Value>,
    conversation: Option<&str>,
    plan: Option<&str>,
) -> Result<String, String> {
    let review_snapshot = if git_available {
        serde_json::json!({
            "changed_files": files,
            "unstaged_diff": diff_text(unstaged_diff).unwrap_or_default(),
            "staged_diff": diff_text(staged_diff).unwrap_or_default(),
        })
    } else {
        serde_json::json!({
            "git": false,
            "diagnostics": review_context.get("diagnostics"),
            "conversation": conversation.unwrap_or_default(),
            "plan": plan.unwrap_or_default(),
        })
    };
    Ok(critic_context_revision(
        &serde_json::to_string(&review_snapshot).map_err(|error| error.to_string())?,
    ))
}

fn normalize_changed_files_in_review_context(
    review_context: &mut serde_json::Value,
    roots: &[PathBuf],
) -> BTreeSet<String> {
    let mut files = BTreeSet::new();
    let key =
        if review_context.get("changedFiles").is_some() { "changedFiles" } else { "changed_files" };
    let entries = review_context
        .get_mut(key)
        .and_then(|value| value.get_mut("files"))
        .and_then(serde_json::Value::as_array_mut);
    if let Some(entries) = entries {
        for entry in entries {
            if let Some(raw_path) = entry.get("path").and_then(serde_json::Value::as_str) {
                let normalized = normalize_path_against_roots(raw_path, roots);
                if !normalized.is_empty() {
                    files.insert(normalized.clone());
                    if let Some(object) = entry.as_object_mut() {
                        object.insert(String::from("path"), serde_json::Value::String(normalized));
                    }
                }
            }
        }
    }
    files
}

fn normalize_path_against_roots(raw: &str, roots: &[PathBuf]) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let candidate = Path::new(trimmed);
    let canonical = if candidate.is_absolute() {
        std::fs::canonicalize(candidate).unwrap_or_else(|_| candidate.to_path_buf())
    } else {
        candidate.to_path_buf()
    };
    for root in roots {
        if let Ok(relative) = canonical.strip_prefix(root) {
            return strip_leading_dot_slash(&relative.to_string_lossy().replace('\\', "/"));
        }
        if let Ok(relative) = candidate.strip_prefix(root) {
            return strip_leading_dot_slash(&relative.to_string_lossy().replace('\\', "/"));
        }
    }
    strip_leading_dot_slash(&trimmed.replace('\\', "/"))
}

fn strip_leading_dot_slash(path: &str) -> String {
    let mut current = path;
    while let Some(rest) = current.strip_prefix("./") {
        current = rest;
    }
    current.to_string()
}

/// Serializes and redacts `payload`, progressively trimming low-priority bulky
/// sections (diffs first, then symbols/conversation/plan) so the output always
/// stays within `budget_bytes`.
pub(super) fn serialize_budgeted_critic_context(
    mut payload: serde_json::Value,
    secrets: &[String],
    budget_bytes: usize,
) -> Result<String, String> {
    let encode_pretty = |value: &serde_json::Value| -> Result<String, String> {
        let text = serde_json::to_string_pretty(value).map_err(|error| error.to_string())?;
        Ok(ee_agent_host::redact::redact_secret_values(&text, secrets))
    };
    let encode_compact = |value: &serde_json::Value| -> Result<String, String> {
        let text = serde_json::to_string(value).map_err(|error| error.to_string())?;
        Ok(ee_agent_host::redact::redact_secret_values(&text, secrets))
    };

    // Only attempt the expensive pretty encoding when a cheap size estimate
    // says it can plausibly fit; otherwise use compact output directly.
    if json_compact_len_estimate(&payload).saturating_mul(2) <= budget_bytes {
        let pretty = encode_pretty(&payload)?;
        if pretty.len() <= budget_bytes {
            return Ok(pretty);
        }
    }
    let mut compact = encode_compact(&payload)?;
    if compact.len() <= budget_bytes {
        return Ok(compact);
    }

    // 1. Trim inline diffs proportionally while preserving changed-file metadata.
    let diff_budget = budget_bytes / 2;
    trim_diff_field(&mut payload, "unstaged_diff", diff_budget / 2);
    trim_diff_field(&mut payload, "staged_diff", diff_budget / 2);
    compact = encode_compact(&payload)?;
    if compact.len() <= budget_bytes {
        return Ok(compact);
    }

    // 2. Drop nearby symbols and tighten diffs further.
    if let Some(review) =
        payload.get_mut("review_context").and_then(serde_json::Value::as_object_mut)
    {
        review.insert(String::from("nearby_symbols"), serde_json::Value::Array(Vec::new()));
        review.insert(String::from("symbols_truncated"), serde_json::Value::Bool(true));
    }
    trim_diff_field(&mut payload, "unstaged_diff", budget_bytes / 8);
    trim_diff_field(&mut payload, "staged_diff", budget_bytes / 8);
    compact = encode_compact(&payload)?;
    if compact.len() <= budget_bytes {
        return Ok(compact);
    }

    // 3. Drop inline diffs completely and cap plan/conversation strings.
    trim_diff_field(&mut payload, "unstaged_diff", 0);
    trim_diff_field(&mut payload, "staged_diff", 0);
    truncate_string_field(&mut payload, "plan", budget_bytes / 6);
    truncate_string_field(&mut payload, "conversation", budget_bytes / 6);
    truncate_string_field(&mut payload, "focus", budget_bytes / 8);
    compact = encode_compact(&payload)?;
    if compact.len() <= budget_bytes {
        return Ok(compact);
    }

    // 4. Last resort: cap changed_files/diagnostics arrays until within budget.
    if let Some(review) =
        payload.get_mut("review_context").and_then(serde_json::Value::as_object_mut)
    {
        if let Some(diag) = review.get_mut("diagnostics").and_then(serde_json::Value::as_object_mut)
        {
            diag.insert(String::from("diagnostics"), serde_json::Value::Array(Vec::new()));
            diag.insert(String::from("truncated"), serde_json::Value::Bool(true));
        }
        let changed_key =
            if review.contains_key("changedFiles") { "changedFiles" } else { "changed_files" };
        if let Some(changed) =
            review.get_mut(changed_key).and_then(serde_json::Value::as_object_mut)
            && let Some(files) = changed.get_mut("files").and_then(serde_json::Value::as_array_mut)
            && files.len() > 64
        {
            files.truncate(64);
            changed.insert(String::from("truncated"), serde_json::Value::Bool(true));
        }
    }
    compact = encode_compact(&payload)?;
    if compact.len() > budget_bytes {
        let mut end = budget_bytes;
        while end > 0 && !compact.is_char_boundary(end) {
            end -= 1;
        }
        compact.truncate(end);
    }
    Ok(compact)
}

/// Cheap O(n) compact-JSON length estimate without allocating/formatting.
fn json_compact_len_estimate(value: &serde_json::Value) -> usize {
    match value {
        serde_json::Value::Null => 4,
        serde_json::Value::Bool(value) => {
            if *value {
                4
            } else {
                5
            }
        }
        serde_json::Value::Number(number) => number.to_string().len(),
        serde_json::Value::String(text) => text.len().saturating_add(2),
        serde_json::Value::Array(items) => {
            2 + items.iter().map(json_compact_len_estimate).sum::<usize>()
                + items.len().saturating_sub(1)
        }
        serde_json::Value::Object(map) => {
            2 + map
                .iter()
                .map(|(key, value)| {
                    key.len().saturating_add(3).saturating_add(json_compact_len_estimate(value))
                })
                .sum::<usize>()
                + map.len().saturating_sub(1)
        }
    }
}

fn trim_diff_field(payload: &mut serde_json::Value, field: &str, max_bytes: usize) {
    let Some(entry) = payload.get_mut(field).and_then(serde_json::Value::as_object_mut) else {
        return;
    };
    let Some(diff) = entry.get("diff").and_then(serde_json::Value::as_str) else {
        return;
    };
    if diff.len() <= max_bytes {
        return;
    }
    let mut trimmed = String::new();
    if max_bytes > 0 {
        let mut end = max_bytes.min(diff.len());
        while end > 0 && !diff.is_char_boundary(end) {
            end -= 1;
        }
        trimmed.push_str(&diff[..end]);
    }
    trimmed.push_str(DIFF_TRUNCATED_NOTE);
    entry.insert(String::from("diff"), serde_json::Value::String(trimmed));
    entry.insert(String::from("truncated"), serde_json::Value::Bool(true));
}

fn truncate_string_field(payload: &mut serde_json::Value, field: &str, max_bytes: usize) {
    let Some(object) = payload.as_object_mut() else {
        return;
    };
    let Some(text) = object.get(field).and_then(serde_json::Value::as_str) else {
        return;
    };
    if text.len() <= max_bytes {
        return;
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let truncated = format!("{}...[truncated]", &text[..end]);
    object.insert(field.to_string(), serde_json::Value::String(truncated));
}

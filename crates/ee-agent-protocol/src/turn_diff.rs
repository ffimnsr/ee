//! Per-turn workspace diff query surface.
//!
//! ACP has no request for reading the host-visible workspace changes of a
//! settled turn.  `ee` adds `session/turn_diff`, served by orchestrator-backed
//! providers from their content-addressed workspace snapshots.  The request is
//! read-only: it never starts a prompt, allocates a turn, or mutates session
//! state.  Summary requests omit patches; selecting one path asks for only that
//! file's bounded patch.

use serde::{Deserialize, Serialize};

use crate::Meta;
use crate::SessionId;

/// Wire method name for the read-only turn diff query.
pub const SESSION_TURN_DIFF_METHOD_NAME: &str = "session/turn_diff";

/// Request parameters for `session/turn_diff`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct SessionTurnDiffRequest {
    /// Session whose captured turn is queried.
    pub session_id: SessionId,
    /// Turn sequence; `None` selects the latest captured turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<u64>,
    /// Whether to include unified patches. Summary requests keep this off.
    #[serde(default)]
    pub include_patches: bool,
    /// Optional display path filter; only that changed file is returned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Reserved ACP metadata.
    #[serde(default, rename = "_meta", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Meta>,
}

impl SessionTurnDiffRequest {
    /// Builds a summary request for the latest settled turn.
    #[must_use]
    pub fn new(session_id: impl Into<SessionId>) -> Self {
        Self {
            session_id: session_id.into(),
            turn: None,
            include_patches: false,
            path: None,
            meta: None,
        }
    }

    /// Selects an explicit turn sequence.
    #[must_use]
    pub fn with_turn(mut self, turn: u64) -> Self {
        self.turn = Some(turn);
        self
    }

    /// Includes unified patches in the response.
    #[must_use]
    pub fn with_patches(mut self, include: bool) -> Self {
        self.include_patches = include;
        self
    }

    /// Filters the response to one changed display path.
    #[must_use]
    pub fn with_path(mut self, path: impl Into<String>) -> Self {
        self.path = Some(path.into());
        self
    }

    /// Attaches ACP `_meta`.
    #[must_use]
    pub fn with_meta(mut self, meta: Option<Meta>) -> Self {
        self.meta = meta;
        self
    }
}

/// One changed file in a turn diff response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct SessionTurnDiffFile {
    /// Display path (primary-root relative when inside the primary root).
    pub path: String,
    /// Change kind.
    pub change: SessionTurnDiffChange,
    /// Added line count, computed from the full diff before patch truncation.
    #[serde(default)]
    pub additions: u64,
    /// Deleted line count, computed from the full diff before patch truncation.
    #[serde(default)]
    pub deletions: u64,
    /// Whether at least one side is binary/non-UTF-8 text.
    #[serde(default)]
    pub binary: bool,
    /// Unified patch when requested and representable as text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patch: Option<String>,
    /// Whether the per-file patch was truncated by the snapshot patch cap.
    #[serde(default)]
    pub patch_truncated: bool,
}

impl SessionTurnDiffFile {
    /// Builds one changed-file row.
    #[must_use]
    pub fn new(
        path: impl Into<String>,
        change: SessionTurnDiffChange,
        additions: u64,
        deletions: u64,
    ) -> Self {
        Self {
            path: path.into(),
            change,
            additions,
            deletions,
            binary: false,
            patch: None,
            patch_truncated: false,
        }
    }

    /// Marks the file as binary (no text patch).
    #[must_use]
    pub fn binary(mut self, binary: bool) -> Self {
        self.binary = binary;
        self
    }

    /// Attaches a unified patch and its truncation state.
    #[must_use]
    pub fn patch(mut self, patch: Option<String>, truncated: bool) -> Self {
        self.patch = patch;
        self.patch_truncated = truncated;
        self
    }
}

/// Change kind for one changed file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionTurnDiffChange {
    /// File exists only after the turn.
    Added,
    /// File exists in both snapshots with different bytes.
    Modified,
    /// File exists only before the turn.
    Deleted,
}

impl SessionTurnDiffChange {
    /// Short one-letter status marker used by TUI lists.
    #[must_use]
    pub const fn marker(self) -> &'static str {
        match self {
            Self::Added => "A",
            Self::Modified => "M",
            Self::Deleted => "D",
        }
    }

    /// Text label used by diff headers.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Added => "added",
            Self::Modified => "modified",
            Self::Deleted => "deleted",
        }
    }
}

/// Response for `session/turn_diff`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct SessionTurnDiffResponse {
    /// Session that owns the queried turn.
    pub session_id: SessionId,
    /// Snapshot turn sequence.
    pub turn: u64,
    /// Changed files in sorted display-path order.
    #[serde(default)]
    pub files: Vec<SessionTurnDiffFile>,
    /// Whether the response had to drop or truncate patches for size.
    #[serde(default)]
    pub truncated: bool,
}

impl SessionTurnDiffResponse {
    /// Builds an empty response for one turn.
    #[must_use]
    pub fn new(session_id: impl Into<SessionId>, turn: u64) -> Self {
        Self { session_id: session_id.into(), turn, files: Vec::new(), truncated: false }
    }

    /// Sets the changed-file list.
    #[must_use]
    pub fn files(mut self, files: Vec<SessionTurnDiffFile>) -> Self {
        self.files = files;
        self
    }

    /// Marks the response as size-truncated.
    #[must_use]
    pub fn truncated(mut self, truncated: bool) -> Self {
        self.truncated = truncated;
        self
    }
}

impl agent_client_protocol::JsonRpcMessage for SessionTurnDiffRequest {
    fn matches_method(method: &str) -> bool {
        method == SESSION_TURN_DIFF_METHOD_NAME
    }

    fn method(&self) -> &str {
        SESSION_TURN_DIFF_METHOD_NAME
    }

    fn to_untyped_message(
        &self,
    ) -> std::result::Result<agent_client_protocol::UntypedMessage, crate::Error> {
        agent_client_protocol::UntypedMessage::new(SESSION_TURN_DIFF_METHOD_NAME, self)
    }

    fn parse_message(
        method: &str,
        params: &impl serde::Serialize,
    ) -> std::result::Result<Self, crate::Error> {
        if method != SESSION_TURN_DIFF_METHOD_NAME {
            return Err(crate::Error::method_not_found());
        }
        agent_client_protocol::util::json_cast_params(params)
    }
}

impl agent_client_protocol::JsonRpcRequest for SessionTurnDiffRequest {
    type Response = SessionTurnDiffResponse;
}

impl agent_client_protocol::JsonRpcResponse for SessionTurnDiffResponse {
    fn into_json(self, _method: &str) -> std::result::Result<serde_json::Value, crate::Error> {
        serde_json::to_value(self).map_err(|error| {
            crate::Error::internal_error().data(serde_json::json!({ "reason": error.to_string() }))
        })
    }

    fn from_value(
        _method: &str,
        value: serde_json::Value,
    ) -> std::result::Result<Self, crate::Error> {
        serde_json::from_value(value).map_err(|error| {
            crate::Error::invalid_params().data(serde_json::json!({ "reason": error.to_string() }))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn summary_request_defaults_to_latest_without_patches() {
        let request = SessionTurnDiffRequest::new("s-1");
        let wire = serde_json::to_value(&request).expect("serializes");
        assert_eq!(wire["sessionId"], "s-1");
        assert_eq!(wire["includePatches"], false);
        assert!(wire.get("turn").is_none());
        assert!(wire.get("path").is_none());
        let restored: SessionTurnDiffRequest = serde_json::from_value(wire).expect("parses");
        assert_eq!(restored, request);
    }

    #[test]
    fn patch_request_roundtrips_optional_fields() {
        let request = SessionTurnDiffRequest::new("s-1")
            .with_turn(4)
            .with_patches(true)
            .with_path("src/lib.rs");
        let wire = serde_json::to_value(&request).expect("serializes");
        assert_eq!(wire["turn"], 4);
        assert_eq!(wire["includePatches"], true);
        assert_eq!(wire["path"], "src/lib.rs");
        let restored: SessionTurnDiffRequest = serde_json::from_value(wire).expect("parses");
        assert_eq!(restored, request);
    }

    #[test]
    fn response_roundtrips_counts_and_patch_metadata() {
        let response = SessionTurnDiffResponse::new("s-1", 3)
            .files(vec![
                SessionTurnDiffFile::new("a.rs", SessionTurnDiffChange::Modified, 2, 1)
                    .patch(Some(String::from("+x\n")), false),
                SessionTurnDiffFile::new("img.png", SessionTurnDiffChange::Added, 0, 0)
                    .binary(true),
            ])
            .truncated(true);
        let wire = serde_json::to_value(&response).expect("serializes");
        assert_eq!(wire["sessionId"], "s-1");
        assert_eq!(wire["turn"], 3);
        assert_eq!(wire["files"][0]["change"], "modified");
        assert_eq!(wire["files"][0]["additions"], 2);
        assert_eq!(wire["files"][0]["deletions"], 1);
        assert_eq!(wire["files"][1]["binary"], true);
        let restored: SessionTurnDiffResponse = serde_json::from_value(wire).expect("parses");
        assert_eq!(restored, response);
    }

    #[test]
    fn change_markers_are_stable() {
        assert_eq!(SessionTurnDiffChange::Added.marker(), "A");
        assert_eq!(SessionTurnDiffChange::Modified.marker(), "M");
        assert_eq!(SessionTurnDiffChange::Deleted.marker(), "D");
        assert_eq!(SessionTurnDiffChange::Added.label(), "added");
        assert_eq!(serde_json::to_value(SessionTurnDiffChange::Deleted).unwrap(), json!("deleted"));
    }
}

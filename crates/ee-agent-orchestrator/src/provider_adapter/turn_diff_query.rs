//! `session/turn_diff` query over the orchestrator workspace snapshot store.
//!
//! Runs on the ACP server request path, never inside a model turn.  Reads the
//! selected session runtime's snapshot store and converts the bounded report
//! into protocol rows.

use ee_agent_acp_server::{ProviderError, ProviderFuture, SessionTurnDiffContext};
use ee_agent_protocol::{SessionTurnDiffChange, SessionTurnDiffFile, SessionTurnDiffResponse};

use super::OrchestratorProvider;
use crate::workspace_snapshot::{DiffChange, TurnDiffReportLookup};

pub(super) fn session_turn_diff(
    provider: &OrchestratorProvider,
    ctx: SessionTurnDiffContext,
) -> ProviderFuture<Result<SessionTurnDiffResponse, ProviderError>> {
    let sessions = provider.sessions.clone();
    Box::pin(async move {
        let session_id = ctx.session_id.to_string();
        let (runtime, workspace) = {
            let sessions = sessions.lock().expect("adapter sessions poisoned");
            let Some(session) = sessions.get(&session_id) else {
                return Err(ProviderError::InvalidRequest(format!(
                    "unknown orchestrator session: {session_id}"
                )));
            };
            (session.runtime.clone(), session.workspace.clone())
        };
        let workspace = runtime.session_workspace_override().unwrap_or(workspace);
        let snapshots = runtime.workspace_snapshots();
        let lookup = snapshots
            .turn_diff_report(
                &session_id,
                ctx.turn,
                &workspace,
                ctx.include_patches,
                ctx.path.as_deref(),
            )
            .map_err(ProviderError::from)?;
        let report = match lookup {
            TurnDiffReportLookup::Ready(report) => report,
            TurnDiffReportLookup::InProgress(turn) => {
                return Err(ProviderError::InvalidRequest(format!(
                    "turn {turn} is still in progress; changes are available after the final response"
                )));
            }
            TurnDiffReportLookup::Missing => {
                return Err(ProviderError::InvalidRequest(format!(
                    "session {session_id} has no completed captured turn"
                )));
            }
        };
        if let Some(path) = ctx.path.as_deref()
            && report.files.is_empty()
        {
            return Err(ProviderError::InvalidRequest(format!(
                "path {path:?} did not change in turn {}",
                report.turn
            )));
        }
        let files = report
            .files
            .into_iter()
            .map(|file| {
                let change = match file.change {
                    DiffChange::Added => SessionTurnDiffChange::Added,
                    DiffChange::Modified => SessionTurnDiffChange::Modified,
                    DiffChange::Deleted => SessionTurnDiffChange::Deleted,
                };
                SessionTurnDiffFile::new(file.path, change, file.additions, file.deletions)
                    .binary(file.binary)
                    .patch(file.patch, file.patch_truncated)
            })
            .collect();
        Ok(SessionTurnDiffResponse::new(ctx.session_id, report.turn)
            .files(files)
            .truncated(report.truncated))
    })
}

//! `session/turn_diff` dispatch.
//!
//! Read-only query for a settled orchestrated turn's workspace changes.  The
//! framework validates the session id before calling the provider; the
//! provider owns snapshot lookup and patch bounds.

use ee_agent_protocol::SessionTurnDiffRequest;
use serde_json::Value;

use super::{RequestDispatcher, parse_params, to_value};
use crate::error::AcpServerError;
use crate::provider::{AgentProvider, SessionTurnDiffContext};

/// Handles one `session/turn_diff` request.
pub(crate) async fn dispatch<P: AgentProvider>(
    dispatcher: &RequestDispatcher<P>,
    params: Value,
) -> Result<Value, ee_agent_protocol::Error> {
    let request: SessionTurnDiffRequest = parse_params(params)?;
    if dispatcher.sessions.get(&request.session_id).is_none() {
        return Err(AcpServerError::UnknownSession(request.session_id).into_rpc_error());
    }
    let response = dispatcher
        .with_provider_timeout(dispatcher.provider.session_turn_diff(SessionTurnDiffContext {
            session_id: request.session_id,
            turn: request.turn,
            include_patches: request.include_patches,
            path: request.path,
            metadata: request.meta,
        }))
        .await?;
    to_value(response)
}

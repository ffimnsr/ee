//! Cancellation registry for deferred client → agent requests.
//!
//! ACP v2 `$/cancel_request` names a request id the client issued.  The
//! server cancels deferred work it can stop (v2 `session/resume` replay) by
//! flipping the registered watch sender; work that already answered the
//! request (v2 `session/prompt` is acknowledged immediately) has no entry and
//! the notification is ignored per the spec.
//!
//! A per-request cancel channel is shared with the active-prompt registry so
//! connection shutdown and `session/cancel` also wake deferred tasks without
//! sending a second response.

use std::collections::HashMap;
use std::sync::Mutex;

use ee_agent_protocol::RequestId;
use tokio::sync::watch;

/// Registry of deferred client requests that can still be cancelled.
#[derive(Default)]
pub(crate) struct PendingRequestCancellations {
    inner: Mutex<HashMap<RequestId, watch::Sender<bool>>>,
}

impl PendingRequestCancellations {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Registers the shared cancel sender for a deferred request id.
    pub(crate) fn track(&self, request_id: RequestId, cancel: watch::Sender<bool>) {
        self.inner.lock().expect("request cancellations poisoned").insert(request_id, cancel);
    }

    /// Flips the cancel sender for `request_id`; returns `false` when the id
    /// is unknown or already answered so the receiver ignores it.
    pub(crate) fn cancel(&self, request_id: &RequestId) -> bool {
        let cancel = self.inner.lock().expect("request cancellations poisoned").remove(request_id);
        match cancel {
            Some(cancel) => {
                let _ = cancel.send(true);
                true
            }
            None => false,
        }
    }

    /// Removes the request entry after its response is queued (idempotent).
    pub(crate) fn finish(&self, request_id: &RequestId) {
        self.inner.lock().expect("request cancellations poisoned").remove(request_id);
    }
}

/// Resolves only after the cancellation watch flips to `true`.
///
/// A dropped sender without a cancellation signal must not cancel the
/// deferred request; the task waits instead (mirrors command cancellation).
pub(crate) async fn wait_until_cancelled(cancel: &mut watch::Receiver<bool>) {
    if cancel.wait_for(|value| *value).await.is_err() {
        std::future::pending::<()>().await;
    }
}

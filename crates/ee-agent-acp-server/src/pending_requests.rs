//! Pending agent → client request registry with cancellation notifications.
//!
//! Shared by the server run loop (which routes client responses and owns the
//! transport outbox) and every [`ClientBridge`](super::client::ClientBridge).
//! ACP v2 request cancellation (`$/cancel_request`) is emitted whenever the
//! agent stops waiting for a response: on timeout, when the owning prompt
//! ends, or when `session/cancel` abandons the foreground work.  The
//! notification is best-effort: the entry is removed locally before/after the
//! send so a later client answer is ignored as unknown.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use ee_agent_protocol::{RequestId, Response, SessionId};
use serde_json::Value;
use tokio::sync::oneshot;

use crate::client::client_error_to_provider;
use crate::error::ProviderError;

/// One in-flight agent → client request.
struct PendingRequest {
    /// The session the request belongs to (v2 foreground-state reporting).
    session_id: SessionId,
    /// The prompt that issued the request; entries are cleaned up when the
    /// owning prompt ends.
    owner: u64,
    /// Resolved by [`PendingRequests::handle_response`], a timeout, or
    /// [`PendingRequests::fail_all`].
    sender: oneshot::Sender<Result<Value, ProviderError>>,
}

/// Invoked when a pending agent → client request starts (`true`) or stops
/// (`false`) for a session.  The server uses it to report v2 `state_update`
/// foreground transitions (`requires_action` while blocked, `running` when the
/// client answers) on v2 connections.
type PendingToggle = Arc<dyn Fn(&SessionId, bool) + Send + Sync>;

/// Invoked with the request id when the agent abandons a pending request and
/// should tell the client via `$/cancel_request`.
type CancelNotifier = Arc<dyn Fn(&RequestId) + Send + Sync>;

/// Registry of in-flight agent → client requests, keyed by request id.
///
/// Shared by the server run loop (which routes inbound responses here) and
/// every [`ClientBridge`](super::client::ClientBridge) (which inserts and
/// awaits requests).
#[derive(Default)]
pub(crate) struct PendingRequests {
    inner: Mutex<HashMap<RequestId, PendingRequest>>,
    toggle: Option<PendingToggle>,
    cancel_notifier: Option<CancelNotifier>,
}

impl PendingRequests {
    #[cfg(any(test, feature = "test-utils"))]
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Creates the registry with a foreground-state toggle and a cancellation
    /// notifier; both callbacks fire with the pending request lifecycle (see
    /// [`PendingToggle`] and [`CancelNotifier`]).
    pub(crate) fn with_callbacks<T, C>(toggle: T, cancel_notifier: C) -> Self
    where
        T: Fn(&SessionId, bool) + Send + Sync + 'static,
        C: Fn(&RequestId) + Send + Sync + 'static,
    {
        Self {
            inner: Mutex::new(HashMap::new()),
            toggle: Some(Arc::new(toggle)),
            cancel_notifier: Some(Arc::new(cancel_notifier)),
        }
    }

    /// Registers a pending request before it is written to the transport.
    pub(crate) fn insert(
        &self,
        id: RequestId,
        owner: u64,
        session_id: SessionId,
        sender: oneshot::Sender<Result<Value, ProviderError>>,
    ) {
        self.notify(&session_id, true);
        self.inner
            .lock()
            .expect("pending requests poisoned")
            .insert(id, PendingRequest { session_id, owner, sender });
    }

    /// Routes one inbound JSON-RPC response envelope to its pending request.
    ///
    /// Matching requests are resolved with the result or a mapped provider
    /// error; unknown ids (late responses, unsolicited frames) are ignored
    /// with tracing debug.
    pub(crate) fn handle_response(&self, response: Response<Value>) {
        match response {
            Response::Result { id, result } => self.resolve(id, Ok(result)),
            Response::Error { id, error } => self.resolve(id, Err(client_error_to_provider(error))),
        }
    }

    /// Removes the pending request with the given id, if present, without
    /// notifying the client (used when the request was never sent).
    pub(crate) fn remove(&self, id: &RequestId) {
        let entry = self.inner.lock().expect("pending requests poisoned").remove(id);
        if let Some(entry) = entry {
            self.notify(&entry.session_id, false);
        }
    }

    /// Removes a timed-out pending request and tells the client to cancel it
    /// with `$/cancel_request` when one was still in flight.
    pub(crate) fn cancel_and_remove(&self, id: &RequestId) {
        let entry = self.inner.lock().expect("pending requests poisoned").remove(id);
        if let Some(entry) = entry {
            self.notify(&entry.session_id, false);
            self.notify_cancel(id);
        }
    }

    /// Number of pending requests (unit tests assert cleanup).
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.inner.lock().expect("pending requests poisoned").len()
    }

    /// Resolves every pending request with the given failure — used when the
    /// transport closes so blocked providers can finish.
    pub(crate) fn fail_all(&self, reason: ProviderError) {
        let entries = std::mem::take(&mut *self.inner.lock().expect("pending requests poisoned"));
        tracing::debug!(count = entries.len(), "failing pending client requests on close");
        for (_, entry) in entries {
            self.notify(&entry.session_id, false);
            let _ = entry.sender.send(Err(reason.clone()));
        }
    }

    /// Removes every pending request owned by one prompt (its bridge handle
    /// was dropped: prompt finished, was cancelled, or was aborted) and
    /// notifies the client with `$/cancel_request` for each abandoned id.
    pub(crate) fn remove_owner(&self, owner: u64) {
        let removed = {
            let mut entries = self.inner.lock().expect("pending requests poisoned");
            entries
                .extract_if(|_, entry| entry.owner == owner)
                .collect::<Vec<(RequestId, PendingRequest)>>()
        };
        for (id, entry) in removed {
            self.notify(&entry.session_id, false);
            self.notify_cancel(&id);
            // Dropping `entry.sender` surfaces "client request abandoned".
        }
    }

    /// Cancels every pending request for one session and tells the client
    /// with `$/cancel_request` for each.  Used by v2 `session/cancel`: the
    /// agent stops waiting for pending permission/elicitation work and drops
    /// the blocked provider calls with [`ProviderError::Cancellation`].
    pub(crate) fn cancel_session(&self, session_id: &SessionId) {
        let removed = {
            let mut entries = self.inner.lock().expect("pending requests poisoned");
            entries
                .extract_if(|_, entry| &entry.session_id == session_id)
                .collect::<Vec<(RequestId, PendingRequest)>>()
        };
        for (id, entry) in removed {
            self.notify(&entry.session_id, false);
            self.notify_cancel(&id);
            let _ = entry.sender.send(Err(ProviderError::Cancellation));
        }
    }

    fn resolve(&self, id: RequestId, result: Result<Value, ProviderError>) {
        let Some(entry) = self.inner.lock().expect("pending requests poisoned").remove(&id) else {
            tracing::debug!(%id, "ignoring response for unknown request id");
            return;
        };
        self.notify(&entry.session_id, false);
        let _ = entry.sender.send(result);
    }

    /// Reports a foreground-state transition (v2-only on the wire; the
    /// callback decides what to emit).
    fn notify(&self, session_id: &SessionId, pending: bool) {
        if let Some(toggle) = &self.toggle {
            toggle(session_id, pending);
        }
    }

    fn notify_cancel(&self, id: &RequestId) {
        if let Some(notifier) = &self.cancel_notifier {
            notifier(id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn registry(
        toggles: Arc<Mutex<Vec<(String, bool)>>>,
        cancels: Arc<Mutex<Vec<RequestId>>>,
    ) -> PendingRequests {
        PendingRequests::with_callbacks(
            move |session_id: &SessionId, pending: bool| {
                toggles.lock().expect("toggles poisoned").push((session_id.0.to_string(), pending));
            },
            move |id: &RequestId| {
                cancels.lock().expect("cancels poisoned").push(id.clone());
            },
        )
    }

    fn insert(
        registry: &PendingRequests,
        id: i64,
        owner: u64,
        session_id: &str,
    ) -> oneshot::Receiver<Result<Value, ProviderError>> {
        let (sender, receiver) = oneshot::channel();
        registry.insert(
            RequestId::Number(id),
            owner,
            SessionId::new(session_id.to_string()),
            sender,
        );
        receiver
    }

    #[tokio::test]
    async fn cancel_and_remove_notifies_client_and_toggle() {
        let toggles = Arc::new(Mutex::new(Vec::new()));
        let cancels = Arc::new(Mutex::new(Vec::new()));
        let pending = registry(toggles.clone(), cancels.clone());
        let _rx = insert(&pending, 7, 1, "s1");
        pending.cancel_and_remove(&RequestId::Number(7));

        assert_eq!(pending.len(), 0);
        assert_eq!(*cancels.lock().expect("cancels poisoned"), vec![RequestId::Number(7)]);
        assert_eq!(
            *toggles.lock().expect("toggles poisoned"),
            vec![(String::from("s1"), true), (String::from("s1"), false)]
        );
    }

    #[tokio::test]
    async fn remove_owner_cancels_every_abandoned_request() {
        let toggles = Arc::new(Mutex::new(Vec::new()));
        let cancels = Arc::new(Mutex::new(Vec::new()));
        let pending = registry(toggles, cancels.clone());
        let rx = insert(&pending, 1, 9, "s1");
        let _other = insert(&pending, 2, 10, "s1");
        pending.remove_owner(9);

        assert_eq!(pending.len(), 1);
        assert_eq!(*cancels.lock().expect("cancels poisoned"), vec![RequestId::Number(1)]);
        assert!(rx.await.is_err(), "sender dropped");
    }

    #[tokio::test]
    async fn cancel_session_cancels_only_that_sessions_requests() {
        let toggles = Arc::new(Mutex::new(Vec::new()));
        let cancels = Arc::new(Mutex::new(Vec::new()));
        let pending = registry(toggles, cancels.clone());
        let rx = insert(&pending, 1, 1, "s1");
        let mut other_rx = insert(&pending, 2, 2, "s2");
        pending.cancel_session(&SessionId::new("s1"));

        assert_eq!(pending.len(), 1);
        assert_eq!(*cancels.lock().expect("cancels poisoned"), vec![RequestId::Number(1)]);
        assert!(matches!(rx.await.expect("resolved"), Err(ProviderError::Cancellation)));
        assert!(
            matches!(other_rx.try_recv(), Err(oneshot::error::TryRecvError::Empty)),
            "other session request stays pending"
        );
    }

    #[tokio::test]
    async fn answered_request_is_not_cancelled() {
        let toggles = Arc::new(Mutex::new(Vec::new()));
        let cancels = Arc::new(Mutex::new(Vec::new()));
        let pending = registry(toggles, cancels.clone());
        let rx = insert(&pending, 3, 1, "s1");
        pending.handle_response(Response::Result { id: RequestId::Number(3), result: json!({}) });
        pending.cancel_and_remove(&RequestId::Number(3));

        assert_eq!(pending.len(), 0);
        assert!(cancels.lock().expect("cancels poisoned").is_empty());
        assert_eq!(rx.await.expect("resolved").expect("ok"), json!({}));
    }
}

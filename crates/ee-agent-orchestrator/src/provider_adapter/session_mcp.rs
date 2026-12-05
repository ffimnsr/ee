//! Session-scoped, long-lived MCP manager ownership.
//!
//! The adapter keeps one [`McpSessionManager`] per session and reuses it across
//! prompt turns, so external stdio/HTTP servers are spawned once and keep their
//! state. Only a descriptor replacement (a new session server list) rebuilds
//! the manager; the previous connections are closed explicitly.

use std::sync::Arc;

use ee_agent_acp_server::ClientBridge;
use tokio::sync::{Mutex, watch};

use super::{McpServerDescriptor, McpSessionManager};
use crate::McpToolPolicy;

/// One session's long-lived manager plus the descriptor generation it serves.
pub(super) struct SessionMcp {
    /// Descriptor generation that produced this manager.
    pub(super) generation: u64,
    /// Shared connection manager.
    pub(super) manager: Arc<McpSessionManager>,
}

/// Returns the session's manager, creating or replacing it when the descriptor
/// generation changed. A fresh prompt bridge/cancellation watch is installed
/// on every call so reconnects and in-flight calls observe the current turn.
pub(super) async fn manager_for_session(
    state: &Mutex<Option<SessionMcp>>,
    generation: u64,
    descriptors: &[McpServerDescriptor],
    bridge: ClientBridge,
    cancel: watch::Receiver<bool>,
    policy: &McpToolPolicy,
) -> Arc<McpSessionManager> {
    let mut guard = state.lock().await;
    if let Some(current) = guard.as_ref()
        && current.generation == generation
    {
        let manager = Arc::clone(&current.manager);
        manager.set_turn(bridge, cancel);
        return manager;
    }
    let previous = guard.take();
    let manager =
        Arc::new(McpSessionManager::new(descriptors.to_vec(), bridge, cancel, policy.clone()));
    *guard = Some(SessionMcp { generation, manager: Arc::clone(&manager) });
    drop(guard);
    if let Some(previous) = previous {
        previous.manager.shutdown().await;
    }
    manager
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Duration;

    use ee_agent_protocol::{McpServer, McpServerStdio};
    use tokio::sync::mpsc;

    use super::*;

    fn descriptor(name: &str) -> McpServerDescriptor {
        McpServerDescriptor::from_wire(McpServer::Stdio(McpServerStdio::new(
            name,
            PathBuf::from("/usr/bin/false"),
        )))
        .expect("descriptor")
    }

    fn bridge() -> ClientBridge {
        let (tx, _rx) = mpsc::unbounded_channel();
        ClientBridge::new_for_test(Duration::from_secs(60), tx)
    }

    #[tokio::test]
    async fn same_generation_reuses_one_manager() {
        let state = Mutex::new(None);
        let descriptors = vec![descriptor("srv")];
        let policy = McpToolPolicy::default();
        let (_cancel_tx, cancel) = watch::channel(false);
        let first =
            manager_for_session(&state, 0, &descriptors, bridge(), cancel.clone(), &policy).await;
        let second = manager_for_session(&state, 0, &descriptors, bridge(), cancel, &policy).await;
        assert!(Arc::ptr_eq(&first, &second), "same generation must reuse the manager");
        assert!(state.lock().await.is_some());
    }

    #[tokio::test]
    async fn descriptor_generation_change_replaces_the_manager() {
        let state = Mutex::new(None);
        let policy = McpToolPolicy::default();
        let (_cancel_tx, cancel) = watch::channel(false);
        let first =
            manager_for_session(&state, 0, &[descriptor("srv")], bridge(), cancel.clone(), &policy)
                .await;
        let second =
            manager_for_session(&state, 1, &[descriptor("srv")], bridge(), cancel, &policy).await;
        assert!(!Arc::ptr_eq(&first, &second), "new generation must rebuild the manager");
        let stored = state.lock().await;
        let stored = stored.as_ref().expect("manager stored");
        assert_eq!(stored.generation, 1);
        assert!(Arc::ptr_eq(&stored.manager, &second));
    }
}

//! Warm isolated read-only critic connections keyed by ACP agent id.
//!
//! One dedicated read-only subprocess is retained per critic agent so repeated
//! critiques reuse the connection while every run still opens and closes its own
//! ephemeral `sessionId`. Reconfigure and shutdown evict every warm process.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinHandle;

use crate::critic::{CriticAgentBroker, CriticRevisionObserver};
use crate::error::AgentError;
use crate::events::AgentEvent;
use crate::manager::AgentManager;

struct WarmEntry {
    manager: AgentManager,
    events: broadcast::Sender<AgentEvent>,
    pump: JoinHandle<()>,
}

/// Warm pool of isolated read-only critic connections.
#[derive(Clone)]
pub struct CriticWarmPool {
    base: AgentManager,
    entries: Arc<Mutex<HashMap<String, WarmEntry>>>,
}

impl CriticWarmPool {
    /// Creates a pool over the root manager; no subprocess starts yet.
    #[must_use]
    pub fn new(base: AgentManager) -> Self {
        Self { base, entries: Arc::new(Mutex::new(HashMap::new())) }
    }

    /// Builds one broker bound to the warm isolated connection for its agent.
    ///
    /// A new dedicated read-only subprocess is created lazily on first use per
    /// agent id and retained until [`Self::evict`], [`Self::clear`], or drop.
    ///
    /// # Errors
    ///
    /// Fails when the agent id is unknown or the broker config is invalid.
    pub fn broker(
        &self,
        config: crate::critic::ExternalCriticConfig,
        timeout: Option<Duration>,
        revision_observer: Arc<dyn CriticRevisionObserver>,
    ) -> Result<CriticAgentBroker, AgentError> {
        let (manager, events) = {
            let mut entries = self.entries.lock().expect("critic pool poisoned");
            if let Some(entry) = entries.get(&config.agent_id) {
                (entry.manager.clone(), entry.events.subscribe())
            } else {
                let (event_tx, mut event_rx) = mpsc::unbounded_channel();
                let manager = self.base.isolated_for_agent_with_events(
                    &config.agent_id,
                    crate::critic_policy::critic_read_only_handler(
                        self.base.handler_for_isolated_connection(),
                    ),
                    crate::critic::critic_connection_options(&self.base),
                    event_tx,
                )?;
                let (broadcast_tx, _) = broadcast::channel(256);
                let forward = broadcast_tx.clone();
                let pump = tokio::spawn(async move {
                    while let Some(event) = event_rx.recv().await {
                        if forward.send(event).is_err() {
                            // No active critique subscriber; keep the warm
                            // process alive and keep draining its private stream.
                        }
                    }
                });
                let subscription = broadcast_tx.subscribe();
                let warm = manager.clone();
                entries.insert(
                    config.agent_id.clone(),
                    WarmEntry { manager, events: broadcast_tx, pump },
                );
                (warm, subscription)
            }
        };
        CriticAgentBroker::with_warm_events(
            manager,
            config,
            timeout,
            revision_observer,
            events,
            self.base.base_permission_decider(),
        )
    }

    /// Tears down one warm critic connection.
    pub async fn evict(&self, agent_id: &str) {
        let entry = self.entries.lock().expect("critic pool poisoned").remove(agent_id);
        if let Some(entry) = entry {
            entry.pump.abort();
            entry.manager.shutdown().await;
        }
    }

    /// Tears down every warm critic connection on reload or shutdown.
    pub async fn clear(&self) {
        let entries = {
            let mut guard = self.entries.lock().expect("critic pool poisoned");
            std::mem::take(&mut *guard)
        };
        for (_, entry) in entries {
            entry.pump.abort();
            entry.manager.shutdown().await;
        }
    }
}

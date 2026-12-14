//! Live single-line critic progress for the agent status bar.

use ee_agent_host::CriticProgressEvent;

use super::super::*;

impl App {
    /// Drains pending critic progress into the status bar without touching the
    /// transcript. Completion, cancellation, and timeout replace this line.
    pub(crate) fn pump_external_critic_progress(&mut self) {
        let Some(pending) = self.agents.pending_external_critic.as_mut() else {
            return;
        };
        let mut changed = false;
        while let Ok(event) = pending.progress.try_recv() {
            changed = true;
            match event {
                CriticProgressEvent::Connecting => {
                    pending.last_activity = String::from("connecting");
                }
                CriticProgressEvent::SessionReady { .. } => {
                    pending.last_activity = String::from("reviewing");
                }
                CriticProgressEvent::ToolActivity { title, status, .. } => {
                    if status != "pending" {
                        pending.tools_seen = pending.tools_seen.saturating_add(1);
                    }
                    pending.last_activity =
                        if title.trim().is_empty() { String::from("reading") } else { title };
                }
                CriticProgressEvent::Thinking => {
                    pending.last_activity = String::from("thinking");
                }
                CriticProgressEvent::Verifying => {
                    pending.last_activity = String::from("verifying findings");
                }
            }
        }
        if !changed {
            return;
        }
        let elapsed = pending.started_at.elapsed().as_secs();
        let route = pending.route_label.clone();
        let tools = pending.tools_seen;
        let activity = pending.last_activity.clone();
        let root_session_id = pending.root_session_id.clone();
        let line =
            format!("rubber-duck [{route}] · {activity} ({tools} tools) · {elapsed}s · read-only");
        if let Some(index) =
            self.agents.threads.iter().position(|thread| thread.session_id == root_session_id)
        {
            self.agents.threads[index].set_rubber_duck_notice(line.clone());
        }
        self.backend.status_message = Some(line);
    }
}

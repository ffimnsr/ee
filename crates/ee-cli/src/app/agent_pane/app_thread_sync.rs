//! `impl App`: thread snapshot field sync.

use ee_agent_protocol::{
    PermissionOption, PermissionOptionKind, RequestPermissionOutcome, SelectedPermissionOutcome,
};

use super::super::*;
use super::format::{format_usage_info, thread_display_name};

/// Selects an offered permission option by kind. Never fabricates an option
/// the agent did not send.
pub(super) fn select_permission_option(
    options: &[PermissionOption],
    kinds: &[PermissionOptionKind],
) -> Option<RequestPermissionOutcome> {
    options.iter().find(|option| kinds.contains(&option.kind)).map(|option| {
        RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(option.option_id.clone()))
    })
}

impl App {
    pub(super) fn sync_thread_snapshot_fields(&mut self, thread_index: usize) {
        let Some(thread) = self.agents.threads.get_mut(thread_index) else {
            return;
        };
        thread.available_commands = thread.host.available_commands();
        if let Some(usage) = thread.host.usage() {
            thread.usage = Some(format_usage_info(usage.used, usage.size, usage.cost.as_ref()));
        }
        if let Some(info) = thread.host.session_info() {
            let title = match info.title.as_opt_ref() {
                Some(Some(title)) => Some(title.clone()),
                Some(None) => None,
                None => thread.session_title.clone(),
            };
            let updated_at = match info.updated_at.as_opt_ref() {
                Some(Some(updated_at)) => Some(updated_at.clone()),
                Some(None) => None,
                None => thread.session_updated_at.clone(),
            };
            thread.session_title = title;
            thread.session_updated_at = updated_at;
        }
        thread.display_name = thread_display_name(
            thread.index,
            thread.session_name.as_deref(),
            thread.session_title.as_deref(),
        );
    }
}

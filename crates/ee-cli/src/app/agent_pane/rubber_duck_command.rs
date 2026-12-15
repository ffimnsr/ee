//! Host-side `/rubber-duck` command grammar and session-local route switching.

use ee_agent_host::CritiqueTarget;
use ee_agent_protocol::{
    ContentBlock, RubberDuckCommand, RubberDuckReviewTarget, RubberDuckUseTarget, TextContent,
    parse_rubber_duck_command,
};

use super::super::*;
use super::RubberDuckRoute;
use super::app_replies::build_root_fix_prompt;
use super::thread_ui::ThreadUiState;
use crate::config::RubberDuckTarget;

impl App {
    /// Handles one `/rubber-duck` invocation. Returns `true` when consumed
    /// locally; `false` lets an advertised provider command receive the raw
    /// prompt unchanged.
    pub(super) fn agents_submit_rubber_duck(&mut self, raw_args: &str) -> bool {
        let command = match parse_rubber_duck_command(Some(raw_args)) {
            Ok(command) => command,
            Err(reason) => {
                self.backend.status_message = Some(reason);
                return true;
            }
        };
        match command {
            RubberDuckCommand::Status => {
                self.agents_show_rubber_duck_status();
                true
            }
            RubberDuckCommand::Use(target) => {
                self.agents_apply_rubber_duck_use(target);
                true
            }
            RubberDuckCommand::Review { target, question } => {
                self.agents_submit_rubber_duck_review(target, question, false)
            }
            RubberDuckCommand::Fix { target, question } => {
                self.agents_submit_rubber_duck_fix(target, question)
            }
        }
    }

    fn agents_submit_rubber_duck_fix(
        &mut self,
        target: Option<RubberDuckReviewTarget>,
        question: Option<String>,
    ) -> bool {
        // When invoked with no explicit target/question and a fresh verified
        // critique with findings already exists for the current workspace
        // revision, remediate those findings immediately without re-running
        // the critic.
        if target.is_none()
            && question.is_none()
            && let Some(active) = self.agents.active_thread_index()
            && self.agents.pending_external_critic.is_none()
            && self.agents.threads[active].state == ThreadUiState::Ready
        {
            let session_id = self.agents.threads[active].session_id.clone();
            if let Some(stored) = self.agents.last_verified_critique.get(&session_id).cloned()
                && stored.has_findings
                && !stored.stale
                && self
                    .external_critic_context()
                    .is_ok_and(|(_, _, revision, _)| revision == stored.revision)
            {
                let instruction = build_root_fix_prompt(&stored.report_json);
                self.send_agent_prompt_blocks(
                    active,
                    String::from(
                        "EE /rubber-duck fix requested; applying accepted findings under normal approvals.",
                    ),
                    vec![ContentBlock::Text(TextContent::new(instruction))],
                    None,
                );
                self.backend.status_message = Some(String::from(
                    "rubber-duck fix dispatched to root agent from latest verified review",
                ));
                return true;
            }
        }
        self.agents_submit_rubber_duck_review(target, question, true)
    }

    fn agents_submit_rubber_duck_review(
        &mut self,
        target: Option<RubberDuckReviewTarget>,
        question: Option<String>,
        fix_after_review: bool,
    ) -> bool {
        match self.resolve_rubber_duck_route() {
            RubberDuckRoute::Disabled => {
                self.backend.status_message =
                    Some(String::from("rubber duck disabled by configuration"));
                true
            }
            RubberDuckRoute::Unavailable { reason } => {
                self.backend.status_message = Some(format!("rubber duck unavailable: {reason}"));
                true
            }
            RubberDuckRoute::SameProvider { model_id } => {
                let active =
                    self.agents.active_thread_index().expect("route requires active session");
                let agent_id = self.agents.threads[active].agent_id.clone();
                let explicit = target.map(|target| match target {
                    RubberDuckReviewTarget::Diff => CritiqueTarget::Implementation,
                    RubberDuckReviewTarget::Plan => CritiqueTarget::Plan,
                });
                self.agents_submit_external_rubber_duck(
                    &agent_id,
                    Some(&model_id),
                    false,
                    explicit,
                    question,
                    fix_after_review,
                );
                true
            }
            RubberDuckRoute::CrossProvider(agent_id) => {
                let explicit = target.map(|target| match target {
                    RubberDuckReviewTarget::Diff => CritiqueTarget::Implementation,
                    RubberDuckReviewTarget::Plan => CritiqueTarget::Plan,
                });
                self.agents_submit_external_rubber_duck(
                    &agent_id,
                    None,
                    true,
                    explicit,
                    question,
                    fix_after_review,
                );
                true
            }
        }
    }

    fn agents_show_rubber_duck_status(&mut self) {
        let settings = self.config.agents.rubber_duck.clone();
        let route = self.resolve_rubber_duck_route();
        let timeout = settings
            .timeout_ms
            .map_or_else(|| String::from("none"), |timeout| format!("{timeout}ms"));
        let route_label = rubber_duck_status_route_label(&settings.target, &route);
        let line = match &route {
            RubberDuckRoute::Unavailable { reason } => format!(
                "rubber-duck: {route_label} · target {} · timeout {timeout} · {reason}",
                settings.target
            ),
            _ => format!(
                "rubber-duck: {route_label} · target {} · timeout {timeout} · read-only",
                settings.target
            ),
        };
        if let Some(active) = self.agents.active_thread_index() {
            self.agents.threads[active].push_system(line.clone());
        }
        self.backend.status_message = Some(line);
    }

    fn agents_apply_rubber_duck_use(&mut self, target: RubberDuckUseTarget) {
        let previous = self.config.agents.rubber_duck.clone();
        let next = match &target {
            RubberDuckUseTarget::Auto => crate::config::RubberDuckSettings {
                enabled: true,
                target: RubberDuckTarget::Auto,
                ..previous.clone()
            },
            RubberDuckUseTarget::Off => {
                crate::config::RubberDuckSettings { enabled: false, ..previous.clone() }
            }
            RubberDuckUseTarget::Agent(agent_id) => crate::config::RubberDuckSettings {
                enabled: true,
                target: RubberDuckTarget::Agent(agent_id.clone()),
                ..previous.clone()
            },
            RubberDuckUseTarget::Model(model_id) => crate::config::RubberDuckSettings {
                enabled: true,
                target: RubberDuckTarget::Model(model_id.clone()),
                ..previous.clone()
            },
        };
        self.config.agents.rubber_duck = next;
        let route = self.resolve_rubber_duck_route();
        let needs_validation =
            matches!(target, RubberDuckUseTarget::Agent(_) | RubberDuckUseTarget::Model(_));
        if needs_validation && let RubberDuckRoute::Unavailable { reason } = &route {
            self.config.agents.rubber_duck = previous;
            self.backend.status_message = Some(format!("rubber-duck target not applied: {reason}"));
            return;
        }
        let settings = &self.config.agents.rubber_duck;
        let timeout = settings
            .timeout_ms
            .map_or_else(|| String::from("none"), |timeout| format!("{timeout}ms"));
        let route_label = rubber_duck_status_route_label(&settings.target, &route);
        let reload_note = match target {
            RubberDuckUseTarget::Model(_) => " · session-local; applies on the next critique",
            RubberDuckUseTarget::Agent(_) => " · session-local; applies now",
            RubberDuckUseTarget::Auto | RubberDuckUseTarget::Off => " · session-local; applies now",
        };
        let line = format!(
            "rubber-duck target set: {route_label} · target {} · timeout {timeout}{reload_note}",
            settings.target
        );
        if let Some(active) = self.agents.active_thread_index() {
            self.agents.threads[active].push_system(line.clone());
        }
        self.backend.status_message = Some(line);
    }
}

fn rubber_duck_status_route_label(target: &RubberDuckTarget, route: &RubberDuckRoute) -> String {
    match route {
        RubberDuckRoute::Disabled => String::from("off"),
        RubberDuckRoute::Unavailable { .. } => match target {
            RubberDuckTarget::Auto => String::from("auto -> unavailable"),
            target => format!("{target} -> unavailable"),
        },
        _ => match target {
            RubberDuckTarget::Auto => format!("auto -> {}", route.display_label()),
            target => target.to_string(),
        },
    }
}

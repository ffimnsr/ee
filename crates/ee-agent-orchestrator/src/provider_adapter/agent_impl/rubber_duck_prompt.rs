//! Parse first-party `/rubber-duck` prompt arguments for the orchestrator.

use ee_agent_protocol::{RubberDuckCommand, RubberDuckReviewTarget, parse_rubber_duck_command};

use crate::CritiqueTarget;

/// Explicit review input or a host-only command message.
pub(super) enum ParsedManualRubberDuck {
    /// Run the critic with this target override and optional question.
    Review { target: Option<CritiqueTarget>, question: Option<String> },
    /// The command is host-local or malformed; emit this one-line message.
    Message(String),
}

pub(super) fn parse_manual_rubber_duck(instructions: Option<&str>) -> ParsedManualRubberDuck {
    match parse_rubber_duck_command(instructions) {
        Ok(RubberDuckCommand::Review { target, question }) => {
            let target = target.map(|target| match target {
                RubberDuckReviewTarget::Diff => CritiqueTarget::Implementation,
                RubberDuckReviewTarget::Plan => CritiqueTarget::Plan,
            });
            ParsedManualRubberDuck::Review { target, question }
        }
        Ok(RubberDuckCommand::Status) => ParsedManualRubberDuck::Message(String::from(
            "rubber-duck: status and route switching are host commands; configure [agents.rubber_duck] or run /rubber-duck status in ee",
        )),
        Ok(RubberDuckCommand::Use(_)) => ParsedManualRubberDuck::Message(String::from(
            "rubber-duck: /rubber-duck use is host-local; configure [agents.rubber_duck] or run it in ee",
        )),
        Err(reason) => ParsedManualRubberDuck::Message(format!("rubber-duck: {reason}")),
    }
}

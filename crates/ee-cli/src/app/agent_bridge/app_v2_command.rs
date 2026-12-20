//! `impl App`: ACP v2 agent-owned command permission classification.

use super::super::*;

use crate::policy::{
    DecisionReason, OperationIdentity, TransportKind, TrustCategory, TrustOperation, TrustOutcome,
    inspect_terminal_command, parse_terminal_command, resolve_command_cwd,
};

use super::app_trust::TrustEvaluationFlags;

/// Decision for one ACP v2 agent-owned command permission request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum V2CommandPermission {
    /// Workspace-trusted safe-read/persistent allow: answer `allow_once`.
    Allow,
    /// Safeguard or persistent/session deny: answer a reject option.
    Deny,
    /// Anything ambiguous: keep the explicit UI prompt.
    Ask,
}

impl App {
    /// Outcome of classifying one ACP v2 agent-owned command permission.
    /// The same workspace terminal grant that covers native `terminal/create`
    /// and the built-in `ee_terminal_create`/`ee_terminal_open` tools also cover validated ACP v2
    /// command subjects; the real session id and advertised mode gate it.
    pub(crate) fn v2_command_permission(
        &self,
        session_id: &str,
        command: &str,
        cwd: &std::path::Path,
    ) -> V2CommandPermission {
        let primary = self.current_workspace_root();
        let primary = std::fs::canonicalize(&primary).unwrap_or(primary);
        let roots = self.canonical_workspace_roots();
        let Ok(canonical_cwd) = resolve_command_cwd(cwd, &roots) else {
            return V2CommandPermission::Ask;
        };
        if !canonical_cwd.starts_with(&primary) {
            return V2CommandPermission::Ask;
        }
        let agent = self
            .agents
            .thread_index(session_id)
            .and_then(|index| self.agents.threads.get(index))
            .map(|thread| thread.agent_id.clone());
        let terminal_authority = self.workspace_trusted()
            && self.workspace_terminal_execution_granted()
            && self.trusted_mode_allows(session_id);
        let unrestricted = terminal_authority && self.workspace_terminal_unrestricted_granted();
        // Safeguards run before shell parsing: a destructive command behind
        // shell syntax must stay a hard deny instead of downgrading to Ask.
        if inspect_terminal_command(
            command,
            &[],
            &canonical_cwd,
            &roots,
            dirs::home_dir().as_deref(),
            &self.protected_state_paths(),
        )
        .is_some()
        {
            return V2CommandPermission::Deny;
        }
        let flags = TrustEvaluationFlags {
            workspace_execute: terminal_authority,
            workspace_execute_unrestricted: unrestricted,
            ..TrustEvaluationFlags::default()
        };
        let parsed = parse_terminal_command(command, &[]).ok();
        // Persistent/session per-command deny and mandatory-confirm rules match
        // the command identity. Evaluate them before the unrestricted grant so
        // `--unrestricted` can never bypass an explicit command deny.
        if let Some((executable, argv)) = parsed.clone() {
            let request = ee_agent_protocol::CreateTerminalRequest::new(
                ee_agent_protocol::SessionId::new(session_id),
                executable,
            )
            .args(argv)
            .cwd(Some(canonical_cwd.clone()));
            let command_operation = TrustOperation {
                workspace: self.primary_workspace_identity(),
                agent: agent.clone(),
                transport: TransportKind::Acp,
                category: TrustCategory::Execute,
                identity: OperationIdentity::Command {
                    executable: request.command.clone(),
                    argv: request.args.clone(),
                },
            };
            let fingerprint = v2_command_fingerprint(&command_operation);
            let command_decision = self.evaluate_operation_with_safeguard(
                &command_operation,
                session_id,
                &fingerprint,
                None,
                TrustEvaluationFlags {
                    workspace_execute: terminal_authority,
                    workspace_execute_unrestricted: unrestricted,
                    ..TrustEvaluationFlags::default()
                },
            );
            match command_decision.outcome {
                TrustOutcome::Allow => return V2CommandPermission::Allow,
                TrustOutcome::Deny => return V2CommandPermission::Deny,
                TrustOutcome::Confirm
                    if command_decision.reason == DecisionReason::MandatoryConfirm =>
                {
                    return V2CommandPermission::Ask;
                }
                TrustOutcome::Confirm => {}
            }
        }
        // An explicit unrestricted terminal grant deliberately covers command
        // text the strict parser cannot normalize (pipes, redirects, globs),
        // exactly like native ACP v1 and the built-in terminal tool. It only
        // runs after the per-command and safeguard checks above.
        if unrestricted {
            let operation = TrustOperation {
                workspace: self.primary_workspace_identity(),
                agent: agent.clone(),
                transport: TransportKind::Acp,
                category: TrustCategory::Execute,
                identity: OperationIdentity::Unknown,
            };
            let decision = self.evaluate_operation_with_safeguard(
                &operation,
                session_id,
                "v2-unrestricted-command",
                None,
                flags,
            );
            return match decision.outcome {
                TrustOutcome::Allow => V2CommandPermission::Allow,
                TrustOutcome::Deny => V2CommandPermission::Deny,
                TrustOutcome::Confirm => V2CommandPermission::Ask,
            };
        }
        let Some((executable, argv)) = parsed else {
            return V2CommandPermission::Ask;
        };
        // The built-in safe-read allow matches the profile identity; evaluate
        // it after the command identity so a command deny always wins.
        let request = ee_agent_protocol::CreateTerminalRequest::new(
            ee_agent_protocol::SessionId::new(session_id),
            executable,
        )
        .args(argv)
        .cwd(Some(canonical_cwd));
        let command_operation = TrustOperation {
            workspace: self.primary_workspace_identity(),
            agent: agent.clone(),
            transport: TransportKind::Acp,
            category: TrustCategory::Execute,
            identity: OperationIdentity::Command {
                executable: request.command.clone(),
                argv: request.args.clone(),
            },
        };
        let fingerprint = v2_command_fingerprint(&command_operation);
        let command_decision = self.evaluate_operation_with_safeguard(
            &command_operation,
            session_id,
            &fingerprint,
            None,
            TrustEvaluationFlags {
                workspace_execute: terminal_authority,
                workspace_execute_unrestricted: unrestricted,
                ..TrustEvaluationFlags::default()
            },
        );
        match command_decision.outcome {
            TrustOutcome::Allow => return V2CommandPermission::Allow,
            TrustOutcome::Deny => return V2CommandPermission::Deny,
            TrustOutcome::Confirm
                if command_decision.reason == DecisionReason::MandatoryConfirm =>
            {
                return V2CommandPermission::Ask;
            }
            TrustOutcome::Confirm => {}
        }
        let Some(profile) = self.profile_id_for_request(&request) else {
            return V2CommandPermission::Ask;
        };
        let operation = TrustOperation {
            workspace: self.primary_workspace_identity(),
            agent,
            transport: TransportKind::Acp,
            category: TrustCategory::Execute,
            identity: OperationIdentity::Profile { profile: profile.to_string() },
        };
        let decision = self.evaluate_operation_with_safeguard(
            &operation,
            session_id,
            &v2_command_fingerprint(&operation),
            None,
            TrustEvaluationFlags {
                workspace_execute: terminal_authority,
                workspace_execute_unrestricted: unrestricted,
                ..TrustEvaluationFlags::default()
            },
        );
        match decision.outcome {
            TrustOutcome::Allow => V2CommandPermission::Allow,
            TrustOutcome::Deny => V2CommandPermission::Deny,
            TrustOutcome::Confirm => V2CommandPermission::Ask,
        }
    }
}

/// Stable per-command session-policy fingerprint, so a session deny for one
/// ACP v2 command cannot cover a different command.
fn v2_command_fingerprint(operation: &TrustOperation) -> String {
    match &operation.identity {
        OperationIdentity::Command { executable, argv } => {
            format!("v2-command:{executable}\u{0}{}", argv.join("\u{0}"))
        }
        OperationIdentity::Profile { profile } => format!("v2-profile:{profile}"),
        _ => String::from("v2-permission"),
    }
}

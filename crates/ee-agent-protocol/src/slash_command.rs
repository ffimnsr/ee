//! Shared slash-command parsing for ACP agent providers.
//!
//! Agents advertise slash commands through `available_commands_update` and
//! receive them as ordinary `session/prompt` text; this module owns the
//! deterministic parsing both providers (and future ones) share.  A command
//! is recognized only when the first non-space character of the prompt is
//! `/`; the command name is the token up to the first whitespace, and any
//! remaining text is preserved exactly as the command's instructions (only
//! the whitespace separating the name from the instructions is normalized
//! away).  Prefix collisions such as `/compactness` never match `/compact`.

use crate::{AvailableCommand, AvailableCommandInput, UnstructuredCommandInput};

/// Slash commands owned by the ee editor/TUI surface. User command templates
/// cannot shadow these, and providers must not reuse the names for a different
/// meaning.
pub const TUI_LOCAL_COMMAND_NAMES: &[&str] = &[
    "quit",
    "q",
    "quit_full",
    "qf",
    "help",
    "status",
    "doctor",
    "init",
    "review",
    "security-review",
    "diff",
    "changes",
    "copy",
    "rename",
    "new",
    "new_thread",
    "archive",
    "delete",
    "fork",
    "sessions",
    "export",
    "stop",
    "steer",
    "resume",
    "discard",
    "reconnect",
    "login",
    "logout",
    "next",
    "prev",
    "clear",
    "layout",
    "thoughts",
    "config",
    "reload",
    "mcp",
    "memory",
    "approval",
    "trust",
    "permissions",
    "context",
    "mention",
    "add-dir",
    "tasks",
    "ps",
    "terminals",
    "terminal",
    "mode",
    "model",
    "agent",
    "queue",
    "details",
    "transcript",
    "draft",
    "keys",
];

/// The advertised slash-command name for LLM session compaction.
pub const COMPACT_COMMAND_NAME: &str = "compact";

/// The advertised slash-command name for bounded contrasting-model critique.
pub const RUBBER_DUCK_COMMAND_NAME: &str = "rubber-duck";

/// The advertised slash-command name for discarding a paused turn's pending
/// checkpoint (manual-resume rejection).  Only meaningful when recovery is
/// enabled and a recoverable interruption is pending.
pub const DISCARD_COMMAND_NAME: &str = "discard";

/// The advertised slash-command name for continuing a paused turn from its
/// pending checkpoint without re-sending the original prompt.  Covers the
/// client-crash case: after `session/resume` or `session/load`, the client
/// types `/resume` and the turn continues even though the original prompt
/// text is lost.  Without a pending checkpoint the command is an ordinary
/// prompt.
pub const RESUME_COMMAND_NAME: &str = "resume";

/// The advertised slash-command name for forking the current session from a
/// stored checkpoint. The optional argument is the checkpoint sequence; when
/// omitted the newest checkpoint is used.
pub const BRANCH_COMMAND_NAME: &str = "branch";

/// The advertised slash-command name for restoring the current session in
/// place to a stored checkpoint. The optional argument is the checkpoint
/// sequence; when omitted the newest checkpoint is used.
pub const REVERT_COMMAND_NAME: &str = "revert";

/// The advertised slash-command name for reporting one turn's workspace diff.
/// The optional argument is the turn sequence; when omitted the newest turn is
/// used.
pub const DIFF_COMMAND_NAME: &str = "turn-diff";

/// The advertised slash-command name for writing a bounded session transfer
/// document (redacted by default).
pub const EXPORT_SESSION_COMMAND_NAME: &str = "export-session";

/// The advertised slash-command name for importing a session transfer
/// document into an empty session.
pub const IMPORT_SESSION_COMMAND_NAME: &str = "import-session";

/// The advertised slash-command name for selecting a user-defined primary
/// agent. Distinct from the CLI's `/agent` model-switch alias so the two
/// layers cannot intercept each other. The optional argument is the agent
/// name; when omitted the provider lists the available primary agents.
pub const PRIMARY_AGENT_COMMAND_NAME: &str = "primary-agent";

/// The advertised slash-command name for reflecting on the last task and
/// writing at most one contrast-backed experience entry. The optional
/// arguments override the library domain and experience-library root.
pub const REFLECT_COMMAND_NAME: &str = "reflect";

/// The advertised slash-command name for the recursive harness improvement
/// loop. Arguments: `k=N`, `mode=parallel|sequential`, `workers=N`, `dry-run`,
/// `no-reflect`.
pub const HARNESS_COMMAND_NAME: &str = "harness";

/// The advertised slash-command name for applying the last harness run's
/// chosen tree to the active `.agents` surface after confirmation.
pub const ADOPT_COMMAND_NAME: &str = "adopt";

/// The advertised slash-command name for the outer fresh-context Ralph loop.
/// Arguments: optional leading `max=N`, `stalled=N`, `verify="<cmd>"`,
/// `promise=<TOKEN>`, followed by the goal text.
pub const RALPH_COMMAND_NAME: &str = "ralph";

/// One parsed slash command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlashCommand {
    /// The command name token (e.g. `compact`).
    pub name: String,
    /// Optional instruction text after the command name, preserved exactly
    /// (interior and trailing whitespace untouched); `None` when the prompt
    /// carries nothing after the name.
    pub instructions: Option<String>,
}

/// Parses a prompt as a slash command, or returns `None` when the prompt is
/// not a command (first non-space character is not `/`) or names nothing.
///
/// The command name is the token up to the first whitespace; leading
/// whitespace is ignored before the `/`, and the whitespace separating the
/// name from the instructions is normalized away (the instructions
/// themselves are preserved exactly).
#[must_use]
pub fn parse_slash_command(text: &str) -> Option<SlashCommand> {
    let trimmed = text.trim_start();
    if !trimmed.starts_with('/') {
        return None;
    }
    let mut parts = trimmed[1..].splitn(2, char::is_whitespace);
    let name = parts.next()?;
    if name.is_empty() {
        return None;
    }
    let rest = parts.next().unwrap_or_default();
    let instructions = rest.trim_start();
    Some(SlashCommand {
        name: name.to_string(),
        instructions: (!instructions.is_empty()).then(|| instructions.to_string()),
    })
}

/// Whether the prompt is a `/compact` (or `/compact <instructions>`) command.
#[must_use]
pub fn is_compact_command(text: &str) -> bool {
    parse_slash_command(text).is_some_and(|command| command.name == COMPACT_COMMAND_NAME)
}

/// Explicit review target selected by a `/rubber-duck` shorthand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RubberDuckReviewTarget {
    /// Review current diff/implementation work.
    Diff,
    /// Review the active plan or last assistant response.
    Plan,
}

/// Session-local target selected by `/rubber-duck use`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RubberDuckUseTarget {
    /// Let the host prefer same-provider and fall back cross-provider.
    Auto,
    /// Disable the critic.
    Off,
    /// Route to another configured agent.
    Agent(String),
    /// Use a contrasting model on the active provider.
    Model(String),
}

/// Parsed `/rubber-duck` grammar owned by the client-side critic handler.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RubberDuckCommand {
    /// Run a review. `target` is an explicit shorthand; `None` means auto.
    Review { target: Option<RubberDuckReviewTarget>, question: Option<String> },
    /// Fix accepted findings from the latest fresh review, or run a review and
    /// immediately ask the root agent to fix accepted findings under normal
    /// approval gates.
    Fix { target: Option<RubberDuckReviewTarget>, question: Option<String> },
    /// Show the resolved host route.
    Status,
    /// Apply a session-local host route override.
    Use(RubberDuckUseTarget),
}

/// Parses `/rubber-duck` arguments.
///
/// `instructions` is the text after the command name. An empty value selects
/// the automatic target. A leading `diff` or `plan` token selects an explicit
/// target and leaves the remaining text as the optional question. `fix`
/// requests root remediation of accepted findings (accepting optional `diff`
/// or `plan` and question). `status` and `use` are exact host shorthands;
/// every other text is a user question.
///
/// # Errors
///
/// Returns a user-facing usage message when `use` is malformed.
pub fn parse_rubber_duck_command(instructions: Option<&str>) -> Result<RubberDuckCommand, String> {
    let Some(text) = instructions.map(str::trim).filter(|text| !text.is_empty()) else {
        return Ok(RubberDuckCommand::Review { target: None, question: None });
    };
    let (head, rest) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    let rest = rest.trim();
    match head {
        "status" if rest.is_empty() => Ok(RubberDuckCommand::Status),
        "use" => parse_rubber_duck_use(rest).map(RubberDuckCommand::Use),
        "fix" => Ok(parse_rubber_duck_fix(rest)),
        "diff" => Ok(RubberDuckCommand::Review {
            target: Some(RubberDuckReviewTarget::Diff),
            question: non_empty_question(rest),
        }),
        "plan" => Ok(RubberDuckCommand::Review {
            target: Some(RubberDuckReviewTarget::Plan),
            question: non_empty_question(rest),
        }),
        _ => Ok(RubberDuckCommand::Review { target: None, question: Some(text.to_string()) }),
    }
}

fn parse_rubber_duck_fix(rest: &str) -> RubberDuckCommand {
    if rest.is_empty() {
        return RubberDuckCommand::Fix { target: None, question: None };
    }
    let (head, tail) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    let tail = tail.trim();
    match head {
        "diff" => RubberDuckCommand::Fix {
            target: Some(RubberDuckReviewTarget::Diff),
            question: non_empty_question(tail),
        },
        "plan" => RubberDuckCommand::Fix {
            target: Some(RubberDuckReviewTarget::Plan),
            question: non_empty_question(tail),
        },
        _ => RubberDuckCommand::Fix { target: None, question: Some(rest.to_string()) },
    }
}

fn parse_rubber_duck_use(value: &str) -> Result<RubberDuckUseTarget, String> {
    const USAGE: &str = "usage: /rubber-duck use auto|off|agent:<id>|model:<id>";
    let value = value.trim();
    if value == "auto" {
        return Ok(RubberDuckUseTarget::Auto);
    }
    if value == "off" {
        return Ok(RubberDuckUseTarget::Off);
    }
    if let Some(agent_id) = value.strip_prefix("agent:") {
        return validate_use_id("agent", agent_id).map(RubberDuckUseTarget::Agent);
    }
    if let Some(model_id) = value.strip_prefix("model:") {
        return validate_use_id("model", model_id).map(RubberDuckUseTarget::Model);
    }
    Err(USAGE.into())
}

fn validate_use_id(kind: &str, value: &str) -> Result<String, String> {
    if value.is_empty()
        || value.chars().any(|character| character.is_whitespace() || character.is_control())
    {
        return Err(format!("usage: /rubber-duck use {kind}:<id> requires a non-empty id"));
    }
    Ok(value.to_string())
}

fn non_empty_question(value: &str) -> Option<String> {
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_string())
}

/// The `/compact` command advertised by providers through
/// `available_commands_update`: name, description, and an unstructured input
/// hint shown as a draft placeholder by clients.
#[must_use]
pub fn compact_available_command() -> AvailableCommand {
    AvailableCommand::new(
        COMPACT_COMMAND_NAME,
        "Summarize the session's history into a compact continuation summary, preserving decisions, constraints, and validation results.",
    )
    .input(AvailableCommandInput::Unstructured(UnstructuredCommandInput::new(
        "optional instructions for what the summary must preserve",
    )))
}

/// The `/agent` command advertised by providers that discover user-defined
/// The `/primary-agent` command advertised by providers that discover
/// user-defined primary agents. The optional argument is an agent name.
#[must_use]
pub fn primary_agent_available_command() -> AvailableCommand {
    AvailableCommand::new(
        PRIMARY_AGENT_COMMAND_NAME,
        "List or select a user-defined primary agent from .agents/agents or the ee config root.",
    )
    .input(AvailableCommandInput::Unstructured(UnstructuredCommandInput::new(
        "agent name (omit to list)",
    )))
}

/// The `/reflect` command advertised by providers that can curate a session
/// reflection into the workspace experience library.
#[must_use]
pub fn reflect_available_command() -> AvailableCommand {
    AvailableCommand::new(
        REFLECT_COMMAND_NAME,
        "Reflect on the last task and write at most one contrast-backed experience entry after confirmation.",
    )
    .input(AvailableCommandInput::Unstructured(UnstructuredCommandInput::new(
        "optional domain and --library-root DIR",
    )))
}

/// The `/harness` command advertised by providers that can run the recursive
/// harness improvement loop over the last task.
#[must_use]
pub fn harness_available_command() -> AvailableCommand {
    AvailableCommand::new(
        HARNESS_COMMAND_NAME,
        "Run one task through Propose -> Probe -> Compose -> Select and reflect on the result.",
    )
    .input(AvailableCommandInput::Unstructured(UnstructuredCommandInput::new(
        "k=N mode=parallel|sequential workers=N dry-run no-reflect",
    )))
}

/// The `/adopt` command advertised by providers that can apply the last
/// harness run's chosen tree to the active `.agents` surface.
#[must_use]
pub fn adopt_available_command() -> AvailableCommand {
    AvailableCommand::new(
        ADOPT_COMMAND_NAME,
        "Apply the last `/harness` run's chosen tree to the managed `.agents` surface after a diff and explicit confirmation.",
    )
    .input(AvailableCommandInput::Unstructured(UnstructuredCommandInput::new(
        "optional --include-memories",
    )))
}

/// The `/ralph` command advertised by orchestrated providers: runs a bounded
/// fresh-context outer loop over persistent workspace state until deterministic
/// verification passes or a budget/stall limit stops it.
#[must_use]
pub fn ralph_available_command() -> AvailableCommand {
    AvailableCommand::new(
        RALPH_COMMAND_NAME,
        "Run a bounded fresh-context Ralph loop until deterministic verification passes.",
    )
    .input(AvailableCommandInput::Unstructured(UnstructuredCommandInput::new(
        "[max=N] [stalled=N] [verify=\"<cmd>\"] [promise=<TOKEN>] <goal>",
    )))
}

/// The `/discard` command advertised by providers when recovery is enabled:
/// rejects the pending checkpoint of a paused turn, dropping the interrupted
/// work instead of resuming it.
#[must_use]
pub fn discard_available_command() -> AvailableCommand {
    AvailableCommand::new(
        DISCARD_COMMAND_NAME,
        "Discard the paused turn's checkpoint and drop its incomplete work.",
    )
}

/// Whether the prompt is a `/resume` (or `/resume <instructions>`) command.
#[must_use]
pub fn is_resume_command(text: &str) -> bool {
    parse_slash_command(text).is_some_and(|command| command.name == RESUME_COMMAND_NAME)
}

/// The `/resume` command advertised by providers when recovery is enabled:
/// continues a paused turn from its pending checkpoint without the original
/// prompt (client-crash continuation).
#[must_use]
pub fn resume_available_command() -> AvailableCommand {
    AvailableCommand::new(
        RESUME_COMMAND_NAME,
        "Continue the paused turn from its checkpoint without re-sending the original prompt.",
    )
}

/// The `/branch` command advertised by providers with checkpoint branching:
/// forks the session from a stored checkpoint sequence.
#[must_use]
pub fn branch_available_command() -> AvailableCommand {
    AvailableCommand::new(
        BRANCH_COMMAND_NAME,
        "Fork the current session from a stored checkpoint, cloning task, memory, and budget state.",
    )
    .input(AvailableCommandInput::Unstructured(UnstructuredCommandInput::new(
        "optional checkpoint sequence (defaults to the newest checkpoint)",
    )))
}

/// Whether the prompt is a `/revert` (or `/revert <checkpoint_seq>`) command.
#[must_use]
pub fn is_revert_command(text: &str) -> bool {
    parse_slash_command(text).is_some_and(|command| command.name == REVERT_COMMAND_NAME)
}

/// The `/revert` command advertised by providers with checkpoint restore:
/// restores the session in place to a stored checkpoint sequence.
#[must_use]
pub fn revert_available_command() -> AvailableCommand {
    AvailableCommand::new(
        REVERT_COMMAND_NAME,
        "Restore the current session in place to a stored checkpoint. Task, memory, budget, and logged conversation state are restored; workspace files are not changed unless --files is used.",
    )
    .input(AvailableCommandInput::Unstructured(UnstructuredCommandInput::new(
        "optional sequence; --files [paths...] restores workspace files from the pre-turn snapshot",
    )))
}

/// The `/diff` command advertised by providers with workspace snapshots:
/// reports the files and structured patches a turn changed.
#[must_use]
pub fn diff_available_command() -> AvailableCommand {
    AvailableCommand::new(
        DIFF_COMMAND_NAME,
        "Report the files and unified patches changed by one turn's start/end workspace snapshots.",
    )
    .input(AvailableCommandInput::Unstructured(UnstructuredCommandInput::new(
        "optional turn sequence (defaults to the newest captured turn)",
    )))
}

/// The `/export-session` command advertised by providers with a durable
/// session log: writes a bounded JSON transfer document (redacted by default).
#[must_use]
pub fn export_session_available_command() -> AvailableCommand {
    AvailableCommand::new(
        EXPORT_SESSION_COMMAND_NAME,
        "Write a bounded session transfer document. Redacted by default; pass --include-content for full text and tool data.",
    )
    .input(AvailableCommandInput::Unstructured(UnstructuredCommandInput::new(
        "optional output path and --include-content",
    )))
}

/// The `/import-session` command advertised by providers with a durable
/// session log: validates a transfer document and seeds the current empty
/// session from it.
#[must_use]
pub fn import_session_available_command() -> AvailableCommand {
    AvailableCommand::new(
        IMPORT_SESSION_COMMAND_NAME,
        "Import a session transfer document into the current empty session; the imported transcript is restored for the next turn.",
    )
    .input(AvailableCommandInput::Unstructured(UnstructuredCommandInput::new(
        "path to an exported .json document",
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_exact_command() {
        assert_eq!(
            parse_slash_command("/compact"),
            Some(SlashCommand { name: "compact".into(), instructions: None })
        );
    }

    #[test]
    fn parses_command_with_leading_whitespace() {
        assert_eq!(
            parse_slash_command("  \t/compact"),
            Some(SlashCommand { name: "compact".into(), instructions: None })
        );
    }

    #[test]
    fn parses_command_with_instructions_preserved_exactly() {
        // Interior spacing, case, and trailing text survive untouched; only
        // the whitespace between the name and the instructions is skipped.
        assert_eq!(
            parse_slash_command("/compact   focus on the  Auth  module "),
            Some(SlashCommand {
                name: "compact".into(),
                instructions: Some("focus on the  Auth  module ".into()),
            })
        );
        assert_eq!(
            parse_slash_command("/compact keep API v2"),
            Some(SlashCommand { name: "compact".into(), instructions: Some("keep API v2".into()) })
        );
    }

    #[test]
    fn command_with_only_whitespace_after_name_has_no_instructions() {
        assert_eq!(
            parse_slash_command("/compact   "),
            Some(SlashCommand { name: "compact".into(), instructions: None })
        );
    }

    #[test]
    fn empty_and_normal_prompts_are_not_commands() {
        assert_eq!(parse_slash_command(""), None);
        assert_eq!(parse_slash_command("   "), None);
        assert_eq!(parse_slash_command("hello world"), None);
        assert_eq!(parse_slash_command("fix the /compact parser"), None);
        assert_eq!(parse_slash_command("compact"), None, "no slash, no command");
        assert_eq!(parse_slash_command("/"), None, "bare slash names nothing");
    }

    #[test]
    fn prefix_collisions_never_match() {
        assert_eq!(
            parse_slash_command("/compactness"),
            Some(SlashCommand { name: "compactness".into(), instructions: None })
        );
        assert!(!is_compact_command("/compactness"));
        assert!(!is_compact_command("/compactx"));
        assert!(!is_compact_command("  /compactor"));
    }

    #[test]
    fn compact_detection_matches_name_exactly() {
        assert!(is_compact_command("/compact"));
        assert!(is_compact_command("/compact with instructions"));
        assert!(is_compact_command("  /compact"));
        assert!(!is_compact_command("compact"));
        assert!(!is_compact_command("/compactness"));
        assert!(!is_compact_command("/compactness with args"));
        assert!(!is_compact_command("run /compact now"));
    }

    #[test]
    fn rubber_duck_slash_command_preserves_question() {
        assert_eq!(
            parse_slash_command("/rubber-duck   Why  this API? "),
            Some(SlashCommand {
                name: RUBBER_DUCK_COMMAND_NAME.into(),
                instructions: Some("Why  this API? ".into()),
            })
        );
    }

    #[test]
    fn rubber_duck_shorthands_parse_to_review_targets() {
        assert_eq!(
            parse_rubber_duck_command(None),
            Ok(RubberDuckCommand::Review { target: None, question: None })
        );
        assert_eq!(
            parse_rubber_duck_command(Some("  ")),
            Ok(RubberDuckCommand::Review { target: None, question: None })
        );
        assert_eq!(
            parse_rubber_duck_command(Some("diff")),
            Ok(RubberDuckCommand::Review {
                target: Some(RubberDuckReviewTarget::Diff),
                question: None,
            })
        );
        assert_eq!(
            parse_rubber_duck_command(Some("plan check migration ordering")),
            Ok(RubberDuckCommand::Review {
                target: Some(RubberDuckReviewTarget::Plan),
                question: Some("check migration ordering".into()),
            })
        );
        assert_eq!(
            parse_rubber_duck_command(Some("why does auth fail?")),
            Ok(RubberDuckCommand::Review {
                target: None,
                question: Some("why does auth fail?".into()),
            })
        );
        assert_eq!(
            parse_rubber_duck_command(Some("fix")),
            Ok(RubberDuckCommand::Fix { target: None, question: None })
        );
        assert_eq!(
            parse_rubber_duck_command(Some("fix diff")),
            Ok(RubberDuckCommand::Fix {
                target: Some(RubberDuckReviewTarget::Diff),
                question: None,
            })
        );
        assert_eq!(
            parse_rubber_duck_command(Some("fix plan check ordering")),
            Ok(RubberDuckCommand::Fix {
                target: Some(RubberDuckReviewTarget::Plan),
                question: Some("check ordering".into()),
            })
        );
        assert_eq!(
            parse_rubber_duck_command(Some("fix tighten auth checks")),
            Ok(RubberDuckCommand::Fix {
                target: None,
                question: Some("tighten auth checks".into()),
            })
        );
    }

    #[test]
    fn rubber_duck_status_and_use_parse_and_reject_invalid_targets() {
        assert_eq!(parse_rubber_duck_command(Some("status")), Ok(RubberDuckCommand::Status));
        assert_eq!(
            parse_rubber_duck_command(Some("use auto")),
            Ok(RubberDuckCommand::Use(RubberDuckUseTarget::Auto))
        );
        assert_eq!(
            parse_rubber_duck_command(Some("use off")),
            Ok(RubberDuckCommand::Use(RubberDuckUseTarget::Off))
        );
        assert_eq!(
            parse_rubber_duck_command(Some("use agent:beta")),
            Ok(RubberDuckCommand::Use(RubberDuckUseTarget::Agent("beta".into())))
        );
        assert_eq!(
            parse_rubber_duck_command(Some("use model:openai/gpt-5")),
            Ok(RubberDuckCommand::Use(RubberDuckUseTarget::Model("openai/gpt-5".into())))
        );
        assert!(parse_rubber_duck_command(Some("use")).is_err());
        assert!(parse_rubber_duck_command(Some("use nope")).is_err());
        assert!(parse_rubber_duck_command(Some("use agent:")).is_err());
        assert!(parse_rubber_duck_command(Some("use model:")).is_err());
    }

    #[test]
    fn resume_detection_matches_name_exactly() {
        assert!(is_resume_command("/resume"));
        assert!(is_resume_command("/resume keep going"));
        assert!(is_resume_command("  /resume"));
        assert!(!is_resume_command("resume"));
        assert!(!is_resume_command("/resumed"));
        assert!(!is_resume_command("/compact"));
        assert!(!is_resume_command("run /resume now"));
    }

    #[test]
    fn advertised_branch_command_carries_name_description_and_sequence_hint() {
        let command = branch_available_command();
        assert_eq!(command.name, BRANCH_COMMAND_NAME);
        assert!(!command.description.is_empty(), "description advertised");
        let hint = match command.input.as_ref().expect("input advertised") {
            AvailableCommandInput::Unstructured(input) => input.hint.clone(),
            _ => panic!("expected unstructured input"),
        };
        assert!(hint.contains("checkpoint sequence"), "{hint}");
        let json = serde_json::to_string(&command).expect("serializes");
        assert!(json.contains("branch"), "{json}");
        assert_eq!(
            parse_slash_command("/branch 7").map(|parsed| parsed.name),
            Some(BRANCH_COMMAND_NAME.into())
        );
    }

    #[test]
    fn revert_detection_matches_name_exactly() {
        assert!(is_revert_command("/revert"));
        assert!(is_revert_command("/revert 7"));
        assert!(!is_revert_command("revert"));
        assert!(!is_revert_command("/reverted"));
        assert!(!is_revert_command("/branch"));
    }

    #[test]
    fn advertised_revert_command_carries_name_description_and_sequence_hint() {
        let command = revert_available_command();
        assert_eq!(command.name, REVERT_COMMAND_NAME);
        assert!(!command.description.is_empty(), "description advertised");
        let hint = match command.input.as_ref().expect("input advertised") {
            AvailableCommandInput::Unstructured(input) => input.hint.clone(),
            _ => panic!("expected unstructured input"),
        };
        assert!(hint.contains("pre-turn snapshot"), "{hint}");
    }

    #[test]
    fn advertised_turn_diff_command_carries_name_and_turn_hint() {
        let command = diff_available_command();
        assert_eq!(command.name, DIFF_COMMAND_NAME);
        assert!(!command.description.is_empty(), "description advertised");
        let hint = match command.input.as_ref().expect("input advertised") {
            AvailableCommandInput::Unstructured(input) => input.hint.clone(),
            _ => panic!("expected unstructured input"),
        };
        assert!(hint.contains("turn sequence"), "{hint}");
    }

    #[test]
    fn advertised_resume_command_carries_name_and_description() {
        let command = resume_available_command();
        assert_eq!(command.name, RESUME_COMMAND_NAME);
        assert!(!command.description.is_empty(), "description advertised");
        assert!(command.input.is_none(), "/resume carries no input hint");
        let json = serde_json::to_string(&command).expect("serializes");
        let restored: AvailableCommand = serde_json::from_str(&json).expect("parses");
        assert_eq!(restored, command);
        assert!(json.contains("resume"), "{json}");
    }

    #[test]
    fn advertised_compact_command_carries_description_and_input_hint() {
        let command = compact_available_command();
        assert_eq!(command.name, COMPACT_COMMAND_NAME);
        assert!(!command.description.is_empty(), "description advertised");
        let hint = match command.input.expect("input advertised") {
            AvailableCommandInput::Unstructured(input) => input.hint,
            _ => panic!("expected unstructured input"),
        };
        assert!(!hint.is_empty(), "hint advertised");
    }

    #[test]
    fn advertised_command_roundtrips_through_json() {
        let command = compact_available_command();
        let json = serde_json::to_string(&command).expect("serializes");
        let restored: AvailableCommand = serde_json::from_str(&json).expect("parses");
        assert_eq!(restored, command);
        assert!(json.contains("compact"), "{json}");
        assert!(json.contains("hint"), "{json}");
    }
}

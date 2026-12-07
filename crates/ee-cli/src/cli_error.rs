//! Shared rendering for user-facing CLI failures.
//!
//! Every fatal command error goes through one format: a single `error:` prefix,
//! the original `Display` message, and no stacked labels such as
//! `ee: error: fatal: ...` or Rust `Debug` wrappers like `Custom { .. }`.

use std::fmt::Display;

/// Drops redundant leading labels (`error:`, `fatal:`, `ee:`) so callers never
/// print stacked prefixes such as `error: fatal: any`.
pub(crate) fn flatten_cli_message(mut message: &str) -> &str {
    loop {
        let Some(next) =
            ["error: ", "fatal: ", "ee: "].iter().find_map(|prefix| message.strip_prefix(prefix))
        else {
            return message;
        };
        let next = next.trim();
        if next.is_empty() {
            return message;
        }
        message = next;
    }
}

/// Renders one failure as `error: <message>`.
pub(crate) fn render_cli_error(error: &dyn Display) -> String {
    let rendered = error.to_string();
    render_cli_message(rendered.trim())
}

/// Renders a context label with its cause as `error: <context> (<cause>)`.
pub(crate) fn render_cli_error_context(context: &str, error: &dyn Display) -> String {
    let rendered = error.to_string();
    let detail = flatten_cli_message(rendered.trim());
    if detail.is_empty() {
        format!("error: {context}")
    } else {
        format!("error: {context} ({detail})")
    }
}

/// Renders a plain message as `error: <message>`.
pub(crate) fn render_cli_message(message: &str) -> String {
    let message = flatten_cli_message(message.trim());
    if message.is_empty() {
        String::from("error: command failed without additional details")
    } else {
        format!("error: {message}")
    }
}

pub(crate) fn print_cli_error(error: &dyn Display) {
    eprintln!("{}", render_cli_error(error));
}

pub(crate) fn print_cli_error_context(context: &str, error: &dyn Display) {
    eprintln!("{}", render_cli_error_context(context, error));
}

pub(crate) fn exit_cli_error(error: &dyn Display) -> ! {
    print_cli_error(error);
    std::process::exit(1);
}

pub(crate) fn exit_cli_error_context(context: &str, error: &dyn Display) -> ! {
    print_cli_error_context(context, error);
    std::process::exit(1);
}

pub(crate) fn exit_cli_message(message: &str) -> ! {
    eprintln!("{}", render_cli_message(message));
    std::process::exit(1);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_rendering_flattens_prefix_stacks() {
        assert_eq!(render_cli_message("error: fatal: any"), "error: any");
        assert_eq!(render_cli_message("ee: error: boom"), "error: boom");
        assert_eq!(render_cli_message("fatal: missing file"), "error: missing file");
    }

    #[test]
    fn context_rendering_keeps_one_prefix_and_one_separator() {
        let error = std::io::Error::other("permission denied");
        let rendered = render_cli_error_context("cannot read config", &error);

        assert_eq!(rendered, "error: cannot read config (permission denied)");
        assert!(!rendered.contains("error: error:"));
    }

    #[test]
    fn empty_errors_still_name_the_failure() {
        assert_eq!(render_cli_message(""), "error: command failed without additional details");
    }
}

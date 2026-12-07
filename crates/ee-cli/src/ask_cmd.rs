//! `ee ask` and `ee agent <PROMPT...>` one-shot execution.

use std::io;
use std::time::Duration;

use crate::args::AskArgs;

pub(crate) fn run(args: AskArgs) -> io::Result<()> {
    let stdin = crate::agent_headless::read_stdin_prompt().map_err(io::Error::other)?;
    run_with_stdin(args, stdin)
}

pub(crate) fn run_with_stdin(args: AskArgs, stdin: Option<String>) -> io::Result<()> {
    let prompt = compose_prompt(&args.prompt, stdin)?;
    let result = crate::agent_headless::ask(
        args.agent.as_deref(),
        prompt,
        Duration::from_secs(args.timeout_secs.max(1)),
    )
    .map_err(io::Error::other)?;
    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "agent": result.agent_id,
                "session_id": result.session_id,
                "text": result.text,
            }))
            .map_err(|error| io::Error::other(error.to_string()))?
        );
    } else {
        println!("{}", result.text);
    }
    Ok(())
}

fn compose_prompt(parts: &[String], stdin: Option<String>) -> io::Result<String> {
    let mut prompt = parts.join(" ").trim().to_owned();
    if let Some(stdin) = stdin {
        if prompt.is_empty() {
            prompt = stdin;
        } else {
            prompt.push_str("\n\n");
            prompt.push_str(&stdin);
        }
    }
    if prompt.trim().is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "provide a prompt argument or pipe text on stdin",
        ));
    }
    Ok(prompt)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_and_piped_context_are_composed_in_order() {
        assert_eq!(compose_prompt(&[], None).unwrap_err().kind(), io::ErrorKind::InvalidInput);
        assert_eq!(
            compose_prompt(&[String::from("explain"), String::from("this")], None).unwrap(),
            "explain this"
        );
        assert_eq!(
            compose_prompt(&[String::from("explain")], Some(String::from("diff text"))).unwrap(),
            "explain\n\ndiff text"
        );
        assert_eq!(compose_prompt(&[], Some(String::from("diff text"))).unwrap(), "diff text");
    }
}

use super::*;
use ee_agent_protocol::{CreateTerminalRequest, EnvVariable, SessionId};

#[test]
fn terminal_error_codes_are_stable() {
    assert_eq!(TerminalErrorCode::NotOwned.as_str(), "terminal_not_owned");
    assert_eq!(TerminalErrorCode::NotFound.as_str(), "terminal_not_found");
    assert_eq!(TerminalErrorCode::KindMismatch.as_str(), "terminal_kind_mismatch");
    assert_eq!(TerminalErrorCode::LimitReached.as_str(), "terminal_limit_reached");
    assert!(TerminalError::NotOwned.to_string().starts_with("terminal_not_owned: "));
    assert!(TerminalError::NotFound.to_string().starts_with("terminal_not_found: "));
    assert!(TerminalError::KindMismatch.to_string().starts_with("terminal_kind_mismatch: "));
    assert!(
        TerminalError::LimitReached { limit: 8 }
            .to_string()
            .starts_with("terminal_limit_reached: ")
    );
}

#[test]
fn terminal_env_rejects_shell_syntax_and_reserved_host_signals() {
    let mut request = CreateTerminalRequest::new(SessionId::new("s1"), "true");
    request.env = vec![EnvVariable::new("EVIL;touch /tmp/pwned", "1")];
    let error = validate_terminal_env(&request).expect_err("injected name rejected");
    assert!(error.to_string().contains("valid shell identifier"), "{error}");

    request.env = vec![EnvVariable::new("EE_WORKSPACE_TRUSTED", "1")];
    let error = validate_terminal_env(&request).expect_err("reserved name rejected");
    assert!(error.to_string().contains("reserved"), "{error}");

    request.env = vec![EnvVariable::new("SAFE_NAME", "1")];
    validate_terminal_env(&request).expect("valid name accepted");
}

#[test]
fn bounded_output_truncates_from_front_at_char_boundary() {
    let mut output = BoundedOutput::new(10);
    output.push(TerminalOutputStream::Stdout, "hello world".as_bytes());
    assert!(output.truncated());
    assert_eq!(output.as_string(), "ello world");
    assert_eq!(output.total(), 11);
}

#[test]
fn terminal_command_line_preserves_shell_command_and_quotes_explicit_args() {
    let mut request = CreateTerminalRequest::new(SessionId::new("s1"), "ls -la");
    request.args = vec![String::from("path with spaces"), String::from("$(not-expanded)")];

    assert_eq!(terminal_command_line(&request), "ls -la 'path with spaces' '$(not-expanded)'");
}

#[test]
fn git_readonly_profile_commands_disable_optional_index_locks() {
    let mut request = CreateTerminalRequest::new(SessionId::new("s1"), "git");
    request.args = vec![String::from("status")];
    request.env = vec![EnvVariable::new(GIT_OPTIONAL_LOCKS_ENV, "1")];

    let env = terminal_child_env(&request);
    let optional_locks =
        env.iter().filter(|(name, _)| name == GIT_OPTIONAL_LOCKS_ENV).collect::<Vec<_>>();
    assert_eq!(optional_locks, vec![&(String::from(GIT_OPTIONAL_LOCKS_ENV), String::from("0"))]);
}

#[test]
fn other_terminal_commands_preserve_optional_lock_environment() {
    let mut request = CreateTerminalRequest::new(SessionId::new("s1"), "git");
    request.args = vec![String::from("commit")];
    request.env = vec![EnvVariable::new(GIT_OPTIONAL_LOCKS_ENV, "1")];

    let env = terminal_child_env(&request);
    assert!(env.iter().any(|(name, value)| name == GIT_OPTIONAL_LOCKS_ENV && value == "1"));
}

#[test]
fn bounded_output_keeps_final_visible_output() {
    let mut output = BoundedOutput::new(5);
    output.push(TerminalOutputStream::Stdout, "aaaa".as_bytes());
    output.push(TerminalOutputStream::Stdout, "bbb".as_bytes());
    assert_eq!(output.as_string(), "aabbb");
    assert!(output.truncated());
}

#[test]
fn bounded_output_retains_stream_chunks_with_monotonic_sequence_ids() {
    let mut output = BoundedOutput::new(5);
    output.push(TerminalOutputStream::Stdout, b"abcd");
    output.push(TerminalOutputStream::Stderr, "é!".as_bytes());

    assert_eq!(output.total(), 7);
    assert!(output.truncated());
    assert_eq!(output.as_string(), "cdé!");
    assert_eq!(
        output.chunks(),
        vec![
            TerminalOutputChunk {
                sequence: 1,
                stream: TerminalOutputStream::Stdout,
                text: String::from("cd"),
            },
            TerminalOutputChunk {
                sequence: 2,
                stream: TerminalOutputStream::Stderr,
                text: String::from("é!"),
            },
        ]
    );
}

#[test]
fn bounded_output_chunks_keep_utf8_across_chunk_boundaries() {
    let mut output = BoundedOutput::new(64);
    let bytes = "é".as_bytes();
    assert_eq!(bytes.len(), 2);
    output.push(TerminalOutputStream::Stdout, &bytes[..1]);
    output.push(TerminalOutputStream::Stdout, &bytes[1..]);

    let chunks = output.chunks();
    assert_eq!(chunks.len(), 2);
    let text = chunks.iter().map(|chunk| chunk.text.as_str()).collect::<String>();
    assert_eq!(text, "é");
    assert!(!text.contains('\u{fffd}'));
    assert_eq!(output.as_string(), "é");
}

#[test]
fn secret_env_keys_are_detected_case_insensitively() {
    for name in ["TOKEN", "API_KEY", "secret", "Password", "AWS_ACCESS_KEY_ID", "CREDENTIALS"] {
        assert!(is_secret_env_key(name), "{name} must be secret-like");
    }
    for name in ["PATH", "HOME", "EDITOR", "SHELL"] {
        assert!(!is_secret_env_key(name), "{name} must not be secret-like");
    }
}

#[test]
fn env_display_redacts_secret_values() {
    let env = vec![EnvVariable::new("PATH", "/bin"), EnvVariable::new("API_TOKEN", "hunter2")];
    let redacted = redact_env_display(&env);
    assert_eq!(redacted[0], ("PATH".to_string(), "/bin".to_string()));
    assert_eq!(redacted[1], ("API_TOKEN".to_string(), "***".to_string()));
}

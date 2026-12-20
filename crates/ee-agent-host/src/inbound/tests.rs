use super::*;
use ee_agent_protocol::{ElicitationSchema, SessionId, TerminalId};

#[test]
fn capabilities_supports_maps_methods() {
    let caps = HandlerCapabilities::all();
    for method in [
        "fs/read_text_file",
        "fs/write_text_file",
        "_ee/terminal_open",
        "_ee/terminal_list",
        "_ee/terminal_input",
        "_ee/terminal_resize",
        "_ee/terminal_screen",
        "_ee/terminal_wait_activity",
        "_ee/terminal_connection_closed",
        "_ee/create_directory",
        "_ee/delete_path",
        "_ee/copy_path",
        "_ee/move_path",
        "terminal/create",
        "terminal/output",
        "terminal/wait_for_exit",
        "terminal/kill",
        "terminal/release",
        "elicitation/create",
        "_ee/workspace_roots",
        "_ee/list_directory",
        "_ee/list_directory_all",
        "_ee/search_files",
        "_ee/search_files_all",
        "_ee/search_text",
        "_ee/search_text_regex",
        "_ee/search_text_in_files",
        "_ee/replace_text",
        "_ee/apply_patch",
        "_ee/create_text_file",
        "_ee/overwrite_text_file",
        "_ee/read_buffer",
        "_ee/read_buffer_lines",
        "_ee/open_buffers",
        "_ee/git_status",
        "_ee/git_diff",
        "_ee/git_diff_staged",
        "_ee/git_diff_file",
        "_ee/changed_files",
        "_ee/review_context",
        "_ee/terminal_output",
    ] {
        assert!(caps.supports(method), "{method} should be supported");
    }
    assert!(!caps.supports("session/request_permission"));
    assert!(!HandlerCapabilities::none().supports("fs/read_text_file"));
}

#[test]
fn supports_request_gates_elicitation_modes_independently() {
    let form_request = ClientRequest::CreateElicitation(CreateElicitationRequest::new(
        ee_agent_protocol::ElicitationFormMode::new(
            ee_agent_protocol::ElicitationSessionScope::new("s1"),
            ElicitationSchema::new(),
        ),
        "fill",
    ));
    let url_request = ClientRequest::CreateElicitation(CreateElicitationRequest::new(
        ee_agent_protocol::ElicitationUrlMode::new(
            ee_agent_protocol::ElicitationSessionScope::new("s1"),
            "el-1",
            "https://example.com",
        ),
        "open",
    ));

    let form_only = HandlerCapabilities { elicitation_form: true, ..HandlerCapabilities::none() };
    assert!(form_only.supports_request(&form_request));
    assert!(!form_only.supports_request(&url_request));

    let url_only = HandlerCapabilities { elicitation_url: true, ..HandlerCapabilities::none() };
    assert!(url_only.supports_request(&url_request));
    assert!(!url_only.supports_request(&form_request));
}

#[test]
fn client_request_targets_cover_path_bearing_requests_only() {
    let session = SessionId::new("s1");
    let read = ClientRequest::ReadTextFile(ReadTextFileRequest::new(session.clone(), "/tmp/x"));
    assert_eq!(ClientRequest::client_request_target(&read).as_deref(), Some("/tmp/x"));

    let write = ClientRequest::WriteTextFile(WriteTextFileRequest::new(session, "/tmp/y", "z"));
    assert_eq!(ClientRequest::client_request_target(&write).as_deref(), Some("/tmp/y"));

    let copy = ClientRequest::ProxyCopyPath {
        source_path: String::from("/a"),
        destination_path: String::from("/b"),
    };
    assert_eq!(ClientRequest::client_request_target(&copy).as_deref(), Some("/a \u{2192} /b"));

    let search = ClientRequest::ProxySearchFiles { pattern: String::from("src/*.rs") };
    assert_eq!(ClientRequest::client_request_target(&search).as_deref(), Some("src/*.rs"));

    let search_in_files = ClientRequest::ProxySearchTextInFiles {
        query: String::from("private query"),
        file_glob: String::from("src/*.rs"),
    };
    assert_eq!(
        ClientRequest::client_request_target(&search_in_files).as_deref(),
        Some("src/*.rs"),
        "the glob is safe to surface; the query is not"
    );

    let regex_scoped = ClientRequest::ProxySearchTextRegex {
        pattern: String::from("private pattern"),
        file_glob: Some(String::from("src/*.rs")),
    };
    assert_eq!(
        ClientRequest::client_request_target(&regex_scoped).as_deref(),
        Some("src/*.rs"),
        "the glob is safe to surface; the pattern is not"
    );

    let regex_unscoped =
        ClientRequest::ProxySearchTextRegex { pattern: String::from("needle"), file_glob: None };
    assert_eq!(
        ClientRequest::client_request_target(&regex_unscoped).as_deref(),
        None,
        "an unscoped pattern carries no path target"
    );

    let diagnostics =
        ClientRequest::ProxyGetFileDiagnostics { path: String::from("/work/main.rs") };
    assert_eq!(
        ClientRequest::client_request_target(&diagnostics).as_deref(),
        Some("/work/main.rs")
    );

    // Queries, URLs, and collection-style requests carry no target.
    for request in [
        ClientRequest::ProxyWorkspaceRoots,
        ClientRequest::ProxyOpenBuffers,
        ClientRequest::ProxyGitDiff,
        ClientRequest::ProxySearchText { query: String::from("private query") },
        ClientRequest::ProxyFetchUrl {
            url: String::from("https://docs.example/private?token=secret"),
            scope: String::new(),
        },
    ] {
        assert_eq!(ClientRequest::client_request_target(&request), None, "{request:?}");
    }

    // Oversized targets are truncated at a char boundary with a marker.
    let long = ClientRequest::ProxyReadBuffer { path: "x".repeat(500) };
    let target = ClientRequest::client_request_target(&long).expect("long path has target");
    assert_eq!(target.chars().count(), 161, "{target}");
    assert!(target.ends_with('\u{2026}'), "{target}");
}

#[test]
fn client_request_targets_elide_middle_directories_and_read_ranges() {
    let session = SessionId::new("s1");
    // Long/deep paths collapse to head + tail.
    let long_path = "/src/weadasdqweqweqwe/asdasd/asds/hello.txt".to_string();
    let read_deep = ClientRequest::ProxyGetFileDiagnostics { path: long_path.clone() };
    assert_eq!(
        ClientRequest::client_request_target(&read_deep).as_deref(),
        Some("/src/\u{2026}/asds/hello.txt")
    );
    // Same path as a range read carries the requested line window.
    let mut ranged = ReadTextFileRequest::new(session.clone(), long_path);
    ranged.line = Some(200);
    ranged.limit = Some(6);
    let read = ClientRequest::ReadTextFile(ranged);
    assert_eq!(
        ClientRequest::client_request_target(&read).as_deref(),
        Some("/src/\u{2026}/asds/hello.txt (lines 200-205)")
    );
    // Shallow or short paths stay untouched.
    let shallow = ClientRequest::ProxyGetFileDiagnostics { path: String::from("/work/main.rs") };
    assert_eq!(ClientRequest::client_request_target(&shallow).as_deref(), Some("/work/main.rs"));
    let shallow_deep =
        ClientRequest::ProxyGetFileDiagnostics { path: String::from("/work/a/b/c.rs") };
    assert_eq!(
        ClientRequest::client_request_target(&shallow_deep).as_deref(),
        Some("/work/a/b/c.rs")
    );
    // A read without a range has no lines suffix.
    let plain = ReadTextFileRequest::new(session, "/work/main.rs");
    let read = ClientRequest::ReadTextFile(plain);
    assert_eq!(ClientRequest::client_request_target(&read).as_deref(), Some("/work/main.rs"));

    // Hostile ranges cannot overflow the displayed bound.
    let mut hostile = ReadTextFileRequest::new(SessionId::new("s2"), "/work/main.rs");
    hostile.line = Some(u32::MAX - 1);
    hostile.limit = Some(2);
    let read = ClientRequest::ReadTextFile(hostile);
    assert_eq!(
        ClientRequest::client_request_target(&read).as_deref(),
        Some(format!("/work/main.rs (lines {}-{})", u32::MAX - 1, u32::MAX).as_str())
    );
    // Copy targets elide each side independently when deep.
    let copy = ClientRequest::ProxyCopyPath {
        source_path: String::from("/one/long/name/stuff/here/source.rs"),
        destination_path: String::from("/two/deep/tree/target.rs"),
    };
    assert_eq!(
        ClientRequest::client_request_target(&copy).as_deref(),
        Some("/one/\u{2026}/here/source.rs \u{2192} /two/deep/tree/target.rs")
    );
}

#[test]
fn request_method_names_match_wire() {
    let session = SessionId::new("s1");
    let read = ClientRequest::ReadTextFile(ReadTextFileRequest::new(session.clone(), "/tmp/x"));
    assert_eq!(read.method(), "fs/read_text_file");
    assert_eq!(read.session_id(), Some(&session));

    let proxy = ClientRequest::ProxySearchFiles { pattern: String::from("src/*.rs") };
    assert_eq!(proxy.method(), "_ee/search_files");
    assert_eq!(proxy.session_id(), None);

    let create_directory = ClientRequest::ProxyCreateDirectory { path: String::from("/tmp/new") };
    assert_eq!(create_directory.method(), "_ee/create_directory");
    assert_eq!(create_directory.session_id(), None);
    assert!(HandlerCapabilities::all().supports_request(&create_directory));

    let move_path = ClientRequest::ProxyMovePath {
        source_path: String::from("/tmp/old"),
        destination_path: String::from("/tmp/new"),
    };
    assert_eq!(move_path.method(), "_ee/move_path");
    assert_eq!(move_path.session_id(), None);

    let proxy_regex =
        ClientRequest::ProxySearchTextRegex { pattern: String::from("main"), file_glob: None };
    assert_eq!(proxy_regex.method(), "_ee/search_text_regex");
    assert_eq!(proxy_regex.session_id(), None);

    let replace = ClientRequest::ProxyReplaceText {
        path: String::from("/tmp/x"),
        old_text: String::from("old"),
        new_text: String::from("new"),
    };
    assert_eq!(replace.method(), "_ee/replace_text");
    assert_eq!(replace.session_id(), None);

    let terminal =
        ClientRequest::CreateTerminal(CreateTerminalRequest::new(session.clone(), "echo"));
    assert_eq!(terminal.method(), "terminal/create");
    assert_eq!(terminal.session_id(), Some(&session));

    let proxy_terminal = ClientRequest::ProxyTerminalOutput(TerminalOutputRequest::new(
        session.clone(),
        TerminalId::new("t1"),
    ));
    assert_eq!(proxy_terminal.method(), "_ee/terminal_output");
    assert_eq!(proxy_terminal.session_id(), Some(&session));

    let git_status = ClientRequest::ProxyGitStatus;
    assert_eq!(git_status.method(), "_ee/git_status");
    assert_eq!(git_status.session_id(), None);
    assert!(HandlerCapabilities::all().supports(git_status.method()));

    let git_log = ClientRequest::ProxyGitLog { limit: Some(5) };
    assert_eq!(git_log.method(), "_ee/git_log");
    assert_eq!(git_log.session_id(), None);
    assert!(HandlerCapabilities::all().supports(git_log.method()));

    let git_diff_staged = ClientRequest::ProxyGitDiffStaged;
    assert_eq!(git_diff_staged.method(), "_ee/git_diff_staged");
    assert_eq!(git_diff_staged.session_id(), None);
    assert!(HandlerCapabilities::all().supports(git_diff_staged.method()));

    let git_diff_file = ClientRequest::ProxyGitDiffFile { path: String::from("/tmp/x") };
    assert_eq!(git_diff_file.method(), "_ee/git_diff_file");
    assert_eq!(git_diff_file.session_id(), None);
}

#[tokio::test]
async fn recording_handler_denies_and_records() {
    let handler = RecordingHandler::new(HandlerCapabilities::all());
    let request = ClientRequest::KillTerminal(KillTerminalRequest::new(
        SessionId::new("s1"),
        TerminalId::new("t1"),
    ));
    let result = handler.handle(request.clone()).await;
    assert_eq!(
        result,
        Err(AgentError::PermissionDenied { reason: "recording handler denies".into() })
    );
    assert_eq!(handler.seen(), vec![request]);
}

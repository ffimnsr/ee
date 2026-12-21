//! Editor and line-ending tests.
use super::*;

#[test]
fn test_deserialize_view_id() {
    let de = json!("view-id-1");
    assert_eq!(ViewId::deserialize(&de).unwrap(), ViewId(1));

    let de = json!("not-a-view-id");
    assert!(ViewId::deserialize(&de).unwrap_err().is_data());
}

#[test]
fn large_file_line_ending_detection_is_deferred_after_open() {
    let peer = Box::new(DummyPeer);
    let ctx = RpcCtx::new(peer.box_clone());
    let mut core = crate::XiCore::new();
    core.handle_notification(
        &ctx,
        crate::rpc::CoreNotification::ClientStarted {
            config_dir: None,
            client_extras_dir: None,
            workspace_trusted: false,
            workspace_root: None,
            plugins: serde_json::json!({}),
        },
    );
    let mut tmp = tempfile::NamedTempFile::new().unwrap();
    for _ in 0..10_000 {
        tmp.write_all(b"  item\r\n").unwrap();
    }
    tmp.flush().unwrap();

    let view_id_value = core.inner().do_new_view(Some(tmp.path().to_path_buf())).unwrap();
    let view_id: ViewId = serde_json::from_value(view_id_value).unwrap();
    core.inner().handle_idle(NEW_VIEW_IDLE_TOKEN);

    let buffer_id = core.inner().views.get(&view_id).unwrap().borrow().get_buffer_id();
    let initial = core.inner().config_manager.get_buffer_config(buffer_id).items.clone();
    assert!(initial.translate_tabs_to_spaces);
    assert_eq!(initial.tab_size, 2);
    assert_eq!(initial.line_ending, "\n");

    core.inner().handle_idle(VERIFY_LINE_ENDINGS_IDLE_TOKEN);

    let verified = core.inner().config_manager.get_buffer_config(buffer_id).items.clone();
    assert_eq!(verified.line_ending, "\r\n");
}

#[test]
fn client_started_and_set_plugin_settings_reach_plugin_host_config() {
    let peer = Box::new(DummyPeer);
    let ctx = RpcCtx::new(peer.box_clone());
    let mut core = crate::XiCore::new();
    core.handle_notification(
        &ctx,
        crate::rpc::CoreNotification::ClientStarted {
            config_dir: None,
            client_extras_dir: None,
            workspace_trusted: false,
            workspace_root: None,
            plugins: json!({"xi-lsp-plugin": {"enabled": false}}),
        },
    );
    let host_config =
        core.inner().plugin_host.as_ref().expect("plugin host").config().host_config();
    assert_eq!(host_config["plugins"]["xi-lsp-plugin"]["enabled"], json!(false));

    let mut plugins = serde_json::Map::new();
    plugins.insert("xi-lsp-plugin".to_owned(), json!({"enabled": true}));
    core.handle_notification(&ctx, crate::rpc::CoreNotification::SetPluginSettings { plugins });
    let host_config = core.inner().plugin_host.as_ref().unwrap().config().host_config();
    assert_eq!(host_config["plugins"]["xi-lsp-plugin"]["enabled"], json!(true));
}

#[test]
fn plugin_lifecycle_notifications_deserialize_from_rpc_params() {
    let control: crate::rpc::CoreNotification = serde_json::from_value(json!({
        "method": "plugin",
        "params": {
            "command": "stop",
            "view_id": "view-id-1",
            "plugin_name": "xi-lsp-plugin",
        },
    }))
    .unwrap();
    match control {
        crate::rpc::CoreNotification::Plugin { command, plugin_name, .. } => {
            assert_eq!(command, "stop");
            assert_eq!(plugin_name, "xi-lsp-plugin");
        }
        other => panic!("unexpected notification: {other:?}"),
    }

    let settings: crate::rpc::CoreNotification = serde_json::from_value(json!({
        "method": "set_plugin_settings",
        "params": {"plugins": {"xi-lsp-plugin": {"enabled": false}}},
    }))
    .unwrap();
    match settings {
        crate::rpc::CoreNotification::SetPluginSettings { plugins } => {
            assert_eq!(plugins["xi-lsp-plugin"]["enabled"], json!(false));
        }
        other => panic!("unexpected notification: {other:?}"),
    }
}

#[test]
fn normalize_line_endings_edit_updates_buffer_config() {
    let peer = Box::new(DummyPeer);
    let ctx = RpcCtx::new(peer.box_clone());
    let mut core = crate::XiCore::new();
    core.handle_notification(
        &ctx,
        crate::rpc::CoreNotification::ClientStarted {
            config_dir: None,
            client_extras_dir: None,
            workspace_trusted: false,
            workspace_root: None,
            plugins: serde_json::json!({}),
        },
    );

    let mut tmp = tempfile::NamedTempFile::new().unwrap();
    tmp.write_all(b"alpha\r\nbeta\r\n").unwrap();
    tmp.flush().unwrap();

    let view_id_value = core.inner().do_new_view(Some(tmp.path().to_path_buf())).unwrap();
    let view_id: ViewId = serde_json::from_value(view_id_value).unwrap();
    core.inner().handle_idle(NEW_VIEW_IDLE_TOKEN);

    let buffer_id = core.inner().views.get(&view_id).unwrap().borrow().get_buffer_id();
    let initial = core.inner().config_manager.get_buffer_config(buffer_id).items.clone();
    assert_eq!(initial.line_ending, "\r\n");

    core.handle_notification(
        &ctx,
        crate::rpc::CoreNotification::Edit(crate::rpc::EditCommand {
            view_id,
            cmd: crate::rpc::EditNotification::NormalizeLineEndings {
                line_ending: "\n".to_owned(),
            },
        }),
    );

    let updated = core.inner().config_manager.get_buffer_config(buffer_id).items.clone();
    assert_eq!(updated.line_ending, "\n");
}

#[test]
fn save_notification_reports_clear_vlf_status() {
    let peer = RecordingPeer::default();
    let ctx = RpcCtx::new(Box::new(peer.clone()));
    let mut core = crate::XiCore::new();
    core.handle_notification(
        &ctx,
        crate::rpc::CoreNotification::ClientStarted {
            config_dir: None,
            client_extras_dir: None,
            workspace_trusted: false,
            workspace_root: None,
            plugins: serde_json::json!({}),
        },
    );

    core.inner().file_manager.set_open_policy(OpenPolicy::new(OpenThresholds {
        normal_bytes: 1,
        normal_lines: 1,
        vlf_bytes: 2,
        vlf_lines: 1,
        confirm_local_bytes: u64::MAX,
        confirm_remote_bytes: u64::MAX,
        confirm_web_bytes: u64::MAX,
    }));

    let tmp = tempfile::NamedTempFile::new().unwrap();
    tmp.as_file().set_len(8).unwrap();

    let view_id_value = core.inner().do_new_view(Some(tmp.path().to_path_buf())).unwrap();
    let view_id: ViewId = serde_json::from_value(view_id_value).unwrap();
    core.inner().handle_idle(NEW_VIEW_IDLE_TOKEN);

    let buffer_id = core.inner().views.get(&view_id).unwrap().borrow().get_buffer_id();
    assert!(core.inner().editors.get(&buffer_id).unwrap().borrow().is_vlf());
    let read_only_store = crate::vlf::store::VlfStore::open(tmp.path()).unwrap();
    *core.inner().editors.get(&buffer_id).unwrap().borrow_mut() =
        crate::editor::Editor::with_vlf_store(read_only_store);

    peer.take_notifications();
    core.handle_notification(
        &ctx,
        crate::rpc::CoreNotification::Save { view_id, file_path: tmp.path().display().to_string() },
    );

    let notifications = peer.take_notifications();
    let (_, params) = notifications
        .iter()
        .find(|(method, _)| method == "alert")
        .expect("expected VLF save alert");
    assert_eq!(
        params["msg"].as_str(),
        Some(
            "save disabled in VLF: VLF mode is read-only; copy, search, and navigation remain available"
        )
    );
}

#[test]
fn save_notification_saves_editable_vlf_buffer() {
    let peer = RecordingPeer::default();
    let ctx = RpcCtx::new(Box::new(peer.clone()));
    let mut core = crate::XiCore::new();
    core.handle_notification(
        &ctx,
        crate::rpc::CoreNotification::ClientStarted {
            config_dir: None,
            client_extras_dir: None,
            workspace_trusted: false,
            workspace_root: None,
            plugins: serde_json::json!({}),
        },
    );

    core.inner().file_manager.set_open_policy(OpenPolicy::new(OpenThresholds {
        normal_bytes: 1,
        normal_lines: 1,
        vlf_bytes: 2,
        vlf_lines: 1,
        confirm_local_bytes: u64::MAX,
        confirm_remote_bytes: u64::MAX,
        confirm_web_bytes: u64::MAX,
    }));

    let mut tmp = tempfile::NamedTempFile::new().unwrap();
    tmp.write_all(b"alpha").unwrap();
    tmp.flush().unwrap();

    let view_id_value = core.inner().do_new_view(Some(tmp.path().to_path_buf())).unwrap();
    let view_id: ViewId = serde_json::from_value(view_id_value).unwrap();
    core.inner().handle_idle(NEW_VIEW_IDLE_TOKEN);

    let buffer_id = core.inner().views.get(&view_id).unwrap().borrow().get_buffer_id();
    {
        let inner = core.inner();
        let editor_cell = inner.editors.get(&buffer_id).unwrap();
        let mut editor = editor_cell.borrow_mut();
        assert!(editor.is_vlf());
        assert!(editor.enable_vlf_editing());
        let overlay_ctx =
            editor.next_vlf_overlay_edit_context(crate::editor::EditType::InsertChars).unwrap();
        editor.vlf_store.as_ref().unwrap().apply_insert(5, "\n", overlay_ctx).unwrap();
        editor.commit_vlf_overlay_revision(overlay_ctx.revision_id);
        assert!(!editor.is_pristine());
    }

    peer.take_notifications();
    core.handle_notification(
        &ctx,
        crate::rpc::CoreNotification::Save { view_id, file_path: tmp.path().display().to_string() },
    );

    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        drive_save_idle(&mut core, view_id);
        if std::fs::read_to_string(tmp.path()).unwrap() == "alpha\n"
            && core.inner().editors.get(&buffer_id).unwrap().borrow().is_pristine()
        {
            break;
        }
        if std::time::Instant::now() > deadline {
            panic!("editable VLF async save did not complete within 2 s");
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    assert!(core.inner().editors.get(&buffer_id).unwrap().borrow().is_pristine());
    let (saved_path, saved_mod_time, saved_has_changed) = {
        let inner = core.inner();
        let info = inner.file_manager.get_info(buffer_id).unwrap();
        (info.path.clone(), info.mod_time, info.has_changed)
    };
    assert_eq!(saved_path, tmp.path().to_path_buf());
    assert!(saved_mod_time.is_some());
    assert!(!saved_has_changed);
    let notifications = peer.take_notifications();
    assert!(notifications.iter().any(|(method, _)| method == "save_progress"));
    let expected = super::save_complete_alert(tmp.path());
    let (_, params) = notifications
        .iter()
        .find(|(method, _)| method == "alert")
        .expect("expected save-complete alert");
    assert_eq!(params["msg"].as_str(), Some(expected.as_str()));
}

#[test]
fn edit_notification_vlf_replace_range_updates_search_and_viewport() {
    let peer = RecordingPeer::default();
    let ctx = RpcCtx::new(Box::new(peer.clone()));
    let mut core = crate::XiCore::new();
    core.handle_notification(
        &ctx,
        crate::rpc::CoreNotification::ClientStarted {
            config_dir: None,
            client_extras_dir: None,
            workspace_trusted: false,
            workspace_root: None,
            plugins: serde_json::json!({}),
        },
    );

    core.inner().file_manager.set_open_policy(OpenPolicy::new(OpenThresholds {
        normal_bytes: 1,
        normal_lines: 1,
        vlf_bytes: 2,
        vlf_lines: 1,
        confirm_local_bytes: u64::MAX,
        confirm_remote_bytes: u64::MAX,
        confirm_web_bytes: u64::MAX,
    }));

    let mut tmp = tempfile::NamedTempFile::new().unwrap();
    tmp.write_all(b"alpha\nbeta\ngamma\n").unwrap();
    tmp.flush().unwrap();

    let view_id_value = core.inner().do_new_view(Some(tmp.path().to_path_buf())).unwrap();
    let view_id: ViewId = serde_json::from_value(view_id_value).unwrap();
    core.inner().handle_idle(NEW_VIEW_IDLE_TOKEN);

    let buffer_id = core.inner().views.get(&view_id).unwrap().borrow().get_buffer_id();

    core.handle_notification(
        &ctx,
        crate::rpc::CoreNotification::Edit(crate::rpc::EditCommand {
            view_id,
            cmd: crate::rpc::EditNotification::VlfReplaceRange {
                start_line: 1,
                start_col: 4,
                end_line: 1,
                end_col: 4,
                text: String::from(" needle"),
            },
        }),
    );

    assert_eq!(vlf_text(&core, buffer_id), "alpha\nbeta needle\ngamma\n");

    let notifications = peer.take_notifications();
    let (_, scroll) = notifications
        .iter()
        .rev()
        .find(|(method, _)| method == "scroll_to")
        .expect("expected scroll_to after VLF edit");
    assert_eq!(scroll["line"], 1u64);
    assert_eq!(scroll["col"], 11u64);

    core.handle_notification(
        &ctx,
        crate::rpc::CoreNotification::Edit(crate::rpc::EditCommand {
            view_id,
            cmd: crate::rpc::EditNotification::Find {
                chars: String::from("needle"),
                case_sensitive: true,
                regex: false,
                whole_words: false,
            },
        }),
    );

    let notifications = peer.take_notifications();
    let (_, status) = notifications
        .iter()
        .find(|(method, _)| method == "vlf_search_status")
        .expect("expected vlf_search_status after VLF edit");
    assert_eq!(status["stored_match_count"], 1u64);
    assert_eq!(status["ranges"][0]["line"], 1u64);
    assert_eq!(status["ranges"][0]["start_col"], 5u64);
    assert_eq!(status["ranges"][0]["end_col"], 11u64);

    // The legacy `vlf_viewport` fetch is gone: mark dirty and repaint so the
    // unified render serves the edited line through the `update` channel.
    {
        let core_state = core.inner();
        let editor = core_state.editors.get(&buffer_id).expect("editor").borrow();
        let store = editor.vlf_store.as_ref().expect("vlf store").as_ref();
        core_state.views.get(&view_id).unwrap().borrow_mut().set_dirty(store);
    }
    core.inner().handle_idle(crate::tabs::RENDER_VIEW_IDLE_MASK | usize::from(view_id));

    let notifications = peer.take_notifications();
    let (_, update) = notifications
        .iter()
        .find(|(method, _)| method == "update")
        .expect("expected update after VLF scroll");
    let texts = update["update"]["ops"]
        .as_array()
        .expect("ops")
        .iter()
        .flat_map(|op| op["lines"].as_array().cloned().unwrap_or_default())
        .filter_map(|line| line["text"].as_str().map(str::to_owned))
        .collect::<Vec<_>>();
    assert!(
        texts.iter().any(|text| text == "beta needle\n"),
        "unified render must carry the edited line: {texts:?}"
    );
}

#[test]
fn plugin_status_effects_forward_plugin_ui_updates() {
    use ee_plugin_api::contribution::StatusAlignment;
    use ee_plugin_api::effect::{Effect, StatusItem, StatusItemKey};

    use crate::plugin_runtime::host::QueuedEffect;

    let peer = RecordingPeer::default();
    let ctx = RpcCtx::new(Box::new(peer.clone()));
    let mut core = crate::XiCore::new();
    core.handle_notification(
        &ctx,
        crate::rpc::CoreNotification::ClientStarted {
            config_dir: None,
            client_extras_dir: None,
            workspace_trusted: false,
            workspace_root: None,
            plugins: serde_json::json!({}),
        },
    );

    let item = StatusItem {
        key: StatusItemKey::new("lsp:rust:routes"),
        text: String::from("lsp:rust: rust-analyzer"),
        alignment: StatusAlignment::Left,
        priority: 3,
    };
    core.inner()
        .apply_plugin_effects(vec![QueuedEffect { owner: None, effect: Effect::SetStatus(item) }]);

    let notifications = peer.take_notifications();
    assert!(
        !notifications.iter().any(|(method, _)| method == "add_status_item"),
        "legacy status notifications must not be sent: {notifications:?}"
    );
    let (_, update) = notifications
        .iter()
        .find(|(method, params)| method == "plugin_ui_update" && params["kind"] == "status")
        .expect("status effect should forward a plugin_ui_update");
    assert_eq!(update["key"], "lsp:rust:routes");
    assert_eq!(update["text"], "lsp:rust: rust-analyzer");
    assert_eq!(update["alignment"], "left");
    assert_eq!(update["priority"], 3);

    core.inner().apply_plugin_effects(vec![QueuedEffect {
        owner: None,
        effect: Effect::RemoveStatus { key: StatusItemKey::new("lsp:rust:routes") },
    }]);
    let notifications = peer.take_notifications();
    let (_, removal) = notifications
        .iter()
        .find(|(method, params)| method == "plugin_ui_update" && params["kind"] == "status_remove")
        .expect("remove status effect should forward a plugin_ui_update");
    assert_eq!(removal["key"], "lsp:rust:routes");
}

#[test]
fn agent_tool_result_routes_to_requested_view_and_kind() {
    use crate::plugin_runtime::core_api::EffectSink;
    use ee_plugin_api::effect::AgentToolResult;
    use ee_plugin_api::model::ViewId as ApiViewId;

    let peer = RecordingPeer::default();
    let ctx = RpcCtx::new(Box::new(peer.clone()));
    let mut core = crate::XiCore::new();
    core.handle_notification(
        &ctx,
        crate::rpc::CoreNotification::ClientStarted {
            config_dir: None,
            client_extras_dir: None,
            workspace_trusted: false,
            workspace_root: None,
            plugins: serde_json::json!({}),
        },
    );

    let first = tempfile::NamedTempFile::new().unwrap();
    let second = tempfile::NamedTempFile::new().unwrap();
    let first_view: ViewId =
        serde_json::from_value(core.inner().do_new_view(Some(first.path().to_path_buf())).unwrap())
            .unwrap();
    core.inner().do_new_view(Some(second.path().to_path_buf())).unwrap();
    peer.take_notifications();

    let result = AgentToolResult {
        call_id: String::from("call-42"),
        is_error: false,
        content: json!({ "symbols": [] }),
        view_id: Some(ApiViewId(2)),
        result_kind: Some(String::from("document_symbols")),
    };
    core.inner().effect_emit_agent_tool_result(&result).unwrap();
    let notifications = peer.take_notifications();
    let (_, routed) = notifications
        .iter()
        .find(|(method, _)| method == "agent_tool_result")
        .expect("routed agent_tool_result notification");
    assert_eq!(routed["kind"], json!("document_symbols"));
    assert_eq!(routed["payload"], json!({ "symbols": [] }));
    assert_eq!(routed["view_id"], serde_json::to_value(ViewId(2)).unwrap());
    assert_ne!(routed["view_id"], serde_json::to_value(first_view).unwrap());

    let legacy = AgentToolResult {
        call_id: String::from("call-legacy"),
        is_error: false,
        content: json!({ "ok": true }),
        view_id: None,
        result_kind: None,
    };
    core.inner().effect_emit_agent_tool_result(&legacy).unwrap();
    let notifications = peer.take_notifications();
    let (_, fallback) = notifications
        .iter()
        .find(|(method, _)| method == "agent_tool_result")
        .expect("legacy agent_tool_result notification");
    assert_eq!(fallback["kind"], json!("plugin"));
    assert_eq!(fallback["payload"]["call_id"], json!("call-legacy"));
    assert_eq!(fallback["payload"]["content"], json!({ "ok": true }));
}

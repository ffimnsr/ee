use std::sync::Arc;

use super::*;
use crate::app::WorkerTestGate;

fn read_proxy_reply(stream: &mut UnixStream, reader: &mut BufReader<UnixStream>) -> Value {
    stream.set_read_timeout(Some(WAIT)).expect("read timeout settable");
    let mut line = String::new();
    reader.read_line(&mut line).expect("proxy reply within timeout");
    serde_json::from_str(line.trim_end()).expect("proxy reply json")
}

#[test]
fn proxy_search_files_default_returns_unopened_disk_files() {
    let (mut app, temp, _fake) = mcp_app(base_agent_script(), false, true);
    open_pane_and_wait_ready(&mut app);

    let visible = temp.path().join("visible.rs");
    let opened = temp.path().join("opened.rs");
    fs::write(&visible, "needle\n").unwrap();
    fs::write(&opened, "needle\n").unwrap();
    fs::write(temp.path().join(".hidden.rs"), "needle\n").unwrap();
    fs::write(temp.path().join("ignored.log"), "needle\n").unwrap();
    fs::write(temp.path().join(".ignore"), "ignored.log\n").unwrap();
    let canonical_visible = fs::canonicalize(&visible).unwrap();
    let canonical_opened = fs::canonicalize(&opened).unwrap();

    let id = app.backend.open_buffer(Some(opened.clone())).unwrap();
    app.backend.switch_to_id(id).unwrap();
    wait_until(&mut app, "opened buffer registered", |app| {
        app.backend.all_bufs().iter().any(|buf| buf.path.as_deref() == Some(opened.as_path()))
    });

    let mut stream = connect_proxy(&app);
    proxy_send(&mut stream, 1, json!({ "method": "search_files", "pattern": "*.rs" }));
    settle(&mut app);
    let reply = proxy_recv(&mut stream);
    let matches = reply["result"]["value"]["matches"].as_array().unwrap();
    assert!(
        matches.iter().any(|path| path == &json!(canonical_visible.display().to_string())),
        "unopened disk file must match default search_files: {reply}"
    );
    assert!(
        matches.iter().any(|path| {
            path == &json!(canonical_opened.display().to_string())
                || path == &json!(opened.display().to_string())
        }),
        "open buffer must remain listed: {reply}"
    );
    assert!(
        !matches.iter().any(|path| path
            .as_str()
            .is_some_and(|path| path.ends_with(".hidden.rs") || path.ends_with("ignored.log"))),
        "hidden/ignored files excluded by default: {reply}"
    );
}

#[test]
fn slow_worker_search_does_not_block_ui_ticks() {
    let (mut app, temp, _fake) = mcp_app(base_agent_script(), false, true);
    open_pane_and_wait_ready(&mut app);
    let target = temp.path().join("search.txt");
    fs::write(&target, "needle\n").unwrap();

    let gate = WorkerTestGate::new();
    app.agents.bridge_worker_test_gate = Some(Arc::clone(&gate));
    let mut stream = connect_proxy(&app);
    proxy_send(&mut stream, 1, json!({ "method": "search_text", "query": "needle" }));
    wait_until(&mut app, "worker blocked in search", |_| gate.entered());

    let started = Instant::now();
    app.pump_agents();
    let elapsed = started.elapsed();
    assert!(elapsed < Duration::from_secs(1), "UI tick stalled on worker search: {elapsed:?}");

    gate.release();
    settle(&mut app);
    let reply = proxy_recv(&mut stream);
    assert_eq!(reply["result"]["value"]["matches"].as_array().unwrap().len(), 1, "reply: {reply}");
}

#[test]
fn slow_worker_disk_read_does_not_block_ui_ticks() {
    let (mut app, temp, _fake) = mcp_app(base_agent_script(), false, true);
    open_pane_and_wait_ready(&mut app);
    let target = temp.path().join("slow-read.txt");
    fs::write(&target, "disk line\n").unwrap();

    let gate = WorkerTestGate::new();
    app.agents.bridge_worker_test_gate = Some(Arc::clone(&gate));
    let mut stream = connect_proxy(&app);
    proxy_send(
        &mut stream,
        1,
        json!({ "method": "read_buffer", "path": target.display().to_string() }),
    );
    wait_until(&mut app, "worker blocked in read", |_| gate.entered());

    let started = Instant::now();
    app.pump_agents();
    let elapsed = started.elapsed();
    assert!(elapsed < Duration::from_secs(1), "UI tick stalled on worker read: {elapsed:?}");

    gate.release();
    settle(&mut app);
    let reply = proxy_recv(&mut stream);
    assert_eq!(reply["result"]["value"], json!("disk line"));
}

#[test]
fn slow_worker_bridge_read_does_not_block_ui_ticks() {
    let temp = tempfile::tempdir().unwrap();
    let target = temp.path().join("bridge-read.txt");
    fs::write(&target, "bridge line\n").unwrap();
    let target_text = target.to_string_lossy().to_string();
    let script =
        base_agent_script().emit(ee_agent_host::fake::wire::read_text_file("s1", &target_text));
    let (mut app, fake) = mcp_app_in(&temp, script, false, true);
    let gate = WorkerTestGate::new();
    app.agents.bridge_worker_test_gate = Some(Arc::clone(&gate));
    open_pane_and_wait_ready(&mut app);
    wait_until(&mut app, "worker blocked in bridge read", |_| gate.entered());

    let started = Instant::now();
    app.pump_agents();
    let elapsed = started.elapsed();
    assert!(elapsed < Duration::from_secs(1), "UI tick stalled on bridge read: {elapsed:?}");

    gate.release();
    wait_until(&mut app, "bridge read answered", |_| fake.agent().response_with_id(101).is_some());
    let response = fake.agent().response_with_id(101).expect("bridge read response");
    assert_eq!(response["result"]["content"], "bridge line");
}

#[test]
fn dirty_open_buffer_overrides_disk_and_cache_in_search_and_read() {
    let (mut app, temp, _fake) = mcp_app(base_agent_script(), false, true);
    open_pane_and_wait_ready(&mut app);

    let target = temp.path().join("dirty.rs");
    fs::write(&target, "disk-token\n").unwrap();
    let id = app.backend.open_buffer(Some(target.clone())).unwrap();
    app.backend.switch_to_id(id).unwrap();
    wait_until(&mut app, "buffer loaded", |app| {
        app.backend.active().lines.first().is_some_and(|line| line == "disk-token")
    });
    assert!(app.ephemeral_file_cache.get_or_load(&target).is_some(), "warm disk cache");

    app.backend.replace_line_range(0, 0, &[String::from("dirty-token")]).unwrap();
    app.backend.flush_all_pending_edits().unwrap();
    wait_until(&mut app, "buffer dirty", |app| {
        !app.backend.active().pristine
            && app.backend.active().lines.first().is_some_and(|line| line == "dirty-token")
    });

    let mut stream = connect_proxy(&app);
    proxy_send(&mut stream, 1, json!({ "method": "search_text", "query": "disk-token" }));
    settle(&mut app);
    let disk_reply = proxy_recv(&mut stream);
    assert_eq!(
        disk_reply["result"]["value"]["matches"].as_array().unwrap().len(),
        0,
        "dirty buffer must shadow cached/disk bytes: {disk_reply}"
    );

    proxy_send(&mut stream, 2, json!({ "method": "search_text", "query": "dirty-token" }));
    settle(&mut app);
    let dirty_reply = proxy_recv(&mut stream);
    let matches = dirty_reply["result"]["value"]["matches"].as_array().unwrap();
    assert_eq!(matches.len(), 1, "dirty buffer search: {dirty_reply}");
    assert_eq!(matches[0]["line"], json!(1));

    proxy_send(
        &mut stream,
        3,
        json!({ "method": "read_buffer", "path": target.display().to_string() }),
    );
    settle(&mut app);
    let read_reply = proxy_recv(&mut stream);
    assert_eq!(read_reply["result"]["value"], json!("dirty-token"));
}

#[test]
fn concurrent_identical_proxy_reads_coalesce_to_one_disk_load() {
    let (mut app, temp, _fake) = mcp_app(base_agent_script(), false, true);
    open_pane_and_wait_ready(&mut app);
    let target = temp.path().join("same.txt");
    fs::write(&target, "same bytes\n").unwrap();
    let before = app.ephemeral_file_cache.disk_load_count();
    app.ephemeral_file_cache.set_load_delay(Duration::from_millis(100));

    let mut stream = connect_proxy(&app);
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    proxy_send(
        &mut stream,
        1,
        json!({ "method": "read_buffer", "path": target.display().to_string() }),
    );
    proxy_send(
        &mut stream,
        2,
        json!({ "method": "read_buffer", "path": target.display().to_string() }),
    );
    settle(&mut app);
    let first = read_proxy_reply(&mut stream, &mut reader);
    let second = read_proxy_reply(&mut stream, &mut reader);
    let replies = [first, second];
    for reply in &replies {
        assert_eq!(reply["result"]["value"], json!("same bytes"), "reply: {reply}");
    }
    assert_eq!(
        app.ephemeral_file_cache.disk_load_count() - before,
        1,
        "concurrent identical reads must share one disk load"
    );
}

#[test]
fn bridge_path_snapshot_is_reused_until_workspace_buffers_change() {
    let (mut app, temp, _fake) = mcp_app(base_agent_script(), false, true);
    open_pane_and_wait_ready(&mut app);
    let first = app.bridge_path_snapshot();
    let second = app.bridge_path_snapshot();
    assert!(Arc::ptr_eq(&first, &second), "unchanged scope must reuse snapshot");

    let file = temp.path().join("new-buffer.txt");
    fs::write(&file, "content\n").unwrap();
    let id = app.backend.open_buffer(Some(file.clone())).unwrap();
    wait_until(&mut app, "new buffer registered", |app| {
        app.backend.all_bufs().iter().any(|buf| buf.id == id)
    });
    let third = app.bridge_path_snapshot();
    assert!(!Arc::ptr_eq(&first, &third), "open-buffer change must rebuild snapshot");
    assert!(
        third.open_buffers.iter().any(|entry| entry.raw_path == file),
        "new buffer canonical path is present"
    );
}

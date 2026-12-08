//! Provider surface: no critic commands, standard model config options.

use super::*;

#[tokio::test]
async fn opencode_advertises_models_but_never_a_rubber_duck_command() {
    let dirs = TestDirs::new();
    let root = route_for(OpenCodeSurface::Zen, OpenCodeDialect::OpenAiChatCompletions);
    let extra = catalog()
        .find(|route| route.surface == OpenCodeSurface::Zen && route.model_id != root.model_id)
        .expect("catalog documents a second Zen route");
    let codec = Arc::new(ScriptedCodec::new(root.dialect, vec![ScriptedAnswer::text("ok")]));
    let extra_codec = Arc::new(ScriptedCodec::new(extra.dialect, vec![ScriptedAnswer::Pending]));
    let config = test_config(OpenCodeSurface::Zen, root.model_id);
    let provider = opencode_provider_with_codecs(
        &config,
        dirs.state(),
        (root, codec),
        vec![(extra, extra_codec)],
    )
    .expect("provider builds");
    let (harness, task) = spawn_provider(provider, &dirs);
    initialize(&harness).await;
    harness.send(request(
        2,
        "session/new",
        json!({
            "cwd": harness.workspace,
            "additionalDirectories": [],
            "mcpServers": [],
        }),
    ));
    let result = result_of(harness.next_frame().await);
    assert!(result["sessionId"].is_string());
    let options = result["configOptions"].as_array().expect("config options advertised");
    let model = options
        .iter()
        .find(|option| option["id"] == "model" || option["configId"] == "model")
        .expect("standard model option");
    let choices = model["options"].as_array().expect("model choices");
    assert!(choices.len() > 1, "catalog routes fill the model selector: {choices:?}");
    assert!(
        choices
            .iter()
            .any(|choice| choice["name"] == extra.model_id || choice["value"] == extra.model_id),
        "second catalog route is advertised: {choices:?}"
    );

    let update = notification_params(harness.next_frame().await);
    assert_eq!(update["update"]["sessionUpdate"], "available_commands_update");
    let commands = update["update"]["availableCommands"].as_array().expect("commands");
    assert!(
        commands.iter().all(|command| command["name"] != "rubber-duck"),
        "provider must not advertise a critic command: {commands:?}"
    );

    harness.shutdown(task).await;
}

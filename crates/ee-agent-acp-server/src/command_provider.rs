//! One-slot slash-command wrapper shared by first-party providers.
//!
//! ACP transports slash commands as ordinary `session/prompt` text, so a
//! provider advertises the command on every session initialisation and
//! intercepts the exact name before the model loop runs. Provider crates supply
//! one [`AgentCommand`] implementation; the wrapper owns delegate plumbing,
//! advertisement, cancellation, and bounded reply delivery.

use std::sync::Arc;

use ee_agent_protocol::{
    AgentCapabilities, AvailableCommand, ContentBlock, EmbeddedResourceResource, Implementation,
    PromptResponse, SessionId, SessionTurnDiffResponse, StopReason, parse_slash_command,
};
use tokio::sync::watch;

use crate::client::ClientBridge;
use crate::error::ProviderError;
use crate::provider::{
    AgentProvider, LoadSessionContext, LoginContext, NewSessionContext, PromptContext,
    PromptResult, ProviderFuture, SessionInit, SessionTurnDiffContext, SetConfigOptionContext,
    SetModeContext, SetModelContext,
};
use crate::updates::UpdateSink;

/// Message id used for the command's transcript reply.
const COMMAND_MESSAGE_ID: &str = "slash-command";

/// One provider-owned slash command.
pub trait AgentCommand: Send + Sync + 'static {
    /// Command name without the leading slash.
    fn name(&self) -> &'static str;
    /// One-line description shown by ACP clients.
    fn description(&self) -> &'static str;
    /// Produces the bounded reply text, or a bounded diagnostic.
    fn execute(&self) -> ProviderFuture<Result<String, String>>;
}

/// Wraps an [`AgentProvider`] with one local slash command.
pub struct CommandProvider<P> {
    inner: P,
    command: Arc<dyn AgentCommand>,
}

impl<P> CommandProvider<P> {
    /// Wraps `inner` with `command`.
    #[must_use]
    pub fn new(inner: P, command: Arc<dyn AgentCommand>) -> Self {
        Self { inner, command }
    }

    /// The wrapped provider, for provider-specific accessors in tests.
    #[must_use]
    pub fn inner(&self) -> &P {
        &self.inner
    }
}

impl<P: AgentProvider> AgentProvider for CommandProvider<P> {
    fn info(&self) -> Implementation {
        self.inner.info()
    }

    fn capabilities(&self) -> AgentCapabilities {
        self.inner.capabilities()
    }

    fn new_session(
        &self,
        ctx: NewSessionContext,
    ) -> ProviderFuture<Result<SessionInit, ProviderError>> {
        let future = self.inner.new_session(ctx);
        let command = Arc::clone(&self.command);
        Box::pin(async move { future.await.map(|init| advertise(init, &command)) })
    }

    fn load_session(
        &self,
        ctx: LoadSessionContext,
    ) -> ProviderFuture<Result<SessionInit, ProviderError>> {
        let future = self.inner.load_session(ctx);
        let command = Arc::clone(&self.command);
        Box::pin(async move { future.await.map(|init| advertise(init, &command)) })
    }

    fn resume_session(
        &self,
        ctx: LoadSessionContext,
    ) -> ProviderFuture<Result<SessionInit, ProviderError>> {
        let future = self.inner.resume_session(ctx);
        let command = Arc::clone(&self.command);
        Box::pin(async move { future.await.map(|init| advertise(init, &command)) })
    }

    fn prompt(
        &self,
        ctx: PromptContext,
        sink: UpdateSink,
        client: ClientBridge,
        cancel: watch::Receiver<bool>,
    ) -> ProviderFuture<Result<PromptResult, ProviderError>> {
        if !is_command_prompt(&ctx.prompt, self.command.name()) {
            return self.inner.prompt(ctx, sink, client, cancel);
        }
        let command = Arc::clone(&self.command);
        Box::pin(async move { Ok(answer(command, sink, cancel).await) })
    }

    fn set_mode(&self, ctx: SetModeContext) -> ProviderFuture<Result<(), ProviderError>> {
        self.inner.set_mode(ctx)
    }

    fn set_model(&self, ctx: SetModelContext) -> ProviderFuture<Result<(), ProviderError>> {
        self.inner.set_model(ctx)
    }

    fn session_turn_diff(
        &self,
        ctx: SessionTurnDiffContext,
    ) -> ProviderFuture<Result<SessionTurnDiffResponse, ProviderError>> {
        self.inner.session_turn_diff(ctx)
    }

    fn set_config_option(
        &self,
        ctx: SetConfigOptionContext,
    ) -> ProviderFuture<Result<Vec<ee_agent_protocol::SessionConfigOption>, ProviderError>> {
        self.inner.set_config_option(ctx)
    }

    fn session_usage(&self, session_id: &SessionId) -> Option<ee_agent_protocol::UsageUpdate> {
        self.inner.session_usage(session_id)
    }

    fn auth_methods(&self) -> Vec<ee_agent_protocol::v2::AuthMethod> {
        self.inner.auth_methods()
    }

    fn login(&self, ctx: LoginContext) -> ProviderFuture<Result<(), ProviderError>> {
        self.inner.login(ctx)
    }

    fn logout(&self) -> ProviderFuture<Result<(), ProviderError>> {
        self.inner.logout()
    }

    fn cancel_session(&self, session_id: SessionId) -> ProviderFuture<Result<(), ProviderError>> {
        self.inner.cancel_session(session_id)
    }

    fn close_session(&self, session_id: SessionId) -> ProviderFuture<Result<(), ProviderError>> {
        self.inner.close_session(session_id)
    }
}

/// Adds the command unless the inner provider already advertised it.
fn advertise(mut init: SessionInit, command: &Arc<dyn AgentCommand>) -> SessionInit {
    if !init.commands.iter().any(|existing| existing.name == command.name()) {
        init.commands.push(AvailableCommand::new(command.name(), command.description()));
    }
    init
}

/// Answers one command prompt without touching the inner provider.
async fn answer(
    command: Arc<dyn AgentCommand>,
    sink: UpdateSink,
    mut cancel: watch::Receiver<bool>,
) -> PromptResult {
    let text = tokio::select! {
        result = command.execute() => match result {
            Ok(text) => text,
            Err(error) => format!("{} failed: {error}", command.name()),
        },
        () = wait_until_cancelled(&mut cancel) => {
            return PromptResponse::new(StopReason::Cancelled);
        }
    };
    let _ = sink.agent_message_chunk(COMMAND_MESSAGE_ID, text);
    PromptResponse::new(StopReason::EndTurn)
}

/// Resolves only after the session's cancellation watch flips to `true`.
///
/// A dropped sender without a cancellation signal must not cancel the command;
/// it leaves this future pending so the command's own work still decides.
async fn wait_until_cancelled(cancel: &mut watch::Receiver<bool>) {
    if cancel.wait_for(|value| *value).await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// Whether the prompt starts with the exact command name.
fn is_command_prompt(prompt: &[ContentBlock], name: &str) -> bool {
    let text = prompt.iter().filter_map(content_text).collect::<Vec<_>>().join(" ");
    parse_slash_command(&text).is_some_and(|command| command.name == name)
}

fn content_text(block: &ContentBlock) -> Option<&str> {
    match block {
        ContentBlock::Text(text) => Some(text.text.as_str()),
        ContentBlock::Resource(resource) => match &resource.resource {
            EmbeddedResourceResource::TextResourceContents(text) => Some(text.text.as_str()),
            _ => None,
        },
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::provider::{
        AgentProvider, LoadSessionContext, NewSessionContext, PromptContext, PromptResult,
        ProviderFuture, SessionInit,
    };
    use ee_agent_protocol::{
        AgentCapabilities, ContentBlock, Implementation, PromptResponse, SessionId, StopReason,
        TextContent,
    };

    struct Stub {
        prompts: Mutex<usize>,
    }

    impl AgentProvider for Stub {
        fn info(&self) -> Implementation {
            Implementation::new("stub", "0.0.0")
        }

        fn capabilities(&self) -> AgentCapabilities {
            AgentCapabilities::default()
        }

        fn new_session(
            &self,
            _ctx: NewSessionContext,
        ) -> ProviderFuture<Result<SessionInit, ProviderError>> {
            Box::pin(async { Ok(SessionInit::new(SessionId::new("s-1"))) })
        }

        fn load_session(
            &self,
            _ctx: LoadSessionContext,
        ) -> ProviderFuture<Result<SessionInit, ProviderError>> {
            Box::pin(async { Ok(SessionInit::new(SessionId::new("s-1"))) })
        }

        fn prompt(
            &self,
            _ctx: PromptContext,
            _sink: UpdateSink,
            _client: ClientBridge,
            _cancel: watch::Receiver<bool>,
        ) -> ProviderFuture<Result<PromptResult, ProviderError>> {
            *self.prompts.lock().unwrap() += 1;
            Box::pin(async { Ok(PromptResponse::new(StopReason::EndTurn)) })
        }

        fn cancel_session(
            &self,
            _session_id: SessionId,
        ) -> ProviderFuture<Result<(), ProviderError>> {
            Box::pin(async { Ok(()) })
        }

        fn close_session(
            &self,
            _session_id: SessionId,
        ) -> ProviderFuture<Result<(), ProviderError>> {
            Box::pin(async { Ok(()) })
        }

        fn session_turn_diff(
            &self,
            ctx: SessionTurnDiffContext,
        ) -> ProviderFuture<Result<ee_agent_protocol::SessionTurnDiffResponse, ProviderError>>
        {
            Box::pin(async move {
                Ok(ee_agent_protocol::SessionTurnDiffResponse::new(ctx.session_id, 9))
            })
        }
    }

    struct Fixed(&'static str);

    impl AgentCommand for Fixed {
        fn name(&self) -> &'static str {
            "probe"
        }

        fn description(&self) -> &'static str {
            "probe command"
        }

        fn execute(&self) -> ProviderFuture<Result<String, String>> {
            let text = self.0;
            Box::pin(async move { Ok(String::from(text)) })
        }
    }

    fn prompt(text: &str) -> PromptContext {
        PromptContext::new(SessionId::new("s-1"), vec![ContentBlock::Text(TextContent::new(text))])
    }

    #[test]
    fn advertised_command_carries_the_name_and_description() {
        let provider =
            CommandProvider::new(Stub { prompts: Mutex::new(0) }, Arc::new(Fixed("hello")));
        let init =
            futures::executor::block_on(provider.new_session(NewSessionContext::new("/tmp")))
                .expect("session");
        let command = init.commands.iter().find(|command| command.name == "probe").unwrap();
        assert_eq!(command.description, "probe command");
    }

    #[test]
    fn turn_diff_query_forwards_to_the_inner_provider() {
        let provider =
            CommandProvider::new(Stub { prompts: Mutex::new(0) }, Arc::new(Fixed("hello")));
        let response = futures::executor::block_on(
            provider.session_turn_diff(SessionTurnDiffContext::new(SessionId::new("s-1"))),
        )
        .expect("turn diff forwards");
        assert_eq!(response.turn, 9);
        assert_eq!(response.session_id, SessionId::new("s-1"));
    }

    #[test]
    fn exact_command_is_answered_locally_and_other_prompts_delegate() {
        let provider =
            CommandProvider::new(Stub { prompts: Mutex::new(0) }, Arc::new(Fixed("hello")));
        let (outbound, mut updates) = tokio::sync::mpsc::unbounded_channel();
        let sink = UpdateSink::new(SessionId::new("s-1"), outbound);
        let (requests, _request_rx) = tokio::sync::mpsc::unbounded_channel();
        let client = ClientBridge::new_for_test(std::time::Duration::from_secs(1), requests);
        let (_cancel_tx, cancel) = watch::channel(false);

        let answer =
            futures::executor::block_on(provider.prompt(prompt("/probe"), sink, client, cancel))
                .expect("command prompt");
        assert_eq!(*provider.inner().prompts.lock().unwrap(), 0, "inner provider untouched");
        let update = updates.try_recv().expect("command update");
        assert!(format!("{update:?}").contains("hello"));
        assert_eq!(answer.stop_reason, StopReason::EndTurn);

        let (outbound, _updates) = tokio::sync::mpsc::unbounded_channel();
        let sink = UpdateSink::new(SessionId::new("s-1"), outbound);
        let (requests, _request_rx) = tokio::sync::mpsc::unbounded_channel();
        let client = ClientBridge::new_for_test(std::time::Duration::from_secs(1), requests);
        let (_cancel_tx, cancel) = watch::channel(false);
        futures::executor::block_on(provider.prompt(prompt("ordinary"), sink, client, cancel))
            .expect("ordinary prompt");
        assert_eq!(*provider.inner().prompts.lock().unwrap(), 1);
    }
}

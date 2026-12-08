//! Scripted dialect codec and OpenCode fixtures for tests.
//!
//! Everything that exercises the dispatcher, the orchestrator wiring, or the ACP
//! loop uses this module, so no test needs a network, a live OpenCode account, or
//! a credential.
//!
//! The scripted codec sits exactly where the production codecs sit — behind
//! [`DialectCodec`] — so an ACP-level test still covers the cancellation,
//! streamed-update ordering, credential, and error-mapping paths
//! [`OpenCodeModelAdapter`] runs in production; only the wire encoding is
//! replaced.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ee_agent_acp_server::ProviderError;
use ee_agent_orchestrator::{ModelMessage, ModelResponse, ToolDefinition, ToolIntent};
use ee_chat_completions::{BearerToken, DeltaSink, RetryPolicy, TokenSource, emit_finished_deltas};
use serde_json::{Value, json};

use super::{CodecFuture, DialectCodec, OpenCodeModelAdapter};
use crate::config::{
    Config, DEFAULT_CONTEXT_WINDOW_TOKENS, DEFAULT_RETRY_BASE_DELAY_MS, DEFAULT_RETRY_MAX_ATTEMPTS,
    DEFAULT_RETRY_MAX_DELAY_MS, DEFAULT_SYSTEM_PROMPT, DEFAULT_TIMEOUT_MS, MISSING_API_KEY,
};
use crate::routes::{self, OpenCodeDialect, OpenCodeRoute, OpenCodeSurface};

/// Placeholder credential for scripted adapters; never leaves the process.
pub const TEST_API_KEY: &str = "sk-opencode-scripted-test";

/// Bearer token source that always resolves.
#[must_use]
pub fn test_token_source() -> TokenSource {
    Arc::new(|| Ok(BearerToken::new(TEST_API_KEY)))
}

/// Bearer token source that fails the way a missing key fails in production.
#[must_use]
pub fn missing_token_source() -> TokenSource {
    Arc::new(|| Err(String::from(MISSING_API_KEY)))
}

/// Configuration for one documented route, with a scripted credential.
///
/// # Panics
///
/// Panics when `(surface, model_id)` is not a documented catalog entry; fixtures
/// are expected to name real routes.
#[must_use]
pub fn test_config(surface: OpenCodeSurface, model_id: &str) -> Config {
    let route = routes::resolve_route(surface, model_id).expect("fixture names a documented route");
    Config {
        route,
        api_key: Some(String::from(TEST_API_KEY)),
        critic_model: None,
        org_id: None,
        rubber_duck: ee_agent_orchestrator::RubberDuckConfig::default(),
        reasoning_effort: None,
        system_prompt: String::from(DEFAULT_SYSTEM_PROMPT),
        timeouts: ee_chat_completions::Timeouts::new()
            .with_total(Some(Duration::from_millis(DEFAULT_TIMEOUT_MS))),
        generation: ee_agent_orchestrator::GenerationOptions::none(),
        provider_options: ee_chat_completions::ProviderOptions::none(),
        encoding: ee_chat_completions::RequestEncoding::None,
        query: Vec::new(),
        max_iterations: None,
        context_window: DEFAULT_CONTEXT_WINDOW_TOKENS,
        max_output_tokens: None,
        cache_policy: None,
        cache_ttl: None,
        retry: RetryPolicy::new(
            DEFAULT_RETRY_MAX_ATTEMPTS,
            Duration::from_millis(DEFAULT_RETRY_BASE_DELAY_MS),
            Duration::from_millis(DEFAULT_RETRY_MAX_DELAY_MS),
        ),
        checkpoint_dir: None,
        session_log_dir: None,
        session_log_durable: false,
        session_headers: true,
        compaction_mode: ee_agent_orchestrator::CompactionMode::Local,
        file: crate::config_file::ResolvedConfig::default(),
        dotenv: BTreeMap::new(),
    }
}

/// One scripted codec outcome.
#[derive(Debug, Clone)]
pub enum ScriptedAnswer {
    /// Return this normalized response.
    Complete(Box<ModelResponse>),
    /// Never resolve, so a test observes a model call that is still in flight
    /// when cancellation or a deadline arrives.
    Pending,
    /// Fail the way a transport or provider-protocol failure does.
    Failure(String),
    /// Fail the way a cancelled request does.
    Cancellation,
}

impl ScriptedAnswer {
    /// Answers with assistant text that completes the turn.
    #[must_use]
    pub fn text(text: &str) -> Self {
        Self::Complete(Box::new(ModelResponse::new().text(text).completed()))
    }

    /// Answers with reasoning plus assistant text that completes the turn.
    #[must_use]
    pub fn reasoning(reasoning: &str, text: &str) -> Self {
        Self::Complete(Box::new(ModelResponse::new().reasoning(reasoning).text(text).completed()))
    }

    /// Answers with one tool intent; the orchestrator runs the tool and
    /// continues the turn, so the response is not completing.
    #[must_use]
    pub fn tool_call(id: &str, name: &str, arguments: Value) -> Self {
        Self::Complete(Box::new(
            ModelResponse::new().tool_intents(vec![ToolIntent::new(id, name, arguments)]),
        ))
    }

    /// Answers with one provider-executed tool intent and its result.
    ///
    /// The orchestrator records the call and the provider's result without
    /// dispatching anything locally, then continues the turn.
    #[must_use]
    pub fn hosted_tool_call(id: &str, name: &str, result: Value) -> Self {
        Self::Complete(Box::new(ModelResponse::new().tool_intents(vec![
                ToolIntent::new(id, name, json!({}))
                    .with_provider_executed(true)
                    .with_provider_result(result),
            ])))
    }
}

/// One codec request, recorded before its scripted answer was chosen.
#[derive(Debug, Clone)]
pub struct RecordedRequest {
    /// Transcript the adapter forwarded.
    pub transcript: Vec<ModelMessage>,
    /// Tool definitions the adapter forwarded.
    pub tools: Vec<ToolDefinition>,
}

impl RecordedRequest {
    /// Renders the recorded request the way a fixture assertion expects it.
    #[must_use]
    pub fn json(&self) -> Value {
        json!({ "transcript": &self.transcript, "tools": &self.tools })
    }
}

/// Codec that replays scripted answers and records every request it receives.
///
/// Answers are consumed in order, one per model call. When the script runs out
/// the codec parks instead of inventing an answer, so a test that expects fewer
/// model calls than the runtime makes blocks (and its own cancellation or the
/// harness timeout reports it) rather than silently passing.
#[derive(Debug)]
pub struct ScriptedCodec {
    dialect: OpenCodeDialect,
    label: Option<String>,
    answers: Mutex<VecDeque<ScriptedAnswer>>,
    requests: Mutex<Vec<RecordedRequest>>,
}

impl ScriptedCodec {
    /// Builds a codec that answers with `answers` in order.
    #[must_use]
    pub fn new(dialect: OpenCodeDialect, answers: Vec<ScriptedAnswer>) -> Self {
        Self {
            dialect,
            label: None,
            answers: Mutex::new(answers.into_iter().collect()),
            requests: Mutex::new(Vec::new()),
        }
    }

    /// Names the route this double serves so its answers carry the same
    /// producer identity a production codec seals.
    #[must_use]
    pub fn with_label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// Builds a codec that never answers, for cancellation and timeout tests.
    #[must_use]
    pub fn pending(dialect: OpenCodeDialect) -> Self {
        Self::new(dialect, Vec::new())
    }

    /// Returns every request recorded so far, oldest first.
    #[must_use]
    pub fn requests(&self) -> Vec<RecordedRequest> {
        self.requests.lock().expect("scripted requests poisoned").clone()
    }

    /// Returns the transcript of the most recent request, if any request was
    /// recorded.
    #[must_use]
    pub fn last_transcript(&self) -> Option<Vec<ModelMessage>> {
        self.requests
            .lock()
            .expect("scripted requests poisoned")
            .last()
            .map(|r| r.transcript.clone())
    }

    /// Returns the tool definitions of the most recent request, if any request
    /// was recorded.
    #[must_use]
    pub fn last_tools(&self) -> Option<Vec<ToolDefinition>> {
        self.requests.lock().expect("scripted requests poisoned").last().map(|r| r.tools.clone())
    }

    /// Builds the production dispatcher over this codec for `route`.
    ///
    /// # Panics
    ///
    /// Panics when the scripted dialect does not match `route.dialect`, which
    /// keeps a fixture from pretending the agent speaks a protocol its route
    /// does not serve.
    #[must_use]
    pub fn adapter(self: &Arc<Self>, route: OpenCodeRoute) -> OpenCodeModelAdapter {
        OpenCodeModelAdapter::with_codec(route, test_token_source(), self.clone())
    }

    /// Records one request and pops the answer that serves it.
    fn take_answer(&self, transcript: &[ModelMessage], tools: &[ToolDefinition]) -> ScriptedAnswer {
        self.requests
            .lock()
            .expect("scripted requests poisoned")
            .push(RecordedRequest { transcript: transcript.to_vec(), tools: tools.to_vec() });
        self.answers
            .lock()
            .expect("scripted answers poisoned")
            .pop_front()
            .unwrap_or(ScriptedAnswer::Pending)
    }
}

impl DialectCodec for ScriptedCodec {
    fn dialect(&self) -> OpenCodeDialect {
        self.dialect
    }

    fn complete<'a>(
        &'a self,
        transcript: &'a [ModelMessage],
        tools: &'a [ToolDefinition],
    ) -> CodecFuture<'a> {
        let answer = self.take_answer(transcript, tools);
        let label = self.label.clone();
        Box::pin(async move { resolve(answer, label.as_deref()).await })
    }

    fn complete_streaming<'a>(
        &'a self,
        transcript: &'a [ModelMessage],
        tools: &'a [ToolDefinition],
        sink: DeltaSink<'a>,
    ) -> CodecFuture<'a> {
        let answer = self.take_answer(transcript, tools);
        let label = self.label.clone();
        Box::pin(async move {
            let response = resolve(answer, label.as_deref()).await?;
            // Mirrors the production codecs: the finished response reaches the
            // sink before the adapter returns it.
            emit_finished_deltas(&response, sink)?;
            Ok(response)
        })
    }
}

/// Resolves a scripted answer; a pending answer never completes.
async fn resolve(
    answer: ScriptedAnswer,
    label: Option<&str>,
) -> Result<ModelResponse, ProviderError> {
    match answer {
        ScriptedAnswer::Complete(response) => {
            Ok(ee_chat_completions::stamp_provider_executed(*response, label))
        }
        ScriptedAnswer::Pending => std::future::pending().await,
        ScriptedAnswer::Failure(detail) => Err(ProviderError::BackendFailure(detail)),
        ScriptedAnswer::Cancellation => Err(ProviderError::Cancellation),
    }
}

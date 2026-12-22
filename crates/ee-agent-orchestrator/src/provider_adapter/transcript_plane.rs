//! Model-transcript history retention, byte/count bounding, and canonical
//! conversation-history filtering shared by provider turns and log replays.

use std::sync::{Arc, Mutex};

use crate::model::{ModelMessage, ModelRole};

use super::{CONVERSATION_MAX_MESSAGES, MODEL_TRANSCRIPT_MAX_BYTES};

/// Converts the retained normalized transcript into the history handed to the
/// next turn. Tool calls and tool results are preserved; host-derived final
/// reports never enter the model transcript.
pub(super) fn model_history(transcript: &Arc<Mutex<Vec<ModelMessage>>>) -> Vec<ModelMessage> {
    transcript.lock().expect("model transcript poisoned").clone()
}

/// Converts the retained normalized transcript and its aligned session-log ids
/// into the history handed to the next turn.
pub(super) fn model_history_with_ids(
    transcript: &Arc<Mutex<Vec<ModelMessage>>>,
    transcript_ids: &Arc<Mutex<Vec<Option<String>>>>,
) -> (Vec<ModelMessage>, Vec<Option<String>>) {
    let messages = transcript.lock().expect("model transcript poisoned").clone();
    let mut ids = transcript_ids.lock().expect("model transcript ids poisoned").clone();
    ids.resize(messages.len(), None);
    ids.truncate(messages.len());
    (messages, ids)
}

/// Replaces the retained transcript with the latest normalized turn transcript,
/// dropping rebuilt prompt planes and bounding the result by both
/// [`CONVERSATION_MAX_MESSAGES`] and [`MODEL_TRANSCRIPT_MAX_BYTES`].
pub(super) fn record_model_transcript(
    transcript: &Arc<Mutex<Vec<ModelMessage>>>,
    messages: Vec<ModelMessage>,
) {
    let entries = messages.into_iter().map(|message| (None, message)).collect();
    let (normalized, _) = normalize_and_bound_entries(entries);
    *transcript.lock().expect("model transcript poisoned") = normalized;
}

/// Replaces the retained transcript and its aligned session-log ids together.
pub(super) fn record_model_transcript_with_ids(
    transcript: &Arc<Mutex<Vec<ModelMessage>>>,
    transcript_ids: &Arc<Mutex<Vec<Option<String>>>>,
    entries: Vec<(Option<String>, ModelMessage)>,
) {
    let (normalized, ids) = normalize_and_bound_entries(entries);
    *transcript.lock().expect("model transcript poisoned") = normalized;
    *transcript_ids.lock().expect("model transcript ids poisoned") = ids;
}

/// Filters `messages` down to canonical model-visible conversation history.
pub(super) fn normalize_model_messages(
    messages: impl IntoIterator<Item = ModelMessage>,
) -> Vec<ModelMessage> {
    messages.into_iter().filter(crate::prompt::context::is_conversation_history_message).collect()
}

/// Filters `(log_id, message)` pairs down to canonical conversation history.
pub(super) fn normalize_model_entries(
    entries: impl IntoIterator<Item = (Option<String>, ModelMessage)>,
) -> Vec<(Option<String>, ModelMessage)> {
    entries
        .into_iter()
        .filter(|(_, message)| crate::prompt::context::is_conversation_history_message(message))
        .collect()
}

fn normalize_and_bound_entries(
    entries: Vec<(Option<String>, ModelMessage)>,
) -> (Vec<ModelMessage>, Vec<Option<String>>) {
    let mut normalized = normalize_model_entries(entries);
    if normalized.len() > CONVERSATION_MAX_MESSAGES {
        let overflow = normalized.len() - CONVERSATION_MAX_MESSAGES;
        normalized.drain(..overflow);
    }
    let mut total_bytes: usize =
        normalized.iter().map(|(_, message)| crate::model::message_bytes(message)).sum();
    while normalized.len() > 1 && total_bytes > MODEL_TRANSCRIPT_MAX_BYTES {
        let (_, removed) = normalized.remove(0);
        total_bytes = total_bytes.saturating_sub(crate::model::message_bytes(&removed));
    }
    let leading_orphan_tools =
        normalized.iter().take_while(|(_, message)| message.role == ModelRole::Tool).count();
    if leading_orphan_tools > 0 && leading_orphan_tools < normalized.len() {
        normalized.drain(..leading_orphan_tools);
    }
    let mut messages = Vec::with_capacity(normalized.len());
    let mut ids = Vec::with_capacity(normalized.len());
    for (id, message) in normalized {
        ids.push(id);
        messages.push(message);
    }
    (messages, ids)
}

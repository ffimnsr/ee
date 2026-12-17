use super::*;
use crate::reducer::ReducedMessage;
use ee_agent_protocol::TextContent;

#[test]
fn reduced_messages_carry_blocks() {
    let mut state = SessionState::default();
    state.messages.push(ReducedMessage {
        kind: MessageKind::Assistant,
        message_id: Some("m1".into()),
        blocks: vec![ContentBlock::Text(TextContent::new("hi"))],
    });
    assert_eq!(state.messages.len(), 1);
    assert_eq!(state.messages[0].blocks.len(), 1);
}

#[test]
fn concurrent_prompt_reservation_does_not_duplicate_optimistic_message() {
    let (events, _events_rx) = mpsc::unbounded_channel();
    let shared = ThreadShared {
        agent_id: String::from("agent"),
        session_id: SessionId::new("session"),
        state: Mutex::new(SessionState::default()),
        order: Mutex::new(ee_agent_protocol::SessionUpdateOrder::new()),
        turn: Mutex::new(None),
        active_turn: Mutex::new(None),
        paused_turn: Mutex::new(None),
        turn_started: Mutex::new(None),
        evidence: Mutex::new(TurnEvidenceStore::default()),
        evidence_available: AtomicBool::new(false),
        modes: Mutex::new(None),
        events,
    };
    let prompt = vec![ContentBlock::Text(TextContent::new("fix it"))];

    shared.start_turn(prompt.clone(), false).expect("first prompt reserves turn");
    assert!(shared.has_turn_evidence());
    assert!(matches!(shared.start_turn(prompt, false), Err(AgentError::TurnAlreadyRunning)));

    let state = shared.state.lock().expect("session state poisoned");
    assert_eq!(state.messages.len(), 1);
    assert_eq!(state.messages[0].blocks.len(), 1);
}

#[test]
fn resume_reuses_paused_host_evidence_turn() {
    let (events, _events_rx) = mpsc::unbounded_channel();
    let shared = ThreadShared {
        agent_id: String::from("agent"),
        session_id: SessionId::new("session"),
        state: Mutex::new(SessionState::default()),
        order: Mutex::new(ee_agent_protocol::SessionUpdateOrder::new()),
        turn: Mutex::new(None),
        active_turn: Mutex::new(None),
        paused_turn: Mutex::new(None),
        turn_started: Mutex::new(None),
        evidence: Mutex::new(TurnEvidenceStore::default()),
        evidence_available: AtomicBool::new(false),
        modes: Mutex::new(None),
        events,
    };
    let prompt = vec![ContentBlock::Text(TextContent::new("fix it"))];
    let initial = shared.start_turn(prompt.clone(), false).expect("initial turn starts");
    let initial_key = initial.turn.clone();
    let before = shared
        .observe_evidence(
            initial_key.turn_id(),
            TurnObservation::PromptTerminal { outcome: PromptTerminalOutcome::PausedRecoverable },
        )
        .expect("paused prompt evidence")
        .evidence_ids;
    *shared.paused_turn.lock().expect("paused turn poisoned") = Some(initial_key.clone());
    *shared.turn.lock().expect("turn state poisoned") = None;
    *shared.active_turn.lock().expect("active turn poisoned") = None;

    let resumed = shared.start_turn(prompt, true).expect("paused turn resumes");
    assert_eq!(resumed.turn, initial_key);
    let after = shared
        .observe_evidence(
            resumed.turn.turn_id(),
            TurnObservation::PromptTerminal { outcome: PromptTerminalOutcome::Completed },
        )
        .expect("completed prompt evidence");
    assert!(before.iter().all(|id| after.evidence_ids.contains(id)));
    assert_eq!(shared.state.lock().expect("session state poisoned").messages.len(), 1);
}

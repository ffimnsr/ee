//! Immutable render view structures derived from [`super::AppModel`].

/// Immutable view state consumed by the DOM layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewState {
    pub connection: String,
    pub is_connected: bool,
    pub is_connecting: bool,
    pub is_running: bool,
    pub permission_mode: Option<String>,
    pub server_info: Option<String>,
    pub active_session_label: Option<String>,
    pub active_session_cwd: Option<String>,
    pub sessions: Vec<SessionView>,
    pub lines: Vec<ViewLine>,
    pub plan: Vec<String>,
    pub plan_items: Vec<PlanItemView>,
    pub approvals: Vec<ApprovalView>,
    pub current_mode: Option<String>,
    pub available_modes: Vec<SelectOptionView>,
    pub current_model: Option<String>,
    pub available_models: Vec<SelectOptionView>,
    pub can_send: bool,
    pub notice: Option<String>,
}

/// Session row for the sidebar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionView {
    pub id: String,
    pub label: String,
    pub agent_id: String,
    pub cwd: Option<String>,
    pub active: bool,
    pub running: bool,
}

/// One structured plan row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanItemView {
    pub content: String,
    pub status: String,
    pub completed: bool,
}

/// One selectable option in composer mode/model controls.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectOptionView {
    pub id: String,
    pub label: String,
}

/// One rendered transcript line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ViewLine {
    User(String),
    Assistant(String),
    Thought(String),
    Tool(String, String),
    Notice(String),
}

/// Approval card for the DOM layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalView {
    pub request_id: u64,
    pub summary: String,
    pub options: Vec<ApprovalOptionView>,
}

/// Approval button.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalOptionView {
    pub index: usize,
    pub label: String,
    pub decision: &'static str,
}

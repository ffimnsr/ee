//! Runtime tool-slot helpers for protocol adaptations.
use super::*;

impl OrchestratorRuntime {
    /// Removes one registered tool and returns it so the caller can restore it
    /// after the current prompt turn.
    pub(crate) fn take_tool(&self, name: &str) -> Option<Arc<dyn ServerTool>> {
        self.tools.lock().expect("tool registry poisoned").remove(name)
    }
}

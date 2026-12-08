//! `impl OrchestratorRuntime` context, plan, and budget operations.
use super::*;

impl OrchestratorRuntime {
    /// Invalidates revision-sensitive planning state.
    pub fn invalidate_context(&self, invalidation: ContextInvalidation) {
        self.context_cache.lock().expect("context plan cache poisoned").invalidate(invalidation);
    }

    /// Validates and installs a concrete model plan as the session task graph.
    ///
    /// The replacement is atomic: a rejected plan leaves the prior graph
    /// untouched. Registered tool names validate `tool:<name>` actions before
    /// the graph becomes visible to the ACP client.
    pub fn install_plan(&self, items: &[PlanInput]) -> Result<TaskGraph, OrchestratorError> {
        let known_tools = self.tool_names();
        let compilation = PlanCompiler::new().compile(items, &known_tools)?;
        let graph = compilation.graph;
        *self.tasks.lock().expect("task graph poisoned") = graph.clone();
        Ok(graph)
    }

    /// Snapshot of the current budget state, for checkpointing and tests.
    #[must_use]
    pub fn budget_snapshot(&self) -> crate::budget::BudgetSnapshot {
        self.budget.lock().expect("budget tracker poisoned").snapshot()
    }
}

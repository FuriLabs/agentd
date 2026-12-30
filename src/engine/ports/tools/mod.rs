//! The application boundary for a scoped tool implementation.

use crate::core::conversation::{ToolCallId, ToolOutcome, ToolRequest};
use crate::core::tools::Tool;

mod errors;
pub use errors::AuthorizationError;

/// Only the outcome goes to the provider and journal.
pub struct ToolExecution {
    pub outcome: ToolOutcome,
    pub summary: ToolSummary,
}

/// Owner-visible completion metadata, separate from file contents and diagnostics.
pub enum ToolSummary {
    Discovery {
        requested: u32,
        count: u32,
        success: bool,
        errors: std::collections::HashMap<&'static str, &'static str>,
    },
    Succeeded,
    Search {
        count: u32,
        reason: Option<&'static str>,
    },
    Failed(String),
    Uncertain,
}

impl ToolExecution {
    /// Use only for diagnostics suitable for both the provider and the owner.
    pub(crate) fn client_failure(message: impl Into<String>) -> Self {
        let message = message.into();
        Self {
            outcome: ToolOutcome::Failed(message.clone()),
            summary: ToolSummary::Failed(message),
        }
    }
}

impl From<ToolOutcome> for ToolExecution {
    fn from(outcome: ToolOutcome) -> Self {
        let summary = match &outcome {
            ToolOutcome::Succeeded(_) => ToolSummary::Succeeded,
            ToolOutcome::Failed(_) => ToolSummary::Failed("tool failed".into()),
            ToolOutcome::Uncertain(_) => ToolSummary::Uncertain,
        };
        Self { outcome, summary }
    }
}

/// Executes tool requests through a supplied implementation.
#[async_trait::async_trait]
pub trait ToolExecutor: Send {
    /// Explicitly opt in to model-visible tools for this grant.
    fn tools(&self) -> &[Tool] {
        &[]
    }

    /// Wait for any required approval before starting blocking work.
    async fn authorize(&mut self, _request: &ToolRequest) -> Result<(), AuthorizationError> {
        Ok(())
    }

    async fn completed(&mut self, _id: ToolCallId, _summary: ToolSummary) {}

    /// Returns the outcome of a single tool request.
    fn execute(&mut self, request: &ToolRequest, cancelled: &dyn Fn() -> bool) -> ToolExecution;
}

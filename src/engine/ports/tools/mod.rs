//! The application boundary for a scoped tool implementation.

use crate::core::conversation::{ToolCallId, ToolOutcome, ToolRequest};
use crate::core::tools::Tool;

mod errors;
pub use errors::AuthorizationError;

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

    async fn completed(&mut self, _id: ToolCallId, _success: bool) {}

    /// Returns the outcome of a single tool request.
    fn execute(&mut self, request: &ToolRequest, cancelled: &dyn Fn() -> bool) -> ToolOutcome;
}

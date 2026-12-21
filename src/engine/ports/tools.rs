//! The application boundary for a scoped tool implementation.

use crate::core::conversation::{ToolOutcome, ToolRequest};
use crate::core::tools::Tool;

/// Executes tool requests through a supplied implementation.
pub trait ToolExecutor {
    /// Explicitly opt in to model-visible tools for this grant.
    fn tools(&self) -> &[Tool] {
        &[]
    }

    /// Returns the outcome of a single tool request.
    fn execute(&mut self, request: &ToolRequest) -> ToolOutcome;
}

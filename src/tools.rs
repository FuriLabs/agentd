//! The application boundary for a scoped tool implementation.

use crate::conversation::{ToolOutcome, ToolRequest};

/// Executes tool requests through a supplied implementation.
pub trait ToolExecutor {
    /// Returns the outcome of a single tool request.
    fn execute(&mut self, request: &ToolRequest) -> ToolOutcome;
}

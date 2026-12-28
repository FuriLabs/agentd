//! Native filesystem tools confined to a granted workspace directory.

mod edit;
mod errors;
mod glob;
mod grep;
mod list;
mod read;
mod search;
mod traversal;
mod workspace;
mod write;

use errors::WorkspaceError;
pub use workspace::Workspace;

#[cfg(test)]
mod tests;

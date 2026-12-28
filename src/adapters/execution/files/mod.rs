//! Native filesystem tools confined to a granted workspace directory.

mod edit;
mod errors;
mod list;
mod read;
mod search;
#[cfg(test)]
mod traversal;
mod workspace;
mod write;

use errors::WorkspaceError;
pub use workspace::Workspace;

#[cfg(test)]
mod tests;

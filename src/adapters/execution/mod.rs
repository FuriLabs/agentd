//! Bounded operations on caller-supplied resources.

pub(crate) mod discovery;
pub mod files;
pub mod sandbox;

/// Authority granted for one workspace, independent of transcript storage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkspaceAccess {
    ReadOnly,
    ReadWrite,
}

use crate::core::tools::Tool;

#[derive(Debug, thiserror::Error)]
pub enum AuthorizationError {
    #[error("tool unavailable for this workspace")]
    Unavailable,
    #[error("invalid tool argument")]
    InvalidArgument,
    #[error("chat closed")]
    Closed,
    #[error("{} denied", .0.name())]
    Denied(Tool),
    #[error("{} cancelled", .0.name())]
    Cancelled(Tool),
    #[error("{} approval timed out", .0.name())]
    TimedOut(Tool),
}

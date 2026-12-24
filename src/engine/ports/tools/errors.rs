#[derive(Debug, thiserror::Error)]
pub enum AuthorizationError {
    #[error("tool unavailable for this workspace")]
    Unavailable,
    #[error("invalid tool argument")]
    InvalidArgument,
    #[error("chat closed")]
    Closed,
    #[error("write denied")]
    Denied,
    #[error("write cancelled")]
    Cancelled,
    #[error("write approval timed out")]
    TimedOut,
}

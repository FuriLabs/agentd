/// A session ID must be an unsigned decimal u128 without a sign.
#[derive(Debug, thiserror::Error)]
#[error("invalid session ID")]
pub struct InvalidSessionId;

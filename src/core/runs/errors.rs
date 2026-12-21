/// A session ID must be an unsigned decimal u128 without a sign.
#[derive(Debug)]
pub struct InvalidSessionId;

impl std::fmt::Display for InvalidSessionId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("invalid session ID")
    }
}

impl std::error::Error for InvalidSessionId {}

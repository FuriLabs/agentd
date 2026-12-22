use std::fmt;

#[derive(Debug, thiserror::Error)]
pub enum ConnectionError {
    #[error("select an account with SwitchProvider first")]
    NoSelection,
    #[error("invalid provider endpoint: use HTTPS or loopback HTTP")]
    InvalidEndpoint,
    #[error("invalid provider profile")]
    InvalidProfile,
    #[error("{0}")]
    Credential(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("{0}")]
    Provider(#[from] ProviderError),
}

/// A provider could not produce a usable reply.
#[derive(Clone, Debug)]
pub enum ProviderError {
    Http(std::sync::Arc<dyn std::error::Error + Send + Sync>),
    HttpStatus(u16),
    Decode(std::sync::Arc<dyn std::error::Error + Send + Sync>),
    /// The provider endpoint, model, or credential is invalid.
    InvalidConfiguration,
    /// The provider could not complete the request.
    Unavailable,
    /// The provider refused the request.
    Rejected,
    /// The provider adapter cannot send this input.
    UnsupportedInput,
    /// The provider returned a reply the adapter could not decode.
    InvalidReply,
    /// The reply requested a tool that the turn cannot run.
    UnexpectedToolRequest,
}

impl fmt::Display for ProviderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidConfiguration => "the endpoint, model or credential is invalid",
            Self::Rejected | Self::HttpStatus(400..=499) => "the provider rejected the request",
            Self::Unavailable | Self::Http(_) | Self::HttpStatus(_) => {
                "the provider could not complete the request"
            }
            Self::UnsupportedInput => "the provider does not support this message content",
            Self::InvalidReply | Self::Decode(_) => "the provider returned an invalid reply",
            Self::UnexpectedToolRequest => "the provider requested an unexpected tool call",
        })
    }
}

// Diagnostics downcast the underlying error, not the Arc returned by a derived source().
impl std::error::Error for ProviderError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Http(error) | Self::Decode(error) => Some(error.as_ref()),
            _ => None,
        }
    }
}

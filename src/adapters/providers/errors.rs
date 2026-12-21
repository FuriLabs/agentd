use std::sync::Arc;
use std::{error::Error, fmt, io};

use crate::engine::ports::provider::ProviderError;

pub(crate) enum HttpError {
    Request(reqwest::Error),
    Read(io::Error),
    Json(serde_json::Error),
}

impl From<reqwest::Error> for ProviderError {
    fn from(error: reqwest::Error) -> Self {
        HttpError::Request(error.without_url()).into()
    }
}

impl From<HttpError> for ProviderError {
    fn from(error: HttpError) -> Self {
        match error {
            HttpError::Json(_) => Self::Decode(Arc::new(error)),
            HttpError::Request(_) | HttpError::Read(_) => Self::Http(Arc::new(error)),
        }
    }
}

impl fmt::Display for HttpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Request(error) if error.is_timeout() => f.write_str("HTTP request timed out"),
            Self::Request(error) if error.is_builder() => f.write_str("HTTP client setup failed"),
            Self::Request(error) if error.is_connect() => {
                f.write_str("HTTP connection failed")?;
                let mut source = error.source();
                while let Some(cause) = source {
                    if let Some(io) = cause.downcast_ref::<io::Error>() {
                        return write!(f, ": {}", io.kind());
                    }
                    source = cause.source();
                }
                Ok(())
            }
            Self::Request(_) => f.write_str("HTTP request failed"),
            Self::Read(error) => write!(f, "HTTP response read failed: {}", error.kind()),
            Self::Json(error) => write!(
                f,
                "invalid response JSON at line {}, column {}",
                error.line(),
                error.column()
            ),
        }
    }
}

impl fmt::Debug for HttpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl Error for HttpError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Request(error) => Some(error),
            Self::Read(error) => Some(error),
            Self::Json(error) => Some(error),
        }
    }
}

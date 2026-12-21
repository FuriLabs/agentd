use std::fmt;

#[derive(Debug)]
pub enum ContextError {
    InvalidLabel,
    InvalidText,
}

impl fmt::Display for ContextError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidLabel => "invalid context label",
            Self::InvalidText => "invalid context text",
        })
    }
}

impl std::error::Error for ContextError {}

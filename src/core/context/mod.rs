mod errors;
use crate::configs::context::{MAX_BYTES, MAX_LABEL_BYTES};
pub use errors::ContextError;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContextLifetime {
    Turn,
    Session,
    Persistent,
}

pub struct ContextField {
    lifetime: ContextLifetime,
    label: String,
    text: String,
}

impl ContextField {
    pub fn try_new(
        lifetime: ContextLifetime,
        label: String,
        text: String,
    ) -> Result<Self, ContextError> {
        Self::validate(&label, &text)?;
        Ok(Self {
            lifetime,
            label,
            text,
        })
    }

    /// Apply the same constraints to incoming fields and replayed records.
    pub(crate) fn validate(label: &str, text: &str) -> Result<(), ContextError> {
        if label.trim().is_empty()
            || label.len() > MAX_LABEL_BYTES
            || label.chars().any(char::is_control)
        {
            return Err(ContextError::InvalidLabel);
        }
        if text.is_empty() || text.contains('\0') || text.len() > MAX_BYTES {
            return Err(ContextError::InvalidText);
        }
        Ok(())
    }

    pub fn lifetime(&self) -> ContextLifetime {
        self.lifetime
    }
    pub fn label(&self) -> &str {
        &self.label
    }
    pub fn text(&self) -> &str {
        &self.text
    }
}

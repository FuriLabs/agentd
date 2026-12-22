#[derive(Debug, thiserror::Error)]
pub enum ContextError {
    #[error("invalid context label")]
    InvalidLabel,
    #[error("invalid context text")]
    InvalidText,
}

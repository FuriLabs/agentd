use crate::configs::{context::MAX_TOOL_BYTES, files::MAX_RESULT_BYTES};
use crate::core::conversation::{AssistantPart, Message, ToolOutcome, ToolRequest, UserPart};
use crate::engine::ports::provider::ProviderError;

const STOP_NOTICE: &str = "Tool context limit reached. No further actions were taken. Explain what was completed and what remains.";
const ERROR_PREFIX: &str = "Error: ";
const RESULT_RESERVE: usize = MAX_RESULT_BYTES + ERROR_PREFIX.len();

pub(super) struct ToolBudget {
    remaining: usize,
}

impl Default for ToolBudget {
    fn default() -> Self {
        Self {
            remaining: MAX_TOOL_BYTES - STOP_NOTICE.len(),
        }
    }
}

impl ToolBudget {
    pub fn charge_request(
        &mut self,
        parts: &[AssistantPart],
        request: &ToolRequest,
    ) -> Result<bool, ProviderError> {
        let arguments =
            serde_json::to_vec(request.arguments()).map_err(|_| ProviderError::InvalidReply)?;
        let remaining = parts
            .iter()
            .try_fold(self.remaining, |bytes, part| match part {
                AssistantPart::Text(text) => bytes.checked_sub(text.len()),
                AssistantPart::ToolRequest(_) => bytes
                    .checked_sub(request.name().len())?
                    .checked_sub(arguments.len()),
            });
        let Some(remaining) = remaining.filter(|n| *n >= RESULT_RESERVE) else {
            return Ok(false);
        };
        self.remaining = remaining;
        Ok(true)
    }

    pub fn charge_result(&mut self, outcome: &ToolOutcome) {
        let bytes = match outcome {
            ToolOutcome::Succeeded(text) => text.len(),
            ToolOutcome::Failed(text) | ToolOutcome::Uncertain(text) => {
                text.len().saturating_add(ERROR_PREFIX.len())
            }
        };
        self.remaining = self.remaining.saturating_sub(bytes);
    }

    pub fn exhausted(&self) -> bool {
        self.remaining <= RESULT_RESERVE
    }

    pub fn stop_notice() -> Message {
        Message::User(vec![UserPart::Text(STOP_NOTICE.into())])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::conversation::ToolCallId;

    #[test]
    fn reserve_room_for_the_result_before_accepting_utf8_arguments() {
        let request = ToolRequest::new(
            ToolCallId::new(1),
            "read".into(),
            serde_json::Map::from_iter([("path".into(), "é".into())]),
        );
        let parts = [AssistantPart::ToolRequest(request.clone())];
        let exact = RESULT_RESERVE + "read".len() + r#"{"path":"é"}"#.len();
        let mut budget = ToolBudget {
            remaining: exact - 1,
        };
        assert!(!budget.charge_request(&parts, &request).unwrap());
        let mut budget = ToolBudget { remaining: exact };
        assert!(budget.charge_request(&parts, &request).unwrap());
        budget.charge_result(&ToolOutcome::Failed("x".repeat(MAX_RESULT_BYTES)));
        assert!(budget.exhausted());
    }
}

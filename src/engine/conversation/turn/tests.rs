mod recording;
mod workflows;

use super::*;
use crate::engine::runs::RunCoordinator;

impl<S: Journal> Turn<'_, S> {
    pub(crate) fn run_test_turn(
        self,
        runs: &RunCoordinator,
        prompt: &str,
    ) -> Result<RunOutcome, ConversationError> {
        let prior = self
            .conversation
            .history
            .recent_messages(crate::configs::context::MAX_BYTES);
        runs.run_scoped(self.conversation.id, self.run_id, |cancel| {
            self.run_with_history(prompt.into(), prior, None, cancel)
        })
    }
}

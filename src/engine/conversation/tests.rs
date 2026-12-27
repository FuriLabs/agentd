use super::*;
use crate::configs::context::{COMPACT_AT, MAX_BYTES};
use crate::core::context::ContextLifetime;
use crate::core::conversation::AssistantPart;
use crate::core::conversation::Message;
use crate::core::conversation::UserPart;
use crate::core::history::{HistoryEntry, HistoryRecord};
use crate::core::runs::{RunEvent, RunEventKind};
use crate::engine::ports::history::HistoryWriteError;
use crate::engine::ports::provider::ConnectionError;
use crate::engine::ports::provider::{Provider, ProviderError, ProviderReplyPart};
use crate::tests::history::{admitted, connect_to, conversation, finished, input, tool_exchange};

struct Ephemeral;

impl Journal for Ephemeral {
    fn persistent(&self) -> bool {
        false
    }
    async fn append(&mut self, _: &HistoryRecord) -> Result<(), HistoryWriteError> {
        Ok(())
    }
}

#[tokio::test]
async fn cancellation_interrupts_credential_lookup_before_recording_a_turn() {
    let runs = RunCoordinator::default();
    let run = RunId::new(1);
    let mut session =
        Conversation::new(SessionId::new(8), Ephemeral, ConversationHistory::default());
    let request = session.send(&runs, run, input("hello"), async |_| {
        assert!(runs.request_cancel(run).unwrap());
        std::future::pending().await
    });
    let result = tokio::time::timeout(std::time::Duration::from_secs(1), request)
        .await
        .expect("cancellation waited for credential lookup");
    assert!(matches!(result, Err(ConversationError::Cancelled)));
    assert_eq!(session.history.sequence, 0);
    assert!(runs.live_runs().unwrap().is_empty());
}

#[tokio::test]
async fn connection_failure_releases_admission_without_recording_a_turn() {
    let runs = RunCoordinator::default();
    let mut session =
        Conversation::new(SessionId::new(8), Ephemeral, ConversationHistory::default());
    for id in [1, 2] {
        let result = session
            .send(&runs, RunId::new(id), input("Hello"), async |_| {
                Err(ConnectionError::NoSelection)
            })
            .await;
        assert!(matches!(
            result,
            Err(ConversationError::Connection(ConnectionError::NoSelection))
        ));
        assert_eq!(session.history.sequence, 0);
    }
}

#[tokio::test]
async fn a_busy_session_is_rejected_before_credential_lookup() {
    let runs = RunCoordinator::default();
    let id = SessionId::new(8);
    let mut session = Conversation::new(id, Ephemeral, ConversationHistory::default());
    runs.run_scoped(id, RunId::new(1), async |_| {
        let result = session
            .send(&runs, RunId::new(2), input("second"), async |_| {
                panic!("rejected request looked up credentials")
            })
            .await;
        assert!(matches!(result, Err(ConversationError::Admission(_))));
        assert_eq!(session.history.sequence, 0);
        Ok::<_, ConversationError>(RunOutcome::Completed)
    })
    .await
    .unwrap();
}

fn apply_record(history: &mut ConversationHistory, entry: HistoryEntry) {
    history
        .apply_record(HistoryRecord::new(
            (history.sequence + 1).try_into().unwrap(),
            0,
            entry,
        ))
        .unwrap();
}

fn exchange(history: &mut ConversationHistory, id: u128, prompt: &str, reply: &str) {
    let run = RunId::new(id);
    let session = SessionId::new(8);
    for entry in [
        admitted(run, session),
        conversation(
            session,
            run,
            Message::User(vec![UserPart::Text(prompt.into())]),
        ),
        conversation(
            session,
            run,
            Message::Assistant(vec![AssistantPart::Text(reply.into())]),
        ),
        finished(run, session, RunOutcome::Completed),
    ] {
        apply_record(history, entry);
    }
}

#[test]
fn replay_keeps_only_the_amended_question_and_final_answer_for_up_to_ten_calls() {
    for count in 0..=10 {
        let mut history = ConversationHistory::default();
        let ids = (1..=count).collect::<Vec<_>>();
        replay_turn(&mut history, 1, tool_exchange(&ids), RunOutcome::Completed);
        history.ensure_supported().unwrap();
        let prompt = "Check the notes\nOnly today's";
        assert_eq!(history.latest_exchange(), Some((prompt, "Checked")));
        assert_eq!(history.context_bytes(), prompt.len() + "Checked".len());
        assert_eq!(history.recent_messages(MAX_BYTES).len(), 2);
        assert!(!format!("{:?}", history.summary_request()).contains("Private contents"));
    }
}

fn replay_turn(
    history: &mut ConversationHistory,
    id: u128,
    messages: Vec<Message>,
    outcome: RunOutcome,
) {
    let session = SessionId::new(8);
    let run = RunId::new(id);
    apply_record(history, admitted(run, session));
    for message in messages {
        apply_record(history, conversation(session, run, message));
    }
    apply_record(history, finished(run, session, outcome));
}

#[test]
fn malformed_completed_chains_do_not_fall_back_to_an_older_answer() {
    let [prompt, amendment, call, result, answer]: [Message; 5] =
        tool_exchange(&[1]).try_into().unwrap();
    let other_result = tool_exchange(&[2]).remove(3);
    let cases = [
        vec![prompt.clone(), result.clone(), answer.clone()],
        vec![prompt.clone(), call.clone(), other_result, answer.clone()],
        vec![prompt.clone(), call.clone(), answer.clone()],
        vec![prompt.clone(), call.clone(), result.clone()],
        vec![
            prompt.clone(),
            call.clone(),
            result.clone(),
            amendment.clone(),
            answer.clone(),
        ],
        vec![prompt.clone(), amendment.clone(), amendment, answer.clone()],
        vec![
            prompt.clone(),
            answer.clone(),
            call.clone(),
            result.clone(),
            answer.clone(),
        ],
        vec![prompt, call.clone(), call, result, answer],
        tool_exchange(&[7, 7]),
        tool_exchange(&(1..=11).collect::<Vec<_>>()),
    ];
    for messages in cases {
        let mut history = ConversationHistory::default();
        exchange(&mut history, 1, "Earlier", "Old reply");
        replay_turn(&mut history, 2, messages, RunOutcome::Completed);
        assert!(matches!(
            history.ensure_supported(),
            Err(ConversationError::UnsupportedHistory)
        ));
        assert_eq!(history.exchanges.len(), 1);
    }
}

#[test]
fn interrupted_and_cancelled_chains_never_cross_a_checkpoint_or_new_admission() {
    let mut history = ConversationHistory::default();
    let session = SessionId::new(8);
    exchange(&mut history, 1, "Earlier", "Old reply");
    for (id, length) in [(2, 3), (3, 4)] {
        let run = RunId::new(id);
        apply_record(&mut history, admitted(run, session));
        for message in tool_exchange(&[1]).into_iter().take(length) {
            apply_record(&mut history, conversation(session, run, message));
        }
    }
    apply_record(
        &mut history,
        HistoryEntry::Summary {
            session_id: session,
            run_id: RunId::new(4),
            text: "Previous work".into(),
            keep: 0,
        },
    );
    replay_turn(
        &mut history,
        5,
        tool_exchange(&[1, 2]),
        RunOutcome::Cancelled,
    );
    assert!(history.latest_exchange().is_none());
    exchange(&mut history, 6, "Next", "New answer");
    history.ensure_supported().unwrap();
    assert_eq!(history.latest_exchange(), Some(("Next", "New answer")));
    assert_eq!(history.exchanges.len(), 1);
}

#[test]
fn imported_call_ids_survive_interrupted_turns_and_never_wrap() {
    let mut history = ConversationHistory::default();
    replay_turn(
        &mut history,
        1,
        tool_exchange(&[100]),
        RunOutcome::Cancelled,
    );
    assert_eq!(history.next_call_id().unwrap().as_u64(), 101);
    replay_turn(
        &mut history,
        2,
        tool_exchange(&[u64::MAX]),
        RunOutcome::Completed,
    );
    assert!(matches!(
        history.next_call_id(),
        Err(ConversationError::CallIdExhausted)
    ));
    history.ensure_supported().unwrap();
}

#[test]
fn completed_exchanges_survive_failed_and_interrupted_turns() {
    let mut history = ConversationHistory::default();
    exchange(&mut history, 1, "Old", "Old reply");
    exchange(&mut history, 2, "Recent", "Recent reply");
    let session = SessionId::new(8);
    for id in [3, 4] {
        let run = RunId::new(id);
        apply_record(&mut history, admitted(run, session));
        apply_record(
            &mut history,
            conversation(
                session,
                run,
                Message::User(vec![UserPart::Text("Incomplete".into())]),
            ),
        );
        if id == 3 {
            apply_record(
                &mut history,
                HistoryEntry::Lifecycle(RunEvent::new(run, session, RunEventKind::Failed)),
            );
        }
    }
    assert_eq!(history.exchanges.len(), 2);
    assert_eq!(history.latest_exchange(), Some(("Recent", "Recent reply")));
}

#[test]
fn oversized_prompt_is_rejected_before_compaction() {
    let mut history = ConversationHistory::default();
    exchange(&mut history, 1, &"é".repeat(16383), "x");
    let session = Conversation::new(SessionId::new(8), Ephemeral, history);
    assert!(session.prepare(&input("y")).is_ok());
    assert!(matches!(
        session.prepare(&input(&"é".repeat(16385))),
        Err(ConversationError::TooLarge)
    ));
}

#[test]
fn ephemeral_sessions_reject_persistent_context() {
    let session = Conversation::new(SessionId::new(8), Ephemeral, ConversationHistory::default());
    let mut request = input("Draft");
    request.context.push(
        ContextField::try_new(
            ContextLifetime::Persistent,
            "Thread".into(),
            "Private".into(),
        )
        .unwrap(),
    );
    assert!(matches!(
        session.prepare(&request),
        Err(ConversationError::NeedsStorage)
    ));
}

#[tokio::test]
async fn automatic_compaction_keeps_recent_pairs_and_separates_pending_input() {
    struct Model(usize);
    #[async_trait::async_trait]
    impl Provider for Model {
        async fn complete(
            &mut self,
            messages: &[Message],
        ) -> Result<Vec<ProviderReplyPart>, ProviderError> {
            self.0 += 1;
            let text = format!("{messages:?}");
            assert!(text.contains("Recent"));
            let answer = match self.0 {
                1 => {
                    assert!(text.contains("Old goal"));
                    assert!(!text.contains("Pending"));
                    assert!(!text.contains("Private"));
                    "Remember the goal"
                }
                2 => {
                    assert!(!text.contains("Old goal"));
                    assert!(text.contains("Remember the goal"));
                    assert!(text.contains("Private"));
                    assert!(text.contains("Pending"));
                    "Finished"
                }
                _ => panic!("unexpected extra request"),
            };
            Ok(vec![ProviderReplyPart::Text(answer.into())])
        }
    }
    let mut history = ConversationHistory::default();
    exchange(&mut history, 1, "Old goal", &"a".repeat(COMPACT_AT));
    exchange(&mut history, 2, "Recent", "answer");
    let mut conversation = Conversation::new(SessionId::new(8), Ephemeral, history);
    let mut request = input("Pending");
    request.context.push(
        ContextField::try_new(ContextLifetime::Turn, "Document".into(), "Private".into()).unwrap(),
    );
    let reply = conversation
        .send(
            &RunCoordinator::default(),
            RunId::new(3),
            request,
            connect_to(Model(0)),
        )
        .await
        .unwrap();
    assert_eq!(reply, "Finished");
    assert_eq!(conversation.history.exchanges.len(), 2);
}

#[test]
fn oversized_reply_does_not_displace_earlier_goals_from_summary_request() {
    let mut history = ConversationHistory::default();
    exchange(&mut history, 1, "Original goal", "Understood");
    exchange(&mut history, 2, "Details", &"🌳".repeat(9000));
    let request = history.summary_request();
    assert_eq!(request.len(), 5);
    assert!(format!("{request:?}").contains("Original goal"));
    let bytes: usize = request
        .iter()
        .map(|message| match message {
            Message::User(parts) => match &parts[0] {
                UserPart::Text(text) => text.len(),
                _ => unreachable!(),
            },
            Message::Assistant(parts) => match &parts[0] {
                AssistantPart::Text(text) => text.len(),
                _ => unreachable!(),
            },
            _ => unreachable!(),
        })
        .sum();
    assert!(bytes <= MAX_BYTES);
}

#[tokio::test]
async fn unacknowledged_checkpoint_blocks_followup_without_replacing_history() {
    struct FailingJournal;
    impl Journal for FailingJournal {
        fn persistent(&self) -> bool {
            true
        }
        async fn append(&mut self, record: &HistoryRecord) -> Result<(), HistoryWriteError> {
            assert!(matches!(record.entry(), HistoryEntry::Summary { .. }));
            Err(HistoryWriteError::DurabilityUnknown)
        }
    }
    struct Model;
    #[async_trait::async_trait]
    impl Provider for Model {
        async fn complete(
            &mut self,
            _: &[Message],
        ) -> Result<Vec<ProviderReplyPart>, ProviderError> {
            Ok(vec![ProviderReplyPart::Text("Summary".into())])
        }
    }
    let mut history = ConversationHistory::default();
    exchange(&mut history, 1, "Question", "Answer");
    let mut conversation = Conversation::new(SessionId::new(8), FailingJournal, history);
    let runs = RunCoordinator::default();
    let result = conversation
        .compact(&runs, RunId::new(2), "test", true, connect_to(Model))
        .await;
    assert!(matches!(
        result,
        Err(ConversationError::History {
            stage: HistoryStage::Summary,
            error: HistoryWriteError::DurabilityUnknown
        })
    ));
    assert!(conversation.history.summary.is_none());
    assert_eq!(
        conversation.history.latest_exchange(),
        Some(("Question", "Answer"))
    );
    assert!(matches!(
        conversation
            .send(&runs, RunId::new(3), input("next"), async |_| panic!(
                "requires_reopen"
            ))
            .await,
        Err(ConversationError::Closed)
    ));
}

#[test]
fn a_second_checkpoint_updates_the_previous_summary_instead_of_stacking_it() {
    let mut history = ConversationHistory::default();
    for (id, goal) in [(1, "first goal"), (2, "revised goal")] {
        exchange(&mut history, id, "Question", "Answer");
        assert!(history.has_new_exchanges());
        if id == 2 {
            assert!(format!("{:?}", history.summary_request()).contains("first goal"));
        }
        apply_record(
            &mut history,
            HistoryEntry::Summary {
                session_id: SessionId::new(8),
                run_id: RunId::new(id + 10),
                text: goal.into(),
                keep: 0,
            },
        );
        assert!(!history.has_new_exchanges());
    }
    let messages = history.recent_messages(MAX_BYTES);
    assert_eq!(messages.len(), 1);
    assert!(format!("{messages:?}").contains("revised goal"));
}

#[tokio::test]
async fn failed_compaction_leaves_completed_history_available_for_retry() {
    let mut history = ConversationHistory::default();
    exchange(&mut history, 1, "Question", "Answer");
    let mut conversation = Conversation::new(SessionId::new(8), Ephemeral, history);
    let result = conversation
        .compact(
            &RunCoordinator::default(),
            RunId::new(2),
            "test",
            true,
            async |_| Err(crate::engine::ports::provider::ConnectionError::NoSelection),
        )
        .await;
    assert!(matches!(
        result,
        Err(ConversationError::Connection(ConnectionError::NoSelection))
    ));
    assert_eq!(
        conversation.history.latest_exchange(),
        Some(("Question", "Answer"))
    );
    assert!(!conversation.requires_reopen);
}

use std::fs;
use std::num::{NonZeroU64, NonZeroUsize};

use serde_json::{Map, Value, json};

use crate::core::conversation::{
    AssistantPart, ImageReference, Message, ToolCallId, ToolOutcome, ToolRequest, ToolResult,
    UserPart,
};
use crate::core::history::{HistoryEntry, HistoryRecord};
use crate::core::runs::{RunEvent, RunEventKind, RunId, RunOutcome, SessionId};
use crate::tests::history::{admitted, conversation, finished};
use crate::tests::workspace::TestWorkspace;

use super::{StorageError, Transcript, TranscriptError, TranscriptReader, wire::RecordEnvelope};

#[test]
fn the_transcript_lock_lasts_until_the_session_closes() {
    let workspace = TestWorkspace::new();
    let directory = || Some(fs::File::open(&workspace.0).unwrap().into());
    let id = SessionId::new(8);
    let first = Transcript::open(id, directory()).unwrap();
    assert!(matches!(
        Transcript::open(id, directory()),
        Err(StorageError::Busy)
    ));
    drop(first);
    Transcript::open(id, directory()).unwrap();
}

#[test]
fn opening_another_sessions_transcript_preserves_the_original() {
    let workspace = TestWorkspace::new();
    let directory = fs::File::open(&workspace.0).unwrap();
    let path = workspace.0.join("history.jsonl");
    fs::write(&path, ADMITTED).unwrap();
    assert!(matches!(
        Transcript::open(SessionId::new(9), Some(directory.into())),
        Err(StorageError::Transcript(TranscriptError::SessionMismatch))
    ));
    assert_eq!(fs::read_to_string(path).unwrap(), ADMITTED);
}

#[test]
fn transcript_storage_refuses_hard_links_and_symlinks() {
    let workspace = TestWorkspace::new();
    let directory = || Some(fs::File::open(&workspace.0).unwrap().into());
    let id = SessionId::new(8);
    let path = workspace.0.join("history.jsonl");
    let other = workspace.0.join("other");
    fs::write(&other, ADMITTED).unwrap();
    fs::hard_link(&other, &path).unwrap();
    assert!(matches!(
        Transcript::open(id, directory()),
        Err(StorageError::InvalidFile)
    ));
    fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink(other, &path).unwrap();
    assert!(matches!(
        Transcript::open(id, directory()),
        Err(StorageError::InvalidFile)
    ));
}

const TEST_RECORD_LIMIT: NonZeroUsize = NonZeroUsize::new(4096).unwrap();

const ADMITTED: &str = concat!(
    r#"{"version":1,"sequence":1,"project_id":"8","run_id":"9","timestamp_ms":42,"#,
    r#""payload":{"type":"run_lifecycle","kind":"admitted"}}"#,
    "\n",
);

fn encode_text(record: &HistoryRecord) -> String {
    let bytes = RecordEnvelope::encode(record, TEST_RECORD_LIMIT).unwrap();
    String::from_utf8(bytes).unwrap()
}

fn replay(
    log: &str,
    session_id: SessionId,
) -> impl Iterator<Item = Result<HistoryRecord, TranscriptError>> {
    TranscriptReader::new(log.as_bytes(), session_id, TEST_RECORD_LIMIT)
}

fn history_record(sequence: u64, entry: HistoryEntry) -> HistoryRecord {
    HistoryRecord::new(NonZeroU64::new(sequence).unwrap(), 42, entry)
}

#[test]
fn one_text_turn_round_trips_in_record_order() {
    let session_id = SessionId::new(8);
    let run_id = RunId::new(9);
    let entries = [
        admitted(run_id, session_id),
        conversation(
            session_id,
            run_id,
            Message::User(vec![
                UserPart::Text("Build a café menu.\n".into()),
                UserPart::Text("Make it short.".into()),
            ]),
        ),
        conversation(
            session_id,
            run_id,
            Message::Assistant(vec![AssistantPart::Text("A short menu.".into())]),
        ),
        finished(run_id, session_id, RunOutcome::Completed),
    ];
    let expected: Vec<_> = entries
        .into_iter()
        .enumerate()
        .map(|(index, entry)| history_record(index as u64 + 1, entry))
        .collect();
    let mut log = String::new();
    for record in &expected {
        log.push_str(&encode_text(record));
    }

    let actual: Vec<_> = replay(&log, session_id).collect::<Result<_, _>>().unwrap();
    assert_eq!(actual, expected);
}

#[tokio::test]
async fn reopened_and_imported_tool_chains_share_only_the_question_and_answer() {
    use crate::engine::ports::provider::{Provider, ProviderError, ProviderReplyPart};
    use crate::engine::runs::RunCoordinator;
    use crate::tests::history::{connect_to, input, tool_exchange};

    struct FollowUp;

    #[async_trait::async_trait]
    impl Provider for FollowUp {
        async fn complete(
            &mut self,
            messages: &[Message],
        ) -> Result<Vec<ProviderReplyPart>, ProviderError> {
            assert_eq!(
                messages,
                [
                    Message::User(vec![UserPart::Text("Check the notes\nOnly today's".into())]),
                    Message::Assistant(vec![AssistantPart::Text("Checked".into())]),
                    Message::User(vec![UserPart::Text("Anything else?".into())]),
                ]
            );
            Ok(vec![ProviderReplyPart::Text("No".into())])
        }
    }

    let workspace = TestWorkspace::new();
    let session = SessionId::new(8);
    let run = RunId::new(9);
    let mut entries = vec![admitted(run, session)];
    entries.extend(
        tool_exchange(&[1, 42])
            .into_iter()
            .map(|message| conversation(session, run, message)),
    );
    entries.push(finished(run, session, RunOutcome::Completed));
    let log: String = entries
        .into_iter()
        .zip(1..)
        .map(|(entry, sequence)| encode_text(&history_record(sequence, entry)))
        .collect();
    fs::write(workspace.0.join("history.jsonl"), &log).unwrap();
    let directory = fs::File::open(&workspace.0).unwrap();
    let reopened = Transcript::open(session, Some(directory.into())).unwrap();
    let mut imported = Transcript::open(session, None).unwrap();
    imported
        .import_history(reopened.storage.export().unwrap())
        .unwrap();
    let mut exported = fs::File::from(imported.storage.export().unwrap());
    assert_eq!(std::io::read_to_string(&mut exported).unwrap(), log);
    for mut chat in [reopened, imported] {
        let answer = chat
            .send(
                &RunCoordinator::default(),
                RunId::new(10),
                input("Anything else?"),
                connect_to(FollowUp),
            )
            .await
            .unwrap();
        assert_eq!(answer, "No");
    }
}

#[test]
fn tool_requests_and_results_round_trip_with_their_shared_id() {
    let session_id = SessionId::new(8);
    let run_id = RunId::new(9);
    let id = ToolCallId::new(u64::MAX);
    let arguments = Map::from_iter([("items".into(), json!(["a", "b"]))]);
    let messages = [
        Message::Assistant(vec![
            AssistantPart::Text("I'll count the items.".into()),
            AssistantPart::ToolRequest(ToolRequest::new(id, "count_items".into(), arguments)),
            AssistantPart::Text("One moment.".into()),
        ]),
        Message::ToolResult(ToolResult::new(id, ToolOutcome::Succeeded("2".into()))),
        Message::ToolResult(ToolResult::new(
            ToolCallId::new(2),
            ToolOutcome::Failed("Wrong input.".into()),
        )),
    ];
    let mut log = String::new();
    for (index, message) in messages.iter().enumerate() {
        let record = history_record(
            index as u64 + 1,
            conversation(session_id, run_id, message.clone()),
        );
        log.push_str(&encode_text(&record));
    }

    let first: Value = serde_json::from_str(log.lines().next().unwrap()).unwrap();
    assert_eq!(
        first["payload"]["parts"][1],
        json!({
            "kind": "tool_request",
            "call_id": "18446744073709551615",
            "name": "count_items",
            "arguments": {"items": ["a", "b"]}
        })
    );
    let records: Vec<_> = replay(&log, session_id).collect::<Result<_, _>>().unwrap();
    assert_eq!(records.len(), messages.len());
    for (record, message) in records.iter().zip(messages) {
        assert_eq!(record.entry(), &conversation(session_id, run_id, message));
    }
}

#[test]
fn replay_rejects_non_object_tool_arguments() {
    let log = concat!(
        r#"{"version":1,"sequence":1,"project_id":"8","run_id":"9","timestamp_ms":42,"#,
        r#""payload":{"type":"conversation","kind":"assistant","parts":["#,
        r#"{"kind":"tool_request","call_id":"1","name":"count_items","arguments":[]}]}}"#,
        "\n",
    );
    let mut records = replay(log, SessionId::new(8));

    assert!(matches!(
        records.next(),
        Some(Err(TranscriptError::InvalidRecord(_)))
    ));
    assert!(records.next().is_none());
}

#[test]
fn encoding_rejects_tool_arguments_that_exceed_the_record_limit() {
    let arguments =
        Map::from_iter([("items".into(), json!(["a".repeat(TEST_RECORD_LIMIT.get())]))]);
    let record = history_record(
        1,
        conversation(
            SessionId::new(8),
            RunId::new(9),
            Message::Assistant(vec![AssistantPart::ToolRequest(ToolRequest::new(
                ToolCallId::new(1),
                "count_items".into(),
                arguments,
            ))]),
        ),
    );

    assert!(matches!(
        RecordEnvelope::encode(&record, TEST_RECORD_LIMIT),
        Err(TranscriptError::RecordTooLong)
    ));
}

#[test]
fn the_text_codec_rejects_an_image_without_losing_it_silently() {
    let record = history_record(
        1,
        conversation(
            SessionId::new(8),
            RunId::new(9),
            Message::User(vec![UserPart::Image(ImageReference::new(1))]),
        ),
    );

    assert!(matches!(
        RecordEnvelope::encode(&record, TEST_RECORD_LIMIT),
        Err(TranscriptError::UnsupportedConversationContent)
    ));
}

#[test]
fn replay_does_not_skip_an_unsupported_conversation_record() {
    let image = concat!(
        r#"{"version":1,"sequence":2,"project_id":"8","run_id":"9","timestamp_ms":42,"#,
        r#""payload":{"type":"conversation","kind":"user","parts":[{"kind":"image","image_ref":"1"}]}}"#,
        "\n",
    );
    let log = format!("{ADMITTED}{image}");
    let mut records = replay(&log, SessionId::new(8));

    assert_eq!(records.next().unwrap().unwrap().sequence(), NonZeroU64::MIN);
    assert!(matches!(
        records.next(),
        Some(Err(TranscriptError::UnsupportedConversationContent))
    ));
    assert!(records.next().is_none());
}

#[test]
fn encoding_rejects_text_larger_than_the_record_limit() {
    let record = history_record(
        1,
        conversation(
            SessionId::new(8),
            RunId::new(9),
            Message::User(vec![UserPart::Text("a".repeat(TEST_RECORD_LIMIT.get()))]),
        ),
    );

    assert!(matches!(
        RecordEnvelope::encode(&record, TEST_RECORD_LIMIT),
        Err(TranscriptError::RecordTooLong)
    ));
}

#[test]
fn the_encoding_limit_counts_escaped_json_bytes_and_the_newline() {
    let record = history_record(
        1,
        conversation(
            SessionId::new(8),
            RunId::new(9),
            Message::User(vec![UserPart::Text("A \"café\"\nmenu".into())]),
        ),
    );
    let line = RecordEnvelope::encode(&record, TEST_RECORD_LIMIT).unwrap();
    let exact = NonZeroUsize::new(line.len()).unwrap();
    let too_small = NonZeroUsize::new(line.len() - 1).unwrap();

    assert!(
        std::str::from_utf8(&line)
            .unwrap()
            .contains(r#"A \"café\"\nmenu"#)
    );
    assert_eq!(RecordEnvelope::encode(&record, exact).unwrap(), line);
    assert!(matches!(
        RecordEnvelope::encode(&record, too_small),
        Err(TranscriptError::RecordTooLong)
    ));
}

#[test]
fn lifecycle_records_round_trip_without_losing_large_ids() {
    let session_id = SessionId::new(u128::MAX - 1);
    let run_id = RunId::new(u128::MAX);
    let kinds = [
        RunEventKind::Admitted,
        RunEventKind::CancellationRequested,
        RunEventKind::CleanupFailed,
        RunEventKind::Finished(RunOutcome::Completed),
        RunEventKind::Finished(RunOutcome::Cancelled),
        RunEventKind::Failed,
    ];
    let mut log = String::new();
    for (index, kind) in kinds.into_iter().enumerate() {
        let event = RunEvent::new(run_id, session_id, kind);
        let record = history_record(index as u64 + 1, HistoryEntry::Lifecycle(event));
        log.push_str(&encode_text(&record));
    }

    let records: Vec<_> = replay(&log, session_id).collect::<Result<_, _>>().unwrap();
    assert_eq!(records.len(), kinds.len());
    for (index, (record, kind)) in records.iter().zip(kinds).enumerate() {
        assert_eq!(record.sequence().get(), index as u64 + 1);
        assert_eq!(record.timestamp_ms(), 42);
        assert_eq!(
            record.entry(),
            &HistoryEntry::Lifecycle(RunEvent::new(run_id, session_id, kind))
        );
    }
}

#[test]
fn routine_cleanup_progress_cannot_be_encoded_as_history() {
    let event = RunEvent::new(
        RunId::new(9),
        SessionId::new(8),
        RunEventKind::CleanupStarted,
    );

    let record = history_record(1, HistoryEntry::Lifecycle(event));
    assert!(matches!(
        RecordEnvelope::encode(&record, TEST_RECORD_LIMIT),
        Err(TranscriptError::LiveOnlyEvent)
    ));
}

#[test]
fn a_valid_json_tail_without_newline_is_not_replayed() {
    let tail = ADMITTED.replace(r#""sequence":1"#, r#""sequence":2"#);
    let log = format!("{ADMITTED}{}", tail.trim_end());
    let mut replay = replay(&log, SessionId::new(8));

    assert_eq!(replay.next().unwrap().unwrap().sequence(), NonZeroU64::MIN);
    assert!(matches!(
        replay.next(),
        Some(Err(TranscriptError::UnterminatedRecord))
    ));
    assert!(replay.next().is_none());
}

#[test]
fn malformed_complete_line_stops_replay_after_the_valid_prefix() {
    let later = ADMITTED.replace(r#""sequence":1"#, r#""sequence":3"#);
    let log = format!("{ADMITTED}{{broken}}\n{later}");
    let mut replay = replay(&log, SessionId::new(8));

    assert_eq!(
        replay.next().unwrap().unwrap().entry(),
        &admitted(RunId::new(9), SessionId::new(8))
    );
    assert!(matches!(
        replay.next(),
        Some(Err(TranscriptError::MalformedJson(_)))
    ));
    assert!(replay.next().is_none());
}

#[test]
fn replay_rejects_an_unsupported_version() {
    let log = "{\"version\":2,\"new_payload\":{}}\n";
    assert!(matches!(
        replay(log, SessionId::new(8)).next(),
        Some(Err(TranscriptError::UnsupportedVersion(2)))
    ));
}

#[test]
fn replay_rejects_duplicate_sequence_fields_instead_of_taking_the_last() {
    let log = ADMITTED.replace(r#""sequence":1"#, r#""sequence":2,"sequence":1"#);

    assert!(matches!(
        replay(&log, SessionId::new(8)).next(),
        Some(Err(TranscriptError::InvalidRecord(_)))
    ));
}

#[test]
fn replay_rejects_a_gap_in_the_sequence() {
    let later = ADMITTED.replace(r#""sequence":1"#, r#""sequence":3"#);
    let log = format!("{ADMITTED}{later}");
    let mut replay = replay(&log, SessionId::new(8));

    assert_eq!(replay.next().unwrap().unwrap().sequence(), NonZeroU64::MIN);
    assert!(matches!(
        replay.next(),
        Some(Err(TranscriptError::NonconsecutiveSequence {
            previous: 1,
            actual: 3
        }))
    ));
}

#[test]
fn replay_rejects_records_from_another_session() {
    assert!(matches!(
        replay(ADMITTED, SessionId::new(99)).next(),
        Some(Err(TranscriptError::SessionMismatch))
    ));
}

#[test]
fn replay_rejects_an_unknown_lifecycle_kind() {
    let log = ADMITTED.replace("admitted", "unknown");
    assert!(matches!(
        replay(&log, SessionId::new(8)).next(),
        Some(Err(TranscriptError::InvalidRecord(_)))
    ));
}

#[test]
fn replay_enforces_the_supplied_limit_including_the_newline() {
    let session_id = SessionId::new(8);
    let exact_limit = NonZeroUsize::new(ADMITTED.len()).unwrap();
    let mut exact = TranscriptReader::new(ADMITTED.as_bytes(), session_id, exact_limit);
    let record = exact.next().unwrap().unwrap();
    assert_eq!(
        RecordEnvelope::encode(&record, exact_limit).unwrap().len(),
        ADMITTED.len()
    );

    let too_small = NonZeroUsize::new(ADMITTED.len() - 1).unwrap();
    assert!(matches!(
        RecordEnvelope::encode(&record, too_small),
        Err(TranscriptError::RecordTooLong)
    ));
    let mut replay = TranscriptReader::new(ADMITTED.as_bytes(), session_id, too_small);
    assert!(matches!(
        replay.next(),
        Some(Err(TranscriptError::RecordTooLong))
    ));
    assert!(replay.next().is_none());
}

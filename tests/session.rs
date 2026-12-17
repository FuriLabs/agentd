use std::convert::Infallible;
use std::num::NonZeroU64;

use furiai::agent::{HistorySharing, Session, SessionError, SessionFailure};
use furiai::conversation::Message;
use furiai::history::{HistoryEntry, HistoryRecord, HistoryWriteError, HistoryWriter};
use furiai::provider::{Provider, ProviderError, ProviderReplyPart};
use furiai::runs::{RunCoordinator, RunId, SessionId};

struct Recorder<'a>(&'a mut Vec<HistoryRecord>);

impl HistoryWriter for Recorder<'_> {
    fn append(&mut self, time: u64, entry: HistoryEntry) -> Result<(), HistoryWriteError> {
        let sequence = NonZeroU64::new(self.0.len() as u64 + 1).unwrap();
        self.0.push(HistoryRecord::new(sequence, time, entry));
        Ok(())
    }
}

struct Reply;

impl Provider for Reply {
    fn complete(&mut self, _: &[Message]) -> Result<Vec<ProviderReplyPart>, ProviderError> {
        Ok(vec![ProviderReplyPart::Text("Done".into())])
    }
}

#[test]
fn reusing_a_session_does_not_reuse_permission_to_share_history() {
    let coordinator = RunCoordinator::default();
    let session = Session::new(SessionId::new(1), &coordinator);
    let mut records = Vec::new();
    session
        .run(
            RunId::new(1),
            "Remember this",
            HistorySharing::Approved,
            |_| Ok::<_, Infallible>(Recorder(&mut records)),
            || Ok::<_, Infallible>(Reply),
            || 1,
        )
        .unwrap();

    let result = session.run(
        RunId::new(2),
        "What did I say?",
        HistorySharing::NotApproved,
        |visit| {
            records.iter().cloned().for_each(visit);
            Ok::<_, Infallible>(Recorder(&mut records))
        },
        || -> Result<Reply, Infallible> { panic!("connected without consent") },
        || 2,
    );
    assert!(matches!(
        result,
        Err(SessionFailure::Chat(SessionError::SharingRequired))
    ));
}

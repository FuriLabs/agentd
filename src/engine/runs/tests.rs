use std::{
    cell::Cell,
    num::NonZeroUsize,
    sync::{Arc, Mutex},
};

use super::{
    AdmissionError, RunAdmission, RunCancellation, RunCoordinator, RunError, RunEvent,
    RunEventKind, RunId, RunOutcome, RunStatus, RunWorker, SessionId,
};

type ScopedError = RunError<(), ()>;

#[tokio::test]
async fn dropping_pending_work_releases_the_session_and_slot() {
    let runs = RunCoordinator::new(NonZeroUsize::MIN);
    let session = SessionId::new(1);
    let run = RunId::new(1);
    tokio::select! {
        biased;
        _ = runs.run_scoped::<ScopedError>(session, run, async |_| {
            assert_eq!(runs.status(run).unwrap(), Some(RunStatus::Working));
            std::future::pending().await
        }) => panic!("work should still be pending"),
        _ = std::future::ready(()) => {}
    }
    runs.run_scoped::<ScopedError>(session, RunId::new(2), async |_| Ok(RunOutcome::Completed))
        .await
        .unwrap();
}

#[tokio::test]
async fn a_panicking_task_releases_its_reservation() {
    let runs = Arc::new(RunCoordinator::default());
    let worker = Arc::clone(&runs);
    let task = tokio::spawn(async move {
        worker
            .run_scoped::<ScopedError>(SessionId::new(1), RunId::new(1), async |_| {
                panic!("worker failed")
            })
            .await
    });
    assert!(task.await.unwrap_err().is_panic());
    runs.run_scoped::<ScopedError>(SessionId::new(1), RunId::new(1), async |_| {
        Ok(RunOutcome::Completed)
    })
    .await
    .unwrap();
}

#[test]
fn a_second_run_for_the_same_session_is_busy() {
    let mut admission = RunAdmission::default();
    let session = SessionId::new(1);

    let _first = admission.admit(session, RunId::new(1)).unwrap();
    assert_eq!(
        admission.admit(session, RunId::new(2)).err(),
        Some(AdmissionError::SessionBusy {
            run_id: RunId::new(1)
        })
    );
}

#[test]
fn the_default_limit_identifies_both_runs_blocking_a_third_session() {
    let mut admission = RunAdmission::default();
    let first = (SessionId::new(1), RunId::new(1));
    let second = (SessionId::new(2), RunId::new(2));

    let _first = admission.admit(first.0, first.1).unwrap();
    let _second = admission.admit(second.0, second.1).unwrap();
    let Err(AdmissionError::CapacityReached { active_runs }) =
        admission.admit(SessionId::new(3), RunId::new(3))
    else {
        panic!("expected capacity rejection");
    };

    let blocking_runs: Vec<_> = active_runs
        .iter()
        .map(|run| (run.session_id(), run.run_id()))
        .collect();
    assert_eq!(blocking_runs.len(), 2);
    assert!(blocking_runs.contains(&first));
    assert!(blocking_runs.contains(&second));
}

#[test]
fn releasing_a_run_frees_its_session_and_slot() {
    let mut admission = RunAdmission::new(NonZeroUsize::MIN);
    let session = SessionId::new(1);
    let finished = RunId::new(1);
    let next = RunId::new(2);

    admission.admit(session, finished).unwrap();
    assert!(admission.release(finished));
    let _next = admission.admit(session, next).unwrap();
    assert!(!admission.release(finished));
    let Err(AdmissionError::CapacityReached { active_runs }) =
        admission.admit(SessionId::new(2), RunId::new(3))
    else {
        panic!("expected the replacement run to hold the only slot");
    };
    assert_eq!(active_runs.len(), 1);
    assert_eq!(active_runs[0].run_id(), next);
}

#[test]
fn a_duplicate_run_id_does_not_take_ownership_of_another_session() {
    let mut admission = RunAdmission::default();
    let running = RunId::new(1);
    let other_session = SessionId::new(2);

    let _running = admission.admit(SessionId::new(1), running).unwrap();
    assert_eq!(
        admission.admit(other_session, running).err(),
        Some(AdmissionError::RunIdInUse)
    );
    admission.admit(other_session, RunId::new(2)).unwrap();
}

struct FakeWorker<Work, Cleanup> {
    work: Work,
    cleanup: Cleanup,
}

impl<Work, Cleanup> RunWorker for FakeWorker<Work, Cleanup>
where
    Work: FnMut(&RunCancellation) -> Result<RunOutcome, &'static str>,
    Cleanup: FnMut() -> Result<(), &'static str>,
{
    type Error = &'static str;

    fn run(&mut self, cancellation: &RunCancellation) -> Result<RunOutcome, Self::Error> {
        (self.work)(cancellation)
    }

    fn cleanup(&mut self) -> Result<(), Self::Error> {
        (self.cleanup)()
    }
}

type TestWorker = FakeWorker<
    fn(&RunCancellation) -> Result<RunOutcome, &'static str>,
    fn() -> Result<(), &'static str>,
>;

fn completed(_: &RunCancellation) -> Result<RunOutcome, &'static str> {
    Ok(RunOutcome::Completed)
}

fn without_cleanup() -> Result<(), &'static str> {
    Ok(())
}

fn completing_worker() -> TestWorker {
    FakeWorker {
        work: completed,
        cleanup: without_cleanup,
    }
}

fn unexpected_work(_: &RunCancellation) -> Result<RunOutcome, &'static str> {
    panic!("rejected work must not start")
}

fn unexpected_cleanup() -> Result<(), &'static str> {
    panic!("rejected work has nothing to clean up")
}

fn rejecting_worker() -> TestWorker {
    FakeWorker {
        work: unexpected_work,
        cleanup: unexpected_cleanup,
    }
}

fn run_events(
    run_id: RunId,
    session_id: SessionId,
    kinds: impl IntoIterator<Item = RunEventKind>,
) -> Vec<RunEvent> {
    kinds
        .into_iter()
        .map(|kind| RunEvent::new(run_id, session_id, kind))
        .collect()
}

fn record_events(coordinator: RunCoordinator) -> (RunCoordinator, Arc<Mutex<Vec<RunEvent>>>) {
    let events = Arc::new(Mutex::new(Vec::new()));
    let recording = Arc::clone(&events);
    let coordinator =
        coordinator.with_event_sink(move |event| recording.lock().unwrap().push(event));
    (coordinator, events)
}

#[test]
fn the_session_stays_reserved_until_cleanup_finishes() {
    let coordinator = RunCoordinator::default();
    let session = SessionId::new(1);
    let run = RunId::new(1);
    let mut worker = FakeWorker {
        work: completed,
        cleanup: || {
            let mut competing_worker = rejecting_worker();
            assert!(matches!(
                coordinator.run(session, RunId::new(2), &mut competing_worker),
                Err(RunError::Admission(AdmissionError::SessionBusy { run_id })) if run_id == run
            ));
            Ok(())
        },
    };

    assert_eq!(
        coordinator.run(session, run, &mut worker).unwrap(),
        RunOutcome::Completed
    );

    let mut next_worker = completing_worker();
    assert_eq!(
        coordinator
            .run(session, RunId::new(3), &mut next_worker)
            .unwrap(),
        RunOutcome::Completed
    );
}

#[test]
fn worker_failure_still_cleans_up_and_releases_the_only_slot() {
    let coordinator = RunCoordinator::new(NonZeroUsize::MIN);
    let cleaned_up = Cell::new(false);
    let mut worker = FakeWorker {
        work: |_: &RunCancellation| Err("worker failed"),
        cleanup: || {
            cleaned_up.set(true);
            Ok(())
        },
    };

    assert!(matches!(
        coordinator.run(SessionId::new(1), RunId::new(1), &mut worker),
        Err(RunError::Worker("worker failed"))
    ));
    assert!(cleaned_up.get());

    let mut next_worker = completing_worker();
    assert_eq!(
        coordinator
            .run(SessionId::new(2), RunId::new(2), &mut next_worker)
            .unwrap(),
        RunOutcome::Completed
    );
}

#[test]
fn retry_releases_the_slot_without_replaying_work() {
    let (coordinator, events) = record_events(RunCoordinator::new(NonZeroUsize::MIN));
    let failed_run = RunId::new(1);
    let session = SessionId::new(1);
    let cleanup_calls = Cell::new(0);
    let work_calls = Cell::new(0);
    let mut worker = FakeWorker {
        work: |_: &RunCancellation| {
            work_calls.set(work_calls.get() + 1);
            Err("worker failed")
        },
        cleanup: || {
            assert_eq!(
                coordinator.status(failed_run).unwrap(),
                Some(RunStatus::CleaningUp)
            );
            cleanup_calls.set(cleanup_calls.get() + 1);
            match cleanup_calls.get() {
                1 | 2 => Err("cleanup failed"),
                _ => Ok(()),
            }
        },
    };

    let Err(RunError::Cleanup {
        error: "cleanup failed",
        recovery,
    }) = coordinator.run(session, failed_run, &mut worker)
    else {
        panic!("expected a cleanup failure");
    };
    assert_eq!(recovery.work_result(), Err(&"worker failed"));
    assert_eq!(
        coordinator.status(failed_run).unwrap(),
        Some(RunStatus::AwaitingCleanupRetry)
    );
    assert!(!coordinator.request_cancel(failed_run).unwrap());

    let Err(RunError::Cleanup {
        error: "cleanup failed",
        recovery,
    }) = recovery.retry()
    else {
        panic!("the first retry must fail and return the recovery handle");
    };
    assert_eq!(
        coordinator.status(failed_run).unwrap(),
        Some(RunStatus::AwaitingCleanupRetry)
    );

    let mut competing_worker = rejecting_worker();
    assert!(matches!(
        coordinator.run(session, RunId::new(2), &mut competing_worker),
        Err(RunError::Admission(AdmissionError::SessionBusy { run_id })) if run_id == failed_run
    ));
    assert!(matches!(
        coordinator.run(SessionId::new(2), RunId::new(3), &mut competing_worker),
        Err(RunError::Admission(AdmissionError::CapacityReached { .. }))
    ));

    assert!(matches!(
        recovery.retry(),
        Err(RunError::Worker("worker failed"))
    ));
    assert_eq!(coordinator.status(failed_run).unwrap(), None);
    assert_eq!(work_calls.get(), 1);
    assert_eq!(cleanup_calls.get(), 3);
    let expected = run_events(
        failed_run,
        session,
        [
            RunEventKind::Admitted,
            RunEventKind::CleanupStarted,
            RunEventKind::CleanupFailed,
            RunEventKind::CleanupStarted,
            RunEventKind::CleanupFailed,
            RunEventKind::CleanupStarted,
            RunEventKind::Failed,
        ],
    );
    assert_eq!(*events.lock().unwrap(), expected);

    let mut next_worker = completing_worker();
    assert_eq!(
        coordinator
            .run(session, RunId::new(4), &mut next_worker)
            .unwrap(),
        RunOutcome::Completed
    );
}

#[test]
fn a_cancelled_worker_cleans_up_before_reporting_cancellation() {
    let (coordinator, events) = record_events(RunCoordinator::default());
    let run_id = RunId::new(1);
    let session_id = SessionId::new(1);
    let cleaned_up = Cell::new(false);
    let mut worker = FakeWorker {
        work: |cancellation: &RunCancellation| {
            assert_eq!(
                coordinator.status(run_id).unwrap(),
                Some(RunStatus::Working)
            );
            assert!(!cancellation.is_requested());
            std::thread::scope(|scope| {
                let request = scope.spawn(|| coordinator.request_cancel(run_id));
                assert!(request.join().unwrap().unwrap());
            });
            assert!(coordinator.request_cancel(run_id).unwrap());
            assert!(cancellation.is_requested());
            assert_eq!(
                coordinator.status(run_id).unwrap(),
                Some(RunStatus::CancellationRequested)
            );
            Ok(RunOutcome::Cancelled)
        },
        cleanup: || {
            assert_eq!(
                coordinator.status(run_id).unwrap(),
                Some(RunStatus::CleaningUp)
            );
            assert!(!coordinator.request_cancel(run_id).unwrap());
            cleaned_up.set(true);
            Ok(())
        },
    };

    assert_eq!(coordinator.status(run_id).unwrap(), None);
    assert_eq!(
        coordinator.run(session_id, run_id, &mut worker).unwrap(),
        RunOutcome::Cancelled
    );
    assert!(cleaned_up.get());
    assert_eq!(coordinator.status(run_id).unwrap(), None);
    assert!(!coordinator.request_cancel(run_id).unwrap());
    let expected = run_events(
        run_id,
        session_id,
        [
            RunEventKind::Admitted,
            RunEventKind::CancellationRequested,
            RunEventKind::CleanupStarted,
            RunEventKind::Finished(RunOutcome::Cancelled),
        ],
    );
    assert_eq!(*events.lock().unwrap(), expected);
}

#[test]
fn losing_the_recovery_handle_removes_live_status_without_freeing_the_session() {
    let coordinator = RunCoordinator::new(NonZeroUsize::MIN);
    let session = SessionId::new(1);
    let run_id = RunId::new(1);
    let mut worker = FakeWorker {
        work: completed,
        cleanup: || Err("cleanup failed"),
    };
    let Err(RunError::Cleanup { recovery, .. }) = coordinator.run(session, run_id, &mut worker)
    else {
        panic!("expected a recovery handle");
    };
    drop(recovery);

    assert_eq!(coordinator.status(run_id).unwrap(), None);
    assert!(coordinator.live_runs().unwrap().is_empty());
    let mut competing_worker = rejecting_worker();
    assert!(matches!(
        coordinator.run(session, RunId::new(2), &mut competing_worker),
        Err(RunError::Admission(AdmissionError::SessionBusy { run_id: owner })) if owner == run_id
    ));
    let Err(RunError::Admission(AdmissionError::CapacityReached { active_runs })) =
        coordinator.run(SessionId::new(2), RunId::new(2), &mut competing_worker)
    else {
        panic!("unfinished cleanup must still occupy the only slot");
    };
    assert_eq!(active_runs.len(), 1);
    assert_eq!(active_runs[0].run_id(), run_id);
    assert_eq!(active_runs[0].session_id(), session);
}

#[test]
fn live_runs_lists_working_and_recoverable_runs_with_their_sessions() {
    let coordinator = RunCoordinator::default();
    let blocked_session = SessionId::new(1);
    let blocked_run = RunId::new(1);
    let working_session = SessionId::new(2);
    let working_run = RunId::new(2);
    let cleanup_attempts = Cell::new(0);
    let mut blocked_worker = FakeWorker {
        work: completed,
        cleanup: || {
            cleanup_attempts.set(cleanup_attempts.get() + 1);
            match cleanup_attempts.get() {
                1 => Err("cleanup failed"),
                _ => Ok(()),
            }
        },
    };
    let Err(RunError::Cleanup { recovery, .. }) =
        coordinator.run(blocked_session, blocked_run, &mut blocked_worker)
    else {
        panic!("expected a recovery handle");
    };

    let mut working_worker = FakeWorker {
        work: |_: &RunCancellation| {
            let live_runs = coordinator.live_runs().unwrap();
            assert_eq!(live_runs.len(), 2);
            let runs_by_id: std::collections::HashMap<_, _> = live_runs
                .iter()
                .map(|run| (run.run_id(), (run.session_id(), run.status())))
                .collect();
            assert_eq!(
                runs_by_id[&blocked_run],
                (blocked_session, RunStatus::AwaitingCleanupRetry)
            );
            assert_eq!(
                runs_by_id[&working_run],
                (working_session, RunStatus::Working)
            );
            Ok(RunOutcome::Completed)
        },
        cleanup: || Ok(()),
    };
    assert_eq!(
        coordinator
            .run(working_session, working_run, &mut working_worker)
            .unwrap(),
        RunOutcome::Completed
    );

    let remaining = coordinator.live_runs().unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].run_id(), blocked_run);
    assert_eq!(recovery.retry().unwrap(), RunOutcome::Completed);
    assert!(coordinator.live_runs().unwrap().is_empty());
}

#[test]
fn a_stop_request_does_not_override_completed_work() {
    let coordinator = RunCoordinator::default();
    let run_id = RunId::new(1);
    let mut worker = FakeWorker {
        work: |_: &RunCancellation| {
            assert!(coordinator.request_cancel(run_id).unwrap());
            Ok(RunOutcome::Completed)
        },
        cleanup: || Ok(()),
    };

    assert_eq!(
        coordinator
            .run(SessionId::new(1), run_id, &mut worker)
            .unwrap(),
        RunOutcome::Completed
    );
}

use super::*;
use crate::adapters::execution::sandbox::WorkspaceAccess;
use std::num::{NonZeroU32, NonZeroU64, NonZeroUsize};

#[test]
fn an_exit_report_without_a_start_is_rejected() {
    assert!(matches!(
        TaskScope::parse_status(b"{\"exit-code\":0}\n"),
        Err(ScopeError::InvalidStatus(_))
    ));
}

#[test]
fn multiple_exit_reports_are_rejected() {
    let report = b"{\"child-pid\":123}\n{\"exit-code\":0}\n{\"exit-code\":1}\n";
    assert!(matches!(
        TaskScope::parse_status(report),
        Err(ScopeError::ExtraStatus)
    ));
}

#[test]
fn an_incomplete_exit_report_is_rejected() {
    assert!(matches!(
        TaskScope::parse_status(b"{\"child-pid\":123}\n{\"exit-code\":0}"),
        Err(ScopeError::IncompleteStatus)
    ));
}

#[test]
#[ignore = "requires a cgroup v2 systemd user manager"]
fn failed_cleanup_retains_the_same_scope_for_retry() {
    let task = SandboxTask {
        program: Path::new("/usr/bin/true"),
        args: &[],
    };
    let limits = SandboxLimits {
        wall_time: Duration::from_secs(5),
        output_bytes: NonZeroUsize::new(1024).unwrap(),
        memory_bytes: NonZeroU64::new(64 * 1024 * 1024).unwrap(),
        processes: NonZeroU32::new(16).unwrap(),
    };
    let sandbox = Bubblewrap::open(Path::new("/tmp"), WorkspaceAccess::ReadOnly, limits).unwrap();
    let mut scope = TaskScope::start(&sandbox, &task, 5_000_000).unwrap();
    let name = scope.name.clone();
    // Simulate a cgroup whose status cannot be read; the launch gate stays closed.
    scope.cgroup = Some(PathBuf::from("/dev/null"));

    let Err(SandboxError::Cleanup { mut recovery, .. }) = scope.finish() else {
        panic!("a scope with unreadable cgroup status must return a recovery handle");
    };
    assert_eq!(recovery.0.name, name);

    recovery.0.cgroup = None;
    recovery.retry().unwrap();
}
use std::time::Duration;

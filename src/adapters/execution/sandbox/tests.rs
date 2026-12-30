use std::{
    fs,
    num::{NonZeroU32, NonZeroU64, NonZeroUsize},
    path::Path,
    time::{Duration, Instant},
};

use crate::adapters::execution::sandbox::{
    Bubblewrap, SandboxError, SandboxLimits, SandboxOutcome, SandboxTask, WorkspaceAccess,
};
use crate::tests::workspace::TestWorkspace;

#[test]
fn a_relative_executable_is_rejected() {
    let workspace = TestWorkspace::new();
    let sandbox = Bubblewrap::open(&workspace.0, WorkspaceAccess::ReadOnly, limits()).unwrap();
    let task = SandboxTask {
        program: Path::new("true"),
        args: &[],
    };

    assert!(matches!(
        sandbox.run(&task, || false),
        Err(SandboxError::InvalidTask)
    ));
}

#[test]
#[ignore = "requires Bubblewrap and a cgroup v2 systemd user manager"]
fn the_task_inherits_only_its_standard_descriptors() {
    // A service launcher can leave descriptors open across exec.
    let inherited = fs::File::open("/dev/null").unwrap();
    rustix::io::fcntl_setfd(&inherited, rustix::io::FdFlags::empty()).unwrap();
    let workspace = TestWorkspace::new();
    let args = [
        "-I".into(),
        "-S".into(),
        "-c".into(),
        r#"
import os
assert sorted(os.listdir("/proc/self/fd")) == ["0", "1", "2", "3"]
try:
    os.fstat(3)
except OSError as error:
    import errno
    assert error.errno == errno.EBADF
else:
    raise AssertionError("descriptor 3 survived directory enumeration")
"#
        .into(),
    ];
    let sandbox = Bubblewrap::open(&workspace.0, WorkspaceAccess::ReadOnly, limits()).unwrap();
    let task = SandboxTask {
        program: Path::new("/usr/bin/python3"),
        args: &args,
    };

    let result = sandbox.run(&task, || false).unwrap();

    assert_eq!(
        result.outcome(),
        SandboxOutcome::Exited(0),
        "{}",
        String::from_utf8_lossy(result.stderr())
    );
}

#[test]
fn a_pre_cancelled_task_never_starts_its_command() {
    let workspace = TestWorkspace::new();
    let sandbox = Bubblewrap::open(&workspace.0, WorkspaceAccess::ReadWrite, limits()).unwrap();
    let task = SandboxTask {
        program: Path::new("/usr/bin/touch"),
        args: &["started".into()],
    };
    let result = sandbox.run(&task, || true).unwrap();
    assert!(!workspace.0.join("started").exists());
    assert_eq!(result.outcome(), SandboxOutcome::Cancelled);
}

#[test]
#[ignore = "requires Bubblewrap and a cgroup v2 systemd user manager"]
fn cancellation_before_scope_discovery_leaves_the_task_unstarted() {
    let workspace = TestWorkspace::new();
    let args = ["-c".into(), "touch started".into()];
    let sandbox = Bubblewrap::open(&workspace.0, WorkspaceAccess::ReadWrite, limits()).unwrap();
    let task = SandboxTask {
        program: Path::new("/usr/bin/sh"),
        args: &args,
    };
    let mut checks = [false, true].into_iter();

    let result = sandbox.run(&task, || checks.next().unwrap()).unwrap();

    assert_eq!(result.outcome(), SandboxOutcome::Cancelled);
    assert!(!workspace.0.join("started").exists());
}

#[test]
#[ignore = "requires Bubblewrap and a cgroup v2 systemd user manager"]
fn a_background_child_does_not_turn_a_successful_exit_into_a_timeout() {
    let workspace = TestWorkspace::new();
    let args = ["-c".into(), "/usr/bin/sleep 30 & printf done".into()];
    let sandbox = Bubblewrap::open(&workspace.0, WorkspaceAccess::ReadOnly, limits()).unwrap();
    let task = SandboxTask {
        program: Path::new("/usr/bin/sh"),
        args: &args,
    };

    let result = sandbox.run(&task, || false).unwrap();

    assert_eq!(result.outcome(), SandboxOutcome::Exited(0), "{result:?}");
    assert_eq!(result.stdout(), b"done");
}

#[test]
#[ignore = "requires Bubblewrap and a cgroup v2 systemd user manager"]
fn replacing_the_host_path_cannot_redirect_a_granted_workspace() {
    let root = TestWorkspace::new();
    let path = root.0.join("grant");
    fs::create_dir(&path).unwrap();
    fs::write(path.join("notes"), "original").unwrap();
    let sandbox = Bubblewrap::open(&path, WorkspaceAccess::ReadOnly, limits()).unwrap();
    fs::rename(&path, root.0.join("moved")).unwrap();
    fs::create_dir(&path).unwrap();
    fs::write(path.join("notes"), "replacement").unwrap();
    let task = SandboxTask {
        program: Path::new("/usr/bin/cat"),
        args: &["notes".into()],
    };
    assert_eq!(sandbox.run(&task, || false).unwrap().stdout(), b"original");
}

#[test]
fn a_workspace_symlink_is_rejected_before_starting_the_scope() {
    let workspace = TestWorkspace::new();
    let link = workspace.0.join("external");
    std::os::unix::fs::symlink("/", &link).unwrap();
    let through_link = link.join("usr");
    assert!(matches!(
        Bubblewrap::open(&through_link, WorkspaceAccess::ReadWrite, limits()),
        Err(SandboxError::Setup(super::ScopeError::Io(error))) if error.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error())
    ));
}

#[test]
#[ignore = "requires Bubblewrap and a cgroup v2 systemd user manager"]
fn a_read_only_workspace_is_visible_without_host_home() {
    let workspace = TestWorkspace::new();
    fs::write(workspace.0.join("input"), "sample").unwrap();
    let args = [
        "-I".into(),
        "-S".into(),
        "-c".into(),
        r#"
import errno, pathlib
assert pathlib.Path("input").read_text() == "sample"
try:
    pathlib.Path("input").write_text("changed")
except OSError as error:
    assert error.errno == errno.EROFS
else:
    raise AssertionError("workspace was writable")
assert not pathlib.Path("/home").exists()
assert not pathlib.Path("/run/user").exists()
assert pathlib.Path("/proc/self/environ").read_bytes() == b"PWD=/workspace\0"
pathlib.Path("/tmp/private").write_text("scratch")
"#
        .into(),
    ];
    let sandbox = Bubblewrap::open(&workspace.0, WorkspaceAccess::ReadOnly, limits()).unwrap();
    let task = SandboxTask {
        program: Path::new("/usr/bin/python3"),
        args: &args,
    };

    let result = sandbox.run(&task, || false).unwrap();

    assert_eq!(
        result.outcome(),
        SandboxOutcome::Exited(0),
        "{}",
        String::from_utf8_lossy(result.stderr())
    );
    assert_eq!(
        fs::read_to_string(workspace.0.join("input")).unwrap(),
        "sample"
    );
}

#[test]
#[ignore = "requires Bubblewrap network isolation; known failure on FuriPhone Radon 4.19.325"]
fn sandbox_has_a_separate_network_namespace() {
    let workspace = TestWorkspace::new();
    let sandbox = Bubblewrap::open(&workspace.0, WorkspaceAccess::ReadOnly, limits()).unwrap();
    let host_network = fs::read_link("/proc/self/ns/net").unwrap();
    let args = ["-n".into(), "/proc/self/ns/net".into()];
    let task = SandboxTask {
        program: Path::new("/usr/bin/readlink"),
        args: &args,
    };

    let result = sandbox.run(&task, || false).unwrap();

    assert_eq!(result.outcome(), SandboxOutcome::Exited(0));
    assert_ne!(result.stdout(), host_network.as_os_str().as_encoded_bytes());
}

#[test]
#[ignore = "requires Bubblewrap and a cgroup v2 systemd user manager"]
fn a_writable_workspace_keeps_writes_after_a_failed_task() {
    let workspace = TestWorkspace::new();
    let args = ["-c".into(), "echo saved > result; exit 7".into()];
    let sandbox = Bubblewrap::open(&workspace.0, WorkspaceAccess::ReadWrite, limits()).unwrap();
    let task = SandboxTask {
        program: Path::new("/usr/bin/sh"),
        args: &args,
    };

    let result = sandbox.run(&task, || false).unwrap();

    assert_eq!(result.outcome(), SandboxOutcome::Exited(7), "{result:?}");
    assert_eq!(
        fs::read_to_string(workspace.0.join("result")).unwrap(),
        "saved\n"
    );
}

#[test]
#[ignore = "requires Bubblewrap and a cgroup v2 systemd user manager"]
fn output_overflow_stops_the_task_with_only_the_configured_prefix() {
    let workspace = TestWorkspace::new();
    let args = ["sandbox".into()];
    let mut limits = limits();
    limits.output_bytes = NonZeroUsize::new(4).unwrap();
    let sandbox = Bubblewrap::open(&workspace.0, WorkspaceAccess::ReadOnly, limits).unwrap();
    let task = SandboxTask {
        program: Path::new("/usr/bin/yes"),
        args: &args,
    };

    let result = sandbox.run(&task, || false).unwrap();

    assert_eq!(result.outcome(), SandboxOutcome::OutputLimit, "{result:?}");
    assert_eq!(result.stdout(), b"sand");
    assert!(result.stderr().is_empty());
}

#[test]
#[ignore = "requires Bubblewrap and a cgroup v2 systemd user manager"]
fn only_the_combined_output_budget_is_kept() {
    let workspace = TestWorkspace::new();
    let args = ["-c".into(), "printf abc; printf def >&2".into()];
    let mut limits = limits();
    limits.output_bytes = NonZeroUsize::new(5).unwrap();
    let sandbox = Bubblewrap::open(&workspace.0, WorkspaceAccess::ReadOnly, limits).unwrap();
    let task = SandboxTask {
        program: Path::new("/usr/bin/sh"),
        args: &args,
    };

    let result = sandbox.run(&task, || false).unwrap();

    assert_eq!(result.outcome(), SandboxOutcome::OutputLimit);
    assert_eq!(result.stdout().len() + result.stderr().len(), 5);
    assert!(b"abc".starts_with(result.stdout()));
    assert!(b"def".starts_with(result.stderr()));
}

#[test]
#[ignore = "requires Bubblewrap and a cgroup v2 systemd user manager"]
fn arguments_are_passed_literally() {
    let workspace = TestWorkspace::new();
    let literal = "$HOME %n $(exit 1) ; --unshare-user";
    let args = ["%s".into(), literal.into()];
    let sandbox = Bubblewrap::open(&workspace.0, WorkspaceAccess::ReadOnly, limits()).unwrap();
    let task = SandboxTask {
        program: Path::new("/usr/bin/printf"),
        args: &args,
    };

    let result = sandbox.run(&task, || false).unwrap();

    assert_eq!(result.outcome(), SandboxOutcome::Exited(0), "{result:?}");
    assert_eq!(result.stdout(), literal.as_bytes());
}

#[test]
#[ignore = "requires Bubblewrap and a cgroup v2 systemd user manager"]
fn a_scope_that_cannot_start_bubblewrap_does_not_run_the_task() {
    let workspace = TestWorkspace::new();
    let args = ["-c".into(), "echo started > started".into()];
    let mut limits = limits();
    limits.processes = NonZeroU32::new(1).unwrap();
    let sandbox = Bubblewrap::open(&workspace.0, WorkspaceAccess::ReadWrite, limits).unwrap();
    let task = SandboxTask {
        program: Path::new("/usr/bin/sh"),
        args: &args,
    };

    assert!(matches!(
        sandbox.run(&task, || false),
        Err(SandboxError::Setup(_))
    ));
    assert!(!workspace.0.join("started").exists());
}

#[test]
#[ignore = "requires Bubblewrap and a cgroup v2 systemd user manager"]
fn process_limit_applies_to_children_of_the_sandboxed_command() {
    let workspace = TestWorkspace::new();
    let args = [
        "-I".into(),
        "-S".into(),
        "-c".into(),
        r#"
import subprocess
children = []
try:
    for _ in range(12):
        children.append(subprocess.Popen(["/usr/bin/sleep", "30"]))
except BlockingIOError:
    print("process limit enforced")
else:
    raise AssertionError("the task tree exceeded its process budget")
finally:
    for child in children:
        child.kill()
        child.wait()
"#
        .into(),
    ];
    let mut limits = limits();
    limits.processes = NonZeroU32::new(8).unwrap();
    let sandbox = Bubblewrap::open(&workspace.0, WorkspaceAccess::ReadOnly, limits).unwrap();
    let task = SandboxTask {
        program: Path::new("/usr/bin/python3"),
        args: &args,
    };

    let result = sandbox.run(&task, || false).unwrap();

    assert_eq!(result.outcome(), SandboxOutcome::Exited(0), "{result:?}");
    assert_eq!(result.stdout(), b"process limit enforced\n");
}

#[test]
#[ignore = "requires Bubblewrap and a cgroup v2 systemd user manager"]
fn memory_limit_applies_across_workers_in_one_task() {
    let workspace = TestWorkspace::new();
    let args = [
        "-I".into(),
        "-S".into(),
        "-c".into(),
        r#"
import pathlib, subprocess
worker = "import time; contents = b'x' * (40 * 1024 * 1024); time.sleep(30)"
children = [subprocess.Popen(["/usr/bin/python3", "-I", "-S", "-c", worker]) for _ in range(2)]
for child in children:
    assert child.wait() == 0
pathlib.Path("over-budget").touch()
"#
        .into(),
    ];
    let sandbox = Bubblewrap::open(&workspace.0, WorkspaceAccess::ReadWrite, limits()).unwrap();
    let task = SandboxTask {
        program: Path::new("/usr/bin/python3"),
        args: &args,
    };

    let result = sandbox.run(&task, || false).unwrap();

    assert!(
        matches!(
            result.outcome(),
            SandboxOutcome::Terminated | SandboxOutcome::Exited(137)
        ),
        "{result:?}"
    );
    assert!(!workspace.0.join("over-budget").exists());
}

#[test]
#[ignore = "requires Bubblewrap and a cgroup v2 systemd user manager"]
fn a_deadline_stops_a_task_that_is_still_running() {
    let workspace = TestWorkspace::new();
    let args = ["30".into()];
    let mut limits = limits();
    limits.wall_time = Duration::from_millis(500);
    let sandbox = Bubblewrap::open(&workspace.0, WorkspaceAccess::ReadOnly, limits).unwrap();
    let task = SandboxTask {
        program: Path::new("/usr/bin/sleep"),
        args: &args,
    };
    let deadline = Instant::now() + Duration::from_secs(5);

    let result = sandbox.run(&task, || false).unwrap();

    assert_eq!(result.outcome(), SandboxOutcome::TimedOut, "{result:?}");
    assert!(
        Instant::now() < deadline,
        "the runner did not stop promptly"
    );
}

#[test]
#[ignore = "requires Bubblewrap and a cgroup v2 systemd user manager"]
fn cancellation_stops_even_a_descendant_in_its_own_session() {
    let workspace = TestWorkspace::new();
    let args = [
        "-I".into(),
        "-S".into(),
        "-c".into(),
        r#"
import subprocess
worker = """
import fcntl, pathlib, time
with open("child-lock", "w") as lock:
    fcntl.flock(lock, fcntl.LOCK_EX)
    pathlib.Path("child-ready").touch()
    time.sleep(30)
"""
child = subprocess.Popen(
    ['/usr/bin/python3', '-I', '-S', '-c', worker], start_new_session=True
)
child.wait()
"#
        .into(),
    ];
    let sandbox = Bubblewrap::open(&workspace.0, WorkspaceAccess::ReadWrite, limits()).unwrap();
    let task = SandboxTask {
        program: Path::new("/usr/bin/python3"),
        args: &args,
    };
    let ready = workspace.0.join("child-ready");

    let result = sandbox.run(&task, || ready.exists()).unwrap();

    assert!(ready.exists(), "cancellation never reached a running task");
    assert_eq!(result.outcome(), SandboxOutcome::Cancelled, "{result:?}");
    let lock = fs::File::open(workspace.0.join("child-lock")).unwrap();
    assert!(
        rustix::fs::flock(&lock, rustix::fs::FlockOperation::NonBlockingLockExclusive).is_ok(),
        "the detached child still holds its lock after the runner returned"
    );
}

fn limits() -> SandboxLimits {
    SandboxLimits {
        wall_time: Duration::from_secs(5),
        output_bytes: NonZeroUsize::new(16_384).unwrap(),
        memory_bytes: NonZeroU64::new(64 * 1024 * 1024).unwrap(),
        processes: NonZeroU32::new(16).unwrap(),
    }
}

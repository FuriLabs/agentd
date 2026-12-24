//! Bounded local command execution with Bubblewrap and systemd user scopes.

mod errors;
mod output;
mod scope;

use std::{
    ffi::OsString,
    num::{NonZeroU32, NonZeroU64, NonZeroUsize},
    path::Path,
    thread,
    time::{Duration, Instant},
};

use super::files::Workspace;
use output::TaskOutput;
use rustix::fs::{CWD, Mode, OFlags, ResolveFlags, openat2};
use scope::TaskScope;

pub use errors::SandboxError;
pub use scope::{SandboxCleanup, ScopeError};

use crate::configs::sandbox::CHECK_INTERVAL;

pub use super::WorkspaceAccess;

impl WorkspaceAccess {
    fn mount_flag(self) -> std::io::Result<&'static str> {
        match self {
            Self::ReadOnly => Ok("--ro-bind-fd"),
            Self::ReadWrite => Ok("--bind-fd"),
            Self::CreateOnly => Err(std::io::ErrorKind::PermissionDenied.into()),
        }
    }
}

/// Required limits for the whole task, including its descendants.
#[derive(Clone, Copy, Debug)]
pub struct SandboxLimits {
    /// Maximum elapsed time from launch.
    pub wall_time: Duration,
    /// Maximum combined stdout and stderr in bytes, including launcher diagnostics.
    pub output_bytes: NonZeroUsize,
    /// Maximum cgroup memory in bytes; swap is disabled.
    pub memory_bytes: NonZeroU64,
    /// Maximum cgroup tasks, including threads and the sandbox supervisor.
    pub processes: NonZeroU32,
}

/// A command selected by the trusted caller.
pub struct SandboxTask<'a> {
    /// Absolute executable path inside the sandbox.
    pub program: &'a Path,
    /// Arguments passed directly to the executable.
    pub args: &'a [OsString],
}

/// The reason a task stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SandboxOutcome {
    /// Exit code reported by Bubblewrap, which may encode a signal as `128 + signal`.
    Exited(i32),
    /// The caller requested cancellation.
    Cancelled,
    /// The wall-time limit was reached.
    TimedOut,
    /// Output exceeded the combined byte limit.
    OutputLimit,
    /// A started sandbox stopped without reporting an exit code.
    Terminated,
}

/// A stopped task and the bounded output captured from it.
#[derive(Debug)]
pub struct SandboxResult {
    outcome: SandboxOutcome,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

impl SandboxResult {
    /// Returns the reason the task stopped.
    pub fn outcome(&self) -> SandboxOutcome {
        self.outcome
    }

    /// Borrows the captured standard output.
    pub fn stdout(&self) -> &[u8] {
        &self.stdout
    }

    /// Borrows the captured standard error.
    pub fn stderr(&self) -> &[u8] {
        &self.stderr
    }
}

/// Runs commands with private scratch space, a cleared environment, and a separate network namespace.
pub struct Bubblewrap {
    workspace: Workspace,
    limits: SandboxLimits,
}

impl Bubblewrap {
    /// Pin a trusted directory once. The caller must exclude host IPC endpoints,
    /// special files and nested mounts from the granted tree.
    pub fn open(
        path: &Path,
        access: WorkspaceAccess,
        limits: SandboxLimits,
    ) -> Result<Self, SandboxError> {
        let fd = openat2(
            CWD,
            path,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
            ResolveFlags::NO_SYMLINKS,
        )
        .map_err(|error| SandboxError::Setup(std::io::Error::from(error).into()))?;
        let workspace =
            Workspace::new(fd, access).map_err(|error| SandboxError::Setup(error.into()))?;
        Ok(Self::new(workspace, limits))
    }

    /// Reuse an existing grant without resolving the host path again.
    pub fn new(workspace: Workspace, limits: SandboxLimits) -> Self {
        Self { workspace, limits }
    }

    #[expect(
        dead_code,
        reason = "not registered until sandbox discovery is implemented"
    )]
    fn which(&self, _programs: &[String]) -> Result<SandboxResult, SandboxError> {
        todo!("Discover programs inside the sandbox")
    }

    #[expect(
        dead_code,
        reason = "not registered until command approval is implemented"
    )]
    fn shell(&self, _command: &str) -> Result<SandboxResult, SandboxError> {
        todo!("Run an approved shell command inside the sandbox")
    }

    /// Runs the task and confirms cleanup before returning captured output.
    pub fn run(
        &self,
        task: &SandboxTask<'_>,
        mut cancelled: impl FnMut() -> bool,
    ) -> Result<SandboxResult, SandboxError> {
        let start = Instant::now();
        let deadline = start
            .checked_add(self.limits.wall_time)
            .ok_or(SandboxError::InvalidTask)?;
        let runtime_us = u64::try_from(self.limits.wall_time.as_micros())
            .map_err(|_| SandboxError::InvalidTask)?;
        if !task.program.is_absolute() || runtime_us == 0 {
            return Err(SandboxError::InvalidTask);
        }

        let mut output = TaskOutput::new(self.limits.output_bytes.get());
        if cancelled() {
            return Ok(output.finish(SandboxOutcome::Cancelled));
        }

        let mut scope = TaskScope::start(self, task, runtime_us)?;
        let outcome = scope.monitor(&mut output, self.limits, deadline, cancelled);
        let mut scope = scope.finish()?;
        if let Some(outcome) = outcome? {
            return Ok(output.finish(outcome));
        }
        while !output.overflowed() && output.read(&mut scope)? {}
        let outcome = scope.outcome()?;
        let outcome = if output.overflowed() {
            SandboxOutcome::OutputLimit
        } else {
            outcome
        };
        Ok(output.finish(outcome))
    }
}

impl TaskScope {
    fn monitor(
        &mut self,
        output: &mut TaskOutput,
        limits: SandboxLimits,
        deadline: Instant,
        mut cancelled: impl FnMut() -> bool,
    ) -> Result<Option<SandboxOutcome>, SandboxError> {
        loop {
            let changed = output.read(self)?;
            if output.overflowed() {
                return Ok(Some(SandboxOutcome::OutputLimit));
            }
            if self.exited()? {
                // Descendants may still hold output open; stop the scope before draining.
                return Ok(None);
            }
            if cancelled() {
                return Ok(Some(SandboxOutcome::Cancelled));
            }
            if Instant::now() >= deadline {
                return Ok(Some(SandboxOutcome::TimedOut));
            }
            self.release_when_ready(limits)?;
            if !changed {
                thread::sleep(CHECK_INTERVAL);
            }
        }
    }
}

#[cfg(test)]
mod tests;

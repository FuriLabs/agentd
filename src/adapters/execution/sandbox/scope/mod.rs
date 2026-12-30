//! Launch and cleanup of a single transient systemd user scope.

mod errors;
pub use errors::ScopeError;

use std::{
    env,
    ffi::OsStr,
    fmt, fs,
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::{net::UnixStream, process::CommandExt},
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::Instant,
};

use crate::adapters::logging::ErrorReport;
use crate::utils::random_u128;
use rustix::io::{FdFlags, fcntl_setfd};
use serde::Deserialize;

use super::{Bubblewrap, CHECK_INTERVAL, SandboxError, SandboxLimits, SandboxOutcome, SandboxTask};

use crate::configs::sandbox::{CGROUP_ROOT, CLEANUP_WAIT, MAX_STATUS_BYTES, START_GATE};

pub(super) struct TaskScope {
    child: Child,
    name: String,
    cgroup: Option<PathBuf>,
    gate: UnixStream,
    status: UnixStream,
    stdout: UnixStream,
    stderr: UnixStream,
    cleanup_attempted: bool,
}

/// Retains a scope whose shutdown could not be confirmed.
#[must_use = "keep this handle until sandbox cleanup is confirmed"]
pub struct SandboxCleanup(Box<TaskScope>);

impl SandboxCleanup {
    fn failed(self, error: ScopeError) -> SandboxError {
        let summary = match &error {
            ScopeError::Io(error) => format!("cleanup failed: {}", error.kind()),
            ScopeError::InvalidStatus(_) => "invalid cleanup status".to_owned(),
            _ => error.to_string(),
        };
        ErrorReport::log_here("sandbox cleanup", &summary);
        SandboxError::Cleanup {
            error,
            recovery: self,
        }
    }

    /// Retries stopping the original scope without restarting its task.
    pub fn retry(mut self) -> Result<(), SandboxError> {
        match self.0.stop_and_confirm() {
            Ok(()) => Ok(()),
            Err(error) => Err(self.failed(error)),
        }
    }
}

impl fmt::Debug for SandboxCleanup {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SandboxCleanup")
            .field("scope", &self.0.name)
            .finish_non_exhaustive()
    }
}

impl SandboxLimits {
    fn verify_controls(&self, cgroup: &Path) -> Result<(), ScopeError> {
        Self::verify_limit(cgroup, "memory.max", self.memory_bytes.get())?;
        Self::verify_limit(cgroup, "memory.swap.max", 0)?;
        Self::verify_limit(cgroup, "pids.max", u64::from(self.processes.get()))
    }

    fn verify_limit(cgroup: &Path, file: &'static str, maximum: u64) -> Result<(), ScopeError> {
        let setting = fs::read_to_string(cgroup.join(file))?;
        match setting.trim().parse::<u64>() {
            Ok(limit) if limit <= maximum => Ok(()),
            _ => Err(ScopeError::LimitNotEnforced(file)),
        }
    }
}

impl TaskScope {
    pub(super) fn start(
        sandbox: &Bubblewrap,
        task: &SandboxTask<'_>,
        runtime_us: u64,
    ) -> Result<Self, SandboxError> {
        Self::spawn_launcher(sandbox, task, runtime_us)
            .map_err(|error| SandboxError::Setup(error.into()))
    }

    fn spawn_launcher(
        sandbox: &Bubblewrap,
        task: &SandboxTask<'_>,
        runtime_us: u64,
    ) -> io::Result<Self> {
        // The child inherits only a duplicate. The grant itself remains close-on-exec.
        let workspace = sandbox
            .workspace
            .as_ref()
            .map(|w| w.directory.try_clone())
            .transpose()?;
        let probe = sandbox
            .probe
            .as_ref()
            .map(std::fs::File::try_clone)
            .transpose()?;
        let (gate, gate_input) = UnixStream::pair()?;
        let (status, status_output) = UnixStream::pair()?;
        let (stdout, stdout_output) = UnixStream::pair()?;
        let (stderr, stderr_output) = UnixStream::pair()?;
        status.set_read_timeout(Some(CLEANUP_WAIT))?;
        // Only the runner's ends are nonblocking; the task writes on separate sockets.
        stdout.set_nonblocking(true)?;
        stderr.set_nonblocking(true)?;

        let name = format!("agentd-sandbox-{:032x}.scope", random_u128()?);
        let mut command = Self::command("/usr/bin/systemd-run");
        command
            .args([
                "--user",
                "--scope",
                "--collect",
                "--quiet",
                "--no-ask-password",
                "--expand-environment=no",
                "--description=agentd sandbox task",
                "--unit",
                &name,
                "--property",
                &format!("MemoryMax={}", sandbox.limits.memory_bytes),
                "--property=MemorySwapMax=0",
                "--property=OOMPolicy=kill",
                "--property",
                &format!("TasksMax={}", sandbox.limits.processes),
                "--property",
                &format!("RuntimeMaxSec={runtime_us}us"),
                "--property=KillMode=control-group",
                "--property=KillSignal=SIGKILL",
                "--property=TimeoutStopSec=1s",
                "--",
                "/usr/bin/sh",
                "-c",
                START_GATE,
                "agentd-sandbox-gate",
                "/usr/bin/bwrap",
            ])
            .args([
                // TODO: Investigate FuriPhone Radon (4.19.325): even --unshare-net
                // leaves the task in the host network namespace. Do not assume offline execution.
                "--unshare-all",
                "--unshare-user",
                "--disable-userns",
                "--die-with-parent",
                "--new-session",
                "--clearenv",
                "--ro-bind",
                "/usr",
                "/usr",
                "--ro-bind-try",
                "/lib",
                "/lib",
                "--ro-bind-try",
                "/lib64",
                "/lib64",
                "--proc",
                "/proc",
                "--dev",
                "/dev",
                "--tmpfs",
                "/tmp",
            ]);
        if let (Some(grant), Some(fd)) = (&sandbox.workspace, &workspace) {
            command.args([
                grant.access.mount_flag(),
                &fd.as_raw_fd().to_string(),
                "/workspace",
            ]);
        }
        if let Some(fd) = &probe {
            command.args(["--ro-bind-fd", &fd.as_raw_fd().to_string(), "/agentd-probe"]);
        }
        command
            .args([
                "--remount-ro",
                "/",
                "--chdir",
                if workspace.is_some() {
                    "/workspace"
                } else {
                    "/"
                },
                "--json-status-fd",
                &status_output.as_raw_fd().to_string(),
                "--",
            ])
            .arg(task.program)
            .args(task.args)
            .stdin(OwnedFd::from(gate_input))
            .stdout(OwnedFd::from(stdout_output))
            .stderr(OwnedFd::from(stderr_output));

        // SAFETY: The closure only changes flags on owned descriptors in the forked child.
        unsafe {
            command.pre_exec(move || {
                for fd in workspace.iter().chain(&probe) {
                    fcntl_setfd(fd, FdFlags::empty())?;
                }
                fcntl_setfd(&status_output, FdFlags::empty())?;
                Ok(())
            });
        }

        let child = command.spawn()?;
        Ok(Self {
            child,
            name,
            cgroup: None,
            gate,
            status,
            stdout,
            stderr,
            cleanup_attempted: false,
        })
    }

    fn command(program: impl AsRef<OsStr>) -> Command {
        let mut command = Command::new(program);
        // Register before the launcher opts its handoff descriptors back in.
        // SAFETY: only a flag-only syscall and errno capture run after fork.
        // CLOEXEC leaves Rust's spawn error pipe usable until exec succeeds.
        unsafe {
            command.pre_exec(|| {
                let result = libc::syscall(
                    libc::SYS_close_range,
                    3u32,
                    u32::MAX,
                    libc::CLOSE_RANGE_CLOEXEC,
                );
                if result == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        command.env_clear().current_dir("/");
        for name in ["XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS"] {
            if let Some(value) = env::var_os(name) {
                command.env(name, value);
            }
        }
        command
    }

    pub(super) fn release_when_ready(&mut self, limits: SandboxLimits) -> Result<(), SandboxError> {
        self.verify_and_release(limits).map_err(SandboxError::Setup)
    }

    fn verify_and_release(&mut self, limits: SandboxLimits) -> Result<(), ScopeError> {
        if self.cgroup.is_some() {
            return Ok(());
        }
        // systemd-run --scope moves this PID into the scope before exec'ing the gate.
        let membership = match fs::read_to_string(format!("/proc/{}/cgroup", self.child.id())) {
            Ok(membership) => membership,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        let Some(cgroup) = membership
            .lines()
            .find_map(|line| line.strip_prefix("0::/"))
        else {
            return Err(ScopeError::MissingCgroup);
        };
        let cgroup = Path::new(CGROUP_ROOT).join(cgroup);
        if cgroup.file_name() != Some(OsStr::new(&self.name)) {
            return Ok(());
        }

        let controls = limits.verify_controls(&cgroup);
        self.cgroup = Some(cgroup);
        controls?;
        Ok(self.gate.write_all(b"start\n")?)
    }

    pub(super) fn stdout(&mut self) -> &mut UnixStream {
        &mut self.stdout
    }

    pub(super) fn stderr(&mut self) -> &mut UnixStream {
        &mut self.stderr
    }

    pub(super) fn exited(&mut self) -> Result<bool, SandboxError> {
        self.launcher_exited()
            .map_err(|error| SandboxError::Monitor(error.into()))
    }

    fn launcher_exited(&mut self) -> io::Result<bool> {
        Ok(self.child.try_wait()?.is_some())
    }

    pub(super) fn outcome(&mut self) -> Result<SandboxOutcome, SandboxError> {
        self.read_outcome()
            .map_err(SandboxError::Monitor)?
            .ok_or(SandboxError::Setup(ScopeError::NotStarted))
    }

    fn read_outcome(&mut self) -> Result<Option<SandboxOutcome>, ScopeError> {
        let mut report = Vec::new();
        (&mut self.status)
            .take(MAX_STATUS_BYTES + 1)
            .read_to_end(&mut report)?;
        if report.len() as u64 > MAX_STATUS_BYTES {
            return Err(ScopeError::StatusTooLarge);
        }

        Self::parse_status(&report)
    }

    fn parse_status(report: &[u8]) -> Result<Option<SandboxOutcome>, ScopeError> {
        let mut lines = report.split_inclusive(|byte| *byte == b'\n');
        let Some(start) = lines.next() else {
            return Ok(None);
        };
        let start: BubblewrapStart = Self::status_line(start)?;
        if start.child_pid == 0 || start.exit_code.is_some() {
            return Err(ScopeError::InvalidStart);
        }

        let Some(exit) = lines.next() else {
            return Ok(Some(SandboxOutcome::Terminated));
        };
        let exit: BubblewrapExit = Self::status_line(exit)?;
        if lines.next().is_some() {
            return Err(ScopeError::ExtraStatus);
        }
        Ok(Some(SandboxOutcome::Exited(exit.exit_code)))
    }

    fn status_line<T: serde::de::DeserializeOwned>(line: &[u8]) -> Result<T, ScopeError> {
        let line = line
            .strip_suffix(b"\n")
            .ok_or(ScopeError::IncompleteStatus)?;
        serde_json::from_slice(line).map_err(ScopeError::InvalidStatus)
    }

    pub(super) fn finish(mut self) -> Result<Self, SandboxError> {
        match self.stop_and_confirm() {
            Ok(()) => Ok(self),
            Err(error) => Err(SandboxCleanup(Box::new(self)).failed(error)),
        }
    }

    fn stop_and_confirm(&mut self) -> Result<(), ScopeError> {
        self.cleanup_attempted = true;
        // Closing the gate prevents a not-yet-admitted task from starting.
        let gate = self.gate.shutdown(std::net::Shutdown::Write);
        let launcher = self.stop_launcher();
        if !matches!(self.populated(), Ok(Some(false))) {
            self.stop_unit()?;
        }
        if let Err(error) = gate
            && error.kind() != io::ErrorKind::NotConnected
        {
            return Err(error.into());
        }
        launcher?;

        // Allow confirmation to settle after the bounded systemd stop request.
        let deadline = Instant::now() + CLEANUP_WAIT;
        loop {
            if self.launcher_exited()? && self.populated()? != Some(true) {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(ScopeError::StillActive);
            }
            thread::sleep(CHECK_INTERVAL);
        }
    }

    fn stop_launcher(&mut self) -> io::Result<()> {
        if self.launcher_exited()? {
            return Ok(());
        }
        if let Err(error) = self.child.kill()
            && !self.launcher_exited()?
        {
            return Err(error);
        }
        Ok(())
    }

    fn stop_unit(&self) -> Result<(), ScopeError> {
        let stopped = self
            .systemctl()
            .args(["stop", &self.name])
            .stdout(Stdio::null())
            .status()?;
        if stopped.success() || self.populated()? == Some(false) {
            return Ok(());
        }

        // A scope that was never registered (or was already collected) cannot be stopped.
        let state = self
            .systemctl()
            .args(["show", "--property=LoadState", "--value", &self.name])
            .output()?;
        if state.status.success() && state.stdout == b"not-found\n" {
            return Ok(());
        }
        Err(ScopeError::StopUnconfirmed)
    }

    fn systemctl(&self) -> Command {
        let mut command = Self::command("/usr/bin/timeout");
        command
            .args([
                "--kill-after=1s",
                "3s",
                "/usr/bin/systemctl",
                "--user",
                "--no-ask-password",
            ])
            .stdin(Stdio::null())
            .stderr(Stdio::null());
        command
    }

    fn populated(&self) -> Result<Option<bool>, ScopeError> {
        let Some(cgroup) = &self.cgroup else {
            return Ok(None);
        };
        let events = match fs::read_to_string(cgroup.join("cgroup.events")) {
            Ok(events) => events,
            Err(error) if error.kind() == io::ErrorKind::NotFound && !cgroup.try_exists()? => {
                return Ok(Some(false));
            }
            Err(error) => return Err(error.into()),
        };

        match events
            .lines()
            .find_map(|line| line.strip_prefix("populated "))
        {
            Some("0") => Ok(Some(false)),
            Some("1") => Ok(Some(true)),
            _ => Err(ScopeError::MissingPopulation),
        }
    }
}

impl Drop for TaskScope {
    fn drop(&mut self) {
        if !self.cleanup_attempted {
            let _ = self.stop_and_confirm();
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct BubblewrapStart {
    child_pid: u32,
    exit_code: Option<i32>,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
struct BubblewrapExit {
    exit_code: i32,
}

#[cfg(test)]
mod tests;

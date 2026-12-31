use super::errors::DiscoveryError;
use super::*;
use crate::{adapters::logging::ErrorReport, configs::discovery as limits};
use agentd_probe::{ACCESS_DENIED, SANDBOX_SEARCH_ROOTS, UNAVAILABLE};
use std::{fs::File, io, os::unix::fs::MetadataExt};

#[cfg(test)]
pub(crate) mod fixture;

#[cfg(all(feature = "dev-probe", not(debug_assertions)))]
compile_error!("dev-probe is only available in debug builds");

pub(crate) struct ExecutableDiscovery<'a> {
    workspace: Option<&'a Workspace>,
    sandbox_enabled: bool,
    workspace_roots: &'a [String],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InventoryKind<'a> {
    Sandbox,
    Workspace(&'a [String]),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProgramLookup<'a> {
    NotFound,
    Found { root: &'a str },
}

pub(crate) struct InventoryResult<'a> {
    pub inventory: InventoryKind<'a>,
    pub lookups: Result<Vec<ProgramLookup<'a>>, DiscoveryError>,
}

impl<'a> InventoryKind<'a> {
    fn lookup(self, record: u8) -> Option<ProgramLookup<'a>> {
        if record == 0 {
            return Some(ProgramLookup::NotFound);
        }
        let index = usize::from(record - 1);
        let root = match self {
            Self::Sandbox => *SANDBOX_SEARCH_ROOTS.get(index)?,
            Self::Workspace(roots) => roots.get(index)?.as_str(),
        };
        Some(ProgramLookup::Found { root })
    }

    fn decode(self, records: &[u8]) -> Option<InventoryResult<'a>> {
        let lookups = if records.iter().all(|&r| r == ACCESS_DENIED) {
            Err(DiscoveryError::AccessDenied)
        } else if records.iter().all(|&r| r == UNAVAILABLE) {
            Err(DiscoveryError::Unavailable)
        } else {
            Ok(records
                .iter()
                .map(|&r| self.lookup(r))
                .collect::<Option<Vec<_>>>()?)
        };
        Some(InventoryResult {
            inventory: self,
            lookups,
        })
    }
}

pub(crate) struct ProbeResponse<'a> {
    pub inventories: Vec<InventoryResult<'a>>,
}

impl<'a> ProbeResponse<'a> {
    pub(in crate::adapters::execution) fn decode(
        bytes: &[u8],
        count: usize,
        inventories: &[InventoryKind<'a>],
    ) -> Option<Self> {
        if count == 0 || bytes.len() != count * inventories.len() {
            return None;
        }
        let inventories = bytes
            .chunks_exact(count)
            .zip(inventories)
            .map(|(records, kind)| kind.decode(records))
            .collect::<Option<Vec<_>>>()?;
        Some(Self { inventories })
    }
}

impl<'a> ExecutableDiscovery<'a> {
    pub(crate) fn new(
        workspace: Option<&'a Workspace>,
        sandbox_enabled: bool,
        workspace_roots: &'a [String],
    ) -> Option<Self> {
        let workspace = if workspace_roots.is_empty() {
            if !sandbox_enabled {
                return None;
            }
            None
        } else {
            Some(workspace?)
        };
        Some(Self {
            workspace,
            sandbox_enabled,
            workspace_roots,
        })
    }

    pub(crate) fn discover(
        &self,
        names: &[&str],
        cancelled: &dyn Fn() -> bool,
    ) -> ProbeResponse<'a> {
        let mut inventories = Vec::with_capacity(2);
        if self.sandbox_enabled {
            inventories.push(InventoryKind::Sandbox);
        }
        if self.workspace.is_some() {
            inventories.push(InventoryKind::Workspace(self.workspace_roots));
        }
        Bubblewrap::for_discovery(self.workspace)
            .map_err(|error| {
                ErrorReport::log_here("discovery setup", &error.to_string());
                DiscoveryError::Unavailable
            })
            .and_then(|runner| runner.discover_executables(self, names, &inventories, cancelled))
            .unwrap_or_else(|error| ProbeResponse {
                inventories: inventories
                    .into_iter()
                    .map(|inventory| InventoryResult {
                        inventory,
                        lookups: Err(error),
                    })
                    .collect(),
            })
    }
}

impl Bubblewrap {
    fn open_trusted_probe() -> io::Result<File> {
        #[cfg(all(not(test), not(feature = "dev-probe")))]
        let (path, owner) = ("/usr/libexec/agentd-probe", 0);
        #[cfg(all(not(test), feature = "dev-probe"))]
        let (path, owner) = (
            std::env::current_exe()?.with_file_name("agentd-probe"),
            std::fs::metadata("/proc/self")?.uid(),
        );
        #[cfg(test)]
        let (path, owner) = (
            fixture::probe_path(),
            std::fs::metadata("/proc/self")?.uid(),
        );
        let file = File::from(openat2(
            CWD,
            path,
            OFlags::PATH | OFlags::CLOEXEC,
            Mode::empty(),
            ResolveFlags::NO_SYMLINKS,
        )?);
        let stat = file.metadata()?;
        if !stat.is_file()
            || stat.uid() != owner
            || stat.mode() & 0o6022 != 0
            || stat.mode() & 0o111 == 0
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(file)
    }

    fn for_discovery(workspace: Option<&Workspace>) -> io::Result<Bubblewrap> {
        let workspace = workspace
            .map(|grant| {
                Workspace::new(
                    grant.directory.try_clone()?.into(),
                    WorkspaceAccess::ReadOnly,
                )
            })
            .transpose()?;
        Ok(Bubblewrap {
            workspace,
            probe: Some(Self::open_trusted_probe()?),
            limits: SandboxLimits {
                wall_time: limits::WALL_TIME,
                memory_bytes: NonZeroU64::new(limits::MEMORY_BYTES).expect("positive memory limit"),
                processes: NonZeroU32::new(limits::PROCESSES).expect("positive task limit"),
                output_bytes: NonZeroUsize::new(limits::OUTPUT_BYTES)
                    .expect("positive output limit"),
            },
        })
    }

    fn discover_executables<'a>(
        &self,
        discovery: &ExecutableDiscovery<'a>,
        names: &[&str],
        inventories: &[InventoryKind<'a>],
        cancelled: &dyn Fn() -> bool,
    ) -> Result<ProbeResponse<'a>, DiscoveryError> {
        let mut args = vec![
            OsString::from(if discovery.sandbox_enabled { "1" } else { "0" }),
            names.len().to_string().into(),
        ];
        args.extend(
            names
                .iter()
                .copied()
                .chain(discovery.workspace_roots.iter().map(String::as_str))
                .map(OsString::from),
        );
        let task = SandboxTask {
            program: Path::new("/agentd-probe"),
            args: &args,
        };
        let output = match self.run(&task, cancelled) {
            Ok(output) => output,
            Err(SandboxError::Cleanup { recovery, .. }) => {
                // The scope logs cleanup failures. Never restart the probe.
                drop(recovery.retry());
                return Err(DiscoveryError::Unavailable);
            }
            Err(error) => {
                ErrorReport::log_here("discovery", &error.to_string());
                return Err(DiscoveryError::Unavailable);
            }
        };
        match output.outcome() {
            SandboxOutcome::Exited(0) => {
                ProbeResponse::decode(output.stdout(), names.len(), inventories).ok_or_else(|| {
                    ErrorReport::log_here("discovery", "invalid probe response");
                    DiscoveryError::Unavailable
                })
            }
            SandboxOutcome::TimedOut => Err(DiscoveryError::Timeout),
            // The tool reports cancellation for the whole batch.
            SandboxOutcome::Cancelled => Err(DiscoveryError::Unavailable),
            outcome => {
                ErrorReport::log_here("discovery", &format!("probe stopped: {outcome:?}"));
                Err(DiscoveryError::Unavailable)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_incomplete_or_inconsistent_records() {
        for bytes in [&[][..], &[1], &[0, 3], &[0, ACCESS_DENIED], &[1, 0, 0]] {
            assert!(ProbeResponse::decode(bytes, 2, &[InventoryKind::Sandbox]).is_none());
        }
    }

    #[test]
    #[ignore = "requires Bubblewrap and systemd user scopes"]
    fn discovery_omits_or_restricts_the_original_write_grant() {
        let root = crate::tests::workspace::TestWorkspace::new();
        let grant = Workspace::new(
            File::open(&root.0).unwrap().into(),
            WorkspaceAccess::ReadWrite,
        )
        .unwrap();
        for (workspace, check) in [
            (
                None,
                "test \"$PWD\" = / && test ! -e /workspace && test ! -e /proc/self/fd/3",
            ),
            (
                Some(&grant),
                "test \"$PWD\" = /workspace && ! touch /workspace/created",
            ),
        ] {
            let runner = Bubblewrap::for_discovery(workspace).unwrap();
            let task = SandboxTask {
                program: Path::new("/usr/bin/sh"),
                args: &["-c".into(), check.into()],
            };
            assert_eq!(
                runner.run(&task, || false).unwrap().outcome(),
                SandboxOutcome::Exited(0)
            );
        }
        assert!(!root.0.join("created").exists());
        assert_eq!(grant.access, WorkspaceAccess::ReadWrite);
    }

    #[test]
    #[ignore = "requires built probe and systemd user manager"]
    fn discovery_runs_with_only_granted_mounts() {
        let root = crate::tests::workspace::TestWorkspace::new();
        std::fs::create_dir(root.0.join("tools")).unwrap();
        std::os::unix::fs::symlink("/usr/bin/true", root.0.join("tools/true")).unwrap();
        let grant = Workspace::new(
            File::open(&root.0).unwrap().into(),
            WorkspaceAccess::ReadWrite,
        )
        .unwrap();
        for (system, roots) in [
            (true, vec![]),
            (false, vec!["tools".into()]),
            (true, vec!["missing".into(), "tools".into()]),
        ] {
            let results = ExecutableDiscovery::new(Some(&grant), system, &roots)
                .unwrap()
                .discover(&["true", "missing-1234"], &|| false);
            assert_eq!(
                results.inventories.len(),
                usize::from(system) + usize::from(!roots.is_empty())
            );
            for result in results.inventories {
                let root = match result.inventory {
                    InventoryKind::Sandbox => "/usr/bin",
                    InventoryKind::Workspace(_) => "tools",
                };
                assert_eq!(
                    result.lookups.unwrap(),
                    [ProgramLookup::Found { root }, ProgramLookup::NotFound]
                );
            }
        }
    }
}

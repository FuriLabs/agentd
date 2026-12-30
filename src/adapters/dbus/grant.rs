use super::AgentError;
use crate::adapters::execution::{
    WorkspaceAccess, files::Workspace, sandbox::discovery::ExecutableDiscovery,
};
use crate::{core::tools::Tool, engine::ports::tools::ToolExecutor};
use std::collections::HashMap;
use zbus::{OwnedVariant, fdo};

pub(super) struct RunToolGrant {
    workspace: Option<Workspace>,
    pub limit: u32,
    sandbox_enabled: bool,
    workspace_roots: Vec<String>,
}

impl RunToolGrant {
    pub(super) fn parse(
        mut options: HashMap<String, OwnedVariant>,
        limit: u32,
    ) -> fdo::Result<Self> {
        let workspace = Self::parse_workspace(&mut options)?;
        let (sandbox_enabled, workspace_roots) = Self::parse_discovery(&mut options)?;
        if !options.is_empty()
            || (workspace.is_none() && (!sandbox_enabled || !workspace_roots.is_empty()))
        {
            return Err(Self::invalid_options());
        }
        Ok(Self {
            workspace,
            limit,
            sandbox_enabled,
            workspace_roots,
        })
    }

    fn parse_workspace(
        options: &mut HashMap<String, OwnedVariant>,
    ) -> fdo::Result<Option<Workspace>> {
        let access: Option<String> = Self::take_option(options, "access", "s")?;
        let mut directories: Vec<zbus::Fd> =
            Self::take_option(options, "workspace", "ah")?.unwrap_or_default();
        let access = match (directories.len(), access.as_deref()) {
            (0, None) => return Ok(None),
            (1, Some("read")) => WorkspaceAccess::ReadOnly,
            (1, Some("write")) => WorkspaceAccess::ReadWrite,
            _ => return Err(Self::invalid_options()),
        };
        let directory = directories
            .pop()
            .expect("one directory")
            .try_into()
            .map_err(|_| Self::invalid_options())?;
        Ok(Some(
            Workspace::new(directory, access).map_err(AgentError::InvalidWorkspace)?,
        ))
    }

    fn parse_discovery(
        options: &mut HashMap<String, OwnedVariant>,
    ) -> fdo::Result<(bool, Vec<String>)> {
        let sandbox = Self::take_option(options, "sandbox", "b")?.unwrap_or(false);
        let roots: Vec<String> =
            Self::take_option(options, "workspace_roots", "as")?.unwrap_or_default();
        if !agentd_probe::are_valid_workspace_roots(&roots) {
            return Err(Self::invalid_options());
        }
        Ok((sandbox, roots))
    }

    fn take_option<T: TryFrom<OwnedVariant>>(
        options: &mut HashMap<String, OwnedVariant>,
        key: &str,
        signature: &str,
    ) -> fdo::Result<Option<T>> {
        let Some(value) = options.remove(key) else {
            return Ok(None);
        };
        // Empty arrays must still have the requested element type.
        if value.value_signature().to_string() != signature {
            return Err(Self::invalid_options());
        }
        T::try_from(value)
            .map(Some)
            .map_err(|_| Self::invalid_options())
    }

    fn invalid_options() -> fdo::Error {
        fdo::Error::InvalidArgs("invalid workspace or discovery options".into())
    }

    pub(super) fn enabled_tools(&self) -> Vec<Tool> {
        let mut tools = self
            .workspace
            .as_ref()
            .map(|w| w.tools().to_vec())
            .unwrap_or_default();
        if self.discovery().is_some() {
            tools.push(Tool::Which);
        }
        tools
    }

    pub(super) fn workspace_mut(&mut self) -> Option<&mut Workspace> {
        self.workspace.as_mut()
    }

    pub(super) fn discovery(&self) -> Option<ExecutableDiscovery<'_>> {
        ExecutableDiscovery::new(
            self.workspace.as_ref(),
            self.sandbox_enabled,
            &self.workspace_roots,
        )
    }
}

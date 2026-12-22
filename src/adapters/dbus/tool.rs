use crate::core::tools::Tool;

pub(super) struct Tools;

#[zbus::interface(name = "io.furios.Agentd.Tool")]
impl Tools {
    /// Tools available with a read-only workspace grant.
    #[zbus(out_args("tools"))]
    fn list_tools(&self) -> Vec<(&'static str, &'static str)> {
        Tool::READ_ONLY
            .iter()
            .map(|tool| (tool.name(), tool.description()))
            .collect()
    }
}

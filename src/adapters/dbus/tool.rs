use super::chat::RunToolGrant;
use super::{
    chat::Chat,
    run::{RunActivity, RunEvent},
};
use crate::adapters::execution::sandbox::discovery::ExecutableDiscovery;
use crate::configs::dbus::APPROVAL_TIMEOUT;
use crate::core::{
    conversation::{ToolCallId, ToolOutcome, ToolRequest},
    tools::{Tool, ToolOperation},
};
use crate::engine::ports::tools::{AuthorizationError, ToolExecution, ToolExecutor, ToolSummary};
use crate::engine::runs::RunId;
use std::collections::HashMap;
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;
use zbus::OwnedVariant;

pub(super) struct Tools;

#[zbus::interface(name = "io.furios.Agentd.Tool")]
impl Tools {
    #[zbus(out_args("tools"))]
    fn list_tools(&self) -> Vec<(&'static str, &'static str)> {
        Tool::READ_WRITE
            .iter()
            .chain([&Tool::Which])
            .map(|tool| (tool.name(), tool.description()))
            .collect()
    }
}

pub(super) struct ChatToolExecutor {
    grant: RunToolGrant,
    tools: Vec<Tool>,
    events: mpsc::Sender<RunEvent>,
}

pub(super) enum ApprovalDecision {
    Approved,
    Denied,
    Expired,
}

pub(super) struct PendingApproval {
    pub call_id: ToolCallId,
    pub sender: oneshot::Sender<ApprovalDecision>,
    pub deadline: Instant,
}

impl PendingApproval {
    pub fn new(call_id: ToolCallId, sender: oneshot::Sender<ApprovalDecision>) -> Self {
        Self {
            call_id,
            sender,
            deadline: Instant::now() + APPROVAL_TIMEOUT,
        }
    }
}

pub(super) struct ToolAnnouncement {
    pub id: ToolCallId,
    pub name: String,
    pub arguments: HashMap<String, OwnedVariant>,
    pub approval: Option<oneshot::Sender<ApprovalDecision>>,
    pub ack: oneshot::Sender<Instant>,
}

impl ToolAnnouncement {
    fn from_request(
        request: &ToolRequest,
        approval: Option<oneshot::Sender<ApprovalDecision>>,
        ack: oneshot::Sender<Instant>,
    ) -> Result<Self, AuthorizationError> {
        Ok(Self {
            id: request.id(),
            name: request.name().to_owned(),
            arguments: Self::encode_arguments(request)?,
            approval,
            ack,
        })
    }

    fn encode_arguments(
        request: &ToolRequest,
    ) -> Result<HashMap<String, OwnedVariant>, AuthorizationError> {
        let mut arguments = HashMap::with_capacity(request.arguments().len());
        for (key, value) in request.arguments() {
            let argument = if let Some(values) = value.as_array() {
                let names = values
                    .iter()
                    .map(serde_json::Value::as_str)
                    .collect::<Option<Vec<_>>>()
                    .ok_or(AuthorizationError::InvalidArgument)?;
                OwnedVariant::try_from(zbus::Variant::from(names))
                    .map_err(|_| AuthorizationError::InvalidArgument)?
            } else if let Some(text) = value.as_str() {
                OwnedVariant::from(zbus::Str::from(text.to_owned()))
            } else if let Some(unsigned) = value.as_u64() {
                OwnedVariant::from(unsigned)
            } else {
                // Invalid search limits still get a paired, correctable tool result.
                OwnedVariant::from(value.as_i64().ok_or(AuthorizationError::InvalidArgument)?)
            };
            arguments.insert(key.clone(), argument);
        }
        Ok(arguments)
    }
}

impl Chat {
    #[expect(dead_code, reason = "pending owner-directed question protocol")]
    async fn question(&self, _run: RunId, _call: ToolCallId, _prompt: &str) -> ToolOutcome {
        todo!("Ask the user a question")
    }

    #[expect(dead_code, reason = "pending client-provided skill grants")]
    async fn skill(&self, _run: RunId, _call: ToolCallId, _id: &str) -> ToolOutcome {
        todo!("Load skill instructions")
    }

    pub(super) async fn announce_tool(
        &self,
        emitter: &zbus::object_server::SignalEmitter<'_>,
        run: RunId,
        request: ToolAnnouncement,
    ) -> zbus::Result<Option<(ToolCallId, String)>> {
        let (activity, deadline, timeout) = match request.approval {
            Some(sender) => {
                let pending = PendingApproval::new(request.id, sender);
                let deadline = pending.deadline;
                (
                    RunActivity::AwaitingApproval(pending),
                    deadline,
                    APPROVAL_TIMEOUT.as_secs(),
                )
            }
            None => (RunActivity::Reading, Instant::now(), 0),
        };
        if !self.report_activity(emitter, run, activity).await {
            drop(request.ack);
            return Ok(None);
        }
        let sent = Self::tool_requested(
            emitter,
            &run.as_u128().to_string(),
            request.id.as_u64(),
            &request.name,
            request.arguments,
            timeout,
        )
        .await;
        if let Err(error) = sent {
            drop(request.ack);
            self.report_activity(emitter, run, RunActivity::Thinking)
                .await;
            return Err(error);
        }
        // Even if the waiter disappeared, the owner is owed a completion.
        let _ = request.ack.send(deadline);
        Ok(Some((request.id, request.name)))
    }
}

impl RunToolGrant {
    fn enabled_tools(&self) -> Vec<Tool> {
        let mut tools = self
            .workspace
            .as_ref()
            .map(|w| w.tools().to_vec())
            .unwrap_or_default();
        if self.sandbox_enabled || !self.workspace_roots.is_empty() {
            tools.push(Tool::Which);
        }
        tools
    }

    fn discovery(&self) -> ExecutableDiscovery<'_> {
        ExecutableDiscovery {
            workspace: self.workspace.as_ref(),
            sandbox_enabled: self.sandbox_enabled,
            workspace_roots: &self.workspace_roots,
        }
    }
}

impl ChatToolExecutor {
    pub(super) fn new(grant: RunToolGrant, events: mpsc::Sender<RunEvent>) -> Self {
        let tools = grant.enabled_tools();
        Self {
            grant,
            tools,
            events,
        }
    }

    async fn notify_request(
        &self,
        request: &ToolRequest,
        approval: Option<oneshot::Sender<ApprovalDecision>>,
    ) -> Result<Instant, AuthorizationError> {
        let (ack, announced) = oneshot::channel();
        let announcement = ToolAnnouncement::from_request(request, approval, ack)?;
        self.events
            .send(RunEvent::ToolRequested(announcement))
            .await
            .map_err(|_| AuthorizationError::Closed)?;
        announced.await.map_err(|_| AuthorizationError::Closed)
    }

    async fn request_approval(
        &self,
        tool: Tool,
        request: &ToolRequest,
    ) -> Result<(), AuthorizationError> {
        let (sender, mut decision) = oneshot::channel();
        let deadline = self.notify_request(request, Some(sender)).await?;
        // Resolve the deadline under the same state lock as RespondToTool.
        tokio::select! {
            result = &mut decision => {
                self.publish_decision(request.id()).await?;
                Self::approval_result(tool, result)
            }
            _ = tokio::time::sleep_until(deadline) => {
                self.publish_decision(request.id()).await?;
                Self::approval_result(tool, decision.await)
            }
        }
    }

    async fn publish_decision(&self, id: ToolCallId) -> Result<(), AuthorizationError> {
        let (ack, published) = oneshot::channel();
        self.events
            .send(RunEvent::ApprovalResolved(id, ack))
            .await
            .map_err(|_| AuthorizationError::Closed)?;
        published.await.map_err(|_| AuthorizationError::Closed)
    }

    fn approval_result(
        tool: Tool,
        result: Result<ApprovalDecision, oneshot::error::RecvError>,
    ) -> Result<(), AuthorizationError> {
        match result {
            Ok(ApprovalDecision::Approved) => Ok(()),
            Ok(ApprovalDecision::Denied) => Err(AuthorizationError::Denied(tool)),
            Ok(ApprovalDecision::Expired) => Err(AuthorizationError::TimedOut(tool)),
            Err(_) => Err(AuthorizationError::Cancelled(tool)),
        }
    }
}

#[async_trait::async_trait]
impl ToolExecutor for ChatToolExecutor {
    fn tools(&self) -> &[Tool] {
        &self.tools
    }

    async fn authorize(&mut self, request: &ToolRequest) -> Result<(), AuthorizationError> {
        match self
            .tools()
            .iter()
            .find(|tool| tool.name() == request.name())
        {
            Some(Tool::Read | Tool::List | Tool::Glob | Tool::Grep | Tool::Which) => {
                self.notify_request(request, None).await.map(|_| ())
            }
            Some(tool @ (Tool::Write | Tool::Edit)) => self.request_approval(*tool, request).await,
            Some(Tool::Patch | Tool::Question | Tool::Skill | Tool::Shell) | None => {
                Err(AuthorizationError::Unavailable)
            }
        }
    }

    async fn completed(&mut self, id: ToolCallId, summary: ToolSummary) {
        // Preserve the journal outcome even if the owner disconnected.
        let _ = self.events.send(RunEvent::ToolCompleted(id, summary)).await;
    }

    fn execute(&mut self, request: &ToolRequest, cancelled: &dyn Fn() -> bool) -> ToolExecution {
        if request.name() == Tool::Which.name() && self.tools.contains(&Tool::Which) {
            let Some(ToolOperation::Discovery(args)) =
                Tool::Which.parse_arguments(request.arguments())
            else {
                return ToolExecution::client_failure("invalid discovery arguments");
            };
            let names = args.names().map(str::to_owned).collect::<Vec<_>>();
            return self.grant.discovery().which(&names, cancelled);
        }
        match self.grant.workspace.as_mut() {
            Some(workspace) => workspace.execute(request, cancelled),
            None => ToolOutcome::Failed("tool unavailable".into()).into(),
        }
    }
}

impl Chat {
    pub(super) fn tool_completion_fields(
        summary: ToolSummary,
    ) -> (bool, HashMap<String, OwnedVariant>) {
        match summary {
            ToolSummary::Discovery {
                requested,
                count,
                success,
                errors,
            } => {
                let mut fields = HashMap::from([
                    ("requested".into(), requested.into()),
                    ("count".into(), count.into()),
                    ("complete".into(), errors.is_empty().into()),
                ]);
                if !errors.is_empty() {
                    fields.insert(
                        "errors".into(),
                        OwnedVariant::try_from(zbus::Variant::from(errors))
                            .expect("static inventory strings"),
                    );
                }
                (success, fields)
            }
            ToolSummary::Succeeded => (true, HashMap::new()),
            ToolSummary::Search { count, reason } => {
                let mut fields = HashMap::from([
                    ("count".into(), count.into()),
                    ("complete".into(), reason.is_none().into()),
                ]);
                if let Some(reason) = reason {
                    fields.insert("reason".into(), zbus::Str::from(reason).into());
                }
                (true, fields)
            }
            ToolSummary::Failed(message) => (
                false,
                HashMap::from([("error".into(), zbus::Str::from(message).into())]),
            ),
            ToolSummary::Uncertain => (false, HashMap::from([("uncertain".into(), true.into())])),
        }
    }
}

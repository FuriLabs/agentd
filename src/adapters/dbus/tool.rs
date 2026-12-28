use super::{
    chat::Chat,
    run::{Activity, Event},
};
use crate::adapters::execution::files::Workspace;
use crate::configs::dbus::APPROVAL_TIMEOUT;
use crate::core::{
    conversation::{ToolCallId, ToolOutcome, ToolRequest},
    tools::Tool,
};
use crate::engine::ports::tools::{AuthorizationError, ToolExecutor};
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
            .map(|tool| (tool.name(), tool.description()))
            .collect()
    }
}

pub(super) struct ObservedWorkspace {
    pub(super) workspace: Workspace,
    pub(super) events: mpsc::Sender<Event>,
}

pub(super) enum Decision {
    Approved,
    Denied,
    Expired,
}

pub(super) struct PendingApproval {
    pub call_id: ToolCallId,
    pub sender: oneshot::Sender<Decision>,
    pub deadline: Instant,
}

impl PendingApproval {
    pub fn new(call_id: ToolCallId, sender: oneshot::Sender<Decision>) -> Self {
        Self {
            call_id,
            sender,
            deadline: Instant::now() + APPROVAL_TIMEOUT,
        }
    }
}

pub(super) struct Announcement {
    pub id: ToolCallId,
    pub name: String,
    pub arguments: HashMap<String, OwnedVariant>,
    pub approval: Option<oneshot::Sender<Decision>>,
    pub ack: oneshot::Sender<Instant>,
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
        request: Announcement,
    ) -> zbus::Result<Option<(ToolCallId, String)>> {
        let (activity, deadline) = match request.approval {
            Some(sender) => {
                let pending = PendingApproval::new(request.id, sender);
                let deadline = pending.deadline;
                (Activity::AwaitingApproval(pending), deadline)
            }
            None => (Activity::Reading, Instant::now()),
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
        )
        .await;
        if let Err(error) = sent {
            drop(request.ack);
            self.report_activity(emitter, run, Activity::Thinking).await;
            return Err(error);
        }
        // Even if the waiter disappeared, the owner is owed a completion.
        let _ = request.ack.send(deadline);
        Ok(Some((request.id, request.name)))
    }
}

impl ObservedWorkspace {
    async fn notify_request(
        &self,
        request: &ToolRequest,
        approval: Option<oneshot::Sender<Decision>>,
    ) -> Result<Instant, AuthorizationError> {
        let mut arguments = HashMap::with_capacity(request.arguments().len());
        for (key, value) in request.arguments() {
            let argument = if let Some(text) = value.as_str() {
                OwnedVariant::from(zbus::Str::from(text.to_owned()))
            } else if let Some(unsigned) = value.as_u64() {
                OwnedVariant::from(unsigned)
            } else {
                // Invalid search limits still get a paired, correctable tool result.
                OwnedVariant::from(value.as_i64().ok_or(AuthorizationError::InvalidArgument)?)
            };
            arguments.insert(key.clone(), argument);
        }
        let (ack, announced) = oneshot::channel();
        self.events
            .send(Event::ToolRequested(Announcement {
                id: request.id(),
                name: request.name().to_owned(),
                arguments,
                approval,
                ack,
            }))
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
            .send(Event::ApprovalResolved(id, ack))
            .await
            .map_err(|_| AuthorizationError::Closed)?;
        published.await.map_err(|_| AuthorizationError::Closed)
    }

    fn approval_result(
        tool: Tool,
        result: Result<Decision, oneshot::error::RecvError>,
    ) -> Result<(), AuthorizationError> {
        match result {
            Ok(Decision::Approved) => Ok(()),
            Ok(Decision::Denied) => Err(AuthorizationError::Denied(tool)),
            Ok(Decision::Expired) => Err(AuthorizationError::TimedOut(tool)),
            Err(_) => Err(AuthorizationError::Cancelled(tool)),
        }
    }
}

#[async_trait::async_trait]
impl ToolExecutor for ObservedWorkspace {
    fn tools(&self) -> &[Tool] {
        self.workspace.tools()
    }

    async fn authorize(&mut self, request: &ToolRequest) -> Result<(), AuthorizationError> {
        match self
            .tools()
            .iter()
            .find(|tool| tool.name() == request.name())
        {
            Some(Tool::Read | Tool::List | Tool::Glob | Tool::Grep) => {
                self.notify_request(request, None).await.map(|_| ())
            }
            Some(tool @ (Tool::Write | Tool::Edit)) => self.request_approval(*tool, request).await,
            Some(Tool::Patch | Tool::Question | Tool::Skill | Tool::Which | Tool::Shell) | None => {
                Err(AuthorizationError::Unavailable)
            }
        }
    }

    async fn completed(&mut self, id: ToolCallId, success: bool) {
        // Preserve the journal outcome even if the owner disconnected.
        let _ = self.events.send(Event::ToolCompleted(id, success)).await;
    }

    fn execute(&mut self, request: &ToolRequest, cancelled: &dyn Fn() -> bool) -> ToolOutcome {
        self.workspace.execute(request, cancelled)
    }
}

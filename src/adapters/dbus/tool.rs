use super::run::{Activity, Event};
use crate::adapters::execution::files::Workspace;
use crate::configs::dbus::APPROVAL_TIMEOUT;
use crate::core::{
    conversation::{ToolOutcome, ToolRequest},
    tools::Tool,
};
use crate::engine::ports::tools::{AuthorizationError, ToolExecutor};
use std::collections::HashMap;
use tokio::sync::{mpsc, oneshot};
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

impl ObservedWorkspace {
    async fn notify_request(
        &self,
        request: &ToolRequest,
        activity: Activity,
    ) -> Result<(), AuthorizationError> {
        let mut arguments = HashMap::with_capacity(request.arguments().len());
        for (key, value) in request.arguments() {
            let argument = if let Some(text) = value.as_str() {
                OwnedVariant::from(zbus::Str::from(text.to_owned()))
            } else {
                OwnedVariant::from(value.as_u64().ok_or(AuthorizationError::InvalidArgument)?)
            };
            arguments.insert(key.clone(), argument);
        }
        self.events
            .send(Event::ToolRequested(
                request.name().to_owned(),
                arguments,
                activity,
            ))
            .await
            .map_err(|_| AuthorizationError::Closed)
    }

    async fn request_approval(
        &self,
        tool: Tool,
        request: &ToolRequest,
    ) -> Result<(), AuthorizationError> {
        // Cancelling or disconnecting drops the sender held by the active phase.
        let (sender, decision) = oneshot::channel();
        self.notify_request(request, Activity::AwaitingApproval(sender))
            .await?;
        let error = match tokio::time::timeout(APPROVAL_TIMEOUT, decision).await {
            Ok(Ok(true)) => {
                return self
                    .events
                    .send(Event::Activity(Activity::Writing))
                    .await
                    .map_err(|_| AuthorizationError::Closed);
            }
            Ok(Ok(false)) => AuthorizationError::Denied(tool),
            Ok(Err(_)) => AuthorizationError::Cancelled(tool),
            Err(_) => AuthorizationError::TimedOut(tool),
        };
        // Preserve the decision in history even if the client has gone away.
        let _ = self
            .events
            .send(Event::ToolCompleted(request.name().to_owned(), false))
            .await;
        Err(error)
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
            Some(Tool::Read | Tool::List) => self.notify_request(request, Activity::Reading).await,
            Some(tool @ (Tool::Write | Tool::Edit)) => self.request_approval(*tool, request).await,
            Some(Tool::Which | Tool::Shell) | None => Err(AuthorizationError::Unavailable),
        }
    }

    fn execute(&mut self, request: &ToolRequest) -> ToolOutcome {
        let outcome = self.workspace.execute(request);
        // Signal delivery must not interrupt recording a completed action.
        let _ = self.events.blocking_send(Event::ToolCompleted(
            request.name().to_owned(),
            matches!(outcome, ToolOutcome::Succeeded(_)),
        ));
        outcome
    }
}

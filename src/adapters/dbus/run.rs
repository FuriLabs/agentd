//! One owner-directed event stream per accepted request. The conversation stays
//! reserved until the worker has finished writing the transcript.
use super::{
    AgentError,
    chat::{Chat, ChatState},
    tool::ObservedWorkspace,
};
use crate::adapters::{execution::files::Workspace, logging::ErrorReport, storage::Transcript};
use crate::configs::dbus::EVENT_QUEUE;
use crate::core::{context::ContextField, conversation::Message, tools::Tool};
use crate::engine::{
    conversation::{Conversation, ConversationError, TurnInput},
    ports::{
        provider::{CallIds, Provider, ProviderError, ProviderReplyPart, TextSink},
        tools::ToolExecutor,
    },
    runs::RunId,
};
use crate::utils::random_u128;
use std::{collections::HashMap, sync::Arc};
use tokio::sync::{OwnedMutexGuard, mpsc, oneshot};
use zbus::{OwnedVariant, Variant, fdo, message::Header, object_server::SignalEmitter};

pub(super) enum Operation {
    Ask {
        prompt: String,
        share_history: bool,
        fields: Vec<ContextField>,
        workspace: Option<Workspace>,
    },
    Compact,
}

#[derive(Default)]
pub(super) enum RunPhase {
    #[default]
    Idle,
    Active {
        activity: Activity,
        amendment_bytes_left: usize,
        amendment: Option<String>,
    },
    Cancelling,
    Completed(Arc<str>),
    Failed(String),
    Cancelled,
}

pub(super) enum Activity {
    Starting,
    Thinking,
    Reading,
    AwaitingApproval(oneshot::Sender<bool>),
    Writing,
    Compacting,
}

impl RunPhase {
    fn started(amendment_bytes_left: usize) -> Self {
        Self::Active {
            activity: Activity::Starting,
            amendment_bytes_left,
            amendment: None,
        }
    }

    pub(super) fn is_busy(&self) -> bool {
        matches!(self, Self::Active { .. } | Self::Cancelling)
    }

    pub(super) fn run_status(&self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Active {
                activity: Activity::Starting,
                ..
            } => "started",
            Self::Active { .. } | Self::Cancelling => "progress",
            Self::Completed(_) => "completed",
            Self::Failed(_) => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    pub(super) fn agent_status(&self) -> &'static str {
        match self {
            Self::Active { activity, .. } => match activity {
                Activity::Starting | Activity::Thinking => "thinking",
                Activity::Reading => "reading",
                Activity::AwaitingApproval(..) => "awaiting-approval",
                Activity::Writing => "writing",
                Activity::Compacting => "compacting",
            },
            Self::Cancelling => "cancelling",
            _ => "idle",
        }
    }

    pub(super) fn respond_to_tool(&mut self, approve: bool) -> bool {
        let Self::Active { activity, .. } = self else {
            return false;
        };
        let previous = std::mem::replace(activity, Activity::Thinking);
        let Activity::AwaitingApproval(sender) = previous else {
            *activity = previous;
            return false;
        };
        if sender.send(approve).is_err() {
            return false;
        }
        if approve {
            *activity = Activity::Writing;
        }
        true
    }

    pub(super) fn result(&self) -> fdo::Result<String> {
        match self {
            Self::Completed(text) => Ok(text.to_string()),
            Self::Failed(message) => Err(fdo::Error::Failed(message.clone())),
            Self::Cancelled => Err(fdo::Error::Failed("run cancelled".into())),
            _ => Err(fdo::Error::Failed("result not ready".into())),
        }
    }

    // One amendment may be queued until the first provider reply is processed.
    pub(super) fn queue_amendment(&mut self, prompt: String) -> bool {
        let Self::Active {
            amendment_bytes_left,
            amendment,
            ..
        } = self
        else {
            return false;
        };
        if prompt.len() > *amendment_bytes_left {
            return false;
        }
        *amendment_bytes_left = 0;
        *amendment = Some(prompt);
        true
    }

    fn take_amendment(&mut self) -> Option<String> {
        let Self::Active {
            amendment_bytes_left,
            amendment,
            ..
        } = self
        else {
            return None;
        };
        *amendment_bytes_left = 0;
        amendment.take()
    }
}

pub(super) enum Event {
    Activity(Activity),
    Delta(String),
    ToolRequested(String, HashMap<String, OwnedVariant>, Activity),
    ToolCompleted(String, bool),
}

struct ObservedProvider {
    inner: Box<dyn Provider>,
    events: mpsc::Sender<Event>,
}

#[async_trait::async_trait]
impl TextSink for mpsc::Sender<Event> {
    async fn push(&mut self, text: String) -> Result<(), ProviderError> {
        self.send(Event::Delta(text))
            .await
            .map_err(|_| ProviderError::Unavailable)
    }
}

#[async_trait::async_trait]
impl Provider for ObservedProvider {
    async fn complete(
        &mut self,
        messages: &[Message],
    ) -> Result<Vec<ProviderReplyPart>, ProviderError> {
        let _ = self
            .events
            .send(Event::Activity(Activity::Compacting))
            .await;
        self.inner.complete(messages).await
    }

    async fn complete_with_tools(
        &mut self,
        messages: &[Message],
        tools: &[Tool],
        ids: &CallIds,
    ) -> Result<Vec<ProviderReplyPart>, ProviderError> {
        let _ = self.events.send(Event::Activity(Activity::Thinking)).await;
        if !tools.is_empty() {
            return self.inner.complete_with_tools(messages, tools, ids).await;
        }
        self.inner
            .stream_text(messages, ids, &mut self.events)
            .await
    }
}

impl Chat {
    pub(super) fn submit_run(
        &self,
        header: &Header<'_>,
        emitter: SignalEmitter<'_>,
        operation: Operation,
    ) -> fdo::Result<String> {
        let conversation = self.reserve_conversation(header)?;
        let id = RunId::new(random_u128().map_err(|e| AgentError::RunId(e.into()))?);
        let (events, receiver) = mpsc::channel(EVENT_QUEUE);
        let model = self.owner_state(header)?.model.clone();
        if !TurnInput::is_valid_model(&model) {
            return Err(AgentError::InvalidInput.into());
        }
        let input = self.prepare_turn(operation, &model, &events);
        let amendment_bytes = match &input {
            Some(input) if !input.is_valid() => return Err(AgentError::InvalidInput.into()),
            Some(input) => conversation
                .amendment_budget(input)
                .map_err(AgentError::Conversation)?,
            None => 0,
        };
        {
            let mut state = self.owner_state(header)?;
            state.run_id = Some(id);
            state.phase = RunPhase::started(amendment_bytes);
        }
        let chat = self.clone();
        let emitter = self.owner_emitter(emitter);
        tokio::spawn(async move {
            chat.publish_run_status(&emitter, id).await;
            let worker = chat.clone();
            let task = tokio::spawn(async move {
                worker
                    .execute_run(id, conversation, model, input, events)
                    .await
            });
            // Drain the bounded channel before joining: the worker may be waiting to send.
            chat.forward_progress(&emitter, id, receiver).await;
            let result = task
                .await
                .map_err(AgentError::from)
                .and_then(|result| result);
            if let Err(error) = chat.finish_run(&emitter, id, result).await {
                ErrorReport::log("run", "could not report run outcome", &error);
            }
        });
        Ok(id.as_u128().to_string())
    }

    /// Compaction has no user prompt, amendment or workspace.
    fn prepare_turn(
        &self,
        operation: Operation,
        model: &str,
        events: &mpsc::Sender<Event>,
    ) -> Option<TurnInput> {
        let Operation::Ask {
            prompt,
            share_history,
            fields,
            workspace,
        } = operation
        else {
            return None;
        };
        let state = Arc::clone(&self.state);
        let tools = workspace.map(|workspace| {
            Box::new(ObservedWorkspace {
                workspace,
                events: events.clone(),
            }) as Box<dyn ToolExecutor>
        });
        Some(TurnInput {
            prompt,
            share_history,
            model: model.to_owned(),
            context: fields,
            tools,
            take_amendment: Some(Box::new(move || state.lock().ok()?.phase.take_amendment())),
        })
    }

    async fn execute_run(
        &self,
        id: RunId,
        mut conversation: OwnedMutexGuard<Conversation<Transcript>>,
        model: String,
        input: Option<TurnInput>,
        events: mpsc::Sender<Event>,
    ) -> Result<String, AgentError> {
        let account = {
            let state = self.lock_state()?;
            if matches!(state.phase, RunPhase::Cancelling) {
                return Err(AgentError::Conversation(ConversationError::Cancelled));
            }
            state.account.clone()
        };
        let connect = async |model: &str| {
            // Cancellation may have arrived between submission and run admission.
            if self
                .lock_state()
                .is_ok_and(|state| matches!(state.phase, RunPhase::Cancelling))
            {
                let _ = self.runs.request_cancel(id);
                return Err(ProviderError::Unavailable.into());
            }
            let inner = (self.connect)(self.client.clone(), account.as_deref(), model).await?;
            Ok(Box::new(ObservedProvider { inner, events }) as Box<dyn Provider>)
        };
        let result = match input {
            Some(input) => conversation.send(&self.runs, id, input, connect).await,
            None => conversation
                .compact(&self.runs, id, &model, true, connect)
                .await
                .map(|()| String::new()),
        };
        self.lock_state()?.context_bytes = conversation.context_bytes();
        result.map_err(AgentError::Conversation)
    }

    pub(super) fn request_cancel(
        &self,
        state: &mut ChatState,
    ) -> Result<Option<RunId>, AgentError> {
        let Some(run) = state.run_id else {
            return Ok(None);
        };
        if !state.phase.is_busy() {
            return Ok(None);
        }
        let accepted = self
            .runs
            .request_cancel(run)
            .map_err(|_| AgentError::Busy)?;
        // Before admission the worker observes Cancelling on entry. Once progress
        // was reported, a released coordinator slot means it is too late.
        if !accepted
            && !matches!(
                state.phase,
                RunPhase::Active {
                    activity: Activity::Starting,
                    ..
                } | RunPhase::Cancelling
            )
        {
            return Ok(None);
        }
        state.phase = RunPhase::Cancelling;
        Ok(Some(run))
    }

    pub(super) async fn publish_run_status(&self, emitter: &SignalEmitter<'_>, id: RunId) {
        let run = id.as_u128().to_string();
        let values = {
            let Ok(state) = self.lock_state() else { return };
            if state.run_id != Some(id) {
                return;
            }
            HashMap::from([
                ("RunId", Variant::from(run.as_str())),
                ("RunStatus", Variant::from(state.phase.run_status())),
                ("InUse", Variant::from(state.phase.is_busy())),
                ("AgentStatus", Variant::from(state.phase.agent_status())),
                ("ContextBytes", Variant::from(state.context_bytes as u64)),
            ])
        };
        if let Err(error) = Self::emit_properties_changed(emitter, values).await {
            ErrorReport::log("run", "could not send status", &error);
        }
    }

    async fn forward_progress(
        &self,
        emitter: &SignalEmitter<'_>,
        id: RunId,
        mut receiver: mpsc::Receiver<Event>,
    ) {
        let run = id.as_u128().to_string();
        while let Some(event) = receiver.recv().await {
            let sent = match event {
                Event::Activity(activity) => {
                    self.report_activity(emitter, id, activity).await;
                    continue;
                }
                Event::Delta(text) => Self::message_delta(emitter, &run, &text).await,
                Event::ToolRequested(name, args, activity) => {
                    self.report_activity(emitter, id, activity).await;
                    Self::tool_requested(emitter, &run, &name, args).await
                }
                Event::ToolCompleted(name, success) => {
                    Self::tool_completed(emitter, &run, &name, success).await
                }
            };
            if let Err(error) = sent {
                ErrorReport::log("run", "could not send progress", &error);
            }
        }
    }

    async fn report_activity(&self, emitter: &SignalEmitter<'_>, id: RunId, activity: Activity) {
        if let Ok(mut state) = self.lock_state()
            && let RunPhase::Active {
                activity: current, ..
            } = &mut state.phase
        {
            *current = activity;
        }
        self.publish_run_status(emitter, id).await;
    }

    // Make GetResult available before notifying the client.
    async fn set_terminal_phase(
        &self,
        emitter: &SignalEmitter<'_>,
        id: RunId,
        phase: RunPhase,
    ) -> Result<(), AgentError> {
        self.lock_state()?.phase = phase;
        self.publish_run_status(emitter, id).await;
        Ok(())
    }

    async fn finish_run(
        &self,
        emitter: &SignalEmitter<'_>,
        id: RunId,
        result: Result<String, AgentError>,
    ) -> fdo::Result<()> {
        let run = id.as_u128().to_string();
        match result {
            Ok(text) => {
                let reply: Arc<str> = text.into();
                self.set_terminal_phase(emitter, id, RunPhase::Completed(reply.clone()))
                    .await?;
                if !reply.is_empty() {
                    Self::message_received(emitter, &run, &reply).await?;
                }
                Self::run_completed(emitter, &run).await?;
            }
            Err(AgentError::Conversation(ConversationError::Cancelled)) => {
                self.set_terminal_phase(emitter, id, RunPhase::Cancelled)
                    .await?;
                Self::run_cancelled(emitter, &run).await?;
            }
            Err(error) => {
                let message = error.to_string();
                ErrorReport::log("run", &message, &error);
                self.set_terminal_phase(emitter, id, RunPhase::Failed(message.clone()))
                    .await?;
                Self::run_failed(emitter, &run, &message).await?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_decision_ends_the_approval_prompt_immediately() {
        let (sender, mut receiver) = oneshot::channel();
        let mut phase = RunPhase::Active {
            activity: Activity::AwaitingApproval(sender),
            amendment_bytes_left: 0,
            amendment: None,
        };
        assert!(phase.respond_to_tool(true));
        assert_eq!(phase.agent_status(), "writing");
        assert!(!phase.respond_to_tool(false));
        assert_eq!(phase.agent_status(), "writing");
        assert!(receiver.try_recv().unwrap());
    }
}

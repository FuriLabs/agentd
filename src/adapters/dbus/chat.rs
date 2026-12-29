use super::{
    Agent, AgentError, ChatClient, Connect, Credentials, ProviderAccount,
    run::{RunOperation, RunPhase},
};
use crate::adapters::{
    execution::{WorkspaceAccess, files::Workspace},
    storage::Transcript,
};
use crate::configs::{context::MAX_BYTES, dbus::CHAT_INTERFACE};
use crate::core::context::{ContextField, ContextLifetime};
use crate::engine::{
    conversation::{Conversation, ConversationError, TurnInput},
    ports::history::Journal,
    runs::{RunCoordinator, RunId, SessionId},
};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard},
};
use tokio::sync::OwnedMutexGuard;
use zbus::{
    OwnedFd, OwnedVariant, Variant, fdo, message::Header, names::OwnedUniqueName,
    object_server::SignalEmitter,
};

/// A worker reserves the conversation for the whole run. Status and cancellation
/// use a separate, short-lived lock so the owner can still interact with the chat.
#[derive(Clone)]
pub(super) struct Chat {
    pub(super) id: SessionId,
    owner: OwnedUniqueName,
    persistent: bool,
    conversation: Arc<tokio::sync::Mutex<Conversation<Transcript>>>,
    pub(super) state: Arc<Mutex<ChatState>>,
    pub(super) status_publisher: Arc<tokio::sync::Mutex<()>>,
    credentials: Arc<Credentials>,
    pub(super) runs: Arc<RunCoordinator>,
    pub(super) connect: Connect,
    pub(super) client: ChatClient,
}

#[derive(Default)]
pub(super) struct ChatState {
    pub(super) open: bool,
    pub(super) account: Option<Arc<ProviderAccount>>,
    pub(super) model: String,
    pub(super) context_bytes: usize,
    pub(super) run_id: Option<RunId>,
    pub(super) phase: RunPhase,
}

impl ChatState {
    fn matches_run(&self, run_id: &str) -> bool {
        self.run_id
            .is_some_and(|id| id.as_u128().to_string() == run_id)
    }
}

impl Chat {
    fn context_fields(context: Vec<(String, String, String)>) -> fdo::Result<Vec<ContextField>> {
        context
            .into_iter()
            .map(|(scope, label, text)| {
                let lifetime = match scope.as_str() {
                    "turn" => ContextLifetime::Turn,
                    "session" => ContextLifetime::Session,
                    "persistent" => ContextLifetime::Persistent,
                    _ => return Err(AgentError::InvalidContext.into()),
                };
                ContextField::try_new(lifetime, label, text)
                    .map_err(|_| AgentError::InvalidContext.into())
            })
            .collect()
    }

    pub(super) fn new(
        agent: &Agent,
        owner: OwnedUniqueName,
        conversation: Conversation<Transcript>,
    ) -> Self {
        Self {
            id: conversation.session_id(),
            owner,
            persistent: conversation.storage.persistent(),
            status_publisher: Arc::default(),
            state: Arc::new(Mutex::new(ChatState {
                context_bytes: conversation.context_bytes(),
                ..ChatState::default()
            })),
            conversation: Arc::new(tokio::sync::Mutex::new(conversation)),
            credentials: agent.credentials.clone(),
            runs: agent.runs.clone(),
            connect: agent.connect,
            client: agent.client.clone(),
        }
    }

    pub(super) fn activate(&self) -> Result<(), AgentError> {
        self.lock_state()?.open = true;
        Ok(())
    }

    pub(super) fn lock_state(&self) -> Result<MutexGuard<'_, ChatState>, AgentError> {
        Ok(self.state.lock()?)
    }

    pub(super) fn is_owner(&self, header: &Header<'_>) -> bool {
        header.sender() == Some(&*self.owner)
    }

    pub(super) fn owner_state(
        &self,
        header: &Header<'_>,
    ) -> Result<MutexGuard<'_, ChatState>, AgentError> {
        let state = self.lock_state()?;
        if !state.open || !self.is_owner(header) {
            return Err(AgentError::NotOwner);
        }
        Ok(state)
    }

    fn property_state(
        &self,
        header: Option<Header<'_>>,
    ) -> Result<MutexGuard<'_, ChatState>, AgentError> {
        self.owner_state(&header.ok_or(AgentError::MissingCaller)?)
    }

    pub(super) fn reserve_conversation(
        &self,
        header: &Header<'_>,
    ) -> Result<OwnedMutexGuard<Conversation<Transcript>>, AgentError> {
        let state = self.owner_state(header)?;
        if state.phase.is_busy() {
            return Err(AgentError::Busy);
        }
        self.conversation
            .clone()
            .try_lock_owned()
            .map_err(|_| AgentError::Busy)
    }

    pub(super) fn close(&self, header: &Header<'_>) -> Result<(), AgentError> {
        let _reservation = self.reserve_conversation(header)?;
        self.owner_state(header)?.open = false;
        Ok(())
    }

    pub(super) fn disconnect(&self) -> Result<(), AgentError> {
        let mut state = self.lock_state()?;
        state.open = false;
        self.request_cancel(&mut state)?;
        Ok(())
    }

    pub(super) fn owner_emitter(&self, emitter: SignalEmitter<'_>) -> SignalEmitter<'static> {
        emitter
            .into_owned()
            .set_destination(self.owner.inner().clone().into())
    }

    pub(super) async fn emit_properties_changed(
        emitter: &SignalEmitter<'_>,
        values: HashMap<&str, Variant<'_>>,
    ) -> zbus::Result<()> {
        emitter
            .emit(
                "org.freedesktop.DBus.Properties",
                "PropertiesChanged",
                &(CHAT_INTERFACE, values, Vec::<&str>::new()),
            )
            .await
    }
}

#[zbus::interface(name = "io.furios.Agentd.Chat")]
impl Chat {
    #[zbus(out_args("success"))]
    async fn switch_provider(
        &self,
        endpoint: String,
        profile: String,
        #[zbus(header)] header: Header<'_>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> fdo::Result<bool> {
        let _reservation = self.reserve_conversation(&header)?;
        let Some(account) = self.credentials.lookup(&endpoint, &profile).await? else {
            return Ok(false);
        };
        let account = Arc::new(account);
        self.owner_state(&header)?.account = Some(account.clone());
        Self::emit_properties_changed(
            &self.owner_emitter(emitter),
            HashMap::from([
                ("Provider", Variant::from(account.endpoint())),
                ("Profile", Variant::from(account.profile())),
            ]),
        )
        .await?;
        Ok(true)
    }

    #[zbus(out_args("run_id"))]
    fn ask(
        &self,
        prompt: String,
        share_history: bool,
        context: Vec<(String, String, String)>,
        #[zbus(header)] header: Header<'_>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> fdo::Result<String> {
        let fields = Self::context_fields(context)?;
        self.submit_run(
            &header,
            emitter,
            RunOperation::Ask {
                prompt,
                share_history,
                fields,
                grant: None,
            },
        )
    }

    /// Grant file access or executable discovery for this turn.
    #[zbus(out_args("run_id"))]
    #[expect(
        clippy::too_many_arguments,
        reason = "D-Bus wire signature and injected headers"
    )]
    fn ask_with_tools(
        &self,
        prompt: String,
        share_history: bool,
        context: Vec<(String, String, String)>,
        max_tool_calls: u32,
        options: HashMap<String, OwnedVariant>,
        #[zbus(header)] header: Header<'_>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> fdo::Result<String> {
        drop(self.owner_state(&header)?);
        if !(1..=crate::configs::runs::MAX_TOOL_CALLS).contains(&max_tool_calls) {
            return Err(fdo::Error::InvalidArgs(
                "max_tool_calls must be 1 to 10".into(),
            ));
        }
        let fields = Self::context_fields(context)?;
        let grant = RunToolGrant::parse(options, max_tool_calls)?;
        self.submit_run(
            &header,
            emitter,
            RunOperation::Ask {
                prompt,
                share_history,
                fields,
                grant: Some(grant),
            },
        )
    }

    #[zbus(out_args("accepted"))]
    fn respond_to_tool(
        &self,
        run_id: &str,
        call_id: u64,
        approve: bool,
        #[zbus(header)] header: Header<'_>,
    ) -> fdo::Result<bool> {
        let mut state = self.owner_state(&header)?;
        if !state.matches_run(run_id) {
            return Ok(false);
        }
        Ok(state
            .phase
            .respond_to_tool(crate::core::conversation::ToolCallId::new(call_id), approve))
    }

    #[zbus(out_args("run_id"))]
    fn compact(
        &self,
        share_history: bool,
        #[zbus(header)] header: Header<'_>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> fdo::Result<String> {
        drop(self.owner_state(&header)?);
        if !share_history {
            return Err(AgentError::Conversation(ConversationError::SharingRequired).into());
        }
        self.submit_run(&header, emitter, RunOperation::Compact)
    }

    #[zbus(out_args("success"))]
    fn amend_prompt(
        &self,
        prompt: String,
        #[zbus(header)] header: Header<'_>,
    ) -> fdo::Result<bool> {
        let mut state = self.owner_state(&header)?;
        if prompt.trim().is_empty() || prompt.contains('\0') || prompt.len() > MAX_BYTES {
            return Err(AgentError::InvalidInput.into());
        }
        Ok(state.phase.queue_amendment(prompt))
    }

    #[zbus(out_args("success"))]
    async fn cancel(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> fdo::Result<bool> {
        let cancelled = {
            let mut state = self.owner_state(&header)?;
            self.request_cancel(&mut state)?
        };
        let Some(run_id) = cancelled else {
            return Ok(false);
        };
        self.publish_run_status(&self.owner_emitter(emitter), run_id)
            .await;
        Ok(true)
    }

    #[zbus(out_args("reply"))]
    fn get_result(&self, run_id: &str, #[zbus(header)] header: Header<'_>) -> fdo::Result<String> {
        let state = self.owner_state(&header)?;
        if !state.matches_run(run_id) {
            return Err(fdo::Error::InvalidArgs("unknown run".into()));
        }
        state.phase.result()
    }

    #[zbus(out_args("history"))]
    async fn export(&self, #[zbus(header)] header: Header<'_>) -> fdo::Result<OwnedFd> {
        let conversation = self.reserve_conversation(&header)?;
        let history = tokio::task::spawn_blocking(move || conversation.storage.export())
            .await
            .map_err(AgentError::from)?
            .map_err(AgentError::Storage)?;
        Ok(history.into())
    }

    #[zbus(out_args("success"))]
    async fn import(
        &self,
        history: OwnedFd,
        #[zbus(header)] header: Header<'_>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> fdo::Result<bool> {
        let mut conversation = self.reserve_conversation(&header)?;
        let chat = self.clone();
        let bytes = tokio::task::spawn_blocking(move || {
            conversation
                .import_history(history.into())
                .map_err(AgentError::Storage)?;
            let bytes = conversation.context_bytes();
            chat.lock_state()?.context_bytes = bytes;
            Ok::<_, AgentError>(bytes as u64)
        })
        .await
        .map_err(AgentError::from)??;
        Self::emit_properties_changed(
            &self.owner_emitter(emitter),
            HashMap::from([("ContextBytes", Variant::from(bytes))]),
        )
        .await?;
        Ok(true)
    }

    #[zbus(out_args("usage"))]
    fn get_usage_info(
        &self,
        #[zbus(header)] header: Header<'_>,
    ) -> fdo::Result<HashMap<String, OwnedVariant>> {
        let state = self.owner_state(&header)?;
        Ok(HashMap::from([
            (
                "context_bytes".into(),
                OwnedVariant::from(state.context_bytes as u64),
            ),
            ("context_limit".into(), OwnedVariant::from(MAX_BYTES as u64)),
        ]))
    }

    #[zbus(property)]
    fn id(&self, #[zbus(header)] header: Option<Header<'_>>) -> fdo::Result<String> {
        drop(self.property_state(header)?);
        Ok(self.id.as_u128().to_string())
    }
    #[zbus(property)]
    fn persistent(&self, #[zbus(header)] header: Option<Header<'_>>) -> fdo::Result<bool> {
        drop(self.property_state(header)?);
        Ok(self.persistent)
    }
    #[zbus(property)]
    fn in_use(&self, #[zbus(header)] header: Option<Header<'_>>) -> fdo::Result<bool> {
        Ok(self.property_state(header)?.phase.is_busy())
    }
    #[zbus(property)]
    fn provider(&self, #[zbus(header)] header: Option<Header<'_>>) -> fdo::Result<String> {
        let state = self.property_state(header)?;
        Ok(state
            .account
            .as_deref()
            .map_or("", ProviderAccount::endpoint)
            .to_owned())
    }
    #[zbus(property)]
    fn profile(&self, #[zbus(header)] header: Option<Header<'_>>) -> fdo::Result<String> {
        let state = self.property_state(header)?;
        Ok(state
            .account
            .as_deref()
            .map_or("", ProviderAccount::profile)
            .to_owned())
    }
    // Disable zbus's automatic broadcast. The setter notifies only the owner.
    #[zbus(property(emits_changed_signal = "false"))]
    fn agent_model(&self, #[zbus(header)] header: Option<Header<'_>>) -> fdo::Result<String> {
        Ok(self.property_state(header)?.model.clone())
    }
    #[zbus(property)]
    async fn set_agent_model(
        &self,
        model: String,
        #[zbus(header)] header: Option<Header<'_>>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> fdo::Result<()> {
        let header = header.ok_or(AgentError::MissingCaller)?;
        let _reservation = self.reserve_conversation(&header)?;
        if !TurnInput::is_valid_model(&model) {
            return Err(AgentError::InvalidInput.into());
        }
        self.owner_state(&header)?.model = model.clone();
        Self::emit_properties_changed(
            &self.owner_emitter(emitter),
            HashMap::from([("AgentModel", Variant::from(model.as_str()))]),
        )
        .await?;
        Ok(())
    }
    #[zbus(property)]
    fn agent_status(
        &self,
        #[zbus(header)] header: Option<Header<'_>>,
    ) -> fdo::Result<&'static str> {
        Ok(self.property_state(header)?.phase.agent_status())
    }
    #[zbus(property)]
    fn run_status(&self, #[zbus(header)] header: Option<Header<'_>>) -> fdo::Result<&'static str> {
        Ok(self.property_state(header)?.phase.run_status())
    }
    #[zbus(property)]
    fn run_id(&self, #[zbus(header)] header: Option<Header<'_>>) -> fdo::Result<String> {
        Ok(self
            .property_state(header)?
            .run_id
            .map(|id| id.as_u128().to_string())
            .unwrap_or_default())
    }
    #[zbus(property)]
    fn context_bytes(&self, #[zbus(header)] header: Option<Header<'_>>) -> fdo::Result<u64> {
        Ok(self.property_state(header)?.context_bytes as u64)
    }
    #[zbus(property)]
    fn context_limit(&self, #[zbus(header)] header: Option<Header<'_>>) -> fdo::Result<u64> {
        drop(self.property_state(header)?);
        Ok(MAX_BYTES as u64)
    }

    #[zbus(signal)]
    pub(super) async fn message_delta(
        emitter: &SignalEmitter<'_>,
        run_id: &str,
        text: &str,
    ) -> zbus::Result<()>;
    #[zbus(signal)]
    pub(super) async fn message_received(
        emitter: &SignalEmitter<'_>,
        run_id: &str,
        message: &str,
    ) -> zbus::Result<()>;
    #[zbus(signal)]
    pub(super) async fn tool_requested(
        emitter: &SignalEmitter<'_>,
        run_id: &str,
        call_id: u64,
        tool: &str,
        arguments: HashMap<String, OwnedVariant>,
        approval_timeout_seconds: u64,
    ) -> zbus::Result<()>;
    #[zbus(signal)]
    pub(super) async fn tool_completed(
        emitter: &SignalEmitter<'_>,
        run_id: &str,
        call_id: u64,
        tool: &str,
        success: bool,
        summary: HashMap<String, OwnedVariant>,
    ) -> zbus::Result<()>;
    #[zbus(signal)]
    pub(super) async fn run_completed(
        emitter: &SignalEmitter<'_>,
        run_id: &str,
    ) -> zbus::Result<()>;
    #[zbus(signal)]
    pub(super) async fn run_failed(
        emitter: &SignalEmitter<'_>,
        run_id: &str,
        error: &str,
    ) -> zbus::Result<()>;
    #[zbus(signal)]
    pub(super) async fn run_cancelled(
        emitter: &SignalEmitter<'_>,
        run_id: &str,
    ) -> zbus::Result<()>;
}

pub(super) struct RunToolGrant {
    pub workspace: Option<Workspace>,
    pub limit: u32,
    pub sandbox_enabled: bool,
    pub workspace_roots: Vec<String>,
}

impl RunToolGrant {
    fn parse(mut options: HashMap<String, OwnedVariant>, limit: u32) -> fdo::Result<Self> {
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
}

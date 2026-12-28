//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/meta.ts
//! Written by `generate-meta.mjs`; do not edit by hand.
//!
//! The methods of the app-server protocol with their params/result types: the client->server requests the chat adapter
//! sends, and every server->client request and server notification.
//!
//! TS indexes its `…ByMethod` interfaces with a method name. Here every method is also a type, in the module of its
//! direction, and `ClientRequestParamsByMethod<client_request::ThreadStart>` is `v2::ThreadStartParams`: a generic
//! `request<TMethod>(method, params)` is `fn request<M: ClientRequestOf>(&self, params: M::Params) -> … M::Result`.
use super::protocol::{self, v2};
use serde::{Serialize, de::DeserializeOwned};

/// Every server->client request method. Each one MUST be answered or the turn wedges.
pub const SERVER_REQUEST_METHODS: &[&str] = &[
    "item/commandExecution/requestApproval",
    "item/fileChange/requestApproval",
    "item/tool/requestUserInput",
    "mcpServer/elicitation/request",
    "item/permissions/requestApproval",
    "item/tool/call",
    "account/chatgptAuthTokens/refresh",
    "attestation/generate",
    "currentTime/read",
    "applyPatchApproval",
    "execCommandApproval",
];

/// One client->server request method, as a type.
pub trait ClientRequestOf: 'static {
    /// The method on the wire.
    const METHOD: ClientRequestMethod;
    /// What the request carries; `()`, which serialises as `null`, for a method that has no `params` key at all.
    type Params: Serialize + DeserializeOwned + Clone + std::fmt::Debug + 'static;
    /// What the server answers.
    type Result: Serialize + DeserializeOwned + Clone + std::fmt::Debug + 'static;
}

/// One server->client request method, as a type.
pub trait ServerRequestOf: 'static {
    /// The method on the wire.
    const METHOD: ServerRequestMethod;
    /// What the request carries.
    type Params: Serialize + DeserializeOwned + Clone + std::fmt::Debug + 'static;
    /// The shape WE must send back.
    type Result: Serialize + DeserializeOwned + Clone + std::fmt::Debug + 'static;
}

/// One server notification method, as a type.
pub trait ServerNotificationOf: 'static {
    /// The method on the wire.
    const METHOD: ServerNotificationMethod;
    /// What the notification carries.
    type Params: Serialize + DeserializeOwned + Clone + std::fmt::Debug + 'static;
}

/// Typed params map for client->server requests.
pub type ClientRequestParamsByMethod<M> = <M as ClientRequestOf>::Params;
/// Typed result map for client->server requests.
pub type ClientRequestResultsByMethod<M> = <M as ClientRequestOf>::Result;
/// Typed params map for server->client requests.
pub type ServerRequestParamsByMethod<M> = <M as ServerRequestOf>::Params;
/// Typed result map for server->client requests.
pub type ServerRequestResultsByMethod<M> = <M as ServerRequestOf>::Result;
/// Typed params map for server notifications.
pub type ServerNotificationParamsByMethod<M> = <M as ServerNotificationOf>::Params;

/// A module of method types: `Name: Params => Result`, or `Name: Params` for notifications.
macro_rules! methods {
    ($(#[$meta:meta])* $mod:ident, $of:ident, $method:ident { $($name:ident: $params:ty $(=> $result:ty)?,)+ }) => {
        $(#[$meta])*
        pub mod $mod {
            use super::{$method, $of, protocol, v2};
            $(
                #[doc = concat!("`", stringify!($method), "::", stringify!($name), "`.")]
                #[derive(Clone, Copy, Debug, Default)]
                pub struct $name;
                impl $of for $name {
                    const METHOD: $method = $method::$name;
                    type Params = $params;
                    $(type Result = $result;)?
                }
            )+
        }
    };
}

methods! {
    /// Every client->server request method the chat adapter sends, as a type.
    client_request, ClientRequestOf, ClientRequestMethod {
        Initialize: protocol::InitializeParams => protocol::InitializeResponse,
        ThreadStart: v2::ThreadStartParams => v2::ThreadStartResponse,
        ThreadResume: v2::ThreadResumeParams => v2::ThreadResumeResponse,
        ThreadFork: v2::ThreadForkParams => v2::ThreadForkResponse,
        ThreadUnsubscribe: v2::ThreadUnsubscribeParams => v2::ThreadUnsubscribeResponse,
        ThreadGoalSet: v2::ThreadGoalSetParams => v2::ThreadGoalSetResponse,
        ThreadGoalGet: v2::ThreadGoalGetParams => v2::ThreadGoalGetResponse,
        ThreadGoalClear: v2::ThreadGoalClearParams => v2::ThreadGoalClearResponse,
        ThreadSettingsUpdate: v2::ThreadSettingsUpdateParams => v2::ThreadSettingsUpdateResponse,
        ThreadCompactStart: v2::ThreadCompactStartParams => v2::ThreadCompactStartResponse,
        ThreadRevert: v2::ThreadRevertParams => v2::ThreadRevertResponse,
        ThreadTurnsList: v2::ThreadTurnsListParams => v2::ThreadTurnsListResponse,
        SkillsList: v2::SkillsListParams => v2::SkillsListResponse,
        TurnStart: v2::TurnStartParams => v2::TurnStartResponse,
        TurnInterrupt: v2::TurnInterruptParams => v2::TurnInterruptResponse,
        ModelList: v2::ModelListParams => v2::ModelListResponse,
        ConfigMcpServerReload: () => v2::McpServerRefreshResponse,
        McpServerStatusList: v2::ListMcpServerStatusParams => v2::ListMcpServerStatusResponse,
        McpServerResourceRead: v2::McpResourceReadParams => v2::McpResourceReadResponse,
        McpServerToolCall: v2::McpServerToolCallParams => v2::McpServerToolCallResponse,
        AccountLoginStart: v2::LoginAccountParams => v2::LoginAccountResponse,
        AccountRateLimitsRead: v2::GetAccountRateLimitsParams => v2::GetAccountRateLimitsResponse,
        ConfigRead: v2::ConfigReadParams => v2::ConfigReadResponse,
        AccountRead: v2::GetAccountParams => v2::GetAccountResponse,
    }
}

methods! {
    /// Every server->client request method, as a type.
    server_request, ServerRequestOf, ServerRequestMethod {
        ItemCommandExecutionRequestApproval: v2::CommandExecutionRequestApprovalParams => v2::CommandExecutionRequestApprovalResponse,
        ItemFileChangeRequestApproval: v2::FileChangeRequestApprovalParams => v2::FileChangeRequestApprovalResponse,
        ItemToolRequestUserInput: v2::ToolRequestUserInputParams => v2::ToolRequestUserInputResponse,
        McpServerElicitationRequest: v2::McpServerElicitationRequestParams => v2::McpServerElicitationRequestResponse,
        ItemPermissionsRequestApproval: v2::PermissionsRequestApprovalParams => v2::PermissionsRequestApprovalResponse,
        ItemToolCall: v2::DynamicToolCallParams => v2::DynamicToolCallResponse,
        AccountChatgptAuthTokensRefresh: v2::ChatgptAuthTokensRefreshParams => v2::ChatgptAuthTokensRefreshResponse,
        AttestationGenerate: v2::AttestationGenerateParams => v2::AttestationGenerateResponse,
        CurrentTimeRead: v2::CurrentTimeReadParams => v2::CurrentTimeReadResponse,
        ApplyPatchApproval: protocol::ApplyPatchApprovalParams => protocol::ApplyPatchApprovalResponse,
        ExecCommandApproval: protocol::ExecCommandApprovalParams => protocol::ExecCommandApprovalResponse,
    }
}

methods! {
    /// Every server notification method, as a type.
    server_notification, ServerNotificationOf, ServerNotificationMethod {
        Error: v2::ErrorNotification,
        ThreadStarted: v2::ThreadStartedNotification,
        ThreadStatusChanged: v2::ThreadStatusChangedNotification,
        ThreadArchived: v2::ThreadArchivedNotification,
        ThreadDeleted: v2::ThreadDeletedNotification,
        ThreadUnarchived: v2::ThreadUnarchivedNotification,
        ThreadClosed: v2::ThreadClosedNotification,
        ThreadReverted: v2::ThreadRevertedNotification,
        SkillsChanged: v2::SkillsChangedNotification,
        ThreadNameUpdated: v2::ThreadNameUpdatedNotification,
        ThreadGoalUpdated: v2::ThreadGoalUpdatedNotification,
        ThreadGoalCleared: v2::ThreadGoalClearedNotification,
        ThreadQueueChanged: v2::ThreadQueueChangedNotification,
        ProjectChanged: v2::ProjectChangedNotification,
        ThreadProjectUpdated: v2::ThreadProjectUpdatedNotification,
        ThreadEnvironmentConnected: v2::EnvironmentConnectionNotification,
        ThreadEnvironmentDisconnected: v2::EnvironmentConnectionNotification,
        ThreadSettingsUpdated: v2::ThreadSettingsUpdatedNotification,
        ThreadTokenUsageUpdated: v2::ThreadTokenUsageUpdatedNotification,
        TurnStarted: v2::TurnStartedNotification,
        HookStarted: v2::HookStartedNotification,
        TurnCompleted: v2::TurnCompletedNotification,
        HookCompleted: v2::HookCompletedNotification,
        TurnDiffUpdated: v2::TurnDiffUpdatedNotification,
        TurnPlanUpdated: v2::TurnPlanUpdatedNotification,
        ItemStarted: v2::ItemStartedNotification,
        ItemAutoApprovalReviewStarted: v2::ItemGuardianApprovalReviewStartedNotification,
        ItemAutoApprovalReviewCompleted: v2::ItemGuardianApprovalReviewCompletedNotification,
        AutoApprovalReviewStrictReviewRequired: v2::StrictReviewRequiredNotification,
        ItemCompleted: v2::ItemCompletedNotification,
        RawResponseItemCompleted: v2::RawResponseItemCompletedNotification,
        RawResponseCompleted: v2::RawResponseCompletedNotification,
        ItemAgentMessageDelta: v2::AgentMessageDeltaNotification,
        ItemPlanDelta: v2::PlanDeltaNotification,
        CommandExecOutputDelta: v2::CommandExecOutputDeltaNotification,
        ProcessOutputDelta: v2::ProcessOutputDeltaNotification,
        ProcessExited: v2::ProcessExitedNotification,
        ItemCommandExecutionOutputDelta: v2::CommandExecutionOutputDeltaNotification,
        ItemCommandExecutionTerminalInteraction: v2::TerminalInteractionNotification,
        ItemFileChangeOutputDelta: v2::FileChangeOutputDeltaNotification,
        ItemFileChangePatchUpdated: v2::FileChangePatchUpdatedNotification,
        ServerRequestResolved: v2::ServerRequestResolvedNotification,
        ItemMcpToolCallProgress: v2::McpToolCallProgressNotification,
        McpServerOauthLoginCompleted: v2::McpServerOauthLoginCompletedNotification,
        McpServerStartupStatusUpdated: v2::McpServerStatusUpdatedNotification,
        McpServerEventStreamNotification: v2::McpServerEventStreamNotification,
        AccountUpdated: v2::AccountUpdatedNotification,
        AccountRateLimitsUpdated: v2::AccountRateLimitsUpdatedNotification,
        AppListUpdated: v2::AppListUpdatedNotification,
        RemoteControlStatusChanged: v2::RemoteControlStatusChangedNotification,
        ExternalAgentConfigImportProgress: v2::ExternalAgentConfigImportProgressNotification,
        ExternalAgentConfigImportCompleted: v2::ExternalAgentConfigImportCompletedNotification,
        FsChanged: v2::FsChangedNotification,
        ItemReasoningSummaryTextDelta: v2::ReasoningSummaryTextDeltaNotification,
        ItemReasoningSummaryPartAdded: v2::ReasoningSummaryPartAddedNotification,
        ItemReasoningTextDelta: v2::ReasoningTextDeltaNotification,
        ThreadCompacted: v2::ContextCompactedNotification,
        ModelRerouted: v2::ModelReroutedNotification,
        ModelVerification: v2::ModelVerificationNotification,
        ModelProviderAuthRecoveryStarted: v2::AuthRecoveryNotification,
        ModelProviderAuthRecoveryCompleted: v2::AuthRecoveryNotification,
        TurnModerationMetadata: v2::TurnModerationMetadataNotification,
        ModelSafetyBufferingUpdated: v2::ModelSafetyBufferingUpdatedNotification,
        Warning: v2::WarningNotification,
        GuardianWarning: v2::GuardianWarningNotification,
        DeprecationNotice: v2::DeprecationNoticeNotification,
        ConfigWarning: v2::ConfigWarningNotification,
        FuzzyFileSearchSessionUpdated: protocol::FuzzyFileSearchSessionUpdatedNotification,
        FuzzyFileSearchSessionCompleted: protocol::FuzzyFileSearchSessionCompletedNotification,
        ThreadRealtimeStarted: v2::ThreadRealtimeStartedNotification,
        ThreadRealtimeItemAdded: v2::ThreadRealtimeItemAddedNotification,
        ThreadRealtimeItemStarted: v2::ThreadRealtimeItemStartedNotification,
        ThreadRealtimeItemTranscriptDelta: v2::ThreadRealtimeItemTranscriptDeltaNotification,
        ThreadRealtimeItemCompleted: v2::ThreadRealtimeItemCompletedNotification,
        ThreadRealtimeTranscriptDelta: v2::ThreadRealtimeTranscriptDeltaNotification,
        ThreadRealtimeTranscriptDone: v2::ThreadRealtimeTranscriptDoneNotification,
        ThreadRealtimeOutputAudioDelta: v2::ThreadRealtimeOutputAudioDeltaNotification,
        ThreadRealtimeSdp: v2::ThreadRealtimeSdpNotification,
        ThreadRealtimeError: v2::ThreadRealtimeErrorNotification,
        ThreadRealtimeClosed: v2::ThreadRealtimeClosedNotification,
        WindowsWorldWritableWarning: v2::WindowsWorldWritableWarningNotification,
        WindowsSandboxSetupCompleted: v2::WindowsSandboxSetupCompletedNotification,
        AccountLoginCompleted: v2::AccountLoginCompletedNotification,
    }
}

orq_adapter_codex_1::string_enum! {
    /// A client->server request the chat adapter sends; any other method is kept in `Unrecognized`.
    pub enum ClientRequestMethod {
        Initialize = "initialize",
        ThreadStart = "thread/start",
        ThreadResume = "thread/resume",
        ThreadFork = "thread/fork",
        ThreadUnsubscribe = "thread/unsubscribe",
        ThreadGoalSet = "thread/goal/set",
        ThreadGoalGet = "thread/goal/get",
        ThreadGoalClear = "thread/goal/clear",
        ThreadSettingsUpdate = "thread/settings/update",
        ThreadCompactStart = "thread/compact/start",
        ThreadRevert = "thread/revert",
        ThreadTurnsList = "thread/turns/list",
        SkillsList = "skills/list",
        TurnStart = "turn/start",
        TurnInterrupt = "turn/interrupt",
        ModelList = "model/list",
        ConfigMcpServerReload = "config/mcpServer/reload",
        McpServerStatusList = "mcpServerStatus/list",
        McpServerResourceRead = "mcpServer/resource/read",
        McpServerToolCall = "mcpServer/tool/call",
        AccountLoginStart = "account/login/start",
        AccountRateLimitsRead = "account/rateLimits/read",
        ConfigRead = "config/read",
        AccountRead = "account/read",
    }
}

orq_adapter_codex_1::string_enum! {
    /// A client->server notification; any other method is kept in `Unrecognized`.
    pub enum ClientNotificationMethod {
        Initialized = "initialized",
    }
}

orq_adapter_codex_1::string_enum! {
    /// A server->client request; any other method is kept in `Unrecognized`.
    pub enum ServerRequestMethod {
        ItemCommandExecutionRequestApproval = "item/commandExecution/requestApproval",
        ItemFileChangeRequestApproval = "item/fileChange/requestApproval",
        ItemToolRequestUserInput = "item/tool/requestUserInput",
        McpServerElicitationRequest = "mcpServer/elicitation/request",
        ItemPermissionsRequestApproval = "item/permissions/requestApproval",
        ItemToolCall = "item/tool/call",
        AccountChatgptAuthTokensRefresh = "account/chatgptAuthTokens/refresh",
        AttestationGenerate = "attestation/generate",
        CurrentTimeRead = "currentTime/read",
        ApplyPatchApproval = "applyPatchApproval",
        ExecCommandApproval = "execCommandApproval",
    }
}

orq_adapter_codex_1::string_enum! {
    /// A server->client notification; any other method is kept in `Unrecognized`.
    pub enum ServerNotificationMethod {
        Error = "error",
        ThreadStarted = "thread/started",
        ThreadStatusChanged = "thread/status/changed",
        ThreadArchived = "thread/archived",
        ThreadDeleted = "thread/deleted",
        ThreadUnarchived = "thread/unarchived",
        ThreadClosed = "thread/closed",
        ThreadReverted = "thread/reverted",
        SkillsChanged = "skills/changed",
        ThreadNameUpdated = "thread/name/updated",
        ThreadGoalUpdated = "thread/goal/updated",
        ThreadGoalCleared = "thread/goal/cleared",
        ThreadQueueChanged = "thread/queue/changed",
        ProjectChanged = "project/changed",
        ThreadProjectUpdated = "thread/project/updated",
        ThreadEnvironmentConnected = "thread/environment/connected",
        ThreadEnvironmentDisconnected = "thread/environment/disconnected",
        ThreadSettingsUpdated = "thread/settings/updated",
        ThreadTokenUsageUpdated = "thread/tokenUsage/updated",
        TurnStarted = "turn/started",
        HookStarted = "hook/started",
        TurnCompleted = "turn/completed",
        HookCompleted = "hook/completed",
        TurnDiffUpdated = "turn/diff/updated",
        TurnPlanUpdated = "turn/plan/updated",
        ItemStarted = "item/started",
        ItemAutoApprovalReviewStarted = "item/autoApprovalReview/started",
        ItemAutoApprovalReviewCompleted = "item/autoApprovalReview/completed",
        AutoApprovalReviewStrictReviewRequired = "autoApprovalReview/strictReviewRequired",
        ItemCompleted = "item/completed",
        RawResponseItemCompleted = "rawResponseItem/completed",
        RawResponseCompleted = "rawResponse/completed",
        ItemAgentMessageDelta = "item/agentMessage/delta",
        ItemPlanDelta = "item/plan/delta",
        CommandExecOutputDelta = "command/exec/outputDelta",
        ProcessOutputDelta = "process/outputDelta",
        ProcessExited = "process/exited",
        ItemCommandExecutionOutputDelta = "item/commandExecution/outputDelta",
        ItemCommandExecutionTerminalInteraction = "item/commandExecution/terminalInteraction",
        ItemFileChangeOutputDelta = "item/fileChange/outputDelta",
        ItemFileChangePatchUpdated = "item/fileChange/patchUpdated",
        ServerRequestResolved = "serverRequest/resolved",
        ItemMcpToolCallProgress = "item/mcpToolCall/progress",
        McpServerOauthLoginCompleted = "mcpServer/oauthLogin/completed",
        McpServerStartupStatusUpdated = "mcpServer/startupStatus/updated",
        McpServerEventStreamNotification = "mcpServer/event/stream/notification",
        AccountUpdated = "account/updated",
        AccountRateLimitsUpdated = "account/rateLimits/updated",
        AppListUpdated = "app/list/updated",
        RemoteControlStatusChanged = "remoteControl/status/changed",
        ExternalAgentConfigImportProgress = "externalAgentConfig/import/progress",
        ExternalAgentConfigImportCompleted = "externalAgentConfig/import/completed",
        FsChanged = "fs/changed",
        ItemReasoningSummaryTextDelta = "item/reasoning/summaryTextDelta",
        ItemReasoningSummaryPartAdded = "item/reasoning/summaryPartAdded",
        ItemReasoningTextDelta = "item/reasoning/textDelta",
        ThreadCompacted = "thread/compacted",
        ModelRerouted = "model/rerouted",
        ModelVerification = "model/verification",
        ModelProviderAuthRecoveryStarted = "modelProvider/authRecoveryStarted",
        ModelProviderAuthRecoveryCompleted = "modelProvider/authRecoveryCompleted",
        TurnModerationMetadata = "turn/moderationMetadata",
        ModelSafetyBufferingUpdated = "model/safetyBuffering/updated",
        Warning = "warning",
        GuardianWarning = "guardianWarning",
        DeprecationNotice = "deprecationNotice",
        ConfigWarning = "configWarning",
        FuzzyFileSearchSessionUpdated = "fuzzyFileSearch/sessionUpdated",
        FuzzyFileSearchSessionCompleted = "fuzzyFileSearch/sessionCompleted",
        ThreadRealtimeStarted = "thread/realtime/started",
        ThreadRealtimeItemAdded = "thread/realtime/itemAdded",
        ThreadRealtimeItemStarted = "thread/realtime/item/started",
        ThreadRealtimeItemTranscriptDelta = "thread/realtime/item/transcript/delta",
        ThreadRealtimeItemCompleted = "thread/realtime/item/completed",
        ThreadRealtimeTranscriptDelta = "thread/realtime/transcript/delta",
        ThreadRealtimeTranscriptDone = "thread/realtime/transcript/done",
        ThreadRealtimeOutputAudioDelta = "thread/realtime/outputAudio/delta",
        ThreadRealtimeSdp = "thread/realtime/sdp",
        ThreadRealtimeError = "thread/realtime/error",
        ThreadRealtimeClosed = "thread/realtime/closed",
        WindowsWorldWritableWarning = "windows/worldWritableWarning",
        WindowsSandboxSetupCompleted = "windowsSandbox/setupCompleted",
        AccountLoginCompleted = "account/login/completed",
    }
}

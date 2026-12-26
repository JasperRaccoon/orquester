//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/ServerNotificationEnvelope.ts
use serde::{Deserialize, Serialize};
use ::serde_json::Value;
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::{AccountLoginCompletedNotification, CommandExecOutputDeltaNotification, ConfigWarningNotification, ItemGuardianApprovalReviewCompletedNotification, McpServerStatusUpdatedNotification, ModelReroutedNotification, ModelVerificationNotification, ProcessOutputDeltaNotification, ProjectChangedNotification, RawResponseCompletedNotification, RemoteControlStatusChangedNotification};
use orq_adapter_codex_2::agent_host::adapters::codex::generated::protocol::{FuzzyFileSearchSessionCompletedNotification, FuzzyFileSearchSessionUpdatedNotification};
use orq_adapter_codex_2::agent_host::adapters::codex::generated::protocol::v2::{AccountRateLimitsUpdatedNotification, AccountUpdatedNotification, AgentMessageDeltaNotification, AppListUpdatedNotification, AuthRecoveryNotification, CommandExecutionOutputDeltaNotification, ContextCompactedNotification, DeprecationNoticeNotification, EnvironmentConnectionNotification, ErrorNotification, ExternalAgentConfigImportCompletedNotification, ExternalAgentConfigImportProgressNotification, FileChangeOutputDeltaNotification, FileChangePatchUpdatedNotification, FsChangedNotification, GuardianWarningNotification, HookCompletedNotification, HookStartedNotification, ItemCompletedNotification, ItemGuardianApprovalReviewStartedNotification, ItemStartedNotification, McpServerEventStreamNotification, McpServerOauthLoginCompletedNotification, McpToolCallProgressNotification, ModelSafetyBufferingUpdatedNotification, PlanDeltaNotification, ProcessExitedNotification, RawResponseItemCompletedNotification, ReasoningSummaryPartAddedNotification, ReasoningSummaryTextDeltaNotification, ReasoningTextDeltaNotification, ServerRequestResolvedNotification, SkillsChangedNotification, StrictReviewRequiredNotification, TerminalInteractionNotification, ThreadArchivedNotification, ThreadClosedNotification, ThreadDeletedNotification, ThreadGoalClearedNotification, ThreadGoalUpdatedNotification, ThreadNameUpdatedNotification, ThreadProjectUpdatedNotification, ThreadQueueChangedNotification, ThreadRealtimeClosedNotification, ThreadRealtimeErrorNotification, ThreadRealtimeItemAddedNotification, ThreadRealtimeItemCompletedNotification, ThreadRealtimeItemStartedNotification, ThreadRealtimeItemTranscriptDeltaNotification, ThreadRealtimeOutputAudioDeltaNotification, ThreadRealtimeSdpNotification, ThreadRealtimeStartedNotification, ThreadRealtimeTranscriptDeltaNotification, ThreadRealtimeTranscriptDoneNotification, ThreadRevertedNotification, ThreadSettingsUpdatedNotification, ThreadStartedNotification, ThreadStatusChangedNotification, ThreadTokenUsageUpdatedNotification, ThreadUnarchivedNotification, TurnCompletedNotification, TurnDiffUpdatedNotification, TurnModerationMetadataNotification, TurnPlanUpdatedNotification, TurnStartedNotification, WarningNotification, WindowsSandboxSetupCompletedNotification, WindowsWorldWritableWarningNotification};

/// The members of `ServerNotificationEnvelope` that go with its `method`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "method")]
pub enum ServerNotificationEnvelopeMethod {
    #[serde(rename = "error")]
    Error {
        #[serde(default)]
        params: ErrorNotification,
    },
    #[serde(rename = "thread/started")]
    ThreadStarted {
        #[serde(default)]
        params: ThreadStartedNotification,
    },
    #[serde(rename = "thread/status/changed")]
    ThreadStatusChanged {
        #[serde(default)]
        params: ThreadStatusChangedNotification,
    },
    #[serde(rename = "thread/archived")]
    ThreadArchived {
        #[serde(default)]
        params: ThreadArchivedNotification,
    },
    #[serde(rename = "thread/deleted")]
    ThreadDeleted {
        #[serde(default)]
        params: ThreadDeletedNotification,
    },
    #[serde(rename = "thread/unarchived")]
    ThreadUnarchived {
        #[serde(default)]
        params: ThreadUnarchivedNotification,
    },
    #[serde(rename = "thread/closed")]
    ThreadClosed {
        #[serde(default)]
        params: ThreadClosedNotification,
    },
    #[serde(rename = "thread/reverted")]
    ThreadReverted {
        #[serde(default)]
        params: ThreadRevertedNotification,
    },
    #[serde(rename = "skills/changed")]
    SkillsChanged {
        #[serde(default)]
        params: SkillsChangedNotification,
    },
    #[serde(rename = "thread/name/updated")]
    ThreadNameUpdated {
        #[serde(default)]
        params: ThreadNameUpdatedNotification,
    },
    #[serde(rename = "thread/goal/updated")]
    ThreadGoalUpdated {
        #[serde(default)]
        params: ThreadGoalUpdatedNotification,
    },
    #[serde(rename = "thread/goal/cleared")]
    ThreadGoalCleared {
        #[serde(default)]
        params: ThreadGoalClearedNotification,
    },
    #[serde(rename = "thread/queue/changed")]
    ThreadQueueChanged {
        #[serde(default)]
        params: ThreadQueueChangedNotification,
    },
    #[serde(rename = "project/changed")]
    ProjectChanged {
        #[serde(default)]
        params: ProjectChangedNotification,
    },
    #[serde(rename = "thread/project/updated")]
    ThreadProjectUpdated {
        #[serde(default)]
        params: ThreadProjectUpdatedNotification,
    },
    #[serde(rename = "thread/environment/connected")]
    ThreadEnvironmentConnected {
        #[serde(default)]
        params: EnvironmentConnectionNotification,
    },
    #[serde(rename = "thread/environment/disconnected")]
    ThreadEnvironmentDisconnected {
        #[serde(default)]
        params: EnvironmentConnectionNotification,
    },
    #[serde(rename = "thread/settings/updated")]
    ThreadSettingsUpdated {
        #[serde(default)]
        params: ThreadSettingsUpdatedNotification,
    },
    #[serde(rename = "thread/tokenUsage/updated")]
    ThreadTokenUsageUpdated {
        #[serde(default)]
        params: ThreadTokenUsageUpdatedNotification,
    },
    #[serde(rename = "turn/started")]
    TurnStarted {
        #[serde(default)]
        params: TurnStartedNotification,
    },
    #[serde(rename = "hook/started")]
    HookStarted {
        #[serde(default)]
        params: HookStartedNotification,
    },
    #[serde(rename = "turn/completed")]
    TurnCompleted {
        #[serde(default)]
        params: TurnCompletedNotification,
    },
    #[serde(rename = "hook/completed")]
    HookCompleted {
        #[serde(default)]
        params: HookCompletedNotification,
    },
    #[serde(rename = "turn/diff/updated")]
    TurnDiffUpdated {
        #[serde(default)]
        params: TurnDiffUpdatedNotification,
    },
    #[serde(rename = "turn/plan/updated")]
    TurnPlanUpdated {
        #[serde(default)]
        params: TurnPlanUpdatedNotification,
    },
    #[serde(rename = "item/started")]
    ItemStarted {
        #[serde(default)]
        params: ItemStartedNotification,
    },
    #[serde(rename = "item/autoApprovalReview/started")]
    ItemAutoApprovalReviewStarted {
        #[serde(default)]
        params: ItemGuardianApprovalReviewStartedNotification,
    },
    #[serde(rename = "item/autoApprovalReview/completed")]
    ItemAutoApprovalReviewCompleted {
        #[serde(default)]
        params: ItemGuardianApprovalReviewCompletedNotification,
    },
    #[serde(rename = "autoApprovalReview/strictReviewRequired")]
    AutoApprovalReviewStrictReviewRequired {
        #[serde(default)]
        params: StrictReviewRequiredNotification,
    },
    #[serde(rename = "item/completed")]
    ItemCompleted {
        #[serde(default)]
        params: ItemCompletedNotification,
    },
    #[serde(rename = "rawResponseItem/completed")]
    RawResponseItemCompleted {
        #[serde(default)]
        params: RawResponseItemCompletedNotification,
    },
    #[serde(rename = "rawResponse/completed")]
    RawResponseCompleted {
        #[serde(default)]
        params: RawResponseCompletedNotification,
    },
    #[serde(rename = "item/agentMessage/delta")]
    ItemAgentMessageDelta {
        #[serde(default)]
        params: AgentMessageDeltaNotification,
    },
    #[serde(rename = "item/plan/delta")]
    ItemPlanDelta {
        #[serde(default)]
        params: PlanDeltaNotification,
    },
    #[serde(rename = "command/exec/outputDelta")]
    CommandExecOutputDelta {
        #[serde(default)]
        params: CommandExecOutputDeltaNotification,
    },
    #[serde(rename = "process/outputDelta")]
    ProcessOutputDelta {
        #[serde(default)]
        params: ProcessOutputDeltaNotification,
    },
    #[serde(rename = "process/exited")]
    ProcessExited {
        #[serde(default)]
        params: ProcessExitedNotification,
    },
    #[serde(rename = "item/commandExecution/outputDelta")]
    ItemCommandExecutionOutputDelta {
        #[serde(default)]
        params: CommandExecutionOutputDeltaNotification,
    },
    #[serde(rename = "item/commandExecution/terminalInteraction")]
    ItemCommandExecutionTerminalInteraction {
        #[serde(default)]
        params: TerminalInteractionNotification,
    },
    #[serde(rename = "item/fileChange/outputDelta")]
    ItemFileChangeOutputDelta {
        #[serde(default)]
        params: FileChangeOutputDeltaNotification,
    },
    #[serde(rename = "item/fileChange/patchUpdated")]
    ItemFileChangePatchUpdated {
        #[serde(default)]
        params: FileChangePatchUpdatedNotification,
    },
    #[serde(rename = "serverRequest/resolved")]
    ServerRequestResolved {
        #[serde(default)]
        params: ServerRequestResolvedNotification,
    },
    #[serde(rename = "item/mcpToolCall/progress")]
    ItemMcpToolCallProgress {
        #[serde(default)]
        params: McpToolCallProgressNotification,
    },
    #[serde(rename = "mcpServer/oauthLogin/completed")]
    McpServerOauthLoginCompleted {
        #[serde(default)]
        params: McpServerOauthLoginCompletedNotification,
    },
    #[serde(rename = "mcpServer/startupStatus/updated")]
    McpServerStartupStatusUpdated {
        #[serde(default)]
        params: McpServerStatusUpdatedNotification,
    },
    #[serde(rename = "mcpServer/event/stream/notification")]
    McpServerEventStreamNotification {
        #[serde(default)]
        params: McpServerEventStreamNotification,
    },
    #[serde(rename = "account/updated")]
    AccountUpdated {
        #[serde(default)]
        params: AccountUpdatedNotification,
    },
    #[serde(rename = "account/rateLimits/updated")]
    AccountRateLimitsUpdated {
        #[serde(default)]
        params: AccountRateLimitsUpdatedNotification,
    },
    #[serde(rename = "app/list/updated")]
    AppListUpdated {
        #[serde(default)]
        params: AppListUpdatedNotification,
    },
    #[serde(rename = "remoteControl/status/changed")]
    RemoteControlStatusChanged {
        #[serde(default)]
        params: RemoteControlStatusChangedNotification,
    },
    #[serde(rename = "externalAgentConfig/import/progress")]
    ExternalAgentConfigImportProgress {
        #[serde(default)]
        params: ExternalAgentConfigImportProgressNotification,
    },
    #[serde(rename = "externalAgentConfig/import/completed")]
    ExternalAgentConfigImportCompleted {
        #[serde(default)]
        params: ExternalAgentConfigImportCompletedNotification,
    },
    #[serde(rename = "fs/changed")]
    FsChanged {
        #[serde(default)]
        params: FsChangedNotification,
    },
    #[serde(rename = "item/reasoning/summaryTextDelta")]
    ItemReasoningSummaryTextDelta {
        #[serde(default)]
        params: ReasoningSummaryTextDeltaNotification,
    },
    #[serde(rename = "item/reasoning/summaryPartAdded")]
    ItemReasoningSummaryPartAdded {
        #[serde(default)]
        params: ReasoningSummaryPartAddedNotification,
    },
    #[serde(rename = "item/reasoning/textDelta")]
    ItemReasoningTextDelta {
        #[serde(default)]
        params: ReasoningTextDeltaNotification,
    },
    #[serde(rename = "thread/compacted")]
    ThreadCompacted {
        #[serde(default)]
        params: ContextCompactedNotification,
    },
    #[serde(rename = "model/rerouted")]
    ModelRerouted {
        #[serde(default)]
        params: ModelReroutedNotification,
    },
    #[serde(rename = "model/verification")]
    ModelVerification {
        #[serde(default)]
        params: ModelVerificationNotification,
    },
    #[serde(rename = "modelProvider/authRecoveryStarted")]
    ModelProviderAuthRecoveryStarted {
        #[serde(default)]
        params: AuthRecoveryNotification,
    },
    #[serde(rename = "modelProvider/authRecoveryCompleted")]
    ModelProviderAuthRecoveryCompleted {
        #[serde(default)]
        params: AuthRecoveryNotification,
    },
    #[serde(rename = "turn/moderationMetadata")]
    TurnModerationMetadata {
        #[serde(default)]
        params: TurnModerationMetadataNotification,
    },
    #[serde(rename = "model/safetyBuffering/updated")]
    ModelSafetyBufferingUpdated {
        #[serde(default)]
        params: ModelSafetyBufferingUpdatedNotification,
    },
    #[serde(rename = "warning")]
    Warning {
        #[serde(default)]
        params: WarningNotification,
    },
    #[serde(rename = "guardianWarning")]
    GuardianWarning {
        #[serde(default)]
        params: GuardianWarningNotification,
    },
    #[serde(rename = "deprecationNotice")]
    DeprecationNotice {
        #[serde(default)]
        params: DeprecationNoticeNotification,
    },
    #[serde(rename = "configWarning")]
    ConfigWarning {
        #[serde(default)]
        params: ConfigWarningNotification,
    },
    #[serde(rename = "fuzzyFileSearch/sessionUpdated")]
    FuzzyFileSearchSessionUpdated {
        #[serde(default)]
        params: FuzzyFileSearchSessionUpdatedNotification,
    },
    #[serde(rename = "fuzzyFileSearch/sessionCompleted")]
    FuzzyFileSearchSessionCompleted {
        #[serde(default)]
        params: FuzzyFileSearchSessionCompletedNotification,
    },
    #[serde(rename = "thread/realtime/started")]
    ThreadRealtimeStarted {
        #[serde(default)]
        params: ThreadRealtimeStartedNotification,
    },
    #[serde(rename = "thread/realtime/itemAdded")]
    ThreadRealtimeItemAdded {
        #[serde(default)]
        params: ThreadRealtimeItemAddedNotification,
    },
    #[serde(rename = "thread/realtime/item/started")]
    ThreadRealtimeItemStarted {
        #[serde(default)]
        params: ThreadRealtimeItemStartedNotification,
    },
    #[serde(rename = "thread/realtime/item/transcript/delta")]
    ThreadRealtimeItemTranscriptDelta {
        #[serde(default)]
        params: ThreadRealtimeItemTranscriptDeltaNotification,
    },
    #[serde(rename = "thread/realtime/item/completed")]
    ThreadRealtimeItemCompleted {
        #[serde(default)]
        params: ThreadRealtimeItemCompletedNotification,
    },
    #[serde(rename = "thread/realtime/transcript/delta")]
    ThreadRealtimeTranscriptDelta {
        #[serde(default)]
        params: ThreadRealtimeTranscriptDeltaNotification,
    },
    #[serde(rename = "thread/realtime/transcript/done")]
    ThreadRealtimeTranscriptDone {
        #[serde(default)]
        params: ThreadRealtimeTranscriptDoneNotification,
    },
    #[serde(rename = "thread/realtime/outputAudio/delta")]
    ThreadRealtimeOutputAudioDelta {
        #[serde(default)]
        params: ThreadRealtimeOutputAudioDeltaNotification,
    },
    #[serde(rename = "thread/realtime/sdp")]
    ThreadRealtimeSdp {
        #[serde(default)]
        params: ThreadRealtimeSdpNotification,
    },
    #[serde(rename = "thread/realtime/error")]
    ThreadRealtimeError {
        #[serde(default)]
        params: ThreadRealtimeErrorNotification,
    },
    #[serde(rename = "thread/realtime/closed")]
    ThreadRealtimeClosed {
        #[serde(default)]
        params: ThreadRealtimeClosedNotification,
    },
    #[serde(rename = "windows/worldWritableWarning")]
    WindowsWorldWritableWarning {
        #[serde(default)]
        params: WindowsWorldWritableWarningNotification,
    },
    #[serde(rename = "windowsSandbox/setupCompleted")]
    WindowsSandboxSetupCompleted {
        #[serde(default)]
        params: WindowsSandboxSetupCompletedNotification,
    },
    #[serde(rename = "account/login/completed")]
    AccountLoginCompleted {
        #[serde(default)]
        params: AccountLoginCompletedNotification,
    },
    /// A `method` this build does not know, or a member that does not read as its own: the object as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl Default for ServerNotificationEnvelopeMethod {
    fn default() -> Self {
        Self::Unrecognized(Value::Object(Default::default()))
    }
}

/// Server notification envelope sent over app-server transports.
///
/// `emitted_at_ms` records when app-server emitted the notification, before it
/// is fanned out to individual connections.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ServerNotificationEnvelope {
    /// Unix timestamp (in milliseconds) when app-server emitted this notification.
    ///
    /// Optional so clients can decode notifications from older app-server
    /// versions. Current app-server versions always populate it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub emitted_at_ms: Option<i64>,
    #[serde(flatten)]
    pub method: ServerNotificationEnvelopeMethod,
}

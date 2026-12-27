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
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ErrorNotification,
    },
    #[serde(rename = "thread/started")]
    ThreadStarted {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadStartedNotification,
    },
    #[serde(rename = "thread/status/changed")]
    ThreadStatusChanged {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadStatusChangedNotification,
    },
    #[serde(rename = "thread/archived")]
    ThreadArchived {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadArchivedNotification,
    },
    #[serde(rename = "thread/deleted")]
    ThreadDeleted {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadDeletedNotification,
    },
    #[serde(rename = "thread/unarchived")]
    ThreadUnarchived {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadUnarchivedNotification,
    },
    #[serde(rename = "thread/closed")]
    ThreadClosed {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadClosedNotification,
    },
    #[serde(rename = "thread/reverted")]
    ThreadReverted {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadRevertedNotification,
    },
    #[serde(rename = "skills/changed")]
    SkillsChanged {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: SkillsChangedNotification,
    },
    #[serde(rename = "thread/name/updated")]
    ThreadNameUpdated {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadNameUpdatedNotification,
    },
    #[serde(rename = "thread/goal/updated")]
    ThreadGoalUpdated {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadGoalUpdatedNotification,
    },
    #[serde(rename = "thread/goal/cleared")]
    ThreadGoalCleared {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadGoalClearedNotification,
    },
    #[serde(rename = "thread/queue/changed")]
    ThreadQueueChanged {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadQueueChangedNotification,
    },
    #[serde(rename = "project/changed")]
    ProjectChanged {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ProjectChangedNotification,
    },
    #[serde(rename = "thread/project/updated")]
    ThreadProjectUpdated {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadProjectUpdatedNotification,
    },
    #[serde(rename = "thread/environment/connected")]
    ThreadEnvironmentConnected {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: EnvironmentConnectionNotification,
    },
    #[serde(rename = "thread/environment/disconnected")]
    ThreadEnvironmentDisconnected {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: EnvironmentConnectionNotification,
    },
    #[serde(rename = "thread/settings/updated")]
    ThreadSettingsUpdated {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadSettingsUpdatedNotification,
    },
    #[serde(rename = "thread/tokenUsage/updated")]
    ThreadTokenUsageUpdated {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadTokenUsageUpdatedNotification,
    },
    #[serde(rename = "turn/started")]
    TurnStarted {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: TurnStartedNotification,
    },
    #[serde(rename = "hook/started")]
    HookStarted {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: HookStartedNotification,
    },
    #[serde(rename = "turn/completed")]
    TurnCompleted {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: TurnCompletedNotification,
    },
    #[serde(rename = "hook/completed")]
    HookCompleted {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: HookCompletedNotification,
    },
    #[serde(rename = "turn/diff/updated")]
    TurnDiffUpdated {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: TurnDiffUpdatedNotification,
    },
    #[serde(rename = "turn/plan/updated")]
    TurnPlanUpdated {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: TurnPlanUpdatedNotification,
    },
    #[serde(rename = "item/started")]
    ItemStarted {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ItemStartedNotification,
    },
    #[serde(rename = "item/autoApprovalReview/started")]
    ItemAutoApprovalReviewStarted {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ItemGuardianApprovalReviewStartedNotification,
    },
    #[serde(rename = "item/autoApprovalReview/completed")]
    ItemAutoApprovalReviewCompleted {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ItemGuardianApprovalReviewCompletedNotification,
    },
    #[serde(rename = "autoApprovalReview/strictReviewRequired")]
    AutoApprovalReviewStrictReviewRequired {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: StrictReviewRequiredNotification,
    },
    #[serde(rename = "item/completed")]
    ItemCompleted {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ItemCompletedNotification,
    },
    #[serde(rename = "rawResponseItem/completed")]
    RawResponseItemCompleted {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: RawResponseItemCompletedNotification,
    },
    #[serde(rename = "rawResponse/completed")]
    RawResponseCompleted {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: RawResponseCompletedNotification,
    },
    #[serde(rename = "item/agentMessage/delta")]
    ItemAgentMessageDelta {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: AgentMessageDeltaNotification,
    },
    #[serde(rename = "item/plan/delta")]
    ItemPlanDelta {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: PlanDeltaNotification,
    },
    #[serde(rename = "command/exec/outputDelta")]
    CommandExecOutputDelta {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: CommandExecOutputDeltaNotification,
    },
    #[serde(rename = "process/outputDelta")]
    ProcessOutputDelta {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ProcessOutputDeltaNotification,
    },
    #[serde(rename = "process/exited")]
    ProcessExited {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ProcessExitedNotification,
    },
    #[serde(rename = "item/commandExecution/outputDelta")]
    ItemCommandExecutionOutputDelta {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: CommandExecutionOutputDeltaNotification,
    },
    #[serde(rename = "item/commandExecution/terminalInteraction")]
    ItemCommandExecutionTerminalInteraction {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: TerminalInteractionNotification,
    },
    #[serde(rename = "item/fileChange/outputDelta")]
    ItemFileChangeOutputDelta {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: FileChangeOutputDeltaNotification,
    },
    #[serde(rename = "item/fileChange/patchUpdated")]
    ItemFileChangePatchUpdated {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: FileChangePatchUpdatedNotification,
    },
    #[serde(rename = "serverRequest/resolved")]
    ServerRequestResolved {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ServerRequestResolvedNotification,
    },
    #[serde(rename = "item/mcpToolCall/progress")]
    ItemMcpToolCallProgress {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: McpToolCallProgressNotification,
    },
    #[serde(rename = "mcpServer/oauthLogin/completed")]
    McpServerOauthLoginCompleted {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: McpServerOauthLoginCompletedNotification,
    },
    #[serde(rename = "mcpServer/startupStatus/updated")]
    McpServerStartupStatusUpdated {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: McpServerStatusUpdatedNotification,
    },
    #[serde(rename = "mcpServer/event/stream/notification")]
    McpServerEventStreamNotification {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: McpServerEventStreamNotification,
    },
    #[serde(rename = "account/updated")]
    AccountUpdated {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: AccountUpdatedNotification,
    },
    #[serde(rename = "account/rateLimits/updated")]
    AccountRateLimitsUpdated {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: AccountRateLimitsUpdatedNotification,
    },
    #[serde(rename = "app/list/updated")]
    AppListUpdated {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: AppListUpdatedNotification,
    },
    #[serde(rename = "remoteControl/status/changed")]
    RemoteControlStatusChanged {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: RemoteControlStatusChangedNotification,
    },
    #[serde(rename = "externalAgentConfig/import/progress")]
    ExternalAgentConfigImportProgress {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ExternalAgentConfigImportProgressNotification,
    },
    #[serde(rename = "externalAgentConfig/import/completed")]
    ExternalAgentConfigImportCompleted {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ExternalAgentConfigImportCompletedNotification,
    },
    #[serde(rename = "fs/changed")]
    FsChanged {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: FsChangedNotification,
    },
    #[serde(rename = "item/reasoning/summaryTextDelta")]
    ItemReasoningSummaryTextDelta {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ReasoningSummaryTextDeltaNotification,
    },
    #[serde(rename = "item/reasoning/summaryPartAdded")]
    ItemReasoningSummaryPartAdded {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ReasoningSummaryPartAddedNotification,
    },
    #[serde(rename = "item/reasoning/textDelta")]
    ItemReasoningTextDelta {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ReasoningTextDeltaNotification,
    },
    #[serde(rename = "thread/compacted")]
    ThreadCompacted {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ContextCompactedNotification,
    },
    #[serde(rename = "model/rerouted")]
    ModelRerouted {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ModelReroutedNotification,
    },
    #[serde(rename = "model/verification")]
    ModelVerification {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ModelVerificationNotification,
    },
    #[serde(rename = "modelProvider/authRecoveryStarted")]
    ModelProviderAuthRecoveryStarted {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: AuthRecoveryNotification,
    },
    #[serde(rename = "modelProvider/authRecoveryCompleted")]
    ModelProviderAuthRecoveryCompleted {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: AuthRecoveryNotification,
    },
    #[serde(rename = "turn/moderationMetadata")]
    TurnModerationMetadata {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: TurnModerationMetadataNotification,
    },
    #[serde(rename = "model/safetyBuffering/updated")]
    ModelSafetyBufferingUpdated {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ModelSafetyBufferingUpdatedNotification,
    },
    #[serde(rename = "warning")]
    Warning {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: WarningNotification,
    },
    #[serde(rename = "guardianWarning")]
    GuardianWarning {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: GuardianWarningNotification,
    },
    #[serde(rename = "deprecationNotice")]
    DeprecationNotice {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: DeprecationNoticeNotification,
    },
    #[serde(rename = "configWarning")]
    ConfigWarning {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ConfigWarningNotification,
    },
    #[serde(rename = "fuzzyFileSearch/sessionUpdated")]
    FuzzyFileSearchSessionUpdated {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: FuzzyFileSearchSessionUpdatedNotification,
    },
    #[serde(rename = "fuzzyFileSearch/sessionCompleted")]
    FuzzyFileSearchSessionCompleted {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: FuzzyFileSearchSessionCompletedNotification,
    },
    #[serde(rename = "thread/realtime/started")]
    ThreadRealtimeStarted {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadRealtimeStartedNotification,
    },
    #[serde(rename = "thread/realtime/itemAdded")]
    ThreadRealtimeItemAdded {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadRealtimeItemAddedNotification,
    },
    #[serde(rename = "thread/realtime/item/started")]
    ThreadRealtimeItemStarted {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadRealtimeItemStartedNotification,
    },
    #[serde(rename = "thread/realtime/item/transcript/delta")]
    ThreadRealtimeItemTranscriptDelta {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadRealtimeItemTranscriptDeltaNotification,
    },
    #[serde(rename = "thread/realtime/item/completed")]
    ThreadRealtimeItemCompleted {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadRealtimeItemCompletedNotification,
    },
    #[serde(rename = "thread/realtime/transcript/delta")]
    ThreadRealtimeTranscriptDelta {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadRealtimeTranscriptDeltaNotification,
    },
    #[serde(rename = "thread/realtime/transcript/done")]
    ThreadRealtimeTranscriptDone {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadRealtimeTranscriptDoneNotification,
    },
    #[serde(rename = "thread/realtime/outputAudio/delta")]
    ThreadRealtimeOutputAudioDelta {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadRealtimeOutputAudioDeltaNotification,
    },
    #[serde(rename = "thread/realtime/sdp")]
    ThreadRealtimeSdp {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadRealtimeSdpNotification,
    },
    #[serde(rename = "thread/realtime/error")]
    ThreadRealtimeError {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadRealtimeErrorNotification,
    },
    #[serde(rename = "thread/realtime/closed")]
    ThreadRealtimeClosed {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadRealtimeClosedNotification,
    },
    #[serde(rename = "windows/worldWritableWarning")]
    WindowsWorldWritableWarning {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: WindowsWorldWritableWarningNotification,
    },
    #[serde(rename = "windowsSandbox/setupCompleted")]
    WindowsSandboxSetupCompleted {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: WindowsSandboxSetupCompletedNotification,
    },
    #[serde(rename = "account/login/completed")]
    AccountLoginCompleted {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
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
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field", skip_serializing_if = "Option::is_none")]
    pub emitted_at_ms: Option<i64>,
    #[serde(flatten)]
    pub method: ServerNotificationEnvelopeMethod,
}

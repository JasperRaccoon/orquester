//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/ClientRequest.ts
use serde::{Deserialize, Serialize};
use ::serde_json::Value;
use crate::agent_host::adapters::codex::generated::protocol::v2::{RemoteControlDisableParams, RemoteControlEnableParams};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::{InitializeParams, RequestId};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::{CommandExecParams, ConfigValueWriteParams, ExternalAgentConfigImportHistoryRecordParams, ListMcpServerStatusParams, LoginAccountParams, McpServerOauthLoginParams, PluginListParams, PluginSearchParams, PluginShareUpdateTargetsParams, ProcessSpawnParams, ProjectListParams, ReviewStartParams, SendAddCreditsNudgeEmailParams, ThreadForkParams, ThreadGoalSetParams, ThreadListParams, ThreadMemoryModeSetParams, ThreadMetadataUpdateParams, ThreadRealtimeAppendAudioParams, ThreadRealtimeAppendTextParams, ThreadRealtimeStartParams, ThreadResumeParams, ThreadSearchParams, ThreadSectionUpdateParams, ThreadStartParams, TurnStartParams};
use orq_adapter_codex_2::agent_host::adapters::codex::generated::protocol::{FuzzyFileSearchParams, FuzzyFileSearchSessionStartParams, FuzzyFileSearchSessionStopParams, FuzzyFileSearchSessionUpdateParams, GetAuthStatusParams, GetConversationSummaryParams, GitDiffToRemoteParams};
use orq_adapter_codex_2::agent_host::adapters::codex::generated::protocol::v2::{AppsInstalledParams, AppsListParams, AppsReadParams, BedrockDiscoverParams, BedrockSetupParams, CancelLoginAccountParams, CollaborationModeListParams, CommandExecResizeParams, CommandExecTerminateParams, CommandExecWriteParams, ConfigBatchWriteParams, ConfigReadParams, ConsumeAccountRateLimitResetCreditParams, EnvironmentAddParams, EnvironmentInfoParams, EnvironmentStatusParams, ExperimentalFeatureEnablementSetParams, ExperimentalFeatureListParams, ExternalAgentConfigDetectParams, ExternalAgentConfigImportParams, FeedbackUploadParams, FsCopyParams, FsCreateDirectoryParams, FsGetMetadataParams, FsReadDirectoryParams, FsReadFileParams, FsRemoveParams, FsUnwatchParams, FsWatchParams, FsWriteFileParams, GetAccountParams, GetAccountRateLimitsParams, GetAccountTokenUsageParams, HooksListParams, MarketplaceAddParams, MarketplaceRemoveParams, MarketplaceUpgradeParams, McpResourceReadParams, McpServerEventStreamStartParams, McpServerEventStreamStopParams, McpServerToolCallParams, MockExperimentalMethodParams, ModelListParams, ModelProviderCapabilitiesReadParams, PermissionProfileListParams, PluginInstallParams, PluginInstalledParams, PluginReadParams, PluginReconcileParams, PluginShareCheckoutParams, PluginShareDeleteParams, PluginShareListParams, PluginShareSaveParams, PluginSkillReadParams, PluginUninstallParams, ProcessKillParams, ProcessResizePtyParams, ProcessWriteStdinParams, ProjectCreateParams, ProjectDeleteParams, ProjectImportParams, ProjectMoveParams, ProjectReadParams, ProjectUpdateParams, RemoteControlClientsListParams, RemoteControlClientsRevokeParams, RemoteControlPairingStartParams, RemoteControlPairingStatusParams, ServerDiagnosticsParams, SkillsConfigWriteParams, SkillsExtraRootsSetParams, SkillsListParams, ThreadApproveGuardianDeniedActionParams, ThreadArchiveParams, ThreadBackgroundTerminalsCleanParams, ThreadBackgroundTerminalsListParams, ThreadBackgroundTerminalsTerminateParams, ThreadCompactStartParams, ThreadDecrementElicitationParams, ThreadDeleteParams, ThreadGoalClearParams, ThreadGoalGetParams, ThreadIncrementElicitationParams, ThreadInjectItemsParams, ThreadItemsListParams, ThreadLoadedListParams, ThreadQueueAddParams, ThreadQueueDeleteParams, ThreadQueueListParams, ThreadQueueReorderParams, ThreadQueueStartParams, ThreadQueueUpdateParams, ThreadReadParams, ThreadRealtimeAppendSpeechParams, ThreadRealtimeListVoicesParams, ThreadRealtimeStopParams, ThreadRevertParams, ThreadRollbackParams, ThreadSearchOccurrencesParams, ThreadSectionCreateParams, ThreadSectionDeleteParams, ThreadSectionListParams, ThreadSectionMoveParams, ThreadSetNameParams, ThreadSettingsUpdateParams, ThreadShellCommandParams, ThreadTimelineListParams, ThreadTurnsListParams, ThreadUnarchiveParams, ThreadUnsubscribeParams, TurnInterruptParams, TurnSettingsUpdateParams, TurnSteerParams, UserVerificationDeleteParams, UserVerificationEnrollParams, UserVerificationStatusParams, UserVerificationVerifyParams, WindowsSandboxSetupStartParams};

/// Request from the client to the server.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "method")]
pub enum ClientRequest {
    #[serde(rename = "initialize")]
    Initialize {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: InitializeParams,
    },
    #[serde(rename = "server/diagnostics")]
    ServerDiagnostics {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ServerDiagnosticsParams,
    },
    #[serde(rename = "userVerification/status")]
    UserVerificationStatus {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: UserVerificationStatusParams,
    },
    #[serde(rename = "userVerification/enroll")]
    UserVerificationEnroll {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: UserVerificationEnrollParams,
    },
    #[serde(rename = "userVerification/delete")]
    UserVerificationDelete {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: UserVerificationDeleteParams,
    },
    #[serde(rename = "userVerification/verify")]
    UserVerificationVerify {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: UserVerificationVerifyParams,
    },
    #[serde(rename = "thread/start")]
    ThreadStart {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadStartParams,
    },
    #[serde(rename = "thread/resume")]
    ThreadResume {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadResumeParams,
    },
    #[serde(rename = "thread/fork")]
    ThreadFork {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadForkParams,
    },
    #[serde(rename = "thread/archive")]
    ThreadArchive {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadArchiveParams,
    },
    #[serde(rename = "thread/delete")]
    ThreadDelete {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadDeleteParams,
    },
    #[serde(rename = "thread/unsubscribe")]
    ThreadUnsubscribe {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadUnsubscribeParams,
    },
    #[serde(rename = "thread/increment_elicitation")]
    ThreadIncrementElicitation {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadIncrementElicitationParams,
    },
    #[serde(rename = "thread/decrement_elicitation")]
    ThreadDecrementElicitation {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadDecrementElicitationParams,
    },
    #[serde(rename = "thread/name/set")]
    ThreadNameSet {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadSetNameParams,
    },
    #[serde(rename = "thread/goal/set")]
    ThreadGoalSet {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadGoalSetParams,
    },
    #[serde(rename = "thread/goal/get")]
    ThreadGoalGet {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadGoalGetParams,
    },
    #[serde(rename = "thread/goal/clear")]
    ThreadGoalClear {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadGoalClearParams,
    },
    #[serde(rename = "thread/queue/add")]
    ThreadQueueAdd {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadQueueAddParams,
    },
    #[serde(rename = "thread/queue/list")]
    ThreadQueueList {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadQueueListParams,
    },
    #[serde(rename = "thread/queue/update")]
    ThreadQueueUpdate {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadQueueUpdateParams,
    },
    #[serde(rename = "thread/queue/delete")]
    ThreadQueueDelete {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadQueueDeleteParams,
    },
    #[serde(rename = "thread/queue/reorder")]
    ThreadQueueReorder {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadQueueReorderParams,
    },
    #[serde(rename = "thread/queue/start")]
    ThreadQueueStart {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadQueueStartParams,
    },
    #[serde(rename = "thread/metadata/update")]
    ThreadMetadataUpdate {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadMetadataUpdateParams,
    },
    #[serde(rename = "thread/section/move")]
    ThreadSectionMove {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadSectionMoveParams,
    },
    #[serde(rename = "thread/settings/update")]
    ThreadSettingsUpdate {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadSettingsUpdateParams,
    },
    #[serde(rename = "thread/memoryMode/set")]
    ThreadMemoryModeSet {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadMemoryModeSetParams,
    },
    #[serde(rename = "memory/reset")]
    MemoryReset {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
    },
    #[serde(rename = "thread/unarchive")]
    ThreadUnarchive {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadUnarchiveParams,
    },
    #[serde(rename = "thread/compact/start")]
    ThreadCompactStart {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadCompactStartParams,
    },
    #[serde(rename = "thread/shellCommand")]
    ThreadShellCommand {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadShellCommandParams,
    },
    #[serde(rename = "thread/approveGuardianDeniedAction")]
    ThreadApproveGuardianDeniedAction {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadApproveGuardianDeniedActionParams,
    },
    #[serde(rename = "thread/backgroundTerminals/clean")]
    ThreadBackgroundTerminalsClean {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadBackgroundTerminalsCleanParams,
    },
    #[serde(rename = "thread/backgroundTerminals/list")]
    ThreadBackgroundTerminalsList {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadBackgroundTerminalsListParams,
    },
    #[serde(rename = "thread/backgroundTerminals/terminate")]
    ThreadBackgroundTerminalsTerminate {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadBackgroundTerminalsTerminateParams,
    },
    #[serde(rename = "thread/rollback")]
    ThreadRollback {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadRollbackParams,
    },
    #[serde(rename = "thread/revert")]
    ThreadRevert {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadRevertParams,
    },
    #[serde(rename = "thread/list")]
    ThreadList {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadListParams,
    },
    #[serde(rename = "project/list")]
    ProjectList {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ProjectListParams,
    },
    #[serde(rename = "project/read")]
    ProjectRead {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ProjectReadParams,
    },
    #[serde(rename = "project/create")]
    ProjectCreate {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ProjectCreateParams,
    },
    #[serde(rename = "project/import")]
    ProjectImport {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ProjectImportParams,
    },
    #[serde(rename = "project/update")]
    ProjectUpdate {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ProjectUpdateParams,
    },
    #[serde(rename = "project/move")]
    ProjectMove {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ProjectMoveParams,
    },
    #[serde(rename = "project/delete")]
    ProjectDelete {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ProjectDeleteParams,
    },
    #[serde(rename = "threadSection/list")]
    ThreadSectionList {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadSectionListParams,
    },
    #[serde(rename = "threadSection/create")]
    ThreadSectionCreate {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadSectionCreateParams,
    },
    #[serde(rename = "threadSection/update")]
    ThreadSectionUpdate {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadSectionUpdateParams,
    },
    #[serde(rename = "threadSection/delete")]
    ThreadSectionDelete {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadSectionDeleteParams,
    },
    #[serde(rename = "thread/search")]
    ThreadSearch {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadSearchParams,
    },
    #[serde(rename = "thread/searchOccurrences")]
    ThreadSearchOccurrences {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadSearchOccurrencesParams,
    },
    #[serde(rename = "thread/loaded/list")]
    ThreadLoadedList {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadLoadedListParams,
    },
    #[serde(rename = "thread/read")]
    ThreadRead {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadReadParams,
    },
    #[serde(rename = "thread/turns/list")]
    ThreadTurnsList {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadTurnsListParams,
    },
    #[serde(rename = "thread/items/list")]
    ThreadItemsList {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadItemsListParams,
    },
    #[serde(rename = "thread/inject_items")]
    ThreadInjectItems {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadInjectItemsParams,
    },
    #[serde(rename = "skills/list")]
    SkillsList {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: SkillsListParams,
    },
    #[serde(rename = "skills/extraRoots/set")]
    SkillsExtraRootsSet {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: SkillsExtraRootsSetParams,
    },
    #[serde(rename = "hooks/list")]
    HooksList {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: HooksListParams,
    },
    #[serde(rename = "marketplace/add")]
    MarketplaceAdd {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: MarketplaceAddParams,
    },
    #[serde(rename = "marketplace/remove")]
    MarketplaceRemove {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: MarketplaceRemoveParams,
    },
    #[serde(rename = "marketplace/upgrade")]
    MarketplaceUpgrade {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: MarketplaceUpgradeParams,
    },
    #[serde(rename = "plugin/list")]
    PluginList {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: PluginListParams,
    },
    #[serde(rename = "plugin/search")]
    PluginSearch {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: PluginSearchParams,
    },
    #[serde(rename = "plugin/installed")]
    PluginInstalled {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: PluginInstalledParams,
    },
    #[serde(rename = "plugin/reconcile")]
    PluginReconcile {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: PluginReconcileParams,
    },
    #[serde(rename = "plugin/read")]
    PluginRead {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: PluginReadParams,
    },
    #[serde(rename = "plugin/skill/read")]
    PluginSkillRead {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: PluginSkillReadParams,
    },
    #[serde(rename = "plugin/share/save")]
    PluginShareSave {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: PluginShareSaveParams,
    },
    #[serde(rename = "plugin/share/updateTargets")]
    PluginShareUpdateTargets {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: PluginShareUpdateTargetsParams,
    },
    #[serde(rename = "plugin/share/list")]
    PluginShareList {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: PluginShareListParams,
    },
    #[serde(rename = "plugin/share/checkout")]
    PluginShareCheckout {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: PluginShareCheckoutParams,
    },
    #[serde(rename = "plugin/share/delete")]
    PluginShareDelete {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: PluginShareDeleteParams,
    },
    #[serde(rename = "app/read")]
    AppRead {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: AppsReadParams,
    },
    #[serde(rename = "app/list")]
    AppList {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: AppsListParams,
    },
    #[serde(rename = "app/installed")]
    AppInstalled {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: AppsInstalledParams,
    },
    #[serde(rename = "fs/readFile")]
    FsReadFile {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: FsReadFileParams,
    },
    #[serde(rename = "fs/writeFile")]
    FsWriteFile {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: FsWriteFileParams,
    },
    #[serde(rename = "fs/createDirectory")]
    FsCreateDirectory {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: FsCreateDirectoryParams,
    },
    #[serde(rename = "fs/getMetadata")]
    FsGetMetadata {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: FsGetMetadataParams,
    },
    #[serde(rename = "fs/readDirectory")]
    FsReadDirectory {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: FsReadDirectoryParams,
    },
    #[serde(rename = "fs/remove")]
    FsRemove {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: FsRemoveParams,
    },
    #[serde(rename = "fs/copy")]
    FsCopy {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: FsCopyParams,
    },
    #[serde(rename = "fs/watch")]
    FsWatch {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: FsWatchParams,
    },
    #[serde(rename = "fs/unwatch")]
    FsUnwatch {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: FsUnwatchParams,
    },
    #[serde(rename = "skills/config/write")]
    SkillsConfigWrite {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: SkillsConfigWriteParams,
    },
    #[serde(rename = "plugin/install")]
    PluginInstall {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: PluginInstallParams,
    },
    #[serde(rename = "plugin/uninstall")]
    PluginUninstall {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: PluginUninstallParams,
    },
    #[serde(rename = "turn/start")]
    TurnStart {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: TurnStartParams,
    },
    #[serde(rename = "turn/settings/update")]
    TurnSettingsUpdate {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: TurnSettingsUpdateParams,
    },
    #[serde(rename = "turn/steer")]
    TurnSteer {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: TurnSteerParams,
    },
    #[serde(rename = "turn/interrupt")]
    TurnInterrupt {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: TurnInterruptParams,
    },
    #[serde(rename = "thread/realtime/start")]
    ThreadRealtimeStart {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadRealtimeStartParams,
    },
    #[serde(rename = "thread/realtime/appendAudio")]
    ThreadRealtimeAppendAudio {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadRealtimeAppendAudioParams,
    },
    #[serde(rename = "thread/realtime/appendText")]
    ThreadRealtimeAppendText {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadRealtimeAppendTextParams,
    },
    #[serde(rename = "thread/realtime/appendSpeech")]
    ThreadRealtimeAppendSpeech {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadRealtimeAppendSpeechParams,
    },
    #[serde(rename = "thread/realtime/stop")]
    ThreadRealtimeStop {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadRealtimeStopParams,
    },
    #[serde(rename = "thread/timeline/list")]
    ThreadTimelineList {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadTimelineListParams,
    },
    #[serde(rename = "thread/realtime/listVoices")]
    ThreadRealtimeListVoices {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ThreadRealtimeListVoicesParams,
    },
    #[serde(rename = "review/start")]
    ReviewStart {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ReviewStartParams,
    },
    #[serde(rename = "model/list")]
    ModelList {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ModelListParams,
    },
    #[serde(rename = "modelProvider/capabilities/read")]
    ModelProviderCapabilitiesRead {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ModelProviderCapabilitiesReadParams,
    },
    #[serde(rename = "experimentalFeature/list")]
    ExperimentalFeatureList {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ExperimentalFeatureListParams,
    },
    #[serde(rename = "permissionProfile/list")]
    PermissionProfileList {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: PermissionProfileListParams,
    },
    #[serde(rename = "experimentalFeature/enablement/set")]
    ExperimentalFeatureEnablementSet {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ExperimentalFeatureEnablementSetParams,
    },
    #[serde(rename = "remoteControl/enable")]
    RemoteControlEnable {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: Option<RemoteControlEnableParams>,
    },
    #[serde(rename = "remoteControl/disable")]
    RemoteControlDisable {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: Option<RemoteControlDisableParams>,
    },
    #[serde(rename = "remoteControl/status/read")]
    RemoteControlStatusRead {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
    },
    #[serde(rename = "remoteControl/pairing/start")]
    RemoteControlPairingStart {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: RemoteControlPairingStartParams,
    },
    #[serde(rename = "remoteControl/pairing/status")]
    RemoteControlPairingStatus {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: RemoteControlPairingStatusParams,
    },
    #[serde(rename = "remoteControl/client/list")]
    RemoteControlClientList {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: RemoteControlClientsListParams,
    },
    #[serde(rename = "remoteControl/client/revoke")]
    RemoteControlClientRevoke {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: RemoteControlClientsRevokeParams,
    },
    #[serde(rename = "collaborationMode/list")]
    CollaborationModeList {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: CollaborationModeListParams,
    },
    #[serde(rename = "mock/experimentalMethod")]
    MockExperimentalMethod {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: MockExperimentalMethodParams,
    },
    #[serde(rename = "environment/add")]
    EnvironmentAdd {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: EnvironmentAddParams,
    },
    #[serde(rename = "environment/info")]
    EnvironmentInfo {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: EnvironmentInfoParams,
    },
    #[serde(rename = "environment/status")]
    EnvironmentStatus {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: EnvironmentStatusParams,
    },
    #[serde(rename = "mcpServer/oauth/login")]
    McpServerOauthLogin {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: McpServerOauthLoginParams,
    },
    #[serde(rename = "config/mcpServer/reload")]
    ConfigMcpServerReload {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
    },
    #[serde(rename = "mcpServerStatus/list")]
    McpServerStatusList {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ListMcpServerStatusParams,
    },
    #[serde(rename = "mcpServer/resource/read")]
    McpServerResourceRead {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: McpResourceReadParams,
    },
    #[serde(rename = "mcpServer/event/stream/start")]
    McpServerEventStreamStart {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: McpServerEventStreamStartParams,
    },
    #[serde(rename = "mcpServer/event/stream/stop")]
    McpServerEventStreamStop {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: McpServerEventStreamStopParams,
    },
    #[serde(rename = "mcpServer/tool/call")]
    McpServerToolCall {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: McpServerToolCallParams,
    },
    #[serde(rename = "windowsSandbox/setupStart")]
    WindowsSandboxSetupStart {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: WindowsSandboxSetupStartParams,
    },
    #[serde(rename = "windowsSandbox/readiness")]
    WindowsSandboxReadiness {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
    },
    #[serde(rename = "account/login/start")]
    AccountLoginStart {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: LoginAccountParams,
    },
    #[serde(rename = "account/bedrock/discover")]
    AccountBedrockDiscover {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: BedrockDiscoverParams,
    },
    #[serde(rename = "account/bedrock/setup")]
    AccountBedrockSetup {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: BedrockSetupParams,
    },
    #[serde(rename = "account/login/cancel")]
    AccountLoginCancel {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: CancelLoginAccountParams,
    },
    #[serde(rename = "account/logout")]
    AccountLogout {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
    },
    #[serde(rename = "account/rateLimits/read")]
    AccountRateLimitsRead {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field", skip_serializing_if = "Option::is_none")]
        params: Option<GetAccountRateLimitsParams>,
    },
    #[serde(rename = "account/rateLimitResetCredit/consume")]
    AccountRateLimitResetCreditConsume {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ConsumeAccountRateLimitResetCreditParams,
    },
    #[serde(rename = "account/usage/read")]
    AccountUsageRead {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field", skip_serializing_if = "Option::is_none")]
        params: Option<GetAccountTokenUsageParams>,
    },
    #[serde(rename = "account/workspaceMessages/read")]
    AccountWorkspaceMessagesRead {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
    },
    #[serde(rename = "account/sendAddCreditsNudgeEmail")]
    AccountSendAddCreditsNudgeEmail {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: SendAddCreditsNudgeEmailParams,
    },
    #[serde(rename = "feedback/upload")]
    FeedbackUpload {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: FeedbackUploadParams,
    },
    #[serde(rename = "command/exec")]
    CommandExec {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: CommandExecParams,
    },
    #[serde(rename = "command/exec/write")]
    CommandExecWrite {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: CommandExecWriteParams,
    },
    #[serde(rename = "command/exec/terminate")]
    CommandExecTerminate {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: CommandExecTerminateParams,
    },
    #[serde(rename = "command/exec/resize")]
    CommandExecResize {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: CommandExecResizeParams,
    },
    #[serde(rename = "process/spawn")]
    ProcessSpawn {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ProcessSpawnParams,
    },
    #[serde(rename = "process/writeStdin")]
    ProcessWriteStdin {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ProcessWriteStdinParams,
    },
    #[serde(rename = "process/kill")]
    ProcessKill {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ProcessKillParams,
    },
    #[serde(rename = "process/resizePty")]
    ProcessResizePty {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ProcessResizePtyParams,
    },
    #[serde(rename = "config/read")]
    ConfigRead {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ConfigReadParams,
    },
    #[serde(rename = "externalAgentConfig/detect")]
    ExternalAgentConfigDetect {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ExternalAgentConfigDetectParams,
    },
    #[serde(rename = "externalAgentConfig/import")]
    ExternalAgentConfigImport {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ExternalAgentConfigImportParams,
    },
    #[serde(rename = "externalAgentConfig/import/recordHistory")]
    ExternalAgentConfigImportRecordHistory {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ExternalAgentConfigImportHistoryRecordParams,
    },
    #[serde(rename = "externalAgentConfig/import/readHistories")]
    ExternalAgentConfigImportReadHistories {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
    },
    #[serde(rename = "config/value/write")]
    ConfigValueWrite {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ConfigValueWriteParams,
    },
    #[serde(rename = "config/batchWrite")]
    ConfigBatchWrite {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: ConfigBatchWriteParams,
    },
    #[serde(rename = "configRequirements/read")]
    ConfigRequirementsRead {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
    },
    #[serde(rename = "account/read")]
    AccountRead {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: GetAccountParams,
    },
    #[serde(rename = "getConversationSummary")]
    GetConversationSummary {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: GetConversationSummaryParams,
    },
    #[serde(rename = "gitDiffToRemote")]
    GitDiffToRemote {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: GitDiffToRemoteParams,
    },
    #[serde(rename = "getAuthStatus")]
    GetAuthStatus {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: GetAuthStatusParams,
    },
    #[serde(rename = "fuzzyFileSearch")]
    FuzzyFileSearch {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: FuzzyFileSearchParams,
    },
    #[serde(rename = "fuzzyFileSearch/sessionStart")]
    FuzzyFileSearchSessionStart {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: FuzzyFileSearchSessionStartParams,
    },
    #[serde(rename = "fuzzyFileSearch/sessionUpdate")]
    FuzzyFileSearchSessionUpdate {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: FuzzyFileSearchSessionUpdateParams,
    },
    #[serde(rename = "fuzzyFileSearch/sessionStop")]
    FuzzyFileSearchSessionStop {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        id: RequestId,
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        params: FuzzyFileSearchSessionStopParams,
    },
    /// A `method` this build does not know, or a member that does not read as its own: the object as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl Default for ClientRequest {
    fn default() -> Self {
        Self::Unrecognized(Value::Object(Default::default()))
    }
}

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
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: InitializeParams,
    },
    #[serde(rename = "server/diagnostics")]
    ServerDiagnostics {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ServerDiagnosticsParams,
    },
    #[serde(rename = "userVerification/status")]
    UserVerificationStatus {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: UserVerificationStatusParams,
    },
    #[serde(rename = "userVerification/enroll")]
    UserVerificationEnroll {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: UserVerificationEnrollParams,
    },
    #[serde(rename = "userVerification/delete")]
    UserVerificationDelete {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: UserVerificationDeleteParams,
    },
    #[serde(rename = "userVerification/verify")]
    UserVerificationVerify {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: UserVerificationVerifyParams,
    },
    #[serde(rename = "thread/start")]
    ThreadStart {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ThreadStartParams,
    },
    #[serde(rename = "thread/resume")]
    ThreadResume {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ThreadResumeParams,
    },
    #[serde(rename = "thread/fork")]
    ThreadFork {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ThreadForkParams,
    },
    #[serde(rename = "thread/archive")]
    ThreadArchive {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ThreadArchiveParams,
    },
    #[serde(rename = "thread/delete")]
    ThreadDelete {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ThreadDeleteParams,
    },
    #[serde(rename = "thread/unsubscribe")]
    ThreadUnsubscribe {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ThreadUnsubscribeParams,
    },
    #[serde(rename = "thread/increment_elicitation")]
    ThreadIncrementElicitation {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ThreadIncrementElicitationParams,
    },
    #[serde(rename = "thread/decrement_elicitation")]
    ThreadDecrementElicitation {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ThreadDecrementElicitationParams,
    },
    #[serde(rename = "thread/name/set")]
    ThreadNameSet {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ThreadSetNameParams,
    },
    #[serde(rename = "thread/goal/set")]
    ThreadGoalSet {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ThreadGoalSetParams,
    },
    #[serde(rename = "thread/goal/get")]
    ThreadGoalGet {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ThreadGoalGetParams,
    },
    #[serde(rename = "thread/goal/clear")]
    ThreadGoalClear {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ThreadGoalClearParams,
    },
    #[serde(rename = "thread/queue/add")]
    ThreadQueueAdd {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ThreadQueueAddParams,
    },
    #[serde(rename = "thread/queue/list")]
    ThreadQueueList {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ThreadQueueListParams,
    },
    #[serde(rename = "thread/queue/update")]
    ThreadQueueUpdate {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ThreadQueueUpdateParams,
    },
    #[serde(rename = "thread/queue/delete")]
    ThreadQueueDelete {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ThreadQueueDeleteParams,
    },
    #[serde(rename = "thread/queue/reorder")]
    ThreadQueueReorder {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ThreadQueueReorderParams,
    },
    #[serde(rename = "thread/queue/start")]
    ThreadQueueStart {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ThreadQueueStartParams,
    },
    #[serde(rename = "thread/metadata/update")]
    ThreadMetadataUpdate {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ThreadMetadataUpdateParams,
    },
    #[serde(rename = "thread/section/move")]
    ThreadSectionMove {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ThreadSectionMoveParams,
    },
    #[serde(rename = "thread/settings/update")]
    ThreadSettingsUpdate {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ThreadSettingsUpdateParams,
    },
    #[serde(rename = "thread/memoryMode/set")]
    ThreadMemoryModeSet {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ThreadMemoryModeSetParams,
    },
    #[serde(rename = "memory/reset")]
    MemoryReset {
        #[serde(default)]
        id: RequestId,
    },
    #[serde(rename = "thread/unarchive")]
    ThreadUnarchive {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ThreadUnarchiveParams,
    },
    #[serde(rename = "thread/compact/start")]
    ThreadCompactStart {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ThreadCompactStartParams,
    },
    #[serde(rename = "thread/shellCommand")]
    ThreadShellCommand {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ThreadShellCommandParams,
    },
    #[serde(rename = "thread/approveGuardianDeniedAction")]
    ThreadApproveGuardianDeniedAction {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ThreadApproveGuardianDeniedActionParams,
    },
    #[serde(rename = "thread/backgroundTerminals/clean")]
    ThreadBackgroundTerminalsClean {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ThreadBackgroundTerminalsCleanParams,
    },
    #[serde(rename = "thread/backgroundTerminals/list")]
    ThreadBackgroundTerminalsList {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ThreadBackgroundTerminalsListParams,
    },
    #[serde(rename = "thread/backgroundTerminals/terminate")]
    ThreadBackgroundTerminalsTerminate {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ThreadBackgroundTerminalsTerminateParams,
    },
    #[serde(rename = "thread/rollback")]
    ThreadRollback {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ThreadRollbackParams,
    },
    #[serde(rename = "thread/revert")]
    ThreadRevert {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ThreadRevertParams,
    },
    #[serde(rename = "thread/list")]
    ThreadList {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ThreadListParams,
    },
    #[serde(rename = "project/list")]
    ProjectList {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ProjectListParams,
    },
    #[serde(rename = "project/read")]
    ProjectRead {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ProjectReadParams,
    },
    #[serde(rename = "project/create")]
    ProjectCreate {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ProjectCreateParams,
    },
    #[serde(rename = "project/import")]
    ProjectImport {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ProjectImportParams,
    },
    #[serde(rename = "project/update")]
    ProjectUpdate {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ProjectUpdateParams,
    },
    #[serde(rename = "project/move")]
    ProjectMove {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ProjectMoveParams,
    },
    #[serde(rename = "project/delete")]
    ProjectDelete {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ProjectDeleteParams,
    },
    #[serde(rename = "threadSection/list")]
    ThreadSectionList {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ThreadSectionListParams,
    },
    #[serde(rename = "threadSection/create")]
    ThreadSectionCreate {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ThreadSectionCreateParams,
    },
    #[serde(rename = "threadSection/update")]
    ThreadSectionUpdate {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ThreadSectionUpdateParams,
    },
    #[serde(rename = "threadSection/delete")]
    ThreadSectionDelete {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ThreadSectionDeleteParams,
    },
    #[serde(rename = "thread/search")]
    ThreadSearch {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ThreadSearchParams,
    },
    #[serde(rename = "thread/searchOccurrences")]
    ThreadSearchOccurrences {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ThreadSearchOccurrencesParams,
    },
    #[serde(rename = "thread/loaded/list")]
    ThreadLoadedList {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ThreadLoadedListParams,
    },
    #[serde(rename = "thread/read")]
    ThreadRead {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ThreadReadParams,
    },
    #[serde(rename = "thread/turns/list")]
    ThreadTurnsList {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ThreadTurnsListParams,
    },
    #[serde(rename = "thread/items/list")]
    ThreadItemsList {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ThreadItemsListParams,
    },
    #[serde(rename = "thread/inject_items")]
    ThreadInjectItems {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ThreadInjectItemsParams,
    },
    #[serde(rename = "skills/list")]
    SkillsList {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: SkillsListParams,
    },
    #[serde(rename = "skills/extraRoots/set")]
    SkillsExtraRootsSet {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: SkillsExtraRootsSetParams,
    },
    #[serde(rename = "hooks/list")]
    HooksList {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: HooksListParams,
    },
    #[serde(rename = "marketplace/add")]
    MarketplaceAdd {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: MarketplaceAddParams,
    },
    #[serde(rename = "marketplace/remove")]
    MarketplaceRemove {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: MarketplaceRemoveParams,
    },
    #[serde(rename = "marketplace/upgrade")]
    MarketplaceUpgrade {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: MarketplaceUpgradeParams,
    },
    #[serde(rename = "plugin/list")]
    PluginList {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: PluginListParams,
    },
    #[serde(rename = "plugin/search")]
    PluginSearch {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: PluginSearchParams,
    },
    #[serde(rename = "plugin/installed")]
    PluginInstalled {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: PluginInstalledParams,
    },
    #[serde(rename = "plugin/reconcile")]
    PluginReconcile {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: PluginReconcileParams,
    },
    #[serde(rename = "plugin/read")]
    PluginRead {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: PluginReadParams,
    },
    #[serde(rename = "plugin/skill/read")]
    PluginSkillRead {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: PluginSkillReadParams,
    },
    #[serde(rename = "plugin/share/save")]
    PluginShareSave {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: PluginShareSaveParams,
    },
    #[serde(rename = "plugin/share/updateTargets")]
    PluginShareUpdateTargets {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: PluginShareUpdateTargetsParams,
    },
    #[serde(rename = "plugin/share/list")]
    PluginShareList {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: PluginShareListParams,
    },
    #[serde(rename = "plugin/share/checkout")]
    PluginShareCheckout {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: PluginShareCheckoutParams,
    },
    #[serde(rename = "plugin/share/delete")]
    PluginShareDelete {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: PluginShareDeleteParams,
    },
    #[serde(rename = "app/read")]
    AppRead {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: AppsReadParams,
    },
    #[serde(rename = "app/list")]
    AppList {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: AppsListParams,
    },
    #[serde(rename = "app/installed")]
    AppInstalled {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: AppsInstalledParams,
    },
    #[serde(rename = "fs/readFile")]
    FsReadFile {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: FsReadFileParams,
    },
    #[serde(rename = "fs/writeFile")]
    FsWriteFile {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: FsWriteFileParams,
    },
    #[serde(rename = "fs/createDirectory")]
    FsCreateDirectory {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: FsCreateDirectoryParams,
    },
    #[serde(rename = "fs/getMetadata")]
    FsGetMetadata {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: FsGetMetadataParams,
    },
    #[serde(rename = "fs/readDirectory")]
    FsReadDirectory {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: FsReadDirectoryParams,
    },
    #[serde(rename = "fs/remove")]
    FsRemove {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: FsRemoveParams,
    },
    #[serde(rename = "fs/copy")]
    FsCopy {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: FsCopyParams,
    },
    #[serde(rename = "fs/watch")]
    FsWatch {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: FsWatchParams,
    },
    #[serde(rename = "fs/unwatch")]
    FsUnwatch {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: FsUnwatchParams,
    },
    #[serde(rename = "skills/config/write")]
    SkillsConfigWrite {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: SkillsConfigWriteParams,
    },
    #[serde(rename = "plugin/install")]
    PluginInstall {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: PluginInstallParams,
    },
    #[serde(rename = "plugin/uninstall")]
    PluginUninstall {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: PluginUninstallParams,
    },
    #[serde(rename = "turn/start")]
    TurnStart {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: TurnStartParams,
    },
    #[serde(rename = "turn/settings/update")]
    TurnSettingsUpdate {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: TurnSettingsUpdateParams,
    },
    #[serde(rename = "turn/steer")]
    TurnSteer {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: TurnSteerParams,
    },
    #[serde(rename = "turn/interrupt")]
    TurnInterrupt {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: TurnInterruptParams,
    },
    #[serde(rename = "thread/realtime/start")]
    ThreadRealtimeStart {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ThreadRealtimeStartParams,
    },
    #[serde(rename = "thread/realtime/appendAudio")]
    ThreadRealtimeAppendAudio {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ThreadRealtimeAppendAudioParams,
    },
    #[serde(rename = "thread/realtime/appendText")]
    ThreadRealtimeAppendText {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ThreadRealtimeAppendTextParams,
    },
    #[serde(rename = "thread/realtime/appendSpeech")]
    ThreadRealtimeAppendSpeech {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ThreadRealtimeAppendSpeechParams,
    },
    #[serde(rename = "thread/realtime/stop")]
    ThreadRealtimeStop {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ThreadRealtimeStopParams,
    },
    #[serde(rename = "thread/timeline/list")]
    ThreadTimelineList {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ThreadTimelineListParams,
    },
    #[serde(rename = "thread/realtime/listVoices")]
    ThreadRealtimeListVoices {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ThreadRealtimeListVoicesParams,
    },
    #[serde(rename = "review/start")]
    ReviewStart {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ReviewStartParams,
    },
    #[serde(rename = "model/list")]
    ModelList {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ModelListParams,
    },
    #[serde(rename = "modelProvider/capabilities/read")]
    ModelProviderCapabilitiesRead {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ModelProviderCapabilitiesReadParams,
    },
    #[serde(rename = "experimentalFeature/list")]
    ExperimentalFeatureList {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ExperimentalFeatureListParams,
    },
    #[serde(rename = "permissionProfile/list")]
    PermissionProfileList {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: PermissionProfileListParams,
    },
    #[serde(rename = "experimentalFeature/enablement/set")]
    ExperimentalFeatureEnablementSet {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ExperimentalFeatureEnablementSetParams,
    },
    #[serde(rename = "remoteControl/enable")]
    RemoteControlEnable {
        #[serde(default)]
        id: RequestId,
        params: Option<RemoteControlEnableParams>,
    },
    #[serde(rename = "remoteControl/disable")]
    RemoteControlDisable {
        #[serde(default)]
        id: RequestId,
        params: Option<RemoteControlDisableParams>,
    },
    #[serde(rename = "remoteControl/status/read")]
    RemoteControlStatusRead {
        #[serde(default)]
        id: RequestId,
    },
    #[serde(rename = "remoteControl/pairing/start")]
    RemoteControlPairingStart {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: RemoteControlPairingStartParams,
    },
    #[serde(rename = "remoteControl/pairing/status")]
    RemoteControlPairingStatus {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: RemoteControlPairingStatusParams,
    },
    #[serde(rename = "remoteControl/client/list")]
    RemoteControlClientList {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: RemoteControlClientsListParams,
    },
    #[serde(rename = "remoteControl/client/revoke")]
    RemoteControlClientRevoke {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: RemoteControlClientsRevokeParams,
    },
    #[serde(rename = "collaborationMode/list")]
    CollaborationModeList {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: CollaborationModeListParams,
    },
    #[serde(rename = "mock/experimentalMethod")]
    MockExperimentalMethod {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: MockExperimentalMethodParams,
    },
    #[serde(rename = "environment/add")]
    EnvironmentAdd {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: EnvironmentAddParams,
    },
    #[serde(rename = "environment/info")]
    EnvironmentInfo {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: EnvironmentInfoParams,
    },
    #[serde(rename = "environment/status")]
    EnvironmentStatus {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: EnvironmentStatusParams,
    },
    #[serde(rename = "mcpServer/oauth/login")]
    McpServerOauthLogin {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: McpServerOauthLoginParams,
    },
    #[serde(rename = "config/mcpServer/reload")]
    ConfigMcpServerReload {
        #[serde(default)]
        id: RequestId,
    },
    #[serde(rename = "mcpServerStatus/list")]
    McpServerStatusList {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ListMcpServerStatusParams,
    },
    #[serde(rename = "mcpServer/resource/read")]
    McpServerResourceRead {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: McpResourceReadParams,
    },
    #[serde(rename = "mcpServer/event/stream/start")]
    McpServerEventStreamStart {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: McpServerEventStreamStartParams,
    },
    #[serde(rename = "mcpServer/event/stream/stop")]
    McpServerEventStreamStop {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: McpServerEventStreamStopParams,
    },
    #[serde(rename = "mcpServer/tool/call")]
    McpServerToolCall {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: McpServerToolCallParams,
    },
    #[serde(rename = "windowsSandbox/setupStart")]
    WindowsSandboxSetupStart {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: WindowsSandboxSetupStartParams,
    },
    #[serde(rename = "windowsSandbox/readiness")]
    WindowsSandboxReadiness {
        #[serde(default)]
        id: RequestId,
    },
    #[serde(rename = "account/login/start")]
    AccountLoginStart {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: LoginAccountParams,
    },
    #[serde(rename = "account/bedrock/discover")]
    AccountBedrockDiscover {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: BedrockDiscoverParams,
    },
    #[serde(rename = "account/bedrock/setup")]
    AccountBedrockSetup {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: BedrockSetupParams,
    },
    #[serde(rename = "account/login/cancel")]
    AccountLoginCancel {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: CancelLoginAccountParams,
    },
    #[serde(rename = "account/logout")]
    AccountLogout {
        #[serde(default)]
        id: RequestId,
    },
    #[serde(rename = "account/rateLimits/read")]
    AccountRateLimitsRead {
        #[serde(default)]
        id: RequestId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        params: Option<GetAccountRateLimitsParams>,
    },
    #[serde(rename = "account/rateLimitResetCredit/consume")]
    AccountRateLimitResetCreditConsume {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ConsumeAccountRateLimitResetCreditParams,
    },
    #[serde(rename = "account/usage/read")]
    AccountUsageRead {
        #[serde(default)]
        id: RequestId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        params: Option<GetAccountTokenUsageParams>,
    },
    #[serde(rename = "account/workspaceMessages/read")]
    AccountWorkspaceMessagesRead {
        #[serde(default)]
        id: RequestId,
    },
    #[serde(rename = "account/sendAddCreditsNudgeEmail")]
    AccountSendAddCreditsNudgeEmail {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: SendAddCreditsNudgeEmailParams,
    },
    #[serde(rename = "feedback/upload")]
    FeedbackUpload {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: FeedbackUploadParams,
    },
    #[serde(rename = "command/exec")]
    CommandExec {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: CommandExecParams,
    },
    #[serde(rename = "command/exec/write")]
    CommandExecWrite {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: CommandExecWriteParams,
    },
    #[serde(rename = "command/exec/terminate")]
    CommandExecTerminate {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: CommandExecTerminateParams,
    },
    #[serde(rename = "command/exec/resize")]
    CommandExecResize {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: CommandExecResizeParams,
    },
    #[serde(rename = "process/spawn")]
    ProcessSpawn {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ProcessSpawnParams,
    },
    #[serde(rename = "process/writeStdin")]
    ProcessWriteStdin {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ProcessWriteStdinParams,
    },
    #[serde(rename = "process/kill")]
    ProcessKill {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ProcessKillParams,
    },
    #[serde(rename = "process/resizePty")]
    ProcessResizePty {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ProcessResizePtyParams,
    },
    #[serde(rename = "config/read")]
    ConfigRead {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ConfigReadParams,
    },
    #[serde(rename = "externalAgentConfig/detect")]
    ExternalAgentConfigDetect {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ExternalAgentConfigDetectParams,
    },
    #[serde(rename = "externalAgentConfig/import")]
    ExternalAgentConfigImport {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ExternalAgentConfigImportParams,
    },
    #[serde(rename = "externalAgentConfig/import/recordHistory")]
    ExternalAgentConfigImportRecordHistory {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ExternalAgentConfigImportHistoryRecordParams,
    },
    #[serde(rename = "externalAgentConfig/import/readHistories")]
    ExternalAgentConfigImportReadHistories {
        #[serde(default)]
        id: RequestId,
    },
    #[serde(rename = "config/value/write")]
    ConfigValueWrite {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ConfigValueWriteParams,
    },
    #[serde(rename = "config/batchWrite")]
    ConfigBatchWrite {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: ConfigBatchWriteParams,
    },
    #[serde(rename = "configRequirements/read")]
    ConfigRequirementsRead {
        #[serde(default)]
        id: RequestId,
    },
    #[serde(rename = "account/read")]
    AccountRead {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: GetAccountParams,
    },
    #[serde(rename = "getConversationSummary")]
    GetConversationSummary {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: GetConversationSummaryParams,
    },
    #[serde(rename = "gitDiffToRemote")]
    GitDiffToRemote {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: GitDiffToRemoteParams,
    },
    #[serde(rename = "getAuthStatus")]
    GetAuthStatus {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: GetAuthStatusParams,
    },
    #[serde(rename = "fuzzyFileSearch")]
    FuzzyFileSearch {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: FuzzyFileSearchParams,
    },
    #[serde(rename = "fuzzyFileSearch/sessionStart")]
    FuzzyFileSearchSessionStart {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: FuzzyFileSearchSessionStartParams,
    },
    #[serde(rename = "fuzzyFileSearch/sessionUpdate")]
    FuzzyFileSearchSessionUpdate {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
        params: FuzzyFileSearchSessionUpdateParams,
    },
    #[serde(rename = "fuzzyFileSearch/sessionStop")]
    FuzzyFileSearchSessionStop {
        #[serde(default)]
        id: RequestId,
        #[serde(default)]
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

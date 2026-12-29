// GENERATED — do not edit by hand. See ./README.md for the regeneration commands.
// Source: `codex app-server generate-ts --experimental` from codex-cli 0.154.0.
//
// The methods of the app-server protocol with their params/result types: the client->server requests this
// program sends (the list in ./regenerate-meta.mjs), and every server->client request and server notification.

import type { ApplyPatchApprovalParams } from "./protocol/ApplyPatchApprovalParams";
import type { ApplyPatchApprovalResponse } from "./protocol/ApplyPatchApprovalResponse";
import type { ExecCommandApprovalParams } from "./protocol/ExecCommandApprovalParams";
import type { ExecCommandApprovalResponse } from "./protocol/ExecCommandApprovalResponse";
import type { FuzzyFileSearchSessionCompletedNotification } from "./protocol/FuzzyFileSearchSessionCompletedNotification";
import type { FuzzyFileSearchSessionUpdatedNotification } from "./protocol/FuzzyFileSearchSessionUpdatedNotification";
import type { InitializeParams } from "./protocol/InitializeParams";
import type { InitializeResponse } from "./protocol/InitializeResponse";
import type { AccountLoginCompletedNotification as V2AccountLoginCompletedNotification } from "./protocol/v2/AccountLoginCompletedNotification";
import type { AccountRateLimitsUpdatedNotification as V2AccountRateLimitsUpdatedNotification } from "./protocol/v2/AccountRateLimitsUpdatedNotification";
import type { AccountUpdatedNotification as V2AccountUpdatedNotification } from "./protocol/v2/AccountUpdatedNotification";
import type { AgentMessageDeltaNotification as V2AgentMessageDeltaNotification } from "./protocol/v2/AgentMessageDeltaNotification";
import type { AppListUpdatedNotification as V2AppListUpdatedNotification } from "./protocol/v2/AppListUpdatedNotification";
import type { AttestationGenerateParams as V2AttestationGenerateParams } from "./protocol/v2/AttestationGenerateParams";
import type { AttestationGenerateResponse as V2AttestationGenerateResponse } from "./protocol/v2/AttestationGenerateResponse";
import type { AuthRecoveryNotification as V2AuthRecoveryNotification } from "./protocol/v2/AuthRecoveryNotification";
import type { ChatgptAuthTokensRefreshParams as V2ChatgptAuthTokensRefreshParams } from "./protocol/v2/ChatgptAuthTokensRefreshParams";
import type { ChatgptAuthTokensRefreshResponse as V2ChatgptAuthTokensRefreshResponse } from "./protocol/v2/ChatgptAuthTokensRefreshResponse";
import type { CommandExecOutputDeltaNotification as V2CommandExecOutputDeltaNotification } from "./protocol/v2/CommandExecOutputDeltaNotification";
import type { CommandExecutionOutputDeltaNotification as V2CommandExecutionOutputDeltaNotification } from "./protocol/v2/CommandExecutionOutputDeltaNotification";
import type { CommandExecutionRequestApprovalParams as V2CommandExecutionRequestApprovalParams } from "./protocol/v2/CommandExecutionRequestApprovalParams";
import type { CommandExecutionRequestApprovalResponse as V2CommandExecutionRequestApprovalResponse } from "./protocol/v2/CommandExecutionRequestApprovalResponse";
import type { ConfigReadParams as V2ConfigReadParams } from "./protocol/v2/ConfigReadParams";
import type { ConfigReadResponse as V2ConfigReadResponse } from "./protocol/v2/ConfigReadResponse";
import type { ConfigWarningNotification as V2ConfigWarningNotification } from "./protocol/v2/ConfigWarningNotification";
import type { ContextCompactedNotification as V2ContextCompactedNotification } from "./protocol/v2/ContextCompactedNotification";
import type { CurrentTimeReadParams as V2CurrentTimeReadParams } from "./protocol/v2/CurrentTimeReadParams";
import type { CurrentTimeReadResponse as V2CurrentTimeReadResponse } from "./protocol/v2/CurrentTimeReadResponse";
import type { DeprecationNoticeNotification as V2DeprecationNoticeNotification } from "./protocol/v2/DeprecationNoticeNotification";
import type { DynamicToolCallParams as V2DynamicToolCallParams } from "./protocol/v2/DynamicToolCallParams";
import type { DynamicToolCallResponse as V2DynamicToolCallResponse } from "./protocol/v2/DynamicToolCallResponse";
import type { EnvironmentConnectionNotification as V2EnvironmentConnectionNotification } from "./protocol/v2/EnvironmentConnectionNotification";
import type { ErrorNotification as V2ErrorNotification } from "./protocol/v2/ErrorNotification";
import type { ExternalAgentConfigImportCompletedNotification as V2ExternalAgentConfigImportCompletedNotification } from "./protocol/v2/ExternalAgentConfigImportCompletedNotification";
import type { ExternalAgentConfigImportProgressNotification as V2ExternalAgentConfigImportProgressNotification } from "./protocol/v2/ExternalAgentConfigImportProgressNotification";
import type { FileChangeOutputDeltaNotification as V2FileChangeOutputDeltaNotification } from "./protocol/v2/FileChangeOutputDeltaNotification";
import type { FileChangePatchUpdatedNotification as V2FileChangePatchUpdatedNotification } from "./protocol/v2/FileChangePatchUpdatedNotification";
import type { FileChangeRequestApprovalParams as V2FileChangeRequestApprovalParams } from "./protocol/v2/FileChangeRequestApprovalParams";
import type { FileChangeRequestApprovalResponse as V2FileChangeRequestApprovalResponse } from "./protocol/v2/FileChangeRequestApprovalResponse";
import type { FsChangedNotification as V2FsChangedNotification } from "./protocol/v2/FsChangedNotification";
import type { GetAccountParams as V2GetAccountParams } from "./protocol/v2/GetAccountParams";
import type { GetAccountRateLimitsParams as V2GetAccountRateLimitsParams } from "./protocol/v2/GetAccountRateLimitsParams";
import type { GetAccountRateLimitsResponse as V2GetAccountRateLimitsResponse } from "./protocol/v2/GetAccountRateLimitsResponse";
import type { GetAccountResponse as V2GetAccountResponse } from "./protocol/v2/GetAccountResponse";
import type { GuardianWarningNotification as V2GuardianWarningNotification } from "./protocol/v2/GuardianWarningNotification";
import type { HookCompletedNotification as V2HookCompletedNotification } from "./protocol/v2/HookCompletedNotification";
import type { HookStartedNotification as V2HookStartedNotification } from "./protocol/v2/HookStartedNotification";
import type { ItemCompletedNotification as V2ItemCompletedNotification } from "./protocol/v2/ItemCompletedNotification";
import type { ItemGuardianApprovalReviewCompletedNotification as V2ItemGuardianApprovalReviewCompletedNotification } from "./protocol/v2/ItemGuardianApprovalReviewCompletedNotification";
import type { ItemGuardianApprovalReviewStartedNotification as V2ItemGuardianApprovalReviewStartedNotification } from "./protocol/v2/ItemGuardianApprovalReviewStartedNotification";
import type { ItemStartedNotification as V2ItemStartedNotification } from "./protocol/v2/ItemStartedNotification";
import type { ListMcpServerStatusParams as V2ListMcpServerStatusParams } from "./protocol/v2/ListMcpServerStatusParams";
import type { ListMcpServerStatusResponse as V2ListMcpServerStatusResponse } from "./protocol/v2/ListMcpServerStatusResponse";
import type { LoginAccountParams as V2LoginAccountParams } from "./protocol/v2/LoginAccountParams";
import type { LoginAccountResponse as V2LoginAccountResponse } from "./protocol/v2/LoginAccountResponse";
import type { McpResourceReadParams as V2McpResourceReadParams } from "./protocol/v2/McpResourceReadParams";
import type { McpResourceReadResponse as V2McpResourceReadResponse } from "./protocol/v2/McpResourceReadResponse";
import type { McpServerElicitationRequestParams as V2McpServerElicitationRequestParams } from "./protocol/v2/McpServerElicitationRequestParams";
import type { McpServerElicitationRequestResponse as V2McpServerElicitationRequestResponse } from "./protocol/v2/McpServerElicitationRequestResponse";
import type { McpServerEventStreamNotification as V2McpServerEventStreamNotification } from "./protocol/v2/McpServerEventStreamNotification";
import type { McpServerOauthLoginCompletedNotification as V2McpServerOauthLoginCompletedNotification } from "./protocol/v2/McpServerOauthLoginCompletedNotification";
import type { McpServerRefreshResponse as V2McpServerRefreshResponse } from "./protocol/v2/McpServerRefreshResponse";
import type { McpServerStatusUpdatedNotification as V2McpServerStatusUpdatedNotification } from "./protocol/v2/McpServerStatusUpdatedNotification";
import type { McpServerToolCallParams as V2McpServerToolCallParams } from "./protocol/v2/McpServerToolCallParams";
import type { McpServerToolCallResponse as V2McpServerToolCallResponse } from "./protocol/v2/McpServerToolCallResponse";
import type { McpToolCallProgressNotification as V2McpToolCallProgressNotification } from "./protocol/v2/McpToolCallProgressNotification";
import type { ModelListParams as V2ModelListParams } from "./protocol/v2/ModelListParams";
import type { ModelListResponse as V2ModelListResponse } from "./protocol/v2/ModelListResponse";
import type { ModelReroutedNotification as V2ModelReroutedNotification } from "./protocol/v2/ModelReroutedNotification";
import type { ModelSafetyBufferingUpdatedNotification as V2ModelSafetyBufferingUpdatedNotification } from "./protocol/v2/ModelSafetyBufferingUpdatedNotification";
import type { ModelVerificationNotification as V2ModelVerificationNotification } from "./protocol/v2/ModelVerificationNotification";
import type { PermissionsRequestApprovalParams as V2PermissionsRequestApprovalParams } from "./protocol/v2/PermissionsRequestApprovalParams";
import type { PermissionsRequestApprovalResponse as V2PermissionsRequestApprovalResponse } from "./protocol/v2/PermissionsRequestApprovalResponse";
import type { PlanDeltaNotification as V2PlanDeltaNotification } from "./protocol/v2/PlanDeltaNotification";
import type { ProcessExitedNotification as V2ProcessExitedNotification } from "./protocol/v2/ProcessExitedNotification";
import type { ProcessOutputDeltaNotification as V2ProcessOutputDeltaNotification } from "./protocol/v2/ProcessOutputDeltaNotification";
import type { ProjectChangedNotification as V2ProjectChangedNotification } from "./protocol/v2/ProjectChangedNotification";
import type { RawResponseCompletedNotification as V2RawResponseCompletedNotification } from "./protocol/v2/RawResponseCompletedNotification";
import type { RawResponseItemCompletedNotification as V2RawResponseItemCompletedNotification } from "./protocol/v2/RawResponseItemCompletedNotification";
import type { ReasoningSummaryPartAddedNotification as V2ReasoningSummaryPartAddedNotification } from "./protocol/v2/ReasoningSummaryPartAddedNotification";
import type { ReasoningSummaryTextDeltaNotification as V2ReasoningSummaryTextDeltaNotification } from "./protocol/v2/ReasoningSummaryTextDeltaNotification";
import type { ReasoningTextDeltaNotification as V2ReasoningTextDeltaNotification } from "./protocol/v2/ReasoningTextDeltaNotification";
import type { RemoteControlStatusChangedNotification as V2RemoteControlStatusChangedNotification } from "./protocol/v2/RemoteControlStatusChangedNotification";
import type { ServerRequestResolvedNotification as V2ServerRequestResolvedNotification } from "./protocol/v2/ServerRequestResolvedNotification";
import type { SkillsChangedNotification as V2SkillsChangedNotification } from "./protocol/v2/SkillsChangedNotification";
import type { SkillsListParams as V2SkillsListParams } from "./protocol/v2/SkillsListParams";
import type { SkillsListResponse as V2SkillsListResponse } from "./protocol/v2/SkillsListResponse";
import type { StrictReviewRequiredNotification as V2StrictReviewRequiredNotification } from "./protocol/v2/StrictReviewRequiredNotification";
import type { TerminalInteractionNotification as V2TerminalInteractionNotification } from "./protocol/v2/TerminalInteractionNotification";
import type { ThreadArchivedNotification as V2ThreadArchivedNotification } from "./protocol/v2/ThreadArchivedNotification";
import type { ThreadClosedNotification as V2ThreadClosedNotification } from "./protocol/v2/ThreadClosedNotification";
import type { ThreadCompactStartParams as V2ThreadCompactStartParams } from "./protocol/v2/ThreadCompactStartParams";
import type { ThreadCompactStartResponse as V2ThreadCompactStartResponse } from "./protocol/v2/ThreadCompactStartResponse";
import type { ThreadDeletedNotification as V2ThreadDeletedNotification } from "./protocol/v2/ThreadDeletedNotification";
import type { ThreadForkParams as V2ThreadForkParams } from "./protocol/v2/ThreadForkParams";
import type { ThreadForkResponse as V2ThreadForkResponse } from "./protocol/v2/ThreadForkResponse";
import type { ThreadGoalClearedNotification as V2ThreadGoalClearedNotification } from "./protocol/v2/ThreadGoalClearedNotification";
import type { ThreadGoalClearParams as V2ThreadGoalClearParams } from "./protocol/v2/ThreadGoalClearParams";
import type { ThreadGoalClearResponse as V2ThreadGoalClearResponse } from "./protocol/v2/ThreadGoalClearResponse";
import type { ThreadGoalGetParams as V2ThreadGoalGetParams } from "./protocol/v2/ThreadGoalGetParams";
import type { ThreadGoalGetResponse as V2ThreadGoalGetResponse } from "./protocol/v2/ThreadGoalGetResponse";
import type { ThreadGoalSetParams as V2ThreadGoalSetParams } from "./protocol/v2/ThreadGoalSetParams";
import type { ThreadGoalSetResponse as V2ThreadGoalSetResponse } from "./protocol/v2/ThreadGoalSetResponse";
import type { ThreadGoalUpdatedNotification as V2ThreadGoalUpdatedNotification } from "./protocol/v2/ThreadGoalUpdatedNotification";
import type { ThreadNameUpdatedNotification as V2ThreadNameUpdatedNotification } from "./protocol/v2/ThreadNameUpdatedNotification";
import type { ThreadProjectUpdatedNotification as V2ThreadProjectUpdatedNotification } from "./protocol/v2/ThreadProjectUpdatedNotification";
import type { ThreadQueueChangedNotification as V2ThreadQueueChangedNotification } from "./protocol/v2/ThreadQueueChangedNotification";
import type { ThreadRealtimeClosedNotification as V2ThreadRealtimeClosedNotification } from "./protocol/v2/ThreadRealtimeClosedNotification";
import type { ThreadRealtimeErrorNotification as V2ThreadRealtimeErrorNotification } from "./protocol/v2/ThreadRealtimeErrorNotification";
import type { ThreadRealtimeItemAddedNotification as V2ThreadRealtimeItemAddedNotification } from "./protocol/v2/ThreadRealtimeItemAddedNotification";
import type { ThreadRealtimeItemCompletedNotification as V2ThreadRealtimeItemCompletedNotification } from "./protocol/v2/ThreadRealtimeItemCompletedNotification";
import type { ThreadRealtimeItemStartedNotification as V2ThreadRealtimeItemStartedNotification } from "./protocol/v2/ThreadRealtimeItemStartedNotification";
import type { ThreadRealtimeItemTranscriptDeltaNotification as V2ThreadRealtimeItemTranscriptDeltaNotification } from "./protocol/v2/ThreadRealtimeItemTranscriptDeltaNotification";
import type { ThreadRealtimeOutputAudioDeltaNotification as V2ThreadRealtimeOutputAudioDeltaNotification } from "./protocol/v2/ThreadRealtimeOutputAudioDeltaNotification";
import type { ThreadRealtimeSdpNotification as V2ThreadRealtimeSdpNotification } from "./protocol/v2/ThreadRealtimeSdpNotification";
import type { ThreadRealtimeStartedNotification as V2ThreadRealtimeStartedNotification } from "./protocol/v2/ThreadRealtimeStartedNotification";
import type { ThreadRealtimeTranscriptDeltaNotification as V2ThreadRealtimeTranscriptDeltaNotification } from "./protocol/v2/ThreadRealtimeTranscriptDeltaNotification";
import type { ThreadRealtimeTranscriptDoneNotification as V2ThreadRealtimeTranscriptDoneNotification } from "./protocol/v2/ThreadRealtimeTranscriptDoneNotification";
import type { ThreadResumeParams as V2ThreadResumeParams } from "./protocol/v2/ThreadResumeParams";
import type { ThreadResumeResponse as V2ThreadResumeResponse } from "./protocol/v2/ThreadResumeResponse";
import type { ThreadRevertedNotification as V2ThreadRevertedNotification } from "./protocol/v2/ThreadRevertedNotification";
import type { ThreadRevertParams as V2ThreadRevertParams } from "./protocol/v2/ThreadRevertParams";
import type { ThreadRevertResponse as V2ThreadRevertResponse } from "./protocol/v2/ThreadRevertResponse";
import type { ThreadSettingsUpdatedNotification as V2ThreadSettingsUpdatedNotification } from "./protocol/v2/ThreadSettingsUpdatedNotification";
import type { ThreadSettingsUpdateParams as V2ThreadSettingsUpdateParams } from "./protocol/v2/ThreadSettingsUpdateParams";
import type { ThreadSettingsUpdateResponse as V2ThreadSettingsUpdateResponse } from "./protocol/v2/ThreadSettingsUpdateResponse";
import type { ThreadStartedNotification as V2ThreadStartedNotification } from "./protocol/v2/ThreadStartedNotification";
import type { ThreadStartParams as V2ThreadStartParams } from "./protocol/v2/ThreadStartParams";
import type { ThreadStartResponse as V2ThreadStartResponse } from "./protocol/v2/ThreadStartResponse";
import type { ThreadStatusChangedNotification as V2ThreadStatusChangedNotification } from "./protocol/v2/ThreadStatusChangedNotification";
import type { ThreadTokenUsageUpdatedNotification as V2ThreadTokenUsageUpdatedNotification } from "./protocol/v2/ThreadTokenUsageUpdatedNotification";
import type { ThreadTurnsListParams as V2ThreadTurnsListParams } from "./protocol/v2/ThreadTurnsListParams";
import type { ThreadTurnsListResponse as V2ThreadTurnsListResponse } from "./protocol/v2/ThreadTurnsListResponse";
import type { ThreadUnarchivedNotification as V2ThreadUnarchivedNotification } from "./protocol/v2/ThreadUnarchivedNotification";
import type { ThreadUnsubscribeParams as V2ThreadUnsubscribeParams } from "./protocol/v2/ThreadUnsubscribeParams";
import type { ThreadUnsubscribeResponse as V2ThreadUnsubscribeResponse } from "./protocol/v2/ThreadUnsubscribeResponse";
import type { ToolRequestUserInputParams as V2ToolRequestUserInputParams } from "./protocol/v2/ToolRequestUserInputParams";
import type { ToolRequestUserInputResponse as V2ToolRequestUserInputResponse } from "./protocol/v2/ToolRequestUserInputResponse";
import type { TurnCompletedNotification as V2TurnCompletedNotification } from "./protocol/v2/TurnCompletedNotification";
import type { TurnDiffUpdatedNotification as V2TurnDiffUpdatedNotification } from "./protocol/v2/TurnDiffUpdatedNotification";
import type { TurnInterruptParams as V2TurnInterruptParams } from "./protocol/v2/TurnInterruptParams";
import type { TurnInterruptResponse as V2TurnInterruptResponse } from "./protocol/v2/TurnInterruptResponse";
import type { TurnModerationMetadataNotification as V2TurnModerationMetadataNotification } from "./protocol/v2/TurnModerationMetadataNotification";
import type { TurnPlanUpdatedNotification as V2TurnPlanUpdatedNotification } from "./protocol/v2/TurnPlanUpdatedNotification";
import type { TurnStartedNotification as V2TurnStartedNotification } from "./protocol/v2/TurnStartedNotification";
import type { TurnStartParams as V2TurnStartParams } from "./protocol/v2/TurnStartParams";
import type { TurnStartResponse as V2TurnStartResponse } from "./protocol/v2/TurnStartResponse";
import type { WarningNotification as V2WarningNotification } from "./protocol/v2/WarningNotification";
import type { WindowsSandboxSetupCompletedNotification as V2WindowsSandboxSetupCompletedNotification } from "./protocol/v2/WindowsSandboxSetupCompletedNotification";
import type { WindowsWorldWritableWarningNotification as V2WindowsWorldWritableWarningNotification } from "./protocol/v2/WindowsWorldWritableWarningNotification";

/** Every server->client request method. Each one MUST be answered or the turn wedges. */
export const SERVER_REQUEST_METHODS = {
  "item/commandExecution/requestApproval": "item/commandExecution/requestApproval",
  "item/fileChange/requestApproval": "item/fileChange/requestApproval",
  "item/tool/requestUserInput": "item/tool/requestUserInput",
  "mcpServer/elicitation/request": "mcpServer/elicitation/request",
  "item/permissions/requestApproval": "item/permissions/requestApproval",
  "item/tool/call": "item/tool/call",
  "account/chatgptAuthTokens/refresh": "account/chatgptAuthTokens/refresh",
  "attestation/generate": "attestation/generate",
  "currentTime/read": "currentTime/read",
  applyPatchApproval: "applyPatchApproval",
  execCommandApproval: "execCommandApproval",
} as const;

/** Typed params map for client->server requests. */
export interface ClientRequestParamsByMethod {
  readonly initialize: InitializeParams;
  readonly "thread/start": V2ThreadStartParams;
  readonly "thread/resume": V2ThreadResumeParams;
  readonly "thread/fork": V2ThreadForkParams;
  readonly "thread/unsubscribe": V2ThreadUnsubscribeParams;
  readonly "thread/goal/set": V2ThreadGoalSetParams;
  readonly "thread/goal/get": V2ThreadGoalGetParams;
  readonly "thread/goal/clear": V2ThreadGoalClearParams;
  readonly "thread/settings/update": V2ThreadSettingsUpdateParams;
  readonly "thread/compact/start": V2ThreadCompactStartParams;
  readonly "thread/revert": V2ThreadRevertParams;
  readonly "thread/turns/list": V2ThreadTurnsListParams;
  readonly "skills/list": V2SkillsListParams;
  readonly "turn/start": V2TurnStartParams;
  readonly "turn/interrupt": V2TurnInterruptParams;
  readonly "model/list": V2ModelListParams;
  readonly "config/mcpServer/reload": undefined;
  readonly "mcpServerStatus/list": V2ListMcpServerStatusParams;
  readonly "mcpServer/resource/read": V2McpResourceReadParams;
  readonly "mcpServer/tool/call": V2McpServerToolCallParams;
  readonly "account/login/start": V2LoginAccountParams;
  readonly "account/rateLimits/read": V2GetAccountRateLimitsParams;
  readonly "config/read": V2ConfigReadParams;
  readonly "account/read": V2GetAccountParams;
}

/** Typed result map for client->server requests. */
export interface ClientRequestResultsByMethod {
  readonly initialize: InitializeResponse;
  readonly "thread/start": V2ThreadStartResponse;
  readonly "thread/resume": V2ThreadResumeResponse;
  readonly "thread/fork": V2ThreadForkResponse;
  readonly "thread/unsubscribe": V2ThreadUnsubscribeResponse;
  readonly "thread/goal/set": V2ThreadGoalSetResponse;
  readonly "thread/goal/get": V2ThreadGoalGetResponse;
  readonly "thread/goal/clear": V2ThreadGoalClearResponse;
  readonly "thread/settings/update": V2ThreadSettingsUpdateResponse;
  readonly "thread/compact/start": V2ThreadCompactStartResponse;
  readonly "thread/revert": V2ThreadRevertResponse;
  readonly "thread/turns/list": V2ThreadTurnsListResponse;
  readonly "skills/list": V2SkillsListResponse;
  readonly "turn/start": V2TurnStartResponse;
  readonly "turn/interrupt": V2TurnInterruptResponse;
  readonly "model/list": V2ModelListResponse;
  readonly "config/mcpServer/reload": V2McpServerRefreshResponse;
  readonly "mcpServerStatus/list": V2ListMcpServerStatusResponse;
  readonly "mcpServer/resource/read": V2McpResourceReadResponse;
  readonly "mcpServer/tool/call": V2McpServerToolCallResponse;
  readonly "account/login/start": V2LoginAccountResponse;
  readonly "account/rateLimits/read": V2GetAccountRateLimitsResponse;
  readonly "config/read": V2ConfigReadResponse;
  readonly "account/read": V2GetAccountResponse;
}

/** Typed params map for server->client requests. */
export interface ServerRequestParamsByMethod {
  readonly "item/commandExecution/requestApproval": V2CommandExecutionRequestApprovalParams;
  readonly "item/fileChange/requestApproval": V2FileChangeRequestApprovalParams;
  readonly "item/tool/requestUserInput": V2ToolRequestUserInputParams;
  readonly "mcpServer/elicitation/request": V2McpServerElicitationRequestParams;
  readonly "item/permissions/requestApproval": V2PermissionsRequestApprovalParams;
  readonly "item/tool/call": V2DynamicToolCallParams;
  readonly "account/chatgptAuthTokens/refresh": V2ChatgptAuthTokensRefreshParams;
  readonly "attestation/generate": V2AttestationGenerateParams;
  readonly "currentTime/read": V2CurrentTimeReadParams;
  readonly applyPatchApproval: ApplyPatchApprovalParams;
  readonly execCommandApproval: ExecCommandApprovalParams;
}

/** Typed result map for server->client requests. */
export interface ServerRequestResultsByMethod {
  readonly "item/commandExecution/requestApproval": V2CommandExecutionRequestApprovalResponse;
  readonly "item/fileChange/requestApproval": V2FileChangeRequestApprovalResponse;
  readonly "item/tool/requestUserInput": V2ToolRequestUserInputResponse;
  readonly "mcpServer/elicitation/request": V2McpServerElicitationRequestResponse;
  readonly "item/permissions/requestApproval": V2PermissionsRequestApprovalResponse;
  readonly "item/tool/call": V2DynamicToolCallResponse;
  readonly "account/chatgptAuthTokens/refresh": V2ChatgptAuthTokensRefreshResponse;
  readonly "attestation/generate": V2AttestationGenerateResponse;
  readonly "currentTime/read": V2CurrentTimeReadResponse;
  readonly applyPatchApproval: ApplyPatchApprovalResponse;
  readonly execCommandApproval: ExecCommandApprovalResponse;
}

/** Typed params map for server notifications. */
export interface ServerNotificationParamsByMethod {
  readonly error: V2ErrorNotification;
  readonly "thread/started": V2ThreadStartedNotification;
  readonly "thread/status/changed": V2ThreadStatusChangedNotification;
  readonly "thread/archived": V2ThreadArchivedNotification;
  readonly "thread/deleted": V2ThreadDeletedNotification;
  readonly "thread/unarchived": V2ThreadUnarchivedNotification;
  readonly "thread/closed": V2ThreadClosedNotification;
  readonly "thread/reverted": V2ThreadRevertedNotification;
  readonly "skills/changed": V2SkillsChangedNotification;
  readonly "thread/name/updated": V2ThreadNameUpdatedNotification;
  readonly "thread/goal/updated": V2ThreadGoalUpdatedNotification;
  readonly "thread/goal/cleared": V2ThreadGoalClearedNotification;
  readonly "thread/queue/changed": V2ThreadQueueChangedNotification;
  readonly "project/changed": V2ProjectChangedNotification;
  readonly "thread/project/updated": V2ThreadProjectUpdatedNotification;
  readonly "thread/environment/connected": V2EnvironmentConnectionNotification;
  readonly "thread/environment/disconnected": V2EnvironmentConnectionNotification;
  readonly "thread/settings/updated": V2ThreadSettingsUpdatedNotification;
  readonly "thread/tokenUsage/updated": V2ThreadTokenUsageUpdatedNotification;
  readonly "turn/started": V2TurnStartedNotification;
  readonly "hook/started": V2HookStartedNotification;
  readonly "turn/completed": V2TurnCompletedNotification;
  readonly "hook/completed": V2HookCompletedNotification;
  readonly "turn/diff/updated": V2TurnDiffUpdatedNotification;
  readonly "turn/plan/updated": V2TurnPlanUpdatedNotification;
  readonly "item/started": V2ItemStartedNotification;
  readonly "item/autoApprovalReview/started": V2ItemGuardianApprovalReviewStartedNotification;
  readonly "item/autoApprovalReview/completed": V2ItemGuardianApprovalReviewCompletedNotification;
  readonly "autoApprovalReview/strictReviewRequired": V2StrictReviewRequiredNotification;
  readonly "item/completed": V2ItemCompletedNotification;
  readonly "rawResponseItem/completed": V2RawResponseItemCompletedNotification;
  readonly "rawResponse/completed": V2RawResponseCompletedNotification;
  readonly "item/agentMessage/delta": V2AgentMessageDeltaNotification;
  readonly "item/plan/delta": V2PlanDeltaNotification;
  readonly "command/exec/outputDelta": V2CommandExecOutputDeltaNotification;
  readonly "process/outputDelta": V2ProcessOutputDeltaNotification;
  readonly "process/exited": V2ProcessExitedNotification;
  readonly "item/commandExecution/outputDelta": V2CommandExecutionOutputDeltaNotification;
  readonly "item/commandExecution/terminalInteraction": V2TerminalInteractionNotification;
  readonly "item/fileChange/outputDelta": V2FileChangeOutputDeltaNotification;
  readonly "item/fileChange/patchUpdated": V2FileChangePatchUpdatedNotification;
  readonly "serverRequest/resolved": V2ServerRequestResolvedNotification;
  readonly "item/mcpToolCall/progress": V2McpToolCallProgressNotification;
  readonly "mcpServer/oauthLogin/completed": V2McpServerOauthLoginCompletedNotification;
  readonly "mcpServer/startupStatus/updated": V2McpServerStatusUpdatedNotification;
  readonly "mcpServer/event/stream/notification": V2McpServerEventStreamNotification;
  readonly "account/updated": V2AccountUpdatedNotification;
  readonly "account/rateLimits/updated": V2AccountRateLimitsUpdatedNotification;
  readonly "app/list/updated": V2AppListUpdatedNotification;
  readonly "remoteControl/status/changed": V2RemoteControlStatusChangedNotification;
  readonly "externalAgentConfig/import/progress": V2ExternalAgentConfigImportProgressNotification;
  readonly "externalAgentConfig/import/completed": V2ExternalAgentConfigImportCompletedNotification;
  readonly "fs/changed": V2FsChangedNotification;
  readonly "item/reasoning/summaryTextDelta": V2ReasoningSummaryTextDeltaNotification;
  readonly "item/reasoning/summaryPartAdded": V2ReasoningSummaryPartAddedNotification;
  readonly "item/reasoning/textDelta": V2ReasoningTextDeltaNotification;
  readonly "thread/compacted": V2ContextCompactedNotification;
  readonly "model/rerouted": V2ModelReroutedNotification;
  readonly "model/verification": V2ModelVerificationNotification;
  readonly "modelProvider/authRecoveryStarted": V2AuthRecoveryNotification;
  readonly "modelProvider/authRecoveryCompleted": V2AuthRecoveryNotification;
  readonly "turn/moderationMetadata": V2TurnModerationMetadataNotification;
  readonly "model/safetyBuffering/updated": V2ModelSafetyBufferingUpdatedNotification;
  readonly warning: V2WarningNotification;
  readonly guardianWarning: V2GuardianWarningNotification;
  readonly deprecationNotice: V2DeprecationNoticeNotification;
  readonly configWarning: V2ConfigWarningNotification;
  readonly "fuzzyFileSearch/sessionUpdated": FuzzyFileSearchSessionUpdatedNotification;
  readonly "fuzzyFileSearch/sessionCompleted": FuzzyFileSearchSessionCompletedNotification;
  readonly "thread/realtime/started": V2ThreadRealtimeStartedNotification;
  readonly "thread/realtime/itemAdded": V2ThreadRealtimeItemAddedNotification;
  readonly "thread/realtime/item/started": V2ThreadRealtimeItemStartedNotification;
  readonly "thread/realtime/item/transcript/delta": V2ThreadRealtimeItemTranscriptDeltaNotification;
  readonly "thread/realtime/item/completed": V2ThreadRealtimeItemCompletedNotification;
  readonly "thread/realtime/transcript/delta": V2ThreadRealtimeTranscriptDeltaNotification;
  readonly "thread/realtime/transcript/done": V2ThreadRealtimeTranscriptDoneNotification;
  readonly "thread/realtime/outputAudio/delta": V2ThreadRealtimeOutputAudioDeltaNotification;
  readonly "thread/realtime/sdp": V2ThreadRealtimeSdpNotification;
  readonly "thread/realtime/error": V2ThreadRealtimeErrorNotification;
  readonly "thread/realtime/closed": V2ThreadRealtimeClosedNotification;
  readonly "windows/worldWritableWarning": V2WindowsWorldWritableWarningNotification;
  readonly "windowsSandbox/setupCompleted": V2WindowsSandboxSetupCompletedNotification;
  readonly "account/login/completed": V2AccountLoginCompletedNotification;
}

export type ClientRequestMethod = keyof ClientRequestParamsByMethod;
export type ClientNotificationMethod = "initialized";
export type ServerRequestMethod = keyof typeof SERVER_REQUEST_METHODS;
export type ServerNotificationMethod = keyof ServerNotificationParamsByMethod;

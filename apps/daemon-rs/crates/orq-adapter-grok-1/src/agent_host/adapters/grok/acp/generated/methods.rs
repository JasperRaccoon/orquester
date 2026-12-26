//! Port of apps/daemon/src/agent-host/adapters/grok/acp/_generated/methods.ts
//!
//! Written by `generate.mjs` at the crate's root; do not edit by hand.
use super::schema::{AuthenticateRequest, AuthenticateResponse, CancelNotification, CancelRequestNotification, CloseSessionRequest, CloseSessionResponse, CreateTerminalRequest, CreateTerminalResponse, ElicitationCompleteNotification, ElicitationRequest, ElicitationResponse, ForkSessionRequest, ForkSessionResponse, InitializeRequest, InitializeResponse, KillTerminalRequest, KillTerminalResponse, ListSessionsRequest, ListSessionsResponse, LoadSessionRequest, LoadSessionResponse, LogoutRequest, LogoutResponse, NewSessionRequest, NewSessionResponse, PromptRequest, PromptResponse, ReadTextFileRequest, ReadTextFileResponse, ReleaseTerminalRequest, ReleaseTerminalResponse, RequestPermissionRequest, RequestPermissionResponse, ResumeSessionRequest, ResumeSessionResponse, SessionNotification, SetSessionConfigOptionRequest, SetSessionConfigOptionResponse, SetSessionModeRequest, SetSessionModeResponse, SetSessionModelRequest, SetSessionModelResponse, TerminalOutputRequest, TerminalOutputResponse, WaitForTerminalExitRequest, WaitForTerminalExitResponse, WriteTextFileRequest, WriteTextFileResponse};

rt::string_enum! {
    /// Which side receives a method.
    pub enum AcpMethodSide { Agent = "agent", Client = "client", Protocol = "protocol" }
}
rt::string_enum! {
    /// `Notification`: the protocol defines no response type for it.
    pub enum AcpMethodKind { Request = "request", Notification = "notification" }
}

/// One row of [`ACP_METHOD_CATALOG`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AcpMethodDescriptor {
    pub side: AcpMethodSide,
    pub kind: AcpMethodKind,
    /// The name of its params type in `schema`.
    pub params: &'static str,
    /// The name of its result type; `None` for a notification.
    pub result: Option<&'static str>,
}

/// Every ACP method, which side receives it, whether it expects a result, and the
/// names of its params/result types in `./schema.ts`. `kind: "notification"` means
/// the protocol defines no response type for it.
pub const ACP_METHOD_CATALOG: &[(&str, AcpMethodDescriptor)] = &[
    ("authenticate", AcpMethodDescriptor { side: AcpMethodSide::Agent, kind: AcpMethodKind::Request, params: "AuthenticateRequest", result: Some("AuthenticateResponse") }),
    ("initialize", AcpMethodDescriptor { side: AcpMethodSide::Agent, kind: AcpMethodKind::Request, params: "InitializeRequest", result: Some("InitializeResponse") }),
    ("logout", AcpMethodDescriptor { side: AcpMethodSide::Agent, kind: AcpMethodKind::Request, params: "LogoutRequest", result: Some("LogoutResponse") }),
    ("session/cancel", AcpMethodDescriptor { side: AcpMethodSide::Agent, kind: AcpMethodKind::Notification, params: "CancelNotification", result: None }),
    ("session/close", AcpMethodDescriptor { side: AcpMethodSide::Agent, kind: AcpMethodKind::Request, params: "CloseSessionRequest", result: Some("CloseSessionResponse") }),
    ("session/fork", AcpMethodDescriptor { side: AcpMethodSide::Agent, kind: AcpMethodKind::Request, params: "ForkSessionRequest", result: Some("ForkSessionResponse") }),
    ("session/list", AcpMethodDescriptor { side: AcpMethodSide::Agent, kind: AcpMethodKind::Request, params: "ListSessionsRequest", result: Some("ListSessionsResponse") }),
    ("session/load", AcpMethodDescriptor { side: AcpMethodSide::Agent, kind: AcpMethodKind::Request, params: "LoadSessionRequest", result: Some("LoadSessionResponse") }),
    ("session/new", AcpMethodDescriptor { side: AcpMethodSide::Agent, kind: AcpMethodKind::Request, params: "NewSessionRequest", result: Some("NewSessionResponse") }),
    ("session/prompt", AcpMethodDescriptor { side: AcpMethodSide::Agent, kind: AcpMethodKind::Request, params: "PromptRequest", result: Some("PromptResponse") }),
    ("session/resume", AcpMethodDescriptor { side: AcpMethodSide::Agent, kind: AcpMethodKind::Request, params: "ResumeSessionRequest", result: Some("ResumeSessionResponse") }),
    ("session/set_config_option", AcpMethodDescriptor { side: AcpMethodSide::Agent, kind: AcpMethodKind::Request, params: "SetSessionConfigOptionRequest", result: Some("SetSessionConfigOptionResponse") }),
    ("session/set_mode", AcpMethodDescriptor { side: AcpMethodSide::Agent, kind: AcpMethodKind::Request, params: "SetSessionModeRequest", result: Some("SetSessionModeResponse") }),
    ("session/set_model", AcpMethodDescriptor { side: AcpMethodSide::Agent, kind: AcpMethodKind::Request, params: "SetSessionModelRequest", result: Some("SetSessionModelResponse") }),
    ("fs/read_text_file", AcpMethodDescriptor { side: AcpMethodSide::Client, kind: AcpMethodKind::Request, params: "ReadTextFileRequest", result: Some("ReadTextFileResponse") }),
    ("fs/write_text_file", AcpMethodDescriptor { side: AcpMethodSide::Client, kind: AcpMethodKind::Request, params: "WriteTextFileRequest", result: Some("WriteTextFileResponse") }),
    ("session/elicitation", AcpMethodDescriptor { side: AcpMethodSide::Client, kind: AcpMethodKind::Request, params: "ElicitationRequest", result: Some("ElicitationResponse") }),
    ("session/elicitation/complete", AcpMethodDescriptor { side: AcpMethodSide::Client, kind: AcpMethodKind::Notification, params: "ElicitationCompleteNotification", result: None }),
    ("session/request_permission", AcpMethodDescriptor { side: AcpMethodSide::Client, kind: AcpMethodKind::Request, params: "RequestPermissionRequest", result: Some("RequestPermissionResponse") }),
    ("session/update", AcpMethodDescriptor { side: AcpMethodSide::Client, kind: AcpMethodKind::Notification, params: "SessionNotification", result: None }),
    ("terminal/create", AcpMethodDescriptor { side: AcpMethodSide::Client, kind: AcpMethodKind::Request, params: "CreateTerminalRequest", result: Some("CreateTerminalResponse") }),
    ("terminal/kill", AcpMethodDescriptor { side: AcpMethodSide::Client, kind: AcpMethodKind::Request, params: "KillTerminalRequest", result: Some("KillTerminalResponse") }),
    ("terminal/output", AcpMethodDescriptor { side: AcpMethodSide::Client, kind: AcpMethodKind::Request, params: "TerminalOutputRequest", result: Some("TerminalOutputResponse") }),
    ("terminal/release", AcpMethodDescriptor { side: AcpMethodSide::Client, kind: AcpMethodKind::Request, params: "ReleaseTerminalRequest", result: Some("ReleaseTerminalResponse") }),
    ("terminal/wait_for_exit", AcpMethodDescriptor { side: AcpMethodSide::Client, kind: AcpMethodKind::Request, params: "WaitForTerminalExitRequest", result: Some("WaitForTerminalExitResponse") }),
    ("$/cancel_request", AcpMethodDescriptor { side: AcpMethodSide::Protocol, kind: AcpMethodKind::Notification, params: "CancelRequestNotification", result: None }),
];

/// `ACP_METHOD_CATALOG[method]`.
pub fn acp_method_descriptor(method: &str) -> Option<&'static AcpMethodDescriptor> {
    ACP_METHOD_CATALOG.iter().find(|(name, _)| *name == method).map(|(_, descriptor)| descriptor)
}

/// The params of every method that has them, by method.
#[derive(Clone, Debug, PartialEq)]
pub enum AcpMethodParams {
    /// `authenticate`.
    Authenticate(AuthenticateRequest),
    /// `initialize`.
    Initialize(InitializeRequest),
    /// `logout`.
    Logout(LogoutRequest),
    /// `session/cancel`.
    SessionCancel(CancelNotification),
    /// `session/close`.
    SessionClose(CloseSessionRequest),
    /// `session/fork`.
    SessionFork(ForkSessionRequest),
    /// `session/list`.
    SessionList(ListSessionsRequest),
    /// `session/load`.
    SessionLoad(LoadSessionRequest),
    /// `session/new`.
    SessionNew(NewSessionRequest),
    /// `session/prompt`.
    SessionPrompt(PromptRequest),
    /// `session/resume`.
    SessionResume(ResumeSessionRequest),
    /// `session/set_config_option`.
    SessionSetConfigOption(SetSessionConfigOptionRequest),
    /// `session/set_mode`.
    SessionSetMode(SetSessionModeRequest),
    /// `session/set_model`.
    SessionSetModel(SetSessionModelRequest),
    /// `fs/read_text_file`.
    FsReadTextFile(ReadTextFileRequest),
    /// `fs/write_text_file`.
    FsWriteTextFile(WriteTextFileRequest),
    /// `session/elicitation`.
    SessionElicitation(ElicitationRequest),
    /// `session/elicitation/complete`.
    SessionElicitationComplete(ElicitationCompleteNotification),
    /// `session/request_permission`.
    SessionRequestPermission(RequestPermissionRequest),
    /// `session/update`.
    SessionUpdate(SessionNotification),
    /// `terminal/create`.
    TerminalCreate(CreateTerminalRequest),
    /// `terminal/kill`.
    TerminalKill(KillTerminalRequest),
    /// `terminal/output`.
    TerminalOutput(TerminalOutputRequest),
    /// `terminal/release`.
    TerminalRelease(ReleaseTerminalRequest),
    /// `terminal/wait_for_exit`.
    TerminalWaitForExit(WaitForTerminalExitRequest),
    /// `$/cancel_request`.
    CancelRequest(CancelRequestNotification),
}

/// The result of every method that has one, by method.
#[derive(Clone, Debug, PartialEq)]
pub enum AcpMethodResult {
    /// `authenticate`.
    Authenticate(AuthenticateResponse),
    /// `initialize`.
    Initialize(InitializeResponse),
    /// `logout`.
    Logout(LogoutResponse),
    /// `session/close`.
    SessionClose(CloseSessionResponse),
    /// `session/fork`.
    SessionFork(ForkSessionResponse),
    /// `session/list`.
    SessionList(ListSessionsResponse),
    /// `session/load`.
    SessionLoad(LoadSessionResponse),
    /// `session/new`.
    SessionNew(NewSessionResponse),
    /// `session/prompt`.
    SessionPrompt(PromptResponse),
    /// `session/resume`.
    SessionResume(ResumeSessionResponse),
    /// `session/set_config_option`.
    SessionSetConfigOption(SetSessionConfigOptionResponse),
    /// `session/set_mode`.
    SessionSetMode(SetSessionModeResponse),
    /// `session/set_model`.
    SessionSetModel(SetSessionModelResponse),
    /// `fs/read_text_file`.
    FsReadTextFile(ReadTextFileResponse),
    /// `fs/write_text_file`.
    FsWriteTextFile(WriteTextFileResponse),
    /// `session/elicitation`.
    SessionElicitation(ElicitationResponse),
    /// `session/request_permission`.
    SessionRequestPermission(RequestPermissionResponse),
    /// `terminal/create`.
    TerminalCreate(CreateTerminalResponse),
    /// `terminal/kill`.
    TerminalKill(KillTerminalResponse),
    /// `terminal/output`.
    TerminalOutput(TerminalOutputResponse),
    /// `terminal/release`.
    TerminalRelease(ReleaseTerminalResponse),
    /// `terminal/wait_for_exit`.
    TerminalWaitForExit(WaitForTerminalExitResponse),
}

/// A key of [`ACP_METHOD_CATALOG`].
pub type AcpMethodWithParams = &'static str;

/// Method names the AGENT may call on us; everything else must take the unknown-method fallback.
pub const CLIENT_HANDLED_METHODS: &[AcpMethodWithParams] = &[
    "fs/read_text_file",
    "fs/write_text_file",
    "session/elicitation",
    "session/elicitation/complete",
    "session/request_permission",
    "session/update",
    "terminal/create",
    "terminal/kill",
    "terminal/output",
    "terminal/release",
    "terminal/wait_for_exit",
];

/// Method names WE may call on the agent.
pub const AGENT_CALLABLE_METHODS: &[AcpMethodWithParams] = &[
    "authenticate",
    "initialize",
    "logout",
    "session/cancel",
    "session/close",
    "session/fork",
    "session/list",
    "session/load",
    "session/new",
    "session/prompt",
    "session/resume",
    "session/set_config_option",
    "session/set_mode",
    "session/set_model",
];

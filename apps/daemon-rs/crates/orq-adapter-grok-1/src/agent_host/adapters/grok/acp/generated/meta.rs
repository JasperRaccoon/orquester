//! Port of apps/daemon/src/agent-host/adapters/grok/acp/_generated/meta.ts
//!
//! Written by `generate.mjs` at the crate's root; do not edit by hand.

/// The type of [`AGENT_METHODS`].
#[derive(Clone, Copy, Debug)]
pub struct AgentMethods {
    pub authenticate: &'static str,
    pub initialize: &'static str,
    pub logout: &'static str,
    pub session_cancel: &'static str,
    pub session_close: &'static str,
    pub session_fork: &'static str,
    pub session_list: &'static str,
    pub session_load: &'static str,
    pub session_new: &'static str,
    pub session_prompt: &'static str,
    pub session_resume: &'static str,
    pub session_set_config_option: &'static str,
    pub session_set_mode: &'static str,
    pub session_set_model: &'static str,
}
impl AgentMethods {
    /// `Object.values`.
    pub const fn values(&self) -> [&'static str; 14] {
        [self.authenticate, self.initialize, self.logout, self.session_cancel, self.session_close, self.session_fork, self.session_list, self.session_load, self.session_new, self.session_prompt, self.session_resume, self.session_set_config_option, self.session_set_mode, self.session_set_model]
    }
}
/// Methods the CLIENT calls on the AGENT.
pub const AGENT_METHODS: AgentMethods = AgentMethods {
    authenticate: "authenticate",
    initialize: "initialize",
    logout: "logout",
    session_cancel: "session/cancel",
    session_close: "session/close",
    session_fork: "session/fork",
    session_list: "session/list",
    session_load: "session/load",
    session_new: "session/new",
    session_prompt: "session/prompt",
    session_resume: "session/resume",
    session_set_config_option: "session/set_config_option",
    session_set_mode: "session/set_mode",
    session_set_model: "session/set_model",
};

/// The type of [`CLIENT_METHODS`].
#[derive(Clone, Copy, Debug)]
pub struct ClientMethods {
    pub fs_read_text_file: &'static str,
    pub fs_write_text_file: &'static str,
    pub session_elicitation: &'static str,
    pub session_elicitation_complete: &'static str,
    pub session_request_permission: &'static str,
    pub session_update: &'static str,
    pub terminal_create: &'static str,
    pub terminal_kill: &'static str,
    pub terminal_output: &'static str,
    pub terminal_release: &'static str,
    pub terminal_wait_for_exit: &'static str,
}
impl ClientMethods {
    /// `Object.values`.
    pub const fn values(&self) -> [&'static str; 11] {
        [self.fs_read_text_file, self.fs_write_text_file, self.session_elicitation, self.session_elicitation_complete, self.session_request_permission, self.session_update, self.terminal_create, self.terminal_kill, self.terminal_output, self.terminal_release, self.terminal_wait_for_exit]
    }
}
/// Methods the AGENT calls back into the CLIENT.
pub const CLIENT_METHODS: ClientMethods = ClientMethods {
    fs_read_text_file: "fs/read_text_file",
    fs_write_text_file: "fs/write_text_file",
    session_elicitation: "session/elicitation",
    session_elicitation_complete: "session/elicitation/complete",
    session_request_permission: "session/request_permission",
    session_update: "session/update",
    terminal_create: "terminal/create",
    terminal_kill: "terminal/kill",
    terminal_output: "terminal/output",
    terminal_release: "terminal/release",
    terminal_wait_for_exit: "terminal/wait_for_exit",
};

/// The type of [`PROTOCOL_METHODS`].
#[derive(Clone, Copy, Debug)]
pub struct ProtocolMethods {
    pub cancel_request: &'static str,
}
impl ProtocolMethods {
    /// `Object.values`.
    pub const fn values(&self) -> [&'static str; 1] {
        [self.cancel_request]
    }
}
/// Transport-level methods either side may send.
pub const PROTOCOL_METHODS: ProtocolMethods = ProtocolMethods {
    cancel_request: "$/cancel_request",
};

/// The ACP major version negotiated in `initialize`.
pub const ACP_PROTOCOL_VERSION: i64 = 1;
/// The upstream release these tables were generated from.
pub const ACP_SCHEMA_RELEASE: &str = "v0.11.3";

/// One of the names in the table above.
pub type AgentMethodName = &'static str;

/// One of the names in the table above.
pub type ClientMethodName = &'static str;

/// One of the names in the table above.
pub type ProtocolMethodName = &'static str;

/// One of the names in the table above.
pub type AcpMethodName = &'static str;

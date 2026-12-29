//! orq-auth-1: port of 14 TypeScript modules (see plan/PORTMAP.tsv).
/// The agent host's session-tool service (`orq-agent-host-session-tools-2`), over this crate's test toolkit.
#[cfg(test)]
mod agent_host {
    mod session_tools {
        mod definitions_test;
        mod host_test;
    }
}
/// `src/mcp/tools/`: the conversation and workflow tools as a chat calls them (`orq-mcp-tools-*`), over this crate's lookup and approvals.
#[cfg(test)]
mod mcp {
    mod tools {
        mod conversation_chat_test;
        mod workflows_grants_test;
    }
}
/// `src/agent-tools/`: the agent tools' grants (`agent-tools.json`), the approval port of the catalog executor, and their routes.
pub mod agent_tools {
    pub mod approval_port;
    pub mod routes;
    pub mod service;

    /// The production wiring of approvals, end to end through the catalog's executor.
    #[cfg(test)]
    mod executor_port_test;
    #[cfg(test)]
    pub(crate) mod testing;
}
/// `src/auth/`: the remote transport's sessions, throttles and second factor, and the auth routes.
pub mod auth {
    pub mod routes;
    pub mod second_factor;
    pub mod sessions;
    pub mod testing;
    pub mod throttle;
    pub mod totp;
}
/// `src/session-tools/`: the in-chat transport's routes, manifest refresher, legacy names and test tools. The rest is in
/// `orq-session-tools-1` and `orq-boxes-service-2`.
pub mod session_tools {
    pub mod legacy_aliases;
    pub mod route;
    pub mod session_tools_refresh;
    pub mod testing;
}

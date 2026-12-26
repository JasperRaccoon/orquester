//! orq-auth-1: port of 13 TypeScript modules (see plan/PORTMAP.tsv).
/// `src/agent-tools/`: the agent tools' grants (`agent-tools.json`), the approval port of the catalog executor, and their routes.
pub mod agent_tools {
    pub mod approval_port;
    pub mod routes;
    pub mod service;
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

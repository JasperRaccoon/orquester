//! orq-mcp-7: port of 9 TypeScript modules (see plan/PORTMAP.tsv).
/// `src/mcp/`: the executor every tool call goes through, and the external `/mcp` server.
pub mod mcp {
    pub mod executor;
    pub mod server;
}
/// `src/session-profiles/`: the REST surface, and the profile fixtures of the preparer and launch tests.
pub mod session_profiles {
    pub mod preparers {
        pub mod claude_testing;
        pub mod grok_testing;
    }
    pub mod routes;
}
/// `src/workflows/`: the agent block's catalogue check and session create, and the git triggers' event detection.
pub mod workflows {
    pub mod agent {
        pub mod create;
        pub mod preview;
    }
    pub mod triggers {
        pub mod git_events;
        pub mod glob;
    }
}

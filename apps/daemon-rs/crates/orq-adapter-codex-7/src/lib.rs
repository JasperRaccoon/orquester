//! orq-adapter-codex-7: port of 4 TypeScript modules (see plan/PORTMAP.tsv): test support other crates' pieces meet in. The scripted mock
//! `codex app-server` with a deterministic adapter context, the orchestrator seam over it, the workflow runtime booted as the daemon boots it,
//! and the MCP scenario world (the daemon's real routes over a fake agent host).
pub mod agent_host {
    pub mod adapters {
        pub mod codex {
            pub mod seam_testing;
            pub mod testing;
        }
    }
}
pub mod mcp {
    pub mod testing {
        pub mod scenario_world;
    }
}
pub mod workflows {
    pub mod testing {
        pub mod daemon_harness;
    }
}

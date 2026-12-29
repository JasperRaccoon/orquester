//! orq-agent-host-2: port of 9 TypeScript modules (see plan/PORTMAP.tsv).
/// `src/agent-host/`: the process entry and composition root, the secret redactor, and the test kit every host package's tests use.
pub mod agent_host {
    pub mod main;
    pub mod orchestration {
        pub mod testing;
    }
    pub mod session_tools {
        pub mod secret_redaction;
        pub mod testing;
    }
    pub mod two_hosts_fixture;
}

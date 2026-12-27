//! orq-adapter-opencode-4: port of 3 TypeScript modules (see plan/PORTMAP.tsv): one OpenCode thread's session, the SSE reader it listens
//! with, and the ingestion the OpenCode tests fold its events through.
pub mod agent_host {
    pub mod adapters {
        pub mod opencode {
            pub mod session;
            pub mod sse;
            pub mod testing {
                pub mod host;
            }
        }
    }
}

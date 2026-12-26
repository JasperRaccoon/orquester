//! orq-adapter-codex-5: port of 3 TypeScript modules (see plan/PORTMAP.tsv): the Codex adapter's permission modes, an Agent Profile thread's
//! own config, and the session (one `codex app-server` child per thread). The transport and the trackers are in `orq-adapter-codex-3`, the
//! normaliser and the session tools in `-4`, the adapter itself (`index.ts`) in `-6`, the scripted mock server its tests run on in `-7`.
//!
//! **Who holds whom.** The child's exit watcher holds the [`CodexSession`](agent_host::adapters::codex::session::CodexSession) strongly: a
//! session lives until its child's exit was handled, whoever dropped it. Every other callback the session registers (peer handlers, stderr
//! listeners, timers, held frames, the normaliser's thread id) holds a `Weak`.
pub mod agent_host {
    pub mod adapters {
        pub mod codex {
            pub mod modes;
            pub mod profile;
            pub mod session;
        }
        #[cfg(test)]
        mod opencode {
            mod prompt_closed_text_replay_test;
        }
    }
    /// A test file here of modules of another crate (`orq-agent-host-store-1`), over the real ingestion.
    #[cfg(test)]
    mod store {
        mod tool_output_test;
    }
}

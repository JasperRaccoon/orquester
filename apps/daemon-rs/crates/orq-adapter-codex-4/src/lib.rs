//! orq-adapter-codex-4: port of 7 TypeScript modules (see plan/PORTMAP.tsv): the Codex normaliser (`codex app-server` notifications to
//! runtime events), the item classification and collab-child routing it stands on, the history projection, the built-in image tool and
//! the session-tool wiring. The transport, the goal and usage trackers and the protocol types are in `orq-adapter-codex-3`.
//!
//! Frames enter as the JSON they came as (`&Value`): `raw.payload` hands on the whole frame, which the typed protocol would trim.
//!
//! Events leave as [`RuntimeEventDraft`](agent_host::adapters::codex::normalise::RuntimeEventDraft)s, which the session stamps.
pub mod agent_host {
    pub mod adapters {
        pub mod codex {
            pub mod child_routing;
            pub mod fold_testing;
            pub mod history;
            pub mod image_generation;
            pub mod items;
            pub mod normalise;
            pub mod session_tools;
            #[cfg(test)]
            pub mod test_support;
        }
    }
    #[cfg(test)]
    mod ingestion {
        mod assistant_phase_test;
    }
}

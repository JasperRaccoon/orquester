//! orq-knowledge-linking-2: port of 9 TypeScript modules (see plan/PORTMAP.tsv).
/// `src/knowledge/linking/`: the linking service with its state file, the turn the graphs share, automatic re-linking, pair checks, the prompts of
/// the other graphs, and the daemon's worker chats with their managed profile. The rest of `linking/` is in `orq-knowledge-linking-1`.
pub mod knowledge {
    pub mod linking {
        pub mod daemon_workers;
        pub mod fixtures {
            pub mod tiktok_guides;
        }
        pub mod indexer_profile;
        pub mod pair_checks;
        pub mod prompts;
        pub mod relink;
        pub mod service;
        pub mod state;
        pub mod turn;

        /// `inbox.ts`'s worker tasks in parts: they need the executor of `orq-mcp-7`.
        #[cfg(test)]
        pub(crate) mod inbox_pages_test;
    }

    /// Tests of `orq-knowledge-search-3`'s summaries and excerpts: they read this crate's guides.
    #[cfg(test)]
    mod search {
        mod concept_family_summaries_test;
        mod concept_summaries_test;
        mod excerpts_test;
        mod test_kit;
    }
}

/// The knowledge tools' tests: they need the executor of `orq-mcp-7`.
#[cfg(test)]
mod mcp {
    mod tools {
        mod knowledge_test;
    }
}

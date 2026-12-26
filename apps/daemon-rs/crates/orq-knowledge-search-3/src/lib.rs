//! orq-knowledge-search-3: port of 10 TypeScript modules (see plan/PORTMAP.tsv).
/// `src/knowledge/search/`: hybrid search with the read views over the knowledge base, insights, link gaps, the LLM summaries of concepts and
/// concept families, excerpts, the search fakes and the retrieval evaluation. The rest of `search/` is in `orq-knowledge-transfer-1` and
/// `orq-knowledge-search-{1,2}`.
pub mod knowledge {
    pub mod search {
        pub mod concept_family_summaries;
        pub mod concept_summaries;
        pub mod eval {
            pub mod corpus;
            pub mod harness;
        }
        pub mod excerpts;
        pub mod gaps;
        pub mod insights;
        pub mod mentions;
        #[allow(clippy::module_inception)]
        pub mod search;
        pub mod test_fakes;
    }
}

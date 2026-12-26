//! orq-knowledge-search-1: port of 13 TypeScript modules (see plan/PORTMAP.tsv).
/// `src/knowledge/search/`: the concept graph, BM25, scopes, filters and facets, contradictions, and the concept merges, families and
/// vectors over the graph. The rest of `search/` is in `orq-knowledge-transfer-1` and `orq-knowledge-search-{2,3}`.
pub mod knowledge {
    /// `linking/context.ts`'s tests: they need this crate's fake vector index.
    #[cfg(test)]
    mod linking {
        mod context_test;
    }
    pub mod search {
        pub mod bm25;
        pub mod concept_attribution;
        pub mod concept_families;
        pub mod concept_merge_checks;
        pub mod concept_merges;
        pub mod concept_vectors;
        pub mod contradictions;
        pub mod facets;
        pub mod fake_vector_index;
        pub mod filters;
        pub mod graph;
        pub mod same_question;
        pub mod visibility;
    }
}

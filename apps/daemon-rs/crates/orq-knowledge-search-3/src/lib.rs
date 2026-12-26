//! orq-knowledge-search-3: port of 10 TypeScript modules (see plan/PORTMAP.tsv).
/// `src/knowledge/search/`: hybrid search with the read views over the knowledge base, insights, link gaps, the LLM summaries of concepts and
/// concept families, excerpts, the search fakes and the retrieval evaluation. The rest of `search/` is in `orq-knowledge-transfer-1` and
/// `orq-knowledge-search-{1,2}`.
pub mod knowledge {
    /// `routes-graphs.ts`'s tests: they need this crate's silent logger.
    #[cfg(test)]
    mod routes_graphs_test;
    pub mod search {
        pub mod concept_family_summaries;
        pub mod concept_summaries;
        pub mod eval {
            pub mod corpus;
            #[cfg(test)]
            mod eval_test;
            pub mod harness;
        }
        pub mod excerpts;
        pub mod gaps;
        pub mod insights;
        pub mod mentions;
        #[allow(clippy::module_inception)]
        pub mod search;
        pub mod test_fakes;

        // The tests of the rest of `search/`: they need this crate's fakes.
        #[cfg(test)]
        mod concept_merge_checks_test;
        #[cfg(test)]
        mod concept_merges_test;
        #[cfg(test)]
        mod concept_vectors_test;
        #[cfg(test)]
        mod concept_attribution_test;
        #[cfg(test)]
        mod cluster_labels_test;
        #[cfg(test)]
        mod embedder_model_test;
        #[cfg(test)]
        mod facets_test;
        #[cfg(test)]
        mod graph_merges_test;
        #[cfg(test)]
        mod graph_test;
        #[cfg(test)]
        mod same_question_test;
        #[cfg(test)]
        mod search_perf_test;
        #[cfg(test)]
        mod similarity_perf_test;
        #[cfg(test)]
        mod similarity_test;
        #[cfg(test)]
        mod test_kit;
        #[cfg(test)]
        mod vector_index_test;
        #[cfg(test)]
        mod vector_cache_test;
    }
}

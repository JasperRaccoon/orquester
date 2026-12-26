//! orq-knowledge-search-2: port of 4 TypeScript modules (see plan/PORTMAP.tsv).
/// `src/knowledge/search/`: similar entries, near-copies, the similarity graph with its communities, and the LLM names of its clusters. The rest
/// of `search/` is in `orq-knowledge-transfer-1` and `orq-knowledge-search-{1,3}`.
pub mod knowledge {
    pub mod search {
        pub mod cluster_labels;
        pub mod communities;
        pub mod near_copy;
        pub mod similarity;
    }
}

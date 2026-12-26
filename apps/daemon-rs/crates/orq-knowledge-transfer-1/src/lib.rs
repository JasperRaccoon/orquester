//! orq-knowledge-transfer-1: port of 18 TypeScript modules (see plan/PORTMAP.tsv).
/// `src/knowledge/`: the embedder, chunking and the vector index of search; the entry store; the graph file (export, import) and updating a
/// copy from one. The rest is in `orq-knowledge-linking-{1,2}`, `orq-knowledge-search-{1,2,3}` and `orq-knowledge-1`.
pub mod knowledge {
    pub mod search {
        pub mod embedder;
        pub mod text;
        pub mod vector_cache;
        pub mod vector_index;
    }
    pub mod store {
        pub mod entry_file;
        pub mod fs;
        pub mod ids;
        pub mod normalize;
        #[allow(clippy::module_inception)]
        pub mod store;
    }
    pub mod transfer {
        pub mod baseline;
        pub mod graph_file;
        pub mod text_diff;
        pub mod unpack_worker;
        pub mod update_build;
        pub mod update_plan;
        pub mod update_preview;
        pub mod zip_pack_worker;
        pub mod zip_writer;
    }
}

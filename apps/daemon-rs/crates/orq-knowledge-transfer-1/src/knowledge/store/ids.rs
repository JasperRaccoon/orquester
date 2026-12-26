//! Port of apps/daemon/src/knowledge/store/ids.ts

/// `ke_` + 12 lowercase base32 characters (60 random bits).
pub fn new_knowledge_entry_id() -> String {
    todo!()
}

/// `kc_` + 10 lowercase base32 characters (50 random bits).
pub fn new_knowledge_collection_id() -> String {
    todo!()
}

/// `kg_` + 10 lowercase base32 characters (50 random bits). Never the root graph's fixed id (base32 has no `0`).
pub fn new_knowledge_graph_id() -> String {
    todo!()
}

/// `kl_` + 16 lowercase base32 characters (80 random bits): a graph's lineage id (update-from-file spec).
pub fn new_knowledge_lineage_id() -> String {
    todo!()
}

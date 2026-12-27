//! Port of apps/daemon/src/knowledge/store/ids.ts

const BASE32: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";

fn base32(length: usize) -> String {
    rt::crypto::random_bytes(length).into_iter().map(|byte| char::from(BASE32[usize::from(byte & 31)])).collect()
}

/// `ke_` + 12 lowercase base32 characters (60 random bits).
pub fn new_knowledge_entry_id() -> String {
    format!("ke_{}", base32(12))
}

/// `kc_` + 10 lowercase base32 characters (50 random bits).
pub fn new_knowledge_collection_id() -> String {
    format!("kc_{}", base32(10))
}

/// `kg_` + 10 lowercase base32 characters (50 random bits). Never the root graph's fixed id (base32 has no `0`).
pub fn new_knowledge_graph_id() -> String {
    format!("kg_{}", base32(10))
}

/// `kl_` + 16 lowercase base32 characters (80 random bits): a graph's lineage id (update-from-file spec).
pub fn new_knowledge_lineage_id() -> String {
    format!("kl_{}", base32(16))
}

//! orq-knowledge-1: port of 8 TypeScript modules (see plan/PORTMAP.tsv).
/// `src/knowledge/`: the plugin's service, its graphs on disk, its settings, what a calling chat sees, the data, linking and settings routes, and the
/// service's test fakes. The rest is in `orq-knowledge-transfer-1`, `orq-knowledge-search-{1,2,3}` and `orq-knowledge-linking-{1,2}`.
pub mod knowledge {
    pub mod graphs;
    pub mod routes_data;
    pub mod routes_linking;
    pub mod service;
    pub mod settings;
    pub mod settings_routes;
    pub mod test_fakes;
    pub mod visibility;
}

/// `registry.test.ts` alone: the catalog itself is in `orq-mcp-catalog-{1,2}`.
#[cfg(test)]
mod mcp {
    mod catalog {
        mod registry_test;
    }
}

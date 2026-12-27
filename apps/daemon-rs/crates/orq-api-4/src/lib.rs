//! orq-api-4: port of 8 TypeScript modules (see plan/PORTMAP.tsv).
pub mod api_pkg {
    pub mod agent_chat {
        #[cfg(test)]
        mod fold_caused_by_test;
        #[cfg(test)]
        mod fold_retention_test;
        pub mod fold_snapshot;
        pub mod handoff;
        #[cfg(test)]
        mod lineage_test;
    }
    pub mod agent_tools;
    pub mod desktops;
    pub mod forge_links;
    pub mod gpt_image;
    pub mod knowledge;
    pub mod plugins;
}

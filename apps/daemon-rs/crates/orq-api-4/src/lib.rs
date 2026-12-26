//! orq-api-4: port of 8 TypeScript modules (see plan/PORTMAP.tsv).
pub mod api_pkg {
    pub mod agent_chat {
        pub mod fold_snapshot;
        pub mod handoff;
    }
    pub mod agent_tools;
    pub mod desktops;
    pub mod forge_links;
    pub mod gpt_image;
    pub mod knowledge;
    pub mod plugins;
}

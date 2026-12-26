//! orq-boxes-remote-2: port of 13 TypeScript modules (see plan/PORTMAP.tsv).
pub mod boxes {
    /// `src/boxes/remote/`. The rest of these directories (`fs/project_fs`, `exec/testing`, …) is in `orq-boxes-remote-1`.
    pub mod remote {
        pub mod exec {
            pub mod dev_forwards;
            pub mod env;
            pub mod git;
            pub mod run;
            pub mod sandbox;
            pub mod stats;
            pub mod terminals;
        }
        pub mod fs {
            pub mod archive;
            pub mod routes;
            pub mod test_box;
        }
        pub mod gh_api;
        pub mod git_auth;
        pub mod mcp_bridge;

        #[cfg(test)]
        mod handler_hub_test;
    }
}

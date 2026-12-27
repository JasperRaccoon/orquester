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

            // Tests of `orq-boxes-remote-1`'s modules, and of `orq-mcp-3`'s `FsTools`, over the box disk double.
            #[cfg(test)]
            mod fs_tools_test;
            #[cfg(test)]
            mod images_test;
            #[cfg(test)]
            mod project_fs_test;
            #[cfg(test)]
            mod search_test;
            #[cfg(test)]
            mod secret_files_test;
        }
        pub mod gh_api;
        pub mod git_auth;
        pub mod mcp_bridge;

        #[cfg(test)]
        mod handler_hub_test;
    }

    /// `orq-boxes-temporary-1`'s tools, over the box disk double.
    #[cfg(test)]
    mod temporary {
        mod tools_test;
    }
}

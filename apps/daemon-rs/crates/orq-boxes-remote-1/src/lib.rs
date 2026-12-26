//! orq-boxes-remote-1: port of 10 TypeScript modules (see plan/PORTMAP.tsv).
pub mod boxes {
    /// `src/boxes/remote/`. The rest of these directories (`fs/routes`, `exec/terminals`, `desktop/index`, …) is in `orq-boxes-remote-2`.
    pub mod remote {
        pub mod browser {
            pub mod box_browsers;
        }
        pub mod desktop {
            pub mod suggestions;
        }
        pub mod exec {
            pub mod testing;
        }
        pub mod fs {
            pub mod errors;
            pub mod exec;
            pub mod images;
            pub mod paths;
            pub mod project_fs;
            pub mod search;
            pub mod secret_files;
        }
    }
}

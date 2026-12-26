//! orq-boxes-service-1: port of 14 TypeScript modules (see plan/PORTMAP.tsv).
pub mod boxes {
    /// `src/boxes/github/`: the setup driver and the OIDC check. The control repo is in `orq-boxes-github-1`.
    pub mod github {
        pub mod blacksmith_setup;
        pub mod oidc;
    }
    /// `src/boxes/hub/`: the daemon's end of the box links. Its `index.ts` and `routes.ts` are in `orq-boxes-service-2`.
    pub mod hub {
        pub mod auth;
        pub mod builds;
        #[allow(clippy::module_inception)]
        pub mod hub;
        pub mod relay;
    }
    /// `src/boxes/service/`: setup, placement, projects and settings. The store is in `orq-root-4`, `index.ts` in `orq-boxes-service-2`.
    pub mod service {
        pub mod connection_check;
        pub mod git_setup;
        pub mod lifecycle;
        pub mod placement;
        pub mod projects;
        pub mod settings;
    }
    pub mod tailscale {
        pub mod keys;
        pub mod local;
    }
}

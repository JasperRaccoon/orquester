//! orq-devices-hosts-4: port of 15 TypeScript modules (see plan/PORTMAP.tsv).
pub mod devices {
    pub mod direct {
        /// `hub-paths.mjs` as the daemon's hub proxy reads it (the file itself is an asset the stream gate runs).
        pub mod hub_paths;
        #[cfg(test)]
        mod routes_test;
    }
    pub mod hosts {
        pub mod vphone {
            pub mod agent_actions;
            pub mod bridge;
            pub mod cli;
            pub mod factory;
            pub mod guest_client;
            pub mod host;
            pub mod readiness;
            pub mod screen_protocol;
            pub mod snapshot;
            pub mod testing;
        }
    }
    pub mod http_routes;
    pub mod hub_proxy;
    pub mod mjpeg_still_frame;
    pub mod wiring;
    pub mod ws_routes;
}

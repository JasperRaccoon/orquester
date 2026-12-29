//! orq-devices-hosts-2: port of 19 TypeScript modules (see plan/PORTMAP.tsv).
pub mod devices {
    /// `src/devices/direct/`: the viewer's direct route to an owner's machine. `gate.mjs` and `hub-paths.mjs` stay JavaScript (assets).
    pub mod direct {
        pub mod machine_gate;
        pub mod routes;
        pub mod serve;
    }
    pub mod hosts {
        /// `src/devices/hosts/box/` (`box` is a Rust keyword: `hosts::r#box::host`). The Linux side is in `orq-devices-hosts-1`.
        pub mod r#box {
            pub mod agent_device_config;
            pub mod android_darwin;
            pub mod host;
            pub mod host_status;
            pub mod local_agent_device;
            pub mod problems;
            pub mod shared_load;
            pub mod sim_pool;
            pub mod simctl;
            pub mod simslim;
            pub mod simslim_capacity;
            pub mod testing;
        }
    }
}
/// `src/tailnet/`: Tailscale on the daemon host, daemon-level.
pub mod tailnet {
    pub mod address_users;
    pub mod decide;
    pub mod routes;
    pub mod service;
}

//! orq-devices-hosts-1: port of 7 TypeScript modules (see plan/PORTMAP.tsv).
pub mod devices {
    /// `src/devices/hosts/`: this machine as a device host, and what the box hosts share.
    pub mod hosts {
        /// `src/devices/hosts/box/` (`box` is a Rust keyword: `hosts::r#box::remote`).
        pub mod r#box {
            pub mod android_remote;
            pub mod android_testing;
            pub mod local_namespace;
            pub mod remote;
            pub mod rental;
        }
        pub mod android_common;
        pub mod local_android;
    }
}

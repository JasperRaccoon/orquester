//! orq-devices-hosts-3: port of 8 TypeScript modules (see plan/PORTMAP.tsv).
pub mod devices {
    pub mod hosts {
        /// `src/devices/hosts/box/` (`box` is a Rust keyword: `hosts::r#box::android_host`). The rest is in `orq-devices-hosts-1` and `-2`.
        pub mod r#box {
            pub mod android_executor;
            pub mod android_executor_darwin;
            pub mod android_host;
            pub mod android_host_base;
            pub mod win32_android_host;
            pub mod win32_executor;
            pub mod win32_remote;
        }
        pub mod box_host;
    }
}

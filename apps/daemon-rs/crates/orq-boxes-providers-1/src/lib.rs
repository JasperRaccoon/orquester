//! orq-boxes-providers-1: port of 20 TypeScript modules (see plan/PORTMAP.tsv).
pub mod boxes {
    /// `src/boxes/providers/`. Its `index.ts`, `vm-providers.ts` and `gpu-providers.ts` are in `orq-boxes-providers-2`.
    pub mod providers {
        pub mod civo;
        pub mod cloudrift;
        pub mod digitalocean;
        pub mod gpu_common;
        pub mod gpu_price_tables;
        pub mod hetzner;
        pub mod http;
        pub mod jarvislabs;
        pub mod linode;
        pub mod massed;
        pub mod morph;
        pub mod price_tables;
        pub mod runpod;
        pub mod tensordock;
        pub mod thunder;
        pub mod vastai;
        pub mod vm_common;
        pub mod vultr;
    }
    pub mod temporary;
}

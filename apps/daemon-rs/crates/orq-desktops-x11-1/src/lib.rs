//! orq-desktops-x11-1: port of 9 TypeScript modules (see plan/PORTMAP.tsv).
pub mod desktops {
    pub mod automation {
        pub mod pixels;
    }
    pub mod suggestions;
    pub mod windows;
    pub mod x11 {
        pub mod connection;
        pub mod damage;
        pub mod protocol;
        pub mod xauth;
        pub mod xres;
        pub mod xtest;
    }
}

//! orq-boxes-service-2: port of 26 TypeScript modules (see plan/PORTMAP.tsv).
/// `src/boxes/`: the box service assembled, the hub's remote routes, and the VM desktops and GUI installer.
pub mod boxes {
    pub mod hub;
    pub mod remote {
        pub mod desktop;
        pub mod gui;
    }
    pub mod service;
}
/// `src/machines/`: the ports between the machines registry and what acts on machines, and Wake-on-LAN. The registry is in another crate.
pub mod machines {
    pub mod ports;
    pub mod wake;
}
/// `src/self-update/`.
pub mod self_update {
    pub mod routes;
    pub mod service;
}
/// `src/session-tools/`: a thread's instruction block and tool manifest. The refresh service is in another crate.
pub mod session_tools {
    pub mod instructions;
    pub mod manifest;
}

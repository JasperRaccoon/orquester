//! orq-desktops-1: port of 14 TypeScript modules (see plan/PORTMAP.tsv).
/// `src/desktops/`. The rest of it is in `orq-desktops-automation-1` (errors, control, automation, screenshots) and `orq-desktops-x11-1`
/// (windows, suggestions, x11).
pub mod desktops {
    pub mod audio;
    pub mod desktop_host;
    pub mod host_env;
    pub mod host_status;
    pub mod http_routes;
    pub mod integration_testing;
    pub mod manager;
    pub mod ogg_opus;
    pub mod reconcile;
    pub mod store;
    pub mod voxl;
    pub mod voxl_streams;
    pub mod ws_routes;
}

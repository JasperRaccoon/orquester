//! Port of apps/daemon/src/boxes/hub/index.ts
//!
//! The daemon's end of the box links: the hub and the `orq-agent` builds (in `orq-boxes-service-1`), and the remote routes.
pub mod routes;
pub mod test_helpers;

/// TS `BOX_AGENT_SOURCE_DIR` is [`box_agent_source_dir`].
pub use orq_boxes_service_1::boxes::hub::builds::{BoxAgentBuild, BoxAgentBuilds, BoxAgentBuildsOptions, box_agent_source_dir, create_box_agent_builds};
pub use orq_boxes_service_1::boxes::hub::hub::{BoxHubDeps, BoxHubLogger, BoxHubServer, BoxRecordStore, create_box_hub};
pub use routes::{BOX_HUB_PUBLIC_ROUTES, register_box_hub_routes};

#[cfg(test)]
#[path = "hub_test.rs"]
mod hub_test;
#[cfg(test)]
#[path = "agent_integration_test.rs"]
mod agent_integration_test;

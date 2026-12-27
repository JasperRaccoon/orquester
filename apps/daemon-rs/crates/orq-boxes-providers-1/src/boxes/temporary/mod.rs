//! Port of apps/daemon/src/boxes/temporary/index.ts
//!
//! Temporary boxes for agent chats (Ephemeral AI VMs spec §13): the daemon side of the box MCP tools. `contract`: the
//! [`TemporaryBoxes`] seam the box service implements and the operation shapes; `tools`: ownership, operations, chat-close
//! cleanup; `routes`: the temporary-box routes. `contract` and `tools` are in `orq-boxes-temporary-1`.
pub mod routes;

pub use orq_boxes_temporary_1::boxes::temporary::contract::*;
pub use orq_boxes_temporary_1::boxes::temporary::tools::{
    BoxCallOptions, BoxOutcome, BoxRefusal, TemporaryBoxTools, TemporaryBoxToolsDeps, TemporaryBoxesConnection,
};
pub use routes::register_temporary_box_routes;

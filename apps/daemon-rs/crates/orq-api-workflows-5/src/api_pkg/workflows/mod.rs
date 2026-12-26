//! Port of packages/api/src/workflows/index.ts
//!
//! `@orquester/api`'s workflow contracts and helpers, whichever crate holds them.

pub mod layout;
pub mod outline;
pub mod patch;
pub mod prompt_safety;
pub mod triggers_text;

pub use orq_api_workflows_2::api_pkg::workflows::types::*;
pub use orq_api_workflows_1::api_pkg::workflows::expressions::*;
pub use self::prompt_safety::*;
pub use orq_api_workflows_2::api_pkg::workflows::expression_preview::*;
pub use orq_api_workflows_1::api_pkg::workflows::rules::*;
pub use orq_api_workflows_3::api_pkg::workflows::graph::*;
pub use orq_api_workflows_2::api_pkg::workflows::fields::*;
pub use orq_api_workflows_4::api_pkg::workflows::validate::*;
pub use orq_api_workflows_3::api_pkg::workflows::inputs::*;
pub use orq_api_workflows_2::api_pkg::workflows::summary_errors::*;
pub use orq_api_workflows_4::api_pkg::workflows::agent_catalog::*;
pub use self::patch::*;
pub use self::layout::*;
pub use orq_api_workflows_2::api_pkg::workflows::schedule::*;
pub use self::triggers_text::*;
pub use orq_api_workflows_3::api_pkg::workflows::block_types::*;
pub use orq_api_workflows_2::api_pkg::workflows::guide::*;
pub use orq_api_workflows_2::api_pkg::workflows::templates::*;
pub use self::outline::*;
pub use orq_api_workflows_2::api_pkg::workflows::references::*;
pub use orq_api_workflows_4::api_pkg::workflows::outcomes::*;

// Tests of the guide's recipes and the templates: they need every module here.
#[cfg(test)]
#[path = "guide_test.rs"]
mod guide_test;
#[cfg(test)]
#[path = "templates_test.rs"]
mod templates_test;

//! Port of apps/daemon/src/gpt-image/tool-port.ts
//!
//! What the `generate_image` tool reaches through `DaemonApi` (design `docs/superpowers/specs/2026-11-10-gpt-image-plugin-design.md` §6): the GPT Image
//! service's one agent operation. Types and one adapter; the types live in the contracts crate, below the tool module.
use async_trait::async_trait;
use orq_contracts_1::mcp::daemon_api_contract::{DaemonOutcome, DaemonRefusal};
use rt::Result;
use rt::abort::AbortSignal;
use std::rc::Rc;

pub use orq_contracts_1::mcp::daemon_api_contract::{GptImageCallOptions, GptImageToolImage, GptImageToolInput, GptImageToolResult};

/// The service's agent operation.
#[async_trait(?Send)]
pub trait GptImageToolPort {
    /// Fails with `GptImageError`s.
    async fn generate(&self, input: GptImageToolInput, signal: AbortSignal) -> Result<GptImageToolResult>;
}

/// The answer without a port.
fn unwired() -> DaemonRefusal {
    DaemonRefusal::new("GPT_IMAGE_DISABLED", "GPT Image is not available here.")
}

/// Run the operation for the calling agent's chat: refuses callers that are not an agent chat, and turns a `GptImageError` into a refusal. Anything else is
/// logged and answered `INTERNAL`.
pub async fn run_gpt_image_tool(port: Option<Rc<dyn GptImageToolPort>>, input: GptImageToolInput, opts: GptImageCallOptions) -> DaemonOutcome<GptImageToolResult> {
    todo!()
}

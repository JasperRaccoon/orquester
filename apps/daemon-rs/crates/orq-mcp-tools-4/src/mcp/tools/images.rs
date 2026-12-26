//! Port of apps/daemon/src/mcp/tools/images.ts
//!
//! Catalog family `images` (GPT Image design `docs/superpowers/specs/2026-11-10-gpt-image-plugin-design.md` §6): `generate_image`,
//! chat-only, advertised while the GPT Image plugin is on and a Codex account can make images (`session_tools/manifest.rs`). Act
//! tier, no card: it cannot cost money (the ChatGPT plan's own limits apply).
//!
//! One call: the reference images are resolved by the shared chat-images module (paths, `recent:N`, `attachment:<id>`; nothing is
//! sent upstream when one fails), the daemon's GPT Image service generates the image (and writes the project copy when asked), and
//! the image is stored as an attachment of the calling chat. The result is the image itself, then JSON with an `imageRef` (kept
//! through slimming) the chat row shows inline.
//!
//! Everything goes through `DaemonApi`: this module imports types, pure contracts and the DaemonApi-only chat-images helpers.
use orq_mcp_catalog_1::mcp::catalog::contract::AnyOrquesterTool;
use std::rc::Rc;

const DISABLED: &str = "GPT Image is off. Ask the owner to turn it on in Settings → Plugins.";
/// Past this many bytes the image is not inlined (base64 stays under the providers' ~5 MB image cap).
const INLINE_IMAGE_MAX_BYTES: usize = 3_700_000;

fn generate_image() -> AnyOrquesterTool {
    todo!()
}

thread_local! {
    static FAMILY: Rc<[AnyOrquesterTool]> = Rc::from([generate_image()]);
}

/// This family in the catalog (`catalog/mod.rs`): every call returns the same tools.
pub fn images_family() -> Rc<[AnyOrquesterTool]> {
    FAMILY.with(Rc::clone)
}

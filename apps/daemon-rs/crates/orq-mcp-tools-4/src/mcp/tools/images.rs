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
use super::{chat_caller, object, own_chat_claim, set, tool_error, unwrap};
use orq_api_5::api_pkg::ToolsetId;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    ChatImageReference, GENERATE_IMAGE_TOOL_NAME, IMAGE_CAPTION_MAX_LENGTH, ImageToolReference, bound_image_tool_reference, chat_image_markdown,
    parse_chat_image_source,
};
use orq_contracts_1::mcp::daemon_api_contract::{GptImageCallOptions, GptImageToolImage, GptImageToolInput};
use orq_mcp_1::mcp::errors::ToolError;
use orq_mcp_5::mcp::chat_images::{ChatImageInput, resolve_chat_images, store_chat_image};
use orq_mcp_catalog_1::mcp::catalog::contract::{
    AnyOrquesterTool, Audience, CallContext, OrquesterTool, ScopeContext, ScopeReads, Tier, ToolAnnotations, ToolResultKind, ToolRunResult, ToolSpec,
    define_tool,
};
use orq_session_tools_1::session_tools::results::{SessionToolImage, image_result};
use rt::json;
use rt::{Result, base64, str16};
use serde::Deserialize;
use serde_json::json;
use std::rc::Rc;
use zod::z;

const DISABLED: &str = "GPT Image is off. Ask the owner to turn it on in Settings → Plugins.";
/// Past this many bytes the image is not inlined (base64 stays under the providers' ~5 MB image cap).
const INLINE_IMAGE_MAX_BYTES: usize = 3_700_000;

/// One `images` entry as the chat-images module takes it: a chat source (`recent:N`, `attachment:<id>`) or a path.
fn image_input(entry: &str) -> ChatImageInput {
    let text = str16::trim(entry);
    if parse_chat_image_source(text).is_some() { ChatImageInput::from_ref(text) } else { ChatImageInput::from_path(text) }
}

fn caption(prompt: &str) -> String {
    let line = rt::re!(r"[\u0000-\u001f\u007f\s]+", "g").replace(prompt, " ");
    let line = str16::trim(&line);
    if str16::len(line) > IMAGE_CAPTION_MAX_LENGTH { format!("{}…", str16::slice(line, 0, IMAGE_CAPTION_MAX_LENGTH as i64 - 1)) } else { line.to_owned() }
}

#[derive(Deserialize)]
struct GenerateArgs {
    prompt: String,
    images: Option<Vec<String>>,
    transparent: Option<bool>,
    save_as: Option<String>,
}

async fn run_generate(args: GenerateArgs, ctx: CallContext) -> Result<ToolRunResult> {
    let caller = chat_caller(&ctx.caller, GENERATE_IMAGE_TOOL_NAME)?;
    let api = &*ctx.api;
    let Some(generate_image) = api.optional().generate_image else { return Err(tool_error("GPT_IMAGE_DISABLED", DISABLED)) };
    let references: Vec<ChatImageInput> = args.images.iter().flatten().map(|entry| image_input(entry)).collect();
    let resolved = if references.is_empty() { vec![] } else { resolve_chat_images(api, &ctx.caller, &references, "images").await? };
    let input = GptImageToolInput {
        prompt: args.prompt.clone(),
        images: resolved.into_iter().map(|image| GptImageToolImage { bytes: image.bytes, mime_type: image.mime_type }).collect(),
        transparent: args.transparent == Some(true),
        save_as: args.save_as,
        project_path: caller.project_path.clone(),
        in_box: caller.project_box_id.is_some(),
    };
    let made = unwrap(generate_image(input, GptImageCallOptions { signal: Some(ctx.signal.clone()), ..Default::default() }).await?)?;
    let path = json::non_empty(made.path.as_deref());
    let attachment_id = match store_chat_image(api, &ctx.caller, made.bytes.clone(), made.mime_type, &made.name).await {
        Ok(id) => id,
        Err(error) => {
            // The project copy is written by then: say where, so a retry shows it rather than making another (-v2).
            let (Some(path), Some(refusal)) = (path, error.downcast_ref::<ToolError>()) else { return Err(error) };
            let at = made.relative_path.as_deref().unwrap_or(path);
            let message = format!("{} The image was made and saved in the project as {at}: show it with show_image instead of generating it again.", refusal.message);
            return Err(ToolError { message, ..refusal.clone() }.into());
        }
    };
    let text = caption(&args.prompt);
    let revised_prompt = json::non_empty(made.revised_prompt.as_deref());
    let size = made.width.zip(made.height);
    // Within the size a row keeps (a long prompt and path would drop the whole row).
    let image_ref = bound_image_tool_reference(ImageToolReference {
        images: vec![ChatImageReference {
            attachment_id: attachment_id.clone(),
            mime_type: Some(made.mime_type),
            width: size.map(|(width, _)| width),
            height: size.map(|(_, height)| height),
            caption: json::non_empty(Some(&text)).map(str::to_owned),
            path: path.map(str::to_owned),
        }],
        revised_prompt: revised_prompt.map(str::to_owned),
        ..Default::default()
    });
    let inline = made.bytes.len() <= INLINE_IMAGE_MAX_BYTES;
    let too_large = (!inline).then_some("The image is too large to return inline; the user sees it in the chat.");
    let notes: Vec<&str> = [json::non_empty(made.note.as_deref()), too_large].into_iter().flatten().collect();
    let mut value = object(json!({ "imageRef": image_ref, "attachmentId": attachment_id }));
    if let Some(path) = path {
        set(&mut value, "path", path);
        if let Some(relative) = &made.relative_path {
            set(&mut value, "relativePath", relative);
        }
    }
    set(&mut value, "markdown", chat_image_markdown(&attachment_id, if text.is_empty() { "generated image" } else { &text }));
    if let Some(revised_prompt) = revised_prompt {
        set(&mut value, "revisedPrompt", revised_prompt);
    }
    if let Some((width, height)) = size {
        set(&mut value, "width", width);
        set(&mut value, "height", height);
    }
    set(&mut value, "transparent", made.transparent);
    set(&mut value, "account", &made.account);
    if !notes.is_empty() {
        set(&mut value, "note", notes.join(" "));
    }
    if !inline {
        return Ok(value.into());
    }
    let image = SessionToolImage { data: base64::encode(&made.bytes), mime_type: made.mime_type };
    Ok(image_result(image, Some(value)).into())
}

fn generate_image() -> AnyOrquesterTool {
    let spec = ToolSpec {
        name: GENERATE_IMAGE_TOOL_NAME.into(),
        title: "Generate an image".into(),
        description: "Make a picture, icon, logo, illustration or mockup, or edit/restyle images, with GPT Image on the user's ChatGPT plan (no API key, no cost). Use this for every image request: never write a script against an image API. images (≤ 5) switch it to editing: recent:1 is the latest image in this chat (pasted or generated; recent:2 the one before), attachment:<id> one from an earlier result, or a file path (relative: from this chat's directory). transparent: a transparent background. save_as also writes it into the project (a path, or a folder ending in /); a taken name gets -v2. The user sees the image in the chat and you get it back.".into(),
        input: z::shape([
            ("prompt", z::string().min(1).max(32_000).describe("What to make, or what to change in the images.")),
            (
                "images",
                z::array(z::string().min(1).max(4096))
                    .max(5)
                    .optional()
                    .describe("Reference images to edit or restyle: recent:N, attachment:<id>, or a path."),
            ),
            ("transparent", z::boolean().optional().describe("A transparent background (PNG with alpha). Default false.")),
            (
                "save_as",
                z::string().min(1).max(1024).optional().describe(
                    "Also write it into this chat's project: a project-relative file (assets/logo.png) or a folder ending in /. Never overwrites.",
                ),
            ),
        ]),
        audiences: vec![Audience::Chat],
        toolset: ToolsetId::Images,
        tier: Tier::Act.into(),
        annotations: ToolAnnotations {
            read_only_hint: Some(false),
            destructive_hint: Some(false),
            idempotent_hint: Some(false),
            open_world_hint: Some(true),
        },
        result_kind: ToolResultKind::Image,
    };
    // It shows an image in the caller's own chat and may add a file to its own project. The reference images it reads are not claimed as
    // paths: an image anywhere the chat-images module allows is used without an approval card (owner's call, 2026-11-10). `save_as` is
    // written only inside the caller's own project (`gpt_image/storage.rs` refuses anything else before generating).
    let scope = async |_args: GenerateArgs, ctx: ScopeContext| Ok(own_chat_claim(&ctx, ScopeReads::Content, true));
    let note = "It takes seconds to a couple of minutes. The result's markdown shows the image again in a reply.";
    define_tool(OrquesterTool::new(spec, scope, run_generate).with_chat_note(note))
}

thread_local! {
    static FAMILY: Rc<[AnyOrquesterTool]> = Rc::from([generate_image()]);
}

/// This family in the catalog (`catalog/mod.rs`): every call returns the same tools.
pub fn images_family() -> Rc<[AnyOrquesterTool]> {
    FAMILY.with(Rc::clone)
}

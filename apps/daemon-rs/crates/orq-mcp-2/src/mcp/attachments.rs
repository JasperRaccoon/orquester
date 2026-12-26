//! Port of apps/daemon/src/mcp/attachments.ts
use orq_api_agent_chat_13::api_pkg::agent_chat::{AttachmentRef, MAX_TURN_ATTACHMENTS};
use orq_contracts_1::mcp::daemon_api_contract::DaemonApi;
use orq_mcp_catalog_1::mcp::catalog::contract::ThreadCaller;
use serde::{Deserialize, Serialize};
use zod::z;

/// Attachments one message may carry.
pub const MAX_ATTACHMENTS: usize = MAX_TURN_ATTACHMENTS;

zod::schema! {
    /// One attachment argument; its output reads as an [`AttachmentInput`].
    pub static ATTACHMENT_INPUT_SCHEMA = z::union([
        z::object([("path", z::string().min(1).describe("A file in the workspaces sandbox: absolute, or relative to its root."))]).strict(),
        z::object([
            ("name", z::string().min(1).describe("Its extension sets the type unless mimeType is given.")),
            ("base64", z::string().min(1).describe("File bytes, base64.")),
            ("mimeType", z::string().optional().describe("MIME type override.")),
        ])
        .strict(),
    ]);
}

/// `z.infer<typeof attachmentInputSchema>`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum AttachmentInput {
    /// A sandbox file.
    Path { path: String },
    /// The bytes themselves.
    #[serde(rename_all = "camelCase")]
    Inline {
        name: String,
        base64: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mime_type: Option<String>,
    },
}

/// [`upload_inline_attachments`]'s options.
#[derive(Clone, Copy, Default)]
pub struct UploadInlineAttachmentsOptions<'a> {
    /// Default [`MAX_ATTACHMENTS`].
    pub max: Option<usize>,
    /// The calling chat, whose own path spelling is mapped (`caller_host_path`); `None` for an external caller too.
    pub caller: Option<&'a ThreadCaller>,
}

/// Validate every attachment, then upload them in order; nothing is uploaded unless all validate (spec §8). A path attachment is
/// opened while validating and streamed from that handle when sent (§8.3); every handle is closed on the way out, whether the call
/// succeeds, fails validation or is refused by the host. Every refusal is a `ToolError` that starts with `attachments[<i>]` (a
/// send-phase one too), so a caller batching several lists (`answer_question`) can point back.
pub async fn upload_inline_attachments(
    api: &dyn DaemonApi,
    session_id: &str,
    inputs: &[AttachmentInput],
    opts: UploadInlineAttachmentsOptions<'_>,
) -> rt::Result<Vec<AttachmentRef>> {
    todo!("{} {session_id} {} {:?}", api.fs_root(), inputs.len(), opts.max)
}

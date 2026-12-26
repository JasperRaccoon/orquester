//! Port of apps/daemon/src/agent-host/adapters/claude/session.ts (lines 233-249, 2648-2827): the model and the interaction mode of a turn, the
//! session's catalog and skills, and the user message.
use super::ClaudeSession;
use claude_sdk::{PermissionMode, SDKUserMessage};
use orq_adapter_claude_1::agent_host::adapters::claude::skill_dispatch::plan_claude_skill_dispatch;
use orq_adapter_claude_1::agent_host::adapters::claude::skills::{DiscoverClaudeSkillsInput, discover_claude_skills, dispatchable_skill_names};
use orq_adapter_claude_2::agent_host::adapters::claude::models::{
    CLAUDE_OPTION_IDS, find_model, has_known_capabilities, resolve_effort_level, selection_string_option,
};
use orq_adapter_claude_4::agent_host::adapters::claude::config_dir::claude_config_dir;
use orq_adapter_claude_4::agent_host::adapters::claude::probe::with_synthesised_commands;
use orq_adapters_1::agent_host::adapters::attachment_lines::{
    AttachmentPathLine, PlannedAttachment, append_attachment_path_lines, plan_attachments,
};
use orq_agent_host_boxes_1::agent_host::adapter::SessionCatalog;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AttachmentRef, InteractionMode, ModelSelection, SUPPORTED_ATTACHMENT_IMAGE_MIME_TYPES, Skill, SkillScope,
};
use rt::{Promise, Result, base64, fs, str16};
use serde_json::{Value, json};
use std::rc::Rc;

impl ClaudeSession {
    /// What this session loaded, for the composer (`AgentAdapter::session_catalog`): its initialization commands (plus the host's `/compact`) and
    /// the skills a send dispatches. `None` before the handshake answered or once the session is gone.
    pub fn catalog(self: &Rc<Self>) -> Promise<Option<SessionCatalog>> {
        let this = self.clone();
        rt::spawn(async move {
            let commands = this.init_commands.borrow().clone().filter(|_| this.is_alive())?;
            Some(SessionCatalog { slash_commands: with_synthesised_commands(&commands), skills: this.discover_skills().await })
        })
    }

    fn warn_in_chat(&self, message: &str) {
        self.emit(vec![self.normalizer.warning(message, None, None)]);
    }

    pub(super) async fn apply_model_selection(&self, selection: Option<&ModelSelection>) {
        let query = self.query.borrow().clone();
        let (Some(selection), Some(query)) = (selection, query) else { return };
        let slug = Some(str16::trim(&selection.model)).filter(|slug| !slug.is_empty());
        if let Some(slug) = slug.filter(|slug| Some(*slug) != self.current_model.borrow().as_deref()) {
            match query.set_model(Some(slug)).await {
                Ok(()) => {
                    self.current_model.replace(Some(slug.to_owned()));
                    self.normalizer.set_expected_model(Some(slug.to_owned()));
                    self.record.borrow_mut().model = Some(slug.to_owned());
                }
                Err(error) => self.warn_in_chat(&format!("Could not switch the Claude model: {}", error.message())),
            }
        }
        let current_model = self.current_model.borrow().clone();
        let model = find_model(&self.options.models, slug.or(current_model.as_deref()));
        let effort = resolve_effort_level(Some(selection), model);
        let requested_effort = selection_string_option(Some(selection), CLAUDE_OPTION_IDS.effort);
        if let Some(effort) = effort.filter(|effort| Some(*effort) != self.current_effort.get()) {
            // Effort is a per-turn knob; `apply_flag_settings` is the SDK's own path for changing it mid-session without re-making the query.
            match query.apply_flag_settings(json!({ "effortLevel": effort.as_str() })).await {
                Ok(()) => self.current_effort.set(Some(effort)),
                Err(error) => self.warn_in_chat(&format!("Could not apply the Claude effort level: {}", error.message())),
            }
        } else if let (Some(requested), None, Some(model)) = (requested_effort, effort, model.filter(|model| has_known_capabilities(Some(model)))) {
            let name = &model.name;
            self.warn_in_chat(&format!("{name} does not support the \"{requested}\" effort level; the model's default is used."));
        }
    }

    /// Plan mode is **per turn** (§4.4): `set_permission_mode(Plan)` before the turn, and back to the session's base mode otherwise. A RuntimeMode
    /// change restarts the session instead (§3.4): it is never applied here.
    pub(super) async fn apply_interaction_mode(&self, mode: InteractionMode) {
        let query = self.query.borrow().clone();
        let Some(query) = query else { return };
        let target = if mode == InteractionMode::Plan { PermissionMode::Plan } else { self.base_permission_mode.get() };
        if let Err(error) = query.set_permission_mode(target).await {
            self.warn_in_chat(&format!("Could not set the Claude permission mode: {}", error.message()));
        }
    }

    /// Best-effort: a skills dir that cannot be read never fails a turn.
    pub(super) async fn discover_skills(&self) -> Vec<Skill> {
        let options = &self.options;
        let profile = options.profile_launch.as_ref();
        let skills = discover_claude_skills(DiscoverClaudeSkillsInput {
            // The same directory the CLI reads its user-scope skills from. A system home carries no CLAUDE_CONFIG_DIR, and its `home.path` is the
            // daemon user's home dir itself, so that path would look in `<home>/skills` rather than `<home>/.claude/skills`.
            config_dir: claude_config_dir(&options.env),
            cwd: Some(options.cwd.clone()),
            plugin_cache_dir: options.env.get("CLAUDE_CODE_PLUGIN_CACHE_DIR").cloned(),
            // A profile chat loads its own plugins by path; every installed one is switched off.
            plugin_dirs: profile.map(|profile| profile.plugins.iter().map(|plugin| plugin.path.clone()).collect()),
        })
        .await;
        let Some(profile) = profile else { return skills };
        // An Agent Profile chat never loads the user's skills (`setting_sources` drops that source), nor one its `skills` allow-list leaves out:
        // dispatching `/name` for one would only answer "Unknown command".
        let listed = |skill: &Skill| profile.skills.as_ref().is_none_or(|names| names.contains(&skill.name));
        skills.into_iter().filter(|skill| skill.scope != Some(SkillScope::User) && listed(skill)).collect()
    }

    /// Content-block order is load-bearing (§4.5): optional leading text (skill dispatch) → base64 image blocks → the final text block **last**.
    /// The CLI only reads a streamed user message as a slash-command invocation when the last block is text, so leading with the text drops a
    /// hand-typed `/command` back to plain prose on every image-carrying turn. A non-image attachment is a path line in the text, never a content
    /// block (§4.1, §4.5).
    pub(super) async fn build_user_message(&self, text: &str, attachments: &[AttachmentRef], skills: &[Skill]) -> Result<SDKUserMessage> {
        let text_block = |text: &str| json!({ "type": "text", "text": text });
        let dispatch = plan_claude_skill_dispatch(text, &dispatchable_skill_names(skills));

        // Claude ingests images natively. Everything else reaches the agent as a path line it can `Read` without an approval (the thread's
        // attachments dir is an `additionalDirectories` entry, `launch.rs`), appended by `append_attachment_path_lines` (§4.1, §4.5), which skips a
        // path the text already names because the composer inserts it at upload time (§7.4).
        let mut image_blocks: Vec<Value> = Vec::new();
        let mut path_lines: Vec<AttachmentPathLine> = Vec::new();
        // Bound the in-memory base64 payload too. 20 MiB of raw images expands to about 27 MiB.
        for PlannedAttachment { attachment, native, path_label } in plan_attachments(attachments, claude_ingests_attachment, Some(20 * 1024 * 1024)) {
            // Resolved for every ref, native or not: one that no longer resolves fails the turn instead of vanishing from it (§4.1).
            let path = self.options.context.resolve_attachment_path(&self.thread_id, attachment.id()).await?;
            if !native {
                path_lines.push(AttachmentPathLine { name: path_label, path });
                continue;
            }
            let data = base64::encode(fs::read_file(&path).await?);
            image_blocks.push(json!({
                "type": "image",
                "source": { "type": "base64", "media_type": attachment.mime_type(), "data": data },
            }));
        }

        let mut content: Vec<Value> = Vec::new();
        if let Some(dispatch) = dispatch {
            // The command block must stay LAST and untouched (§4.5), so the path lines ride the leading text block, created when the prose was
            // empty, while "already named" reads the whole prompt: a path typed after the `$skill` mention lives in the command block.
            let leading = append_attachment_path_lines(dispatch.leading_text.as_deref().unwrap_or(""), &path_lines, Some(text));
            if !leading.is_empty() {
                content.push(text_block(&leading));
            }
            content.append(&mut image_blocks);
            content.push(text_block(&dispatch.command_text));
        } else {
            content.append(&mut image_blocks);
            let text = append_attachment_path_lines(text, &path_lines, None);
            if !text.is_empty() {
                content.push(text_block(&text));
            }
        }

        let session_id = self.resume_session_id.borrow().clone().unwrap_or_default();
        Ok(SDKUserMessage::user(content).with("session_id", session_id))
    }
}

/// §4.1: Claude ingests an attachment natively, as an inline base64 image block, only for a supported MIME type within the encoded size limit.
/// Everything else (a PDF, a CSV, a pasted-text file, an image of any other mime) reaches the agent as a line of the `Attached files:` block
/// `append_attachment_path_lines` writes, which the attachments-dir grant (`launch.rs`) lets it `Read` without an approval prompt. Judged on the
/// ref alone.
fn claude_ingests_attachment(attachment: &AttachmentRef) -> bool {
    let AttachmentRef::Image(image) = attachment else { return false };
    // Claude API's 10 MB per image includes the base64 expansion: `4 * ceil(size / 3) <= 10_000_000`.
    SUPPORTED_ATTACHMENT_IMAGE_MIME_TYPES.contains(&image.mime_type.as_str()) && image.size_bytes <= 7_500_000
}

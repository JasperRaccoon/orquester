//! Port of apps/daemon/src/agent-host/adapters/claude/skill-dispatch.ts
//!
//! Claude adapter: `$skill` dispatch (spec §4.6.8).
//!
//! Ported from T3 Code (MIT): `apps/server/src/provider/Drivers/ClaudeSkillDispatch.ts`.
//!
//! The composer inserts `$name` for every provider. Codex parses that natively; Claude Code does not and treats it as prose. Claude
//! Code's only user-side invocation is a text block whose **first character** is `/`: the harness expands `/name args` into the
//! SKILL.md body and every character after the name (newlines included) arrives as `ARGUMENTS`.
//!
//! - The check runs on the LAST text block of the message. Earlier text blocks are preserved verbatim, and image blocks may sit
//!   before it.
//! - Leading whitespace, or a `/name` that starts a later line of the same block, is literal text.
//! - Only one skill expands per message; a second `/x` becomes argument text (anthropics/claude-code#87113). The model still starts
//!   the rest through its Skill tool when it reads `/name` in the prompt, so earlier mentions are rewritten to `/name` inline.
use indexmap::IndexSet;
use rt::regex::Regex;
use rt::str16;
use std::sync::LazyLock;

/// The same token shape the composer and the timeline chips recognise, so a rendered chip and a dispatched skill are always the same
/// set. `\p{Sc}` is the currency-symbol class: `$name`, but never `$5k` or `$1e6`. A `.` is part of a name because Claude Code accepts
/// it in a plugin's (`$my.plugin:skill`); only a known name dispatches, so `$1.50` or a sentence's final `.` never do.
pub static SKILL_MENTION_PATTERN: LazyLock<&'static Regex> = LazyLock::new(|| {
    rt::re!(
        r"(^|\s)\p{Sc}(?![0-9][0-9_]*(?:[kKmMbBtT]|[eE][0-9]+)?(?:\s|$))(?=[a-zA-Z0-9:._-]*[a-zA-Z])([a-zA-Z0-9][a-zA-Z0-9:._-]*)(?=\s|$)",
        "gu"
    )
});

/// What [`plan_claude_skill_dispatch`] sends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaudeSkillDispatch {
    /// Text before the dispatched mention, or `None` when it opens the prompt.
    pub leading_text: Option<String>,
    /// `/name` plus the trailing text, ready to be the message's last text block.
    pub command_text: String,
    pub skill_name: String,
}

/// Split `prompt` around the last `$skill` mention that names a known skill. Returns `None` when there is nothing to dispatch, in
/// which case the prompt goes out unchanged. Mentions that do not match a discovered skill stay literal: a `$HOME` in prose must not
/// become a command.
pub fn plan_claude_skill_dispatch(prompt: &str, skill_names: &IndexSet<String>) -> Option<ClaudeSkillDispatch> {
    struct Mention<'p> {
        name: &'p str,
        start: usize,
        end: usize,
    }
    let mut mentions: Vec<Mention> = Vec::new();
    for found in SKILL_MENTION_PATTERN.match_all(prompt) {
        let name = found.str(2);
        if !skill_names.contains(name) {
            continue;
        }
        mentions.push(Mention { name, start: found.start() + found.str(1).len(), end: found.end() });
    }

    let last = mentions.pop()?;

    // From the last to the first, so the earlier positions stay true.
    let mut leading = prompt[..last.start].to_owned();
    for mention in mentions.iter().rev() {
        leading.replace_range(mention.start..mention.end, &format!("/{}", mention.name));
    }
    let leading = str16::trim_end(&leading);

    Some(ClaudeSkillDispatch {
        leading_text: (!leading.is_empty()).then(|| leading.to_owned()),
        command_text: str16::trim_end(&format!("/{}{}", last.name, &prompt[last.end..])).to_owned(),
        skill_name: last.name.to_owned(),
    })
}

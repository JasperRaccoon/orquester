//! Port of apps/daemon/src/knowledge/linking/prompts.ts
//!
//! Knowledge Graph linking: the prompts of a graph other than the root graph (spec
//! docs/superpowers/specs/2026-12-03-knowledge-multiple-graphs-design.md, "Indexing prompts").
//!
//! myKG reads its prompts from its installed package, and the shared runtime carries ONE overlay of them (`install/overlay.rs`,
//! `../mykg-prompts/<line>/`), written for the root graph's subject: saved posts about SaaS, mobile apps, SEO, AI search and paid ads. A graph about
//! anything else (legal documents, say) indexed with them would be pushed towards tactics, tools and metrics.
//!
//! So every other graph's worker chats are shown a **subject-neutral** version of each overlaid prompt (`../mykg-neutral-prompts/<line>/`, same paths,
//! same output contract, no domain wording, no suggested types) with the graph's own **subject** in it: a few lines the user wrote saying what the
//! material is and what is worth modelling. The swap happens in what the inbox broker shows (`InboxBrokerOptions::system_prompt_for`), never in the
//! runtime: task files, task ids and myKG's answer cache are untouched, and nothing is reinstalled.
//!
//! A task's system prompt is the overlaid prompt, sometimes followed by blocks myKG appends (a schema lock, the schema): the overlaid text is recognised
//! as the prompt's start (myKG trims its trailing whitespace) and replaced; whatever follows is kept. A prompt that starts with none of the overlaid
//! texts (myKG's generic repair prompts, a newer myKG's) is shown as it is.
use orq_knowledge_linking_1::knowledge::install::overlay::MYKG_PROMPTS_ROOT;
use rt::{Result, fs, path, sort, str16};
use std::sync::{LazyLock, OnceLock};

/// `assets/knowledge/mykg-neutral-prompts/`: subject-neutral versions of the overlay, by myKG minor line.
pub static MYKG_NEUTRAL_PROMPTS_ROOT: LazyLock<String> = LazyLock::new(|| rt::assets::path("knowledge/mykg-neutral-prompts/"));

/// Where a neutral prompt takes the graph's subject: a paragraph of its own.
pub const SUBJECT_PLACEHOLDER: &str = "{{SUBJECT}}";

/// One overlaid prompt and its neutral version, both without trailing whitespace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NeutralPromptPair {
    pub file: String,
    pub overlay: String,
    pub neutral: String,
}

/// Every `.txt` file under `root`, as sorted relative paths.
fn text_files(root: &str) -> Result<Vec<String>> {
    fn walk(dir: &str, prefix: &str, out: &mut Vec<String>) -> Result<()> {
        for entry in fs::sync::readdir_types(dir)? {
            let relative = format!("{prefix}{}", entry.name);
            if entry.is_directory() {
                walk(&path::join(&[dir, &entry.name]), &format!("{relative}/"), out)?;
            } else if entry.is_file() && entry.name.ends_with(".txt") {
                out.push(relative);
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(root, "", &mut out)?;
    sort::sort(&mut out);
    Ok(out)
}

/// Every neutral prompt with the overlaid prompt it stands in for, of every myKG line shipped, the longest overlaid text first. A neutral prompt with
/// no overlaid one beside it is left out (it could never be recognised). Read synchronously. Defaults: `MYKG_PROMPTS_ROOT`,
/// [`MYKG_NEUTRAL_PROMPTS_ROOT`].
pub fn load_neutral_prompt_pairs(overlay_root: Option<&str>, neutral_root: Option<&str>) -> Result<Vec<NeutralPromptPair>> {
    let overlay_root = overlay_root.unwrap_or_else(|| MYKG_PROMPTS_ROOT.as_str());
    let neutral_root = neutral_root.unwrap_or_else(|| MYKG_NEUTRAL_PROMPTS_ROOT.as_str());
    let mut pairs = Vec::new();
    for file in text_files(neutral_root)? {
        let Ok(overlay) = fs::sync::read_file_to_string(&path::join(&[overlay_root, &file])) else { continue };
        let neutral = fs::sync::read_file_to_string(&path::join(&[neutral_root, &file]))?;
        pairs.push(NeutralPromptPair { file, overlay: str16::trim_end(&overlay).to_owned(), neutral: str16::trim_end(&neutral).to_owned() });
    }
    // The longest overlaid text first: one prompt that starts like another is matched as itself.
    pairs.sort_by_key(|pair| std::cmp::Reverse(str16::len(&pair.overlay)));
    Ok(pairs)
}

/// The subject as the paragraph a neutral prompt carries; "" for no subject.
fn subject_paragraph(subject: &str) -> String {
    let subject = subject.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<String> = subject.split('\n').map(str16::trim).filter(|line| !line.is_empty()).map(|line| format!("  {line}")).collect();
    if lines.is_empty() {
        return String::new();
    }
    format!("The user describes this knowledge base as follows:\n\n{}", lines.join("\n"))
}

/// A neutral prompt with the subject in its place (the placeholder's paragraph goes when there is none).
pub fn fill_subject(neutral: &str, subject: &str) -> String {
    let paragraph = subject_paragraph(subject);
    if !paragraph.is_empty() {
        return neutral.replace(SUBJECT_PLACEHOLDER, &paragraph);
    }
    let bare = neutral.replace(&format!("{SUBJECT_PLACEHOLDER}\n\n"), "").replace(&format!("\n\n{SUBJECT_PLACEHOLDER}"), "");
    bare.replace(SUBJECT_PLACEHOLDER, "")
}

/// The system prompt a worker chat is shown for a task of a graph with this subject, given the one myKG wrote: the neutral version of the overlaid
/// prompt it starts with, the subject filled in, and whatever myKG appended after it; `system` itself when it starts with no overlaid prompt. `pairs`:
/// the shipped ones when `None`, read once (an `Err` when they cannot be).
pub fn graph_system_prompt(system: &str, subject: &str, pairs: Option<&[NeutralPromptPair]>) -> Result<String> {
    static SHIPPED: OnceLock<Vec<NeutralPromptPair>> = OnceLock::new();
    let known = match (pairs, SHIPPED.get()) {
        (Some(pairs), _) => pairs,
        (None, Some(shipped)) => shipped,
        (None, None) => {
            let shipped = load_neutral_prompt_pairs(None, None)?;
            SHIPPED.get_or_init(|| shipped)
        }
    };
    for pair in known {
        if !pair.overlay.is_empty()
            && let Some(appended) = system.strip_prefix(pair.overlay.as_str())
        {
            return Ok(format!("{}{appended}", fill_subject(&pair.neutral, subject)));
        }
    }
    Ok(system.to_owned())
}

#[cfg(test)]
#[path = "prompts_test.rs"]
mod prompts_test;

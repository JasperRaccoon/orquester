//! Port of apps/daemon/src/knowledge/linking/prompts.test.ts
//!
//! A graph other than the root graph is indexed with subject-neutral prompts and its own subject: the overlaid prompt a myKG task starts with is
//! swapped, what myKG appended is kept, anything else is left alone.
use super::*;
use orq_knowledge_linking_1::knowledge::install::overlay::overlay_files;
use orq_knowledge_linking_1::knowledge::install::pins::MYKG_LINE;
use rt::re;

const SUBJECT: &str = "Legal documents of my company: contracts, bylaws.\nParties, obligations, dates, amounts.";

/// every overlaid prompt of the shipped myKG line has a neutral version that takes the graph's subject
#[rt::test]
async fn every_overlaid_prompt_has_a_neutral_version() {
    let pairs = load_neutral_prompt_pairs(None, None).unwrap();
    let mut files: Vec<String> = pairs.iter().map(|pair| pair.file.clone()).collect();
    let mut overlaid: Vec<String> = overlay_files(MYKG_LINE, None).await.unwrap().iter().map(|file| format!("{MYKG_LINE}/{file}")).collect();
    files.sort();
    overlaid.sort();
    assert_eq!(files, overlaid);
    for pair in &pairs {
        assert!(pair.neutral.contains(SUBJECT_PLACEHOLDER), "{} has a place for the subject", pair.file);
    }
}

/// a task's prompt starts with the overlaid text: it is shown as the neutral prompt with the subject, and what myKG appended stays
#[rt::test]
async fn an_overlaid_prompt_is_shown_as_the_neutral_one_with_the_subject() {
    let overlay = fs::read_file_to_string(&path::join(&[&MYKG_PROMPTS_ROOT, MYKG_LINE, "pass2", "system.txt"])).await.unwrap();
    // myKG trims the prompt's end and appends the schema it locked.
    let appended = "\n\n## SCHEMA LOCK\nTypes: Party, Obligation";
    let shown = graph_system_prompt(&format!("{}{appended}", str16::trim_end(&overlay)), SUBJECT, None).unwrap();

    assert!(shown.ends_with(appended), "myKG's own blocks are kept");
    assert!(shown.contains(
        "The user describes this knowledge base as follows:\n\n  Legal documents of my company: contracts, bylaws.\n  Parties, obligations, dates, amounts."
    ));
    assert!(!shown.contains(SUBJECT_PLACEHOLDER));
    assert!(!re!(r"SaaS|paid ads|Ahrefs|@om_patel5").test(&shown), "none of the root graph's subject is left");
    // The output contract is the overlaid prompt's own.
    for line in [r#"Return a single JSON object with exactly two keys: "nodes" and "edges"."#, "PRIOR NODES (when provided)"] {
        assert!(shown.contains(line), "{line}");
    }

    // No subject: the neutral prompt alone, with no gap where the subject would be.
    let bare = graph_system_prompt(str16::trim_end(&overlay), "  \n ", None).unwrap();
    assert!(!bare.contains(SUBJECT_PLACEHOLDER) && !bare.contains("The user describes"));
    assert!(!bare.contains("\n\n\n\n"));
}

/// a prompt that starts with no overlaid text (myKG's repair prompts, a newer myKG's) is shown as it is
#[rt::test]
async fn a_prompt_that_starts_with_no_overlaid_text_is_shown_as_it_is() {
    let repair = "Your previous answer was not valid JSON. Return only the corrected JSON.";
    assert_eq!(graph_system_prompt(repair, SUBJECT, None).unwrap(), repair);
}

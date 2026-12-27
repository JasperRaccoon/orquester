//! Port of apps/daemon/src/knowledge/search/contradictions.test.ts
//!
//! The phase 2 spec's contradiction rules over a hand-built concept graph (edges carry the `context` attribute concept merges keep): either direction,
//! both entries visible, the edge's context as the note, pair checks confirming or overriding.
use super::super::visibility::knowledge_scope;
use super::*;
use orq_api_5::api_pkg::{KnowledgeEdge, KnowledgeVisibility};
use orq_knowledge_linking_1::knowledge::ports::KnowledgePairCheck;
use rt::events::Subscription;

/// Concept → its entries, and its name (its id in capitals when `None`); `contradicts` edges with an optional context.
struct Graph {
    concepts: Vec<(&'static str, Vec<&'static str>, Option<&'static str>)>,
    edges: Vec<GraphEdge>,
}
impl ContradictionGraph for Graph {
    fn visible_edges_of_type(&self, r#type: &str, _scope: &KnowledgeScope, around: Option<&IndexSet<String>>) -> Vec<GraphEdge> {
        let near = |edge: &GraphEdge| around.is_none_or(|near| near.contains(&edge.from) || near.contains(&edge.to));
        self.edges.iter().filter(|edge| edge.r#type.to_lowercase() == r#type && near(edge)).cloned().collect()
    }
    fn visible_entries_of(&self, concept_id: &str, _scope: &KnowledgeScope) -> Vec<String> {
        let concept = self.concepts.iter().find(|(id, ..)| *id == concept_id);
        concept.into_iter().flat_map(|(_, entries, _)| entries).map(|id| (*id).to_owned()).collect()
    }
    fn concept_ref(&self, id: &str, _scope: &KnowledgeScope) -> Option<KnowledgeConceptRefDetail> {
        let (_, _, name) = self.concepts.iter().find(|(known, ..)| *known == id)?;
        let name = name.map_or_else(|| id.to_uppercase(), str::to_owned);
        Some(KnowledgeConceptRefDetail { concept_ref: KnowledgeConceptRef { id: id.to_owned(), name, r#type: "Tactic".into() }, description: None })
    }
    fn concept_ids_of_entry(&self, entry_id: &str) -> Rc<[String]> {
        self.concepts.iter().filter(|(_, entries, _)| entries.contains(&entry_id)).map(|(id, ..)| (*id).to_owned()).collect()
    }
}

fn graph_of(concepts: &[(&'static str, &[&'static str])], edges: &[(&str, &str, Option<&str>)]) -> Graph {
    let edge = |(i, (from, to, context)): (usize, &(&str, &str, Option<&str>))| GraphEdge {
        edge: KnowledgeEdge { id: format!("e{i}"), r#type: "contradicts".into(), from: (*from).into(), to: (*to).into(), confidence: 0.9 },
        context: context.map(Into::into),
        ..Default::default()
    };
    Graph { concepts: concepts.iter().map(|(id, entries)| (*id, entries.to_vec(), None)).collect(), edges: edges.iter().enumerate().map(edge).collect() }
}

struct Checks(Vec<KnowledgePairCheck>);
impl KnowledgePairChecksPort for Checks {
    fn all(&self) -> Vec<KnowledgePairCheck> {
        self.0.clone()
    }
    fn get(&self, a: &str, b: &str) -> Option<KnowledgePairCheck> {
        self.0.iter().find(|check| check.a == a && check.b == b).cloned()
    }
    fn on_change(&self, _listener: Rc<dyn Fn()>) -> Subscription {
        Subscription::new(|| ())
    }
}

fn check(a: &str, b: &str, verdict: KnowledgePairCheckVerdict, note: Option<&str>) -> KnowledgePairCheck {
    KnowledgePairCheck { a: a.into(), b: b.into(), verdict, note: note.map(Into::into), checked_at: "2026-10-27T00:00:00.000Z".into() }
}

type MetaOf = dyn Fn(&str) -> Option<Rc<KnowledgeEntryMeta>>;

/// What a test varies; the rest is every entry of a graph seen by an `all` caller.
struct Ask<'a> {
    graph: &'a Graph,
    checks: Vec<KnowledgePairCheck>,
    accept: &'a dyn Fn(&str) -> bool,
    entry_id: Option<&'a str>,
    entry_meta: Option<&'a MetaOf>,
}
impl<'a> Ask<'a> {
    fn new(graph: &'a Graph) -> Self {
        Self { graph, checks: Vec::new(), accept: &|_| true, entry_id: None, entry_meta: None }
    }
    fn found(self) -> Vec<KnowledgeContradictionFound> {
        let options = FindContradictionsOptions {
            graph: self.graph,
            scope: &knowledge_scope(&KnowledgeVisibility::All, Vec::<String>::new(), None),
            pair_checks: Some(&Checks(self.checks)),
            accept: self.accept,
            entry_id: self.entry_id,
            entry_meta: self.entry_meta,
        };
        find_contradictions(options).into_values().collect()
    }
}

fn sides(found: &[KnowledgeContradictionFound]) -> Vec<(&str, &str)> {
    found.iter().map(|c| (c.a.as_str(), c.b.as_str())).collect()
}

fn pair(from: &str, to: &str) -> KnowledgeConceptPair {
    let concept = |id: &str| KnowledgeConceptRef { id: id.into(), name: id.to_uppercase(), r#type: "Tactic".into() };
    KnowledgeConceptPair { from: concept(from), to: concept(to) }
}

fn item(a: &str, b: &str, source: KnowledgeContradictionSource, pairs: &[KnowledgeConceptPair], note: Option<&str>) -> KnowledgeContradictionFound {
    KnowledgeContradictionFound { a: a.into(), b: b.into(), source, pairs: pairs.to_vec(), note: note.map(Into::into) }
}

use KnowledgeContradictionSource::{Checked, Graph as FromGraph};
use KnowledgePairCheckVerdict::{Consistent, Contradicts};

/// graph: a concept of one entry contradicting a concept of another, in either direction, with the edge's context as the note
#[test]
fn a_contradiction_of_the_graph_in_either_direction() {
    let mut graph = graph_of(
        &[("short", &["ke_a"]), ("long", &["ke_b", "ke_c"]), ("other", &["ke_c"])],
        &[("short", "long", Some("  Trials:  3 days vs 14 days ")), ("other", "short", Some("one says daily, one says weekly")), ("long", "other", None)],
    );
    graph.edges[2].edge.r#type = "supports".into();
    assert_eq!(
        Ask::new(&graph).found(),
        [
            item("ke_a", "ke_b", FromGraph, &[pair("short", "long")], Some("Trials: 3 days vs 14 days")),
            item("ke_a", "ke_c", FromGraph, &[pair("short", "long"), pair("other", "short")], Some("Trials: 3 days vs 14 days")),
        ]
    );
    // The same pairs, seen from one entry (B: only through `long`; an entry is never its own contradiction).
    assert_eq!(Ask { entry_id: Some("ke_b"), ..Ask::new(&graph) }.found().len(), 1);
    assert_eq!(sides(&Ask { entry_id: Some("ke_c"), ..Ask::new(&graph) }.found()), [("ke_a", "ke_c")]);
}

/// an edge without context has no note; an entry that is not accepted is never on either side
#[test]
fn no_context_no_note_and_not_accepted_no_side() {
    let graph = graph_of(&[("x", &["ke_a", "ke_hidden"]), ("y", &["ke_b", "ke_hidden"])], &[("x", "y", None)]);
    let accept: &dyn Fn(&str) -> bool = &|id| id != "ke_hidden";
    let all = Ask { accept, ..Ask::new(&graph) }.found();
    assert_eq!(all, [item("ke_a", "ke_b", FromGraph, &[pair("x", "y")], None)]);
    assert!(Ask { accept, entry_id: Some("ke_hidden"), ..Ask::new(&graph) }.found().is_empty());
    let checks = vec![check("ke_a", "ke_hidden", Contradicts, Some("secret"))];
    assert!(!Ask { accept, checks, ..Ask::new(&graph) }.found().iter().any(|c| c.note.as_deref() == Some("secret")));
}

/// checked: a `contradicts` pair check adds the pair (or confirms the graph's, keeping the pairs its note speaks of); `consistent` and `unrelated` override
/// the graph
#[test]
fn pair_checks_add_confirm_or_override() {
    let graph = graph_of(&[("x", &["ke_a"]), ("y", &["ke_b"]), ("z", &["ke_c"])], &[("x", "y", Some("graph says")), ("x", "z", Some("z refutes x outright"))]);
    let checks = vec![
        check("ke_a", "ke_b", Contradicts, Some("the checker says")),
        check("ke_a", "ke_c", Consistent, None),
        check("ke_b", "ke_d", Contradicts, Some("d")),
    ];
    let found = Ask { checks, accept: &|id| id != "ke_d", ..Ask::new(&graph) }.found();
    assert_eq!(found, [item("ke_a", "ke_b", Checked, &[], Some("the checker says"))]);
    let only = Ask { checks: vec![check("ke_b", "ke_c", Contradicts, None)], entry_id: Some("ke_c"), ..Ask::new(&graph) }.found();
    assert_eq!(only, [item("ke_a", "ke_c", FromGraph, &[pair("x", "z")], Some("z refutes x outright")), item("ke_b", "ke_c", Checked, &[], None)]);
}

/// an entry linked to both concepts of a contradicting pair discusses it: a side of neither, from every direction
#[test]
fn an_entry_linked_to_both_sides_is_neither() {
    // ke_map quotes both sides (as a contradiction map does); ke_a and ke_b each take one.
    let graph = graph_of(
        &[("gmail", &["ke_a", "ke_map"]), ("outlook", &["ke_b", "ke_map"]), ("other", &["ke_map"])],
        &[("gmail", "outlook", Some("Alex says only Gmail is safe; jason says use Outlook or Proton"))],
    );
    assert_eq!(sides(&Ask::new(&graph).found()), [("ke_a", "ke_b")]);
    assert!(Ask { entry_id: Some("ke_map"), ..Ask::new(&graph) }.found().is_empty());
    assert_eq!(sides(&Ask { entry_id: Some("ke_a"), ..Ask::new(&graph) }.found()), [("ke_a", "ke_b")]);
}

/// survey entries (a synthesis, a note titled as a map, audit, hub or index) are never a side, of the graph's guesses or of a pair check
#[test]
fn survey_entries_are_never_a_side() {
    let entry_meta = |id: &str| {
        let (kind, title) = match id {
            "ke_a" => ("post", "Use Gmail for the account"),
            "ke_b" => ("post", "Use Outlook or Proton"),
            "ke_syn" => ("synthesis", "End-to-end playbook"),
            "ke_audit" => ("research note", "Claims audit / stale-tip register"),
            "ke_hub" => ("note", "Map of the knowledge base (hub)"),
            "ke_post" => ("post", "Index your site with IndexNow"),
            _ => return None,
        };
        Some(Rc::new(KnowledgeEntryMeta { kind: kind.into(), title: title.into(), ..Default::default() }))
    };
    let entry_meta: Option<&MetaOf> = Some(&entry_meta);
    let graph = graph_of(
        &[("gmail", &["ke_a", "ke_syn", "ke_audit"]), ("outlook", &["ke_b", "ke_hub", "ke_post"])],
        &[("gmail", "outlook", Some("Gmail versus Outlook for new accounts"))],
    );
    let all = Ask { entry_meta, ..Ask::new(&graph) }.found();
    assert_eq!(sides(&all), [("ke_a", "ke_b"), ("ke_a", "ke_post")], "a post's title naming an index is not a survey");
    assert!(Ask { entry_meta, entry_id: Some("ke_syn"), ..Ask::new(&graph) }.found().is_empty());
    // A verdict recorded before survey entries were left out of pair checks: ignored, whatever it says.
    let checks = vec![
        check("ke_audit", "ke_b", Contradicts, Some("the audit marks it stale")),
        check("ke_a", "ke_syn", Consistent, Some("the synthesis agrees")),
    ];
    let checked = Ask { checks, entry_meta, ..Ask::new(&graph) }.found();
    assert_eq!(sides(&checked), [("ke_a", "ke_b"), ("ke_a", "ke_post")]);
    assert!(checked.iter().all(|c| c.source == FromGraph));
    let checks = vec![check("ke_hub", "ke_b", Contradicts, Some("x"))];
    assert!(Ask { checks, entry_meta, entry_id: Some("ke_hub"), ..Ask::new(&graph) }.found().is_empty());
}

/// a note that says nothing is null; an edge whose note says the conflict is only apparent or resolved is no disagreement
#[test]
fn filler_notes_and_resolved_edges() {
    let graph = graph_of(
        &[("a", &["ke_a"]), ("b", &["ke_b"]), ("c", &["ke_c"]), ("d", &["ke_d"]), ("e", &["ke_e"])],
        &[
            ("a", "b", Some("n/a")),
            ("a", "c", Some("Unresolved; notes disagree on magnitude")),
            ("a", "d", Some("Apparent only; HIG exempts legal consent")),
            ("a", "e", Some("placeholder")),
            ("b", "e", Some("Not either/or; the playbook runs both in parallel")),
            ("c", "e", Some("Daily posting beats weekly for new accounts")),
            ("c", "d", Some("Both can work through sends per reach")),
            ("d", "e", Some("Not a real conflict: different storefronts")),
        ],
    );
    let found = Ask::new(&graph).found();
    let found: Vec<_> = found.iter().map(|c| (c.a.as_str(), c.b.as_str(), c.note.as_deref())).collect();
    assert_eq!(
        found,
        [
            ("ke_a", "ke_b", None),
            ("ke_a", "ke_c", None),
            ("ke_a", "ke_e", None),
            ("ke_c", "ke_e", Some("Daily posting beats weekly for new accounts")),
        ]
    );
    for note in ["n/a", "None", "placeholder", "Unknown.", "unresolved; magnitude", "too short", ""] {
        assert!(is_filler_note(note), "{note}");
    }
    for note in ["Depends on what a trial costs you", "Web lost about a third of initial conversions"] {
        assert!(!is_filler_note(note) && !is_resolved_note(note), "{note}");
    }
    for note in [
        "Apparent only; HIG exempts legal consent",
        "only apparently at odds",
        "Both true at different scales",
        "Resolved by the 2026 policy",
        "Everyone agrees IP reputation is the problem",
    ] {
        assert!(is_resolved_note(note), "{note}");
    }
    assert!(!is_resolved_note("Unresolved; notes disagree"), "unresolved is not resolved");
}

/// note checks: a negated or bare resolved word is a disagreement; a note is filler only whole or as a heading
#[test]
fn resolved_and_filler_notes() {
    // Note, resolved, filler: disagreements a bare word would read as resolved, resolved or apparent only, notes that start with a filler word but say
    // something, and filler (whole, or a filler word set apart as a heading).
    let table = [
        ("The claims are not consistent: one says weekly, the other daily", false, false),
        ("Not resolved: sources disagree on the trial length", false, false),
        ("These are not compatible strategies for a new account", false, false),
        ("Still isn't really resolved by either source", false, false),
        ("Never resolved; both cite their own tests", false, false),
        ("Both posts are consistent in tone but disagree on the price", false, false),
        ("Gmail and Outlook are compatible with the signup flow, but one is banned", false, false),
        ("The un-resolved question is which proxy works", false, false),
        ("Apparent only; HIG exempts legal consent", true, false),
        ("Resolved by the 2026 policy update", true, false),
        ("The dispute was resolved in the later post", true, false),
        ("It is not a real conflict: different storefronts", true, false),
        ("Both true at different scales", true, false),
        ("Compatible only because the 2019 claim was about matching", true, false),
        ("Unknown proxy provider recommended over a residential one", false, false),
        ("None of the tested apps kept the trial", false, false),
        ("Placeholder pages rank in one source and not the other", false, false),
        ("n/a", false, true),
        ("N/A.", false, true),
        ("placeholder", false, true),
        ("Unknown.", false, true),
        ("TBD - placeholder", false, true),
        ("Unresolved; notes disagree on magnitude", false, true),
        ("unresolved: see both entries for the numbers", false, true),
        ("Unclear: the second post never says", false, true),
        ("too short", false, true),
        ("", false, true),
    ];
    for (note, resolved, filler) in table {
        assert_eq!(is_resolved_note(note), resolved, "resolved: {note}");
        assert_eq!(is_filler_note(note), filler, "filler: {note}");
    }
}

/// isSurveyEntry: synthesis entries, and notes titled as surveys (TS's null is a caller's `None` here)
#[test]
fn survey_entries_by_kind_and_title() {
    assert!(is_survey_entry("synthesis", "Plan length is the hidden master variable"));
    assert!(is_survey_entry("research note", "Cross-links: where the saved tips collide"));
    assert!(is_survey_entry("note", "App Store Review Guidelines (index of every section)"));
    assert!(!is_survey_entry("research note", "IndexNow does not feed ChatGPT"));
    assert!(!is_survey_entry("article", "A 10-step roadmap to market an app"));
    assert!(!is_survey_entry("post", "Map out your funnel"));
}

/// a checked contradiction keeps only the graph's concept pairs its note speaks of
#[test]
fn a_checked_note_keeps_the_pairs_it_speaks_of() {
    let selfhost = "Self-host Outline VPN on Hetzner ($5/mo) instead of NordVPN";
    let appstore = "US App Store download and warm-up";
    let mut graph = graph_of(
        &[("selfhost", &["ke_daniel"]), ("appstore", &["ke_note"]), ("residential", &["ke_note"])],
        &[("selfhost", "appstore", None), ("selfhost", "residential", None)],
    );
    graph.concepts[0].2 = Some(selfhost);
    graph.concepts[1].2 = Some(appstore);
    graph.concepts[2].2 = Some("Residential IP for a US TikTok account");
    let note = "Claude says a residential IP beats a datacenter one for a US TikTok account; daniel recommends a self-hosted VPN on a Hetzner datacenter VPS.";
    let found = Ask { checks: vec![check("ke_daniel", "ke_note", Contradicts, Some(note))], ..Ask::new(&graph) }.found();
    let pairs: Vec<_> = found[0].pairs.iter().map(|pair| (pair.from.id.as_str(), pair.to.id.as_str())).collect();
    assert_eq!(pairs, [("selfhost", "residential")], "not the App Store download, which the note never mentions");
    assert!(note_involves(note, selfhost));
    assert!(!note_involves(note, appstore));
}

/// a note from before input version 4 names its sides: A is the check's `a` entry, B its `b`; only notes using both letters as sides change
#[test]
fn old_notes_name_their_sides() {
    let jason = ContradictionSide { title: "Make any phone hit a US audience on TikTok: 13 steps", author: Some("jason"), handle: Some("jasonugc") };
    let alex = ContradictionSide { title: "Step-by-step iPhone setup", author: Some("Alex Nguyen"), handle: None };
    for (note, named) in [
        (
            "A says to create the account with Outlook. B says to use only Gmail.",
            "jason says to create the account with Outlook. Alex Nguyen says to use only Gmail.",
        ),
        (
            "Both target the US, but A recommends an ISP proxy while B says shared proxies get flagged; A's proxy is checked on IPQS.",
            "Both target the US, but jason recommends an ISP proxy while Alex Nguyen says shared proxies get flagged; jason's proxy is checked on IPQS.",
        ),
        (
            "B claims a VPS looks residential. A claims it is labelled datacenter.",
            "Alex Nguyen claims a VPS looks residential. jason claims it is labelled datacenter.",
        ),
    ] {
        assert_eq!(name_note_sides(note, jason, alex), named);
    }
    for untouched in [
        "Both run A/B tests on the paywall.",
        "A residential IP beats a datacenter one; jason disagrees.",
        "jason says 48 hours; Alex Nguyen says 1-2 days.",
    ] {
        assert!(!note_uses_side_letters(untouched), "{untouched}");
        assert_eq!(name_note_sides(untouched, jason, alex), untouched);
    }
    let by_handle = ContradictionSide { title: "x", author: None, handle: Some("@jasonugc") };
    let by_title = ContradictionSide { title: "Super short guide: US TikTok", ..Default::default() };
    assert_eq!(side_names(by_handle, by_title), ("@jasonugc".into(), "“Super short guide”".into()));
    let title = "TikTok's privacy policy names its region inputs (SIM region, …)";
    let one = ContradictionSide { title, author: Some("Claude"), handle: None };
    let title = "Since Jan 2026 a separate US company runs TikTok's US feed and more";
    let same = ContradictionSide { title, author: Some("claude"), handle: None };
    assert_eq!(
        side_names(one, same),
        ("“TikTok's privacy policy names its region…”".into(), "“Since Jan 2026 a separate US…”".into()),
        "one author on both sides: short titles"
    );

    // find_contradictions names them from the entries' meta (A = the check's `a`), on every reader's path.
    let graph = graph_of(&[], &[]);
    let entry_meta = move |id: &str| {
        let side = match id {
            "ke_a" => jason,
            "ke_b" => alex,
            _ => return None,
        };
        let (author, handle) = (side.author.map(Into::into), side.handle.map(Into::into));
        Some(Rc::new(KnowledgeEntryMeta { kind: "post".into(), title: side.title.into(), author, handle, ..Default::default() }))
    };
    for entry_id in [None, Some("ke_b")] {
        let checks = vec![check("ke_a", "ke_b", Contradicts, Some("A says Outlook. B says Gmail."))];
        let found = Ask { checks, entry_id, entry_meta: Some(&entry_meta), ..Ask::new(&graph) }.found();
        assert_eq!(found[0].note.as_deref(), Some("jason says Outlook. Alex Nguyen says Gmail."), "the same on either entry's page");
    }
}

/// The `contradicts` notes stored in the live knowledge base's pair-checks.json (2026-10-28, read from a copy): only jason ↔ Emanuele Totaro's ends in a
/// sentence about a mere difference of choice.
const STORED_NOTES: &[&str] = &[
    "Alex Nguyen says to post nothing on day one and start posting the first video after 1–2 days of casual use. Erikas Mališauskas says to wait a few days before uploading the first video.",
    "Agent skill recommends a permission-priming screen with Enable and Not now, and placeholder \"aspirational\" testimonials and projected stats. Claude (research) says Apple's HIG allows only one Continue button with no way out, and that such testimonials and stats fall foul of the FTC fake-review rule and App Store 2.3.14.",
    "jason says to create the TikTok account with an Outlook or Proton email, while Alex Nguyen says to use only Gmail and that Outlook, Yahoo and ProtonMail carry a significantly higher risk of the account being flagged or banned.",
    "Evgeniy Mikholap says to warm up the account for 3-5 days before filling the profile and posting daily; Alex Nguyen says not to post on day one and to start posting your first video after 1-2 days of casual usage.",
    "Emanuele Totaro says to warm up the account for 5-7 days; Evgeniy Mikholap says 3-5 days of warming up before filling the profile and posting.",
    "Alex Nguyen says to create only 2-3 TikTok accounts maximum per device, while yanme recommends 5 accounts on each iPhone. They also differ on warm-up: Alex Nguyen says to start posting after 1-2 days, yanme says to warm up for 3 days.",
    "jason says to warm up for 48 hours before posting; Evgeniy Mikholap says 3-5 days of warming up before filling the profile and posting.",
    "daniel says a self-hosted Outline VPN on a Hetzner VPS makes TikTok see a normal US home user, while Claude (research) says that IP is labelled datacenter/hosting, not residential, so the VPS swaps one red flag for another.",
    "jason says to warm up an account for 48 hours before posting, while yanme says to warm up each account for 3 days.",
    "Emanuele Totaro recommends using NordVPN (connected to Los Angeles or San Francisco) for a US TikTok account, while daniel says not to use NordVPN because it gets you shadow banned instantly, and to self-host Outline VPN instead.",
    "Erikas Mališauskas says to post no more than 1 video per day in the first week, and only then up to 3 per day. yanme says to post 2 videos per account per day after a 3-day warm-up, which is during that first week.",
    "“Agent skill” tells the user to write aspirational testimonials with persona tags when the app has no real ones, and to replace them later. Claude (research) says that if such placeholders ship, they are fake testimonials banned by the FTC rule, and it calls this advice the clearest conflict with the rule. It recommends real quotes or no testimonial instead.",
    "Emanuele Totaro says to warm up the account for 5-7 days; yanme says to warm up each account for 3 days.",
    "Claude (research) says to keep to 2-3 accounts per device because bans follow device IDs, while yanme says to run 5 TikTok accounts on each iPhone.",
    "Claude (research) backs the \"2–3 accounts per device\" rule, since a ban follows the device. yanme says to run 5 TikTok accounts on each used iPhone.",
];
const PADDED: &str = "jason says to warm up the account for 48 hours before posting, while Emanuele Totaro says to warm up for 5-7 days. The tool choices differ (ISP proxy with Shadowrocket versus NordVPN), but that is a difference of choice, not a conflict.";
const PADDED_CLAIMS: &str = "jason says to warm up the account for 48 hours before posting, while Emanuele Totaro says to warm up for 5-7 days.";

/// stripNonConflictSentences: a sentence that only says what does not conflict goes; a side's claim always stays (real stored notes)
#[test]
fn sentences_about_no_conflict_go() {
    assert_eq!(strip_non_conflict_sentences(PADDED), PADDED_CLAIMS);
    for note in STORED_NOTES {
        assert_eq!(strip_non_conflict_sentences(note), *note);
    }
    let claim = "jason says to warm up for 48 hours; Ema Totaro says 5-7 days.";
    for padding in [
        "They otherwise agree on the setup.",
        "The rest of their steps are compatible.",
        "Both can hold for different niches.",
        "The VPN choice is compatible.",
        "Their proxies do not conflict.",
        "Using different VPN apps is not a disagreement.",
    ] {
        assert_eq!(strip_non_conflict_sentences(&format!("{claim} {padding}")), claim, "{padding}");
        assert_eq!(strip_non_conflict_sentences(&format!("{padding} {claim}")), claim, "{padding}");
    }
    // A sentence that states a side's claim stays, whatever else it says.
    let stated = "Alex Nguyen says to use only Gmail, which is not a difference of choice: he warns Outlook gets flagged.";
    assert_eq!(strip_non_conflict_sentences(&format!("{claim} {stated}")), format!("{claim} {stated}"));
    // A note of nothing else stays whole (never an empty note); "e.g." does not end a sentence.
    assert_eq!(strip_non_conflict_sentences("A difference of choice, not a conflict."), "A difference of choice, not a conflict.");
    assert_eq!(
        strip_non_conflict_sentences("Alex Nguyen says to use one app, e.g. Gmail. The rest is compatible."),
        "Alex Nguyen says to use one app, e.g. Gmail."
    );
}

/// a stored checked note is read without its padding sentences; the stored text is not changed
#[test]
fn a_stored_note_is_read_without_its_padding() {
    let graph = graph_of(&[("x", &["ke_a"]), ("y", &["ke_b"])], &[]);
    let stored = check("ke_a", "ke_b", Contradicts, Some(PADDED));
    let found = Ask { checks: vec![stored.clone()], ..Ask::new(&graph) }.found();
    assert_eq!(found[0].note.as_deref(), Some(PADDED_CLAIMS));
    assert_eq!(stored.note.as_deref(), Some(PADDED));
}

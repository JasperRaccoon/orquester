//! Port of apps/daemon/src/knowledge/search/concept-families.model.test.ts
//!
//! The concept-family calibration on the pinned model (see `E5_SMALL_FAMILY_PARAMS`), on concept names from the live graph of 2026-10-28 and the live
//! graph's word counts (2,979 names). Runs only with ORQUESTER_KG_MODEL_DIR (a dir holding the model), as in embedder.model.test.ts.
use super::{ConceptFamiliesInput, E5_SMALL_FAMILY_PARAMS, FamilyConcept, family_params_for, family_vocabulary_of, family_words, plan_concept_families};
use crate::knowledge::search::concept_vectors::{ConceptText, concept_embedding_text, dot};
use orq_knowledge_linking_1::knowledge::install::pins::EMBEDDING_MODEL;
use orq_knowledge_transfer_1::knowledge::search::embedder::{KnowledgeEmbedKind, KnowledgeEmbedder, OnnxEmbedderOptions, OnnxSentenceEmbedder};
use indexmap::IndexMap;
use std::rc::Rc;

/// The audit's groups: each one family (every concept from its own guide).
const GROUPS: &[(&str, &[&str])] = &[
    (
        "warmUp",
        &[
            "Warm up the account for 48 hours before posting",
            "TikTok account warm-up",
            "Warm up each account for 3 days",
            "3-5 days of warming up",
            "Warm up the TikTok account for 5-7 days",
            "Warm up account by swiping TikToks 15-30 min with occasional like/bookmark",
            "Scroll TikTok at least 10 min every day after warm-up",
        ],
    ),
    (
        "accountsPerDevice",
        &[
            "One device per account",
            "One new device for each US number/TikTok account",
            "Use a new device for each account",
            "2–3 accounts per device",
            "5 TikTok accounts on each iPhone",
            "Create TikTok accounts (2–3 maximum per device)",
        ],
    ),
    ("sim", &["No SIM in the phone", "Never keep a foreign SIM in the phone", "No SIM rather than a foreign SIM", "No SIM for US TikTok account"]),
    (
        "scamalytics",
        &[
            "Check a Scamalytics score threshold",
            "US number plus Scamalytics threshold",
            "US VPN with IP check on Scamalytics (<60)",
            "Check IP quality on IPQS/Scamalytics before creating the account",
        ],
    ),
    ("erased", &["Factory reset the iPhone", "Use an erased iPhone"]),
    ("entitlements", &["Remove entitlements you don't actively use", "Remove unused entitlements"]),
];

/// Close in meaning to a group, sharing only a generic or common word with it: in none of them.
const OUTSIDERS: &[&str] = &[
    "Locking accounts after chargebacks",
    "Offer account deletion",
    "Post daily on all major platforms",
    "One trial per IP",
    "Buy an ISP proxy at IPRoyal with the ip quality option and socks5 protocol",
];

/// How many of the live graph's 2,979 names have each topic word of the names above.
const LIVE_COUNTS: &[(&str, i64)] = &[
    ("account", 79), ("bookmark", 2), ("buy", 10), ("chargeback", 2), ("daily", 16), ("day", 68), ("deletion", 2), ("devic", 101), ("entitlement", 14),
    ("factory", 4), ("foreign", 2), ("hour", 4), ("ip", 19), ("ipq", 6), ("iproyal", 2), ("isp", 4), ("least", 4), ("lock", 2), ("major", 6),
    ("maximum", 1), ("min", 9), ("number", 25), ("occasional", 1), ("offer", 25), ("option", 12), ("platform", 19), ("post", 41), ("protocol", 1),
    ("proxy", 17), ("quality", 3), ("reset", 6), ("scamalytic", 6), ("scor", 32), ("scroll", 1), ("sim", 9), ("socks5", 2), ("swip", 8), ("threshold", 8),
    ("tiktok", 63), ("trial", 105), ("unus", 3), ("us", 78), ("vpn", 24), ("warm", 13),
];
const LIVE_NAMES: i64 = 2_979;

/// "concept family calibration on the pinned model: the audit's groups are families, look-alikes are not"
#[rt::test]
async fn calibration_on_the_pinned_model() {
    assert_eq!(family_params_for(&EMBEDDING_MODEL.id), Some(E5_SMALL_FAMILY_PARAMS));
    let Ok(model_dir) = std::env::var("ORQUESTER_KG_MODEL_DIR") else {
        eprintln!("skipped: set ORQUESTER_KG_MODEL_DIR to a dir holding {} to run", EMBEDDING_MODEL.id);
        return;
    };
    let embedder = OnnxSentenceEmbedder::new(OnnxEmbedderOptions {
        model_dir,
        model_id: EMBEDDING_MODEL.id.clone(),
        dimensions: EMBEDDING_MODEL.dimensions as usize,
        max_tokens: Some(EMBEDDING_MODEL.max_tokens),
        query_prefix: Some(EMBEDDING_MODEL.query_prefix.clone()),
        passage_prefix: Some(EMBEDDING_MODEL.passage_prefix.clone()),
        thresholds: Some(EMBEDDING_MODEL.thresholds),
        ..OnnxEmbedderOptions::default()
    });
    let names: Vec<&str> = GROUPS.iter().flat_map(|(_, members)| *members).chain(OUTSIDERS).copied().collect();
    let counts: IndexMap<String, i64> = LIVE_COUNTS.iter().map(|(word, count)| ((*word).to_owned(), *count)).collect();
    for name in &names {
        for word in family_words(name) {
            assert!(counts.contains_key(&word), "{word} (of \"{name}\") has its live count");
        }
    }
    let concept = |(i, name): (usize, &&str)| FamilyConcept {
        id: format!("tactic-{i}"),
        r#type: "Tactic".to_owned(),
        name: (*name).to_owned(),
        names: vec![(*name).to_owned()],
        entry_ids: vec![format!("ke_entry{i}")],
        vector_ids: vec![format!("tactic-{i}")],
    };
    let concepts: Vec<FamilyConcept> = names.iter().enumerate().map(concept).collect();
    let text = |c: &FamilyConcept| {
        concept_embedding_text(&ConceptText { id: c.id.clone(), r#type: c.r#type.clone(), name: c.name.clone(), aliases: vec![], description: None })
    };
    let texts: Vec<String> = concepts.iter().map(text).collect();
    let out = embedder.embed(&texts, KnowledgeEmbedKind::Passage).await.unwrap();
    // The look-alike the similar concepts listed (0.931 live, with descriptions): above the family bar, nothing in common but "use".
    let at = |name: &str| names.iter().position(|other| *other == name).unwrap();
    let look_alike = dot(&out[at("Remove entitlements you don't actively use")], &out[at("Use an erased iPhone")]);
    assert!(look_alike >= E5_SMALL_FAMILY_PARAMS.near, "entitlements ~ erased iPhone {look_alike:.3}");

    let vectors = Rc::new(concepts.iter().map(|c| c.id.clone()).zip(out).collect());
    let name_of = |id: &String| concepts.iter().find(|c| c.id == *id).unwrap().name.clone();
    let input = ConceptFamiliesInput {
        concepts: concepts.clone(),
        vectors,
        params: E5_SMALL_FAMILY_PARAMS,
        vocabulary: family_vocabulary_of(counts, LIVE_NAMES),
    };
    let families = plan_concept_families(input, None).await;
    let sorted = |mut group: Vec<String>| {
        group.sort();
        group
    };
    let groups: Vec<Vec<String>> = families.iter().map(|family| sorted(family.concepts.iter().map(name_of).collect())).collect();
    for (label, members) in GROUPS {
        let members = sorted(members.iter().map(|name| (*name).to_owned()).collect());
        assert!(groups.contains(&members), "{label} is one family of exactly its members; families: {groups:?}");
    }
    for outsider in OUTSIDERS {
        assert!(!groups.iter().flatten().any(|name| name == outsider), "{outsider} is in no family");
    }
    embedder.dispose().await;
}

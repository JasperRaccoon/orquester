//! Port of packages/api/src/machines.test.ts
use super::*;
use orq_api_2::api_pkg::machines::{MachineIdParts, box_machine_id, parse_machine_id, tailnet_machine_id};

/// machine ids round-trip and anything else parses as no machine
#[test]
fn machine_ids_round_trip_and_anything_else_parses_as_no_machine() {
    let tailnet = tailnet_machine_id("nX1abcCNTRL").unwrap();
    assert_eq!(parse_machine_id(&tailnet), Some(MachineIdParts::Tailnet { stable_id: "nX1abcCNTRL".into() }));
    let a_box = box_machine_id("0a1b2c3d4e5f").unwrap();
    assert_eq!(parse_machine_id(&a_box), Some(MachineIdParts::Box { box_id: "0a1b2c3d4e5f".into() }));
    for id in ["", "ts:", "box:", "local", "ts:a/b", "box:../x", "vphone:abc"] {
        assert_eq!(parse_machine_id(id), None, "{id}");
    }
    assert!(tailnet_machine_id("a b").is_err());
}

/// alias names are lowercase ASCII slugs, or null when nothing is left
#[test]
fn alias_names_are_lowercase_ascii_slugs_or_null() {
    let name = |label: &str| agent_ssh_alias_name(label);
    assert_eq!(name("Eduard's MacBook Pro").as_deref(), Some("eduard-s-macbook-pro"));
    assert_eq!(name("minipc-DESKTOP-11FQVRE").as_deref(), Some("minipc-desktop-11fqvre"));
    assert_eq!(name("Ünïcödé box").as_deref(), Some("unicode-box"));
    assert_eq!(name("---"), None);
    assert_eq!(name(&format!("{}-b", "a".repeat(39))), Some("a".repeat(39)));
}

/// key comments name their chat and box, and only Orquester's own comments parse
#[test]
fn key_comments_name_their_chat_and_box_and_only_our_own_parse() {
    let tag = |thread_id: Option<&str>, box_id: &str| AgentSshKeyTag { thread_id: thread_id.map(str::to_owned), box_id: box_id.into() };
    for tag in [tag(Some("t-1"), "box1"), tag(None, "box1")] {
        assert_eq!(parse_agent_ssh_key_comment(&agent_ssh_key_comment(&tag).unwrap()), Some(tag));
    }
    for comment in ["jasper@jasper", "orquester", "orquester chat=t-1", "orquester box=box1 extra", "orquester chat= box=x"] {
        assert_eq!(parse_agent_ssh_key_comment(comment), None, "{comment}");
    }
    assert!(agent_ssh_key_comment(&tag(Some("a b"), "box1")).is_err());
}

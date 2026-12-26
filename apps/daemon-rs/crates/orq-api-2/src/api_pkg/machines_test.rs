//! The machine id test of `packages/api/src/machines.test.ts` (its agent-ssh tests belong to that module's crate).
use super::*;

/// machine ids round-trip and anything else parses as no machine
#[test]
fn machine_ids_round_trip_and_anything_else_parses_as_no_machine() {
    assert_eq!(
        parse_machine_id(&tailnet_machine_id("nX1abcCNTRL").unwrap()),
        Some(MachineIdParts::Tailnet { stable_id: "nX1abcCNTRL".into() })
    );
    assert_eq!(
        parse_machine_id(&box_machine_id("0a1b2c3d4e5f").unwrap()),
        Some(MachineIdParts::Box { box_id: "0a1b2c3d4e5f".into() })
    );
    for id in ["", "ts:", "box:", "local", "ts:a/b", "box:../x", "vphone:abc"] {
        assert_eq!(parse_machine_id(id), None, "{id}");
    }
    assert!(tailnet_machine_id("a b").is_err());
}

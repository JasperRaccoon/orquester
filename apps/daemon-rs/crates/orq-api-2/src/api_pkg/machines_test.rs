//! The machine id test of `packages/api/src/machines.test.ts` (its agent-ssh tests belong to that module's crate).
use super::*;
use serde_json::json;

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

/// Not in the TS suite: a refused id is quoted as JSON in the error, and `$` does not match before a final newline.
#[test]
fn refused_ids_are_quoted_in_the_error() {
    assert_eq!(tailnet_machine_id("a\"\n").unwrap_err().message(), r#"Not a Tailscale StableID: "a\"\n""#);
    assert_eq!(box_machine_id("").unwrap_err().message(), r#"Not a box id: """#);
    assert_eq!(parse_machine_id("ts:abc\n"), None);
    assert_eq!(parse_machine_id(&format!("box:{}", "a".repeat(129))), None);
}

/// Not in the TS suite: TS only casts the daemon's answers, so a partial or odd machine still reads.
#[test]
fn a_partial_or_odd_machine_still_reads() {
    let body = json!({ "machines": [
        { "id": "ts:a", "boxId": "m1", "visibility": "free", "capabilities": { "commands": true } },
        { "id": "ts:b", "name": 7, "os": "plan9", "state": "new", "visibility": "new", "capabilities": null, "wake": { "canWake": true },
          "problems": [{ "code": "new" }, { "code": "linger-off" }] },
    ] });
    let read: MachinesResponse = serde_json::from_value(body).unwrap();
    let [partial, odd] = read.machines.as_slice() else { panic!("two machines") };
    assert_eq!((partial.box_id.as_deref(), partial.visibility), (Some("m1"), MachineVisibility::Free));
    assert_eq!(partial.capabilities, MachineCapabilities { devices: false, commands: true, chats: false });
    assert_eq!((odd.name.as_str(), odd.os, odd.visibility, odd.wake.can_wake), ("", MachineOs::Other, MachineVisibility::Hidden, true));
    assert_eq!(odd.problems.iter().map(|problem| problem.code).collect::<Vec<_>>(), [MachineProblemCode::LingerOff]);
    let refused: WakeMachineResponse = serde_json::from_value(json!({ "sent": false })).unwrap();
    assert_eq!(refused, WakeMachineResponse { sent: false, via: None, problem: None });
    // TS throws on an answer without its list or machine.
    assert!(serde_json::from_value::<MachinesResponse>(json!({})).is_err());
    assert!(serde_json::from_value::<MachineResponse>(json!({})).is_err());
}

/// Not in the TS suite: the wire form of a machine: key order, `null` for `| null`, absent for `?`, `self` and `null` overrides.
#[test]
fn a_machine_serialises_as_ts_writes_it() {
    let machine = MachineSummary {
        id: "ts:a".into(),
        name: "a".into(),
        hostname: None,
        dns_name: None,
        os: MachineOs::Macos,
        tailnet_ips: vec![],
        online: true,
        last_seen_at: None,
        state: MachineState::NotPaired,
        visibility: MachineVisibility::Ask,
        capabilities: MachineCapabilities::default(),
        box_id: None,
        self_: Some(true),
        ssh_alias: None,
        ssh_overrides: Some(MachineSshOverrides { user: Some(None), port: Some(Some(22)), ..Default::default() }),
        wake: MachineWakeInfo::default(),
        sudo: MachineSudoInfo::default(),
        problems: vec![],
    };
    let text = rt::json::stringify(&PairMachineOverSshResponse::Pairing { machine: machine.clone() });
    assert_eq!(
        text,
        r#"{"status":"pairing","machine":{"id":"ts:a","name":"a","hostname":null,"dnsName":null,"os":"macos","tailnetIps":[],"online":true,"lastSeenAt":null,"state":"not-paired","visibility":"ask","capabilities":{"devices":false,"commands":false,"chats":false},"boxId":null,"self":true,"sshOverrides":{"user":null,"port":22},"wake":{"canWake":false},"sudo":{},"problems":[]}}"#
    );
    assert_eq!(serde_json::from_str::<PairMachineOverSshResponse>(&text).unwrap(), PairMachineOverSshResponse::Pairing { machine });
}

//! Port of packages/config/src/machines.test.ts
use crate::config_pkg::{
    ByoMachineBox, MachinePolicy, SSH_CONFIG_INCLUDE_LINE, agent_chat_thread_ssh_dir, machines_store_path, managed_ssh_config_path,
    managed_ssh_known_hosts_path, parse_machines_file, resolve_machine_policy, serialize_machines_file, ssh_proxy_socket_path,
};
use rt::json::{self, Value};
use serde_json::json;

/// machine and agent SSH paths sit where the spec puts them
#[test]
fn machine_and_agent_ssh_paths() {
    assert_eq!(machines_store_path("/a"), "/a/daemon/machines.json");
    assert_eq!(ssh_proxy_socket_path("/a"), "/a/daemon/ssh-proxy.sock");
    assert_eq!(agent_chat_thread_ssh_dir("/a", "t1"), "/a/daemon/agent/threads/t1/ssh");
    assert_eq!(managed_ssh_config_path("/home/u", "jasper"), "/home/u/.ssh/orquester/jasper.conf");
    assert_eq!(managed_ssh_known_hosts_path("/home/u"), "/home/u/.ssh/orquester/known_hosts");
    assert_eq!(SSH_CONFIG_INCLUDE_LINE, "Include ~/.ssh/orquester/*.conf");
}

const BYO: Option<ByoMachineBox> = Some(ByoMachineBox { device_host: Some(true) });
fn resolve(stored: Value, byo: Option<ByoMachineBox>) -> MachinePolicy {
    resolve_machine_policy(Some(&json::from_value(stored).unwrap()), byo)
}
#[track_caller]
fn is_policy(policy: MachinePolicy, visibility: &str, [devices, commands, chats]: [bool; 3]) {
    let expected = json!({ "visibility": visibility, "capabilities": { "devices": devices, "commands": commands, "chats": chats } });
    assert_eq!(json::to_value(&policy), expected);
}

/// policy: new peers are hidden, unmigrated paired machines ask first with their device switch
#[test]
fn policy_new_peers_are_hidden_and_unmigrated_paired_machines_ask() {
    is_policy(resolve_machine_policy(None, None), "hidden", [false, false, false]);
    is_policy(resolve_machine_policy(None, BYO), "ask", [true, true, true]);
    is_policy(resolve(json!({ "byoBoxId": "b1" }), Some(ByoMachineBox::default())), "ask", [false, true, true]);
}

/// policy: a stored record wins; missing capabilities are off and an unknown visibility reads as hidden
#[test]
fn policy_a_stored_record_wins() {
    is_policy(resolve(json!({ "visibility": "free", "capabilities": { "commands": true } }), BYO), "free", [false, true, false]);
    let everyone = json!({ "visibility": "everyone", "capabilities": { "devices": true, "commands": true, "chats": true } });
    is_policy(resolve(everyone, BYO), "hidden", [false, false, false]);
}

/// machines.json: unreadable records and unknown keys survive a rewrite
#[test]
fn machines_json_survives_a_rewrite() {
    let raw = json!({
        "version": 1,
        "future": { "keep": true },
        "machines": {
            "ts:nAbc": {
                "visibility": "ask",
                "capabilities": { "devices": true, "gpu": "x" },
                "ssh": { "user": "jasper", "port": 22 },
                "wol": {
                    "nics": [
                        { "mac": "aa:bb:cc:dd:ee:01", "ipv4": "192.168.2.21", "prefixLength": 24, "broadcast": "192.168.2.255", "wolEnabled": true },
                        { "mac": 5 }
                    ],
                    "updatedAt": "2026-11-22T00:00:00.000Z"
                },
                "note": "kept"
            },
            "ts:nBad": { "ssh": { "port": "twenty-two" } }
        }
    });
    let file = parse_machines_file(&raw).unwrap();
    assert_eq!(file.machines.keys().collect::<Vec<_>>(), ["ts:nAbc"]);
    // An unreadable NIC is dropped, the record stays.
    assert_eq!(file.machines["ts:nAbc"].wol.as_ref().unwrap().nics.len(), 1);
    let written = serialize_machines_file(&file);
    assert_eq!(written["future"], json!({ "keep": true }));
    assert_eq!(written["machines"]["ts:nBad"], raw["machines"]["ts:nBad"]);
    assert_eq!(written["machines"]["ts:nAbc"]["note"], "kept");
    assert_eq!(written["machines"]["ts:nAbc"]["capabilities"], json!({ "devices": true, "gpu": "x" }));
    assert!(parse_machines_file(&json!({ "version": 2, "machines": {} })).is_err());
    assert!(parse_machines_file(&json!({ "machines": [] })).is_err());
}

//! Port of apps/daemon/src/tailnet/address-users.test.ts.
use super::*;
use rt::json::from_value;
use serde_json::json;

fn settings(mode: &str, url: &str) -> BoxConnectionSettings {
    let public_url = (mode == "public-url").then_some(url);
    let daemon_url = (mode == "tailscale").then_some(url);
    from_value(json!({
        "mode": mode,
        "publicUrl": public_url,
        "tailscale": { "configured": true, "keyHint": null, "tailnet": null, "daemonUrl": daemon_url, "policySnippet": "" },
        "reachable": "unknown",
        "reachableMessage": null,
        "checkedAt": null
    }))
    .unwrap()
}

fn machine(provider: &str, state: &str) -> Rc<StoredBox> {
    Rc::new(StoredBox { provider: provider.to_owned(), state: state.to_owned(), ..Default::default() })
}

/// tailnetAddressUsers: boxes and paired machines dialing the address, by origin
#[test]
fn boxes_and_paired_machines_dialing_the_address_by_origin() {
    let machines = [machine("byo", "ready"), machine("byo", "destroyed"), machine("hetzner", "ready")];
    let address = ["https://pc.tail1.ts.net:10000".to_owned()];
    let users = |mode: &str, url: &str| tailnet_address_users(&settings(mode, url), &machines, &address);
    assert_eq!(users("tailscale", "https://PC.tail1.ts.net:10000/"), ["Tailscale-mode boxes", "1 paired machine"]);
    assert!(users("tailscale", "https://pc.tail1.ts.net:10001").is_empty());
    assert!(users("public-url", "https://orq.example.com").is_empty());
}

//! Port of apps/daemon/src/tailnet/address-users.ts: who reaches the daemon through its tailnet HTTPS address (tailnet machines spec
//! §4.7.1). The boxes' Connection setting names the URL boxes and paired machines dial (`BoxSettings::route`), so turning that address
//! off disconnects them. Pure: the daemon wiring passes the settings and records.
use orq_api_5::api_pkg::{BoxConnectionMode, BoxConnectionSettings};
use orq_config_3::config_pkg::StoredBox;
use rt::url::Url;
use std::rc::Rc;

fn origin_of(url: &str) -> Option<String> {
    Some(Url::parse(url).ok()?.origin().to_lowercase())
}

/// Plain names of what dials one of `addresses`; empty when nothing does. Only the settings' `mode`, `public_url` and `tailscale` are
/// read.
pub fn tailnet_address_users(settings: &BoxConnectionSettings, records: &[Rc<StoredBox>], addresses: &[String]) -> Vec<String> {
    let dialed = if settings.mode == BoxConnectionMode::Tailscale { &settings.tailscale.daemon_url } else { &settings.public_url };
    let Some(origin) = dialed.as_deref().filter(|url| !url.is_empty()).and_then(origin_of) else { return Vec::new() };
    if !addresses.iter().any(|address| origin_of(address).as_ref() == Some(&origin)) {
        return Vec::new();
    }
    let machines = records.iter().filter(|record| record.provider == "byo" && record.state != "destroyed").count();
    let mut users = vec![if settings.mode == BoxConnectionMode::Tailscale { "Tailscale-mode boxes" } else { "Boxes" }.to_owned()];
    if machines > 0 {
        users.push(if machines == 1 { "1 paired machine".to_owned() } else { format!("{machines} paired machines") });
    }
    users
}

#[cfg(test)]
#[path = "address_users_test.rs"]
mod address_users_test;

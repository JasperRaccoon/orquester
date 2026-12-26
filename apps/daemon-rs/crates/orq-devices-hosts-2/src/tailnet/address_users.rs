//! Port of apps/daemon/src/tailnet/address-users.ts: who reaches the daemon through its tailnet HTTPS address (tailnet machines spec
//! §4.7.1). The boxes' Connection setting names the URL boxes and paired machines dial (`BoxSettings::route`), so turning that address
//! off disconnects them. Pure: the daemon wiring passes the settings and records.
use orq_api_5::api_pkg::BoxConnectionSettings;
use orq_config_3::config_pkg::StoredBox;
use std::rc::Rc;

/// Plain names of what dials one of `addresses`; empty when nothing does. Only the settings' `mode`, `public_url` and `tailscale` are
/// read.
pub fn tailnet_address_users(settings: &BoxConnectionSettings, records: &[Rc<StoredBox>], addresses: &[String]) -> Vec<String> {
    todo!()
}

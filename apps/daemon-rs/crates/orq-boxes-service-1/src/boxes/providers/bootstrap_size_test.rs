//! Port of apps/daemon/src/boxes/providers/bootstrap-size.test.ts
//!
//! Bootstrap deliveries with documented provider/OS limits fit with worst-case inputs: Tailscale on, a 200-character daemon URL, a
//! 64-character box id, a hub-issued bootstrap token (`<boxId>.<43 base64url chars>`, `hub.rs`) and a long Tailscale auth key. The
//! payload each adapter sends is rebuilt with the same exported helpers the adapter calls.
//!
//! Limits and their sources are recorded beside each bound. Providers without a documented limit are exercised by their adapter
//! transport tests; an invented size budget is not a contract.
use crate::boxes::service::lifecycle::CONTAINER_PROVIDERS;
use orq_api_5::api_pkg::BoxKind;
use orq_boxes_1::boxes::contracts::{BootstrapInput, BoxBootstrap};
use orq_boxes_github_1::boxes::github::workflow_template::{
    BLACKSMITH_IMAGES, BLACKSMITH_MAX_LIFETIME_MINUTES, BLACKSMITH_SIZES, blacksmith_runner_label,
};
use orq_boxes_providers_1::boxes::providers::morph::bootstrap_command;
use orq_boxes_providers_1::boxes::providers::vm_common::{base64, cloudbase_init_user_data, user_data_for};
use orq_boxes_providers_2::boxes::providers::blacksmith::blacksmith_adapter;
use orq_boxes_providers_2::boxes::providers::gpu_providers::gpu_provider_adapters;
use orq_boxes_providers_2::boxes::providers::vm_providers::vm_provider_adapters;
use orq_boxes_temporary_1::boxes::bootstrap::bootstrap::build_bootstrap;
use serde_json::json;

const KIB: usize = 1024;
/// Linux `MAX_ARG_STRLEN` (32 pages of 4 KiB): the longest single argv string execve accepts (man 2 execve).
const MAX_ARG_STRLEN: usize = 131_072;

fn box_id() -> String {
    "b".repeat(64)
}
fn worst(tailscale: bool, container: bool) -> BootstrapInput {
    BootstrapInput {
        box_id: box_id(),
        daemon_url: format!("https://orq-host.tail1234.ts.net:8443/{}", "p".repeat(162)),
        bootstrap_token: format!("{}.{}", box_id(), "A".repeat(43)),
        // Real keys are `tskey-auth-<id>CNTRL-<secret>`, about 60 characters.
        tailscale_auth_key: tailscale.then(|| format!("tskey-auth-k{}CNTRL-{}", "0".repeat(16), "x".repeat(70))),
        container,
    }
}

/// What a provider's adapter sends for this bootstrap and kind, the limit it applies to and where the limit is documented; `None`
/// without a documented limit.
fn delivery(provider: &str, b: &BoxBootstrap, kind: BoxKind) -> Option<(String, usize, &'static str)> {
    let windows = kind.as_str().starts_with("windows");
    Some(match provider {
        "hetzner" => (b.cloud_init.clone(), 32 * KIB, "docs.hetzner.cloud: user_data 'is limited to 32KiB'"),
        // OVH Public Cloud is OpenStack: Nova takes user data as base64 of at most 65535 bytes.
        "ovh" => {
            let data = if windows { cloudbase_init_user_data(b) } else { b.cloud_init.clone() };
            (base64(&data), 65_535, "OpenStack Nova create-server schema: base64 user_data maxLength 65535")
        }
        "digitalocean" => (b.cloud_init.clone(), 64 * KIB, "DigitalOcean API: user_data 'may not exceed 64 KiB in size'"),
        "exoscale" => (base64(&user_data_for(kind, b)), 32_768, "Exoscale API v2 create-instance: user-data (base64) maxLength 32768"),
        "linode" => (base64(&b.cloud_init), 65_535, "Akamai/Linode API: metadata.user_data 'can't exceed 65535 bytes when encoded'"),
        "morph" => (bootstrap_command(&b.posix_script)[2].clone(), MAX_ARG_STRLEN, "exec argv run over SSH; Linux MAX_ARG_STRLEN per argument"),
        "oracle" => {
            let mut metadata = json!({ "user_data": base64(&user_data_for(kind, b)) });
            if kind != BoxKind::Windows {
                metadata["ssh_authorized_keys"] = format!("ssh-ed25519 {} orq-box", "A".repeat(68)).into();
            }
            (metadata.to_string(), 32_000, "OCI LaunchInstanceDetails: metadata + extendedMetadata at most 32,000 bytes combined")
        }
        "vastai" => (b.staged_posix_script.clone().unwrap(), 4048, "vast.ai create-instance: onstart 'is limited to 4048 characters'"),
        "hyperstack" => (base64(&b.cloud_init), 65_535, "Hyperstack docs: base64 cloud-init 'cannot exceed 65,535 bytes'"),
        // Only the daemon URL travels (as a workflow_dispatch input); the workflow downloads orq-agent itself.
        "blacksmith" => {
            let (size, image) = (BLACKSMITH_SIZES.last().unwrap().id, BLACKSMITH_IMAGES.last().unwrap().id);
            let inputs = json!({
                "box_id": box_id(),
                "lifetime_minutes": BLACKSMITH_MAX_LIFETIME_MINUTES.to_string(),
                "daemon_url": b.env["ORQ_DAEMON_URL"],
                "runner": blacksmith_runner_label(size.as_str(), image.as_str()),
                "os": "macos",
                "prepare": "devices"
            });
            (inputs.to_string(), 65_535, "GitHub workflow_dispatch: 'The maximum payload for inputs is 65,535 characters'")
        }
        _ => return None,
    })
}

/// bootstrap payloads fit documented provider limits with worst-case inputs
#[test]
fn bootstrap_payloads_fit_documented_limits() {
    assert_eq!(worst(true, false).daemon_url.len(), 200);
    let mut checked = std::collections::BTreeSet::new();
    let adapters = vm_provider_adapters().into_iter().chain(gpu_provider_adapters()).chain([blacksmith_adapter()]);
    for adapter in adapters {
        let id = adapter.id().as_str();
        for tailscale in [true, false] {
            let bootstrap = build_bootstrap(&worst(tailscale, CONTAINER_PROVIDERS.contains(&id))).unwrap();
            for &kind in adapter.kinds() {
                let Some((payload, limit, source)) = delivery(id, &bootstrap, kind) else { continue };
                checked.insert(id);
                let size = payload.len();
                assert!(size <= limit, "{id} ({kind}, Tailscale {}): {size} bytes > {limit} ({source})", if tailscale { "on" } else { "off" });
            }
        }
    }
    assert_eq!(checked.len(), 10, "every documented delivery has an adapter: {checked:?}");
}

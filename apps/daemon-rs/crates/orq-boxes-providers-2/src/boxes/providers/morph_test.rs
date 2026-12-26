//! Port of apps/daemon/src/boxes/providers/morph.test.ts
use super::vm_test_support::*;
use orq_boxes_1::boxes::contracts::ProviderCredentials;
use orq_boxes_providers_1::boxes::providers::morph::morph_adapter;

const API: &str = "https://cloud.morph.so/api";
const DIGEST: &str = "orquester-morphvm-minimal-2c-8192m-32768d";
const INSTANCE: &str = "https://cloud.morph.so/api/instance/morphvm_11111111";
const EXEC: &str = "https://cloud.morph.so/api/instance/morphvm_11111111/exec";

fn api_key() -> ProviderCredentials {
    credentials(&[("apiKey", "morph_test_key")])
}
fn recorded(name: &str) -> Value {
    fixture("morph", name)
}
fn snapshots_by_digest(name: &str) -> ReplayRoute {
    get(format!("{API}/snapshot?digest={DIGEST}"), recorded(name))
}
fn start_instance(name: &str) -> ReplayRoute {
    post(format!("{API}/instance"), recorded(name))
}

/// The script the exec writes: the base64 between the printf quotes, decoded.
fn script_from_exec(body: &Value) -> String {
    let command = body["command"].as_array().unwrap();
    assert_eq!(command[..2], ["/bin/sh", "-c"]);
    let found = rt::re!(r"printf '%s' '([A-Za-z0-9+/=]+)' \| base64 -d").exec(command[2].as_str().unwrap());
    let encoded = found.expect("the exec writes the script from base64");
    String::from_utf8(rt::base64::decode(encoded.str(1))).unwrap()
}

/// validate: ok with a working key, a message for a bad or missing one
#[rt::test]
async fn validate_tells_a_working_key() {
    let url = format!("{API}/image");
    let replay = replay_fetch(vec![
        get(&url, recorded("images")),
        get(&url, recorded("error-unauthorized")).status(401).header("content-type", "text/plain"),
    ]);
    let (adapter, options) = (morph_adapter(), replay_options(&replay));
    assert_eq!(adapter.validate(&api_key(), &options).await.unwrap(), Ok(()));
    assert_eq!(replay.request(0).headers["authorization"], "Bearer morph_test_key");

    let bad = refusal(adapter.validate(&credentials(&[("apiKey", "wrong-key")]), &options).await);
    assert_eq!(bad, "Morph: unauthorized (check the key and its permissions)");

    assert_eq!(refusal(adapter.validate(&credentials(&[("apiKey", " ")]), &options).await), "Morph: API key is missing");
    assert_eq!(replay.requests.borrow().len(), 2);
}

/// offers: balanced sizes priced in MCUs, one region, live images with the minimal image first
#[rt::test]
async fn offers_balanced_sizes() {
    let replay = replay_fetch(vec![get(format!("{API}/image"), recorded("images"))]);
    let options = replay_options(&replay);
    let offers = morph_adapter().offers(&api_key(), BoxKind::Linux, &options).await.unwrap();
    assert_eq!(offers.price_source.as_str(), "table");
    let shown: Vec<_> = offers.sizes.iter().map(|size| (&size.id, size.vcpu, size.ram_gb, size.disk_gb, size.hourly_usd)).collect();
    assert_same(
        shown,
        json!([
            ["1vcpu-4gb", 1, 4, 16, 0.05],
            ["2vcpu-8gb", 2, 8, 32, 0.1],
            ["4vcpu-16gb", 4, 16, 64, 0.2],
            ["8vcpu-32gb", 8, 32, 128, 0.4],
            ["16vcpu-64gb", 16, 64, 256, 0.8]
        ]),
    );
    assert!(offers.sizes.iter().all(|size| size.gpu.is_none() && size.regions.is_empty()));
    assert_same(&offers.regions, json!([{ "id": "default", "label": "Morph Cloud", "country": null }]));
    assert_same(
        &offers.images,
        json!([{ "id": "morphvm-minimal", "label": "Minimal Morph VM" }, { "id": "morphvm-sandbox", "label": "morphvm-sandbox" }]),
    );
    assert_rejects(morph_adapter().offers(&api_key(), BoxKind::Windows, &options).await, "does not rent windows");
}

/// create: base snapshot by digest, one instance start with the marker, the bootstrap started over exec
#[rt::test(paused)]
async fn create_from_a_base_snapshot() {
    let replay = replay_fetch(vec![
        snapshots_by_digest("snapshots-empty"),
        post(format!("{API}/snapshot"), recorded("create-snapshot")),
        get(format!("{API}/snapshot/snapshot_11111111"), recorded("snapshot-ready")),
        start_instance("instance-pending"),
        get(INSTANCE, recorded("instance-ready")),
        post(EXEC, recorded("exec-ok")),
    ]);
    let request = test_create_request("2vcpu-8gb", "default");
    let result = morph_adapter().create(&api_key(), &request, &replay_options(&replay)).await.unwrap();

    assert_same(
        replay.request(1).body,
        json!({
            "image_id": "morphvm-minimal",
            "vcpus": 2,
            "memory": 8192,
            "disk_size": 32768,
            "digest": DIGEST,
            "metadata": { "orquester": "base" }
        }),
    );
    assert_same(
        replay.request(3).body,
        json!({ "snapshot_id": "snapshot_11111111", "metadata": { "orquester-box": TEST_BOX_ID, "name": format!("orq-{TEST_BOX_ID}") } }),
    );
    let exec = replay.request(5).body;
    // The script deletes its own file (it holds the bootstrap token) before anything else.
    assert_eq!(script_from_exec(&exec), format!("rm -f \"$0\"\n{}", request.bootstrap.posix_script));
    let program = exec["command"][2].as_str().unwrap();
    let detached = rt::re!(r#"setsid nohup \/bin\/sh -c '.*command -v curl.*exec \/bin\/sh "\$0"' "\$f" > .* < \/dev\/null &$"#);
    assert!(detached.test(program), "{program}");
    assert!(!program.contains("orq-bootstrap-posix"));

    assert_same(&result.ref_, json!({ "instanceId": "morphvm_11111111", "snapshotId": "snapshot_11111111" }));
    assert_eq!(result.hourly_usd, Some(0.1));
    assert_eq!(replay.pending().len(), 0);
}

/// create: reuses the ready snapshot of the size and image
#[rt::test]
async fn create_reuses_the_ready_snapshot() {
    let digest = "orquester-morphvm-sandbox-2c-8192m-32768d";
    let list = format!("{API}/snapshot?digest={digest}");
    let replay = replay_fetch(vec![
        get(&list, json!({ "object": "list", "data": [with(&recorded("snapshot-ready"), &["digest"], digest)] })),
        start_instance("instance-ready"),
        post(EXEC, recorded("exec-ok")),
    ]);
    let request = ProviderCreateRequest { image: Some("morphvm-sandbox".into()), ..test_create_request("2vcpu-8gb", "default") };
    morph_adapter().create(&api_key(), &request, &replay_options(&replay)).await.unwrap();
    let lines: Vec<String> = replay.requests.borrow().iter().map(|entry| format!("{} {}", entry.method, entry.url)).collect();
    assert_eq!(lines, [format!("GET {list}"), format!("POST {API}/instance"), format!("POST {EXEC}")]);
}

/// create: a failed instance start is never retried and surfaces Morph's message
#[rt::test]
async fn a_failed_start_is_not_retried() {
    let replay = replay_fetch(vec![snapshots_by_digest("snapshots-by-digest"), start_instance("error-unavailable").status(503).times(2.0)]);
    let error = http_error(morph_adapter().create(&api_key(), &test_create_request("2vcpu-8gb", "default"), &replay_options(&replay)).await);
    assert_eq!((error.status, error.message.as_str()), (503, "Morph: No capacity available for the requested instance size"));
    assert_eq!(replay.count("POST"), 1);
}

/// create: an instance that errors or a failing bootstrap exec is deleted
#[rt::test(paused)]
async fn a_failed_instance_is_deleted() {
    let request = test_create_request("2vcpu-8gb", "default");
    let errored = replay_fetch(vec![
        snapshots_by_digest("snapshots-by-digest"),
        start_instance("instance-pending"),
        get(INSTANCE, with(&recorded("instance-ready"), &["status"], "error")),
        empty("DELETE", INSTANCE, 204),
    ]);
    assert_rejects(morph_adapter().create(&api_key(), &request, &replay_options(&errored)).await, "Morph: the instance is error");
    assert_eq!(errored.pending().len(), 0);

    let failed_exec = replay_fetch(vec![
        snapshots_by_digest("snapshots-by-digest"),
        start_instance("instance-ready"),
        post(EXEC, json!({ "exit_code": 2, "stdout": "", "stderr": "sh: syntax error near orq-bootstrap-posix" })),
        empty("DELETE", INSTANCE, 204),
    ]);
    let error = morph_adapter().create(&api_key(), &request, &replay_options(&failed_exec)).await.unwrap_err();
    assert_eq!(error.message(), "Morph: starting the bootstrap failed (exit code 2)");
    assert_eq!(failed_exec.pending().len(), 0);
}

/// create: rejects an unknown size before any call
#[rt::test]
async fn an_unknown_size_is_refused_first() {
    let replay = replay_fetch(vec![]);
    let result = morph_adapter().create(&api_key(), &test_create_request("3vcpu-12gb", "default"), &replay_options(&replay)).await;
    assert_rejects(result, "unknown size 3vcpu-12gb");
    assert_eq!(replay.requests.borrow().len(), 0);
}

/// status: maps instance states, 404 is gone, 429 is retried
#[rt::test]
async fn status_maps_states() {
    let ready = recorded("instance-ready");
    let reported = |state: &str| get(INSTANCE, with(&ready, &["status"], state));
    let replay = replay_fetch(vec![
        get(INSTANCE, recorded("error-rate-limit")).status(429).header("retry-after", "0"),
        get(INSTANCE, ready.clone()),
        reported("pending"),
        reported("paused"),
        reported("error"),
        reported("something-new"),
        get(INSTANCE, recorded("error-not-found")).status(404),
    ]);
    let (adapter, options, api_key) = (morph_adapter(), replay_options(&replay), api_key());
    let ref_ = reference(json!({ "instanceId": "morphvm_11111111", "snapshotId": "snapshot_11111111" }));
    let read = async || adapter.status(&api_key, &ref_, &options).await.unwrap();
    assert_same(read().await, status("running", json!(null), json!(null)));
    assert_eq!(read().await.state, ProviderInstanceState::Pending);
    let paused = read().await;
    assert_eq!(paused.state, ProviderInstanceState::Stopped);
    assert_eq!(paused.detail.as_deref(), Some("Morph reports the instance paused"));
    assert_eq!(read().await.state, ProviderInstanceState::Error);
    // A state the adapter does not know is transient (pending), never a failure that destroys the box.
    assert_eq!(read().await.state, ProviderInstanceState::Pending);
    assert_eq!(read().await.state, ProviderInstanceState::Gone);
    assert_eq!(replay.pending().len(), 0);
}

/// destroy: deletes the instance, keeps the shared snapshot, and is idempotent
#[rt::test]
async fn destroy_keeps_the_shared_snapshot() {
    let replay = replay_fetch(vec![empty("DELETE", INSTANCE, 204), route("DELETE", INSTANCE, recorded("error-not-found")).status(404)]);
    let (adapter, options) = (morph_adapter(), replay_options(&replay));
    let ref_ = reference(json!({ "instanceId": "morphvm_11111111", "snapshotId": "snapshot_11111111" }));
    adapter.destroy(&api_key(), &ref_, &options).await.unwrap();
    adapter.destroy(&api_key(), &ref_, &options).await.unwrap();
    assert_eq!(replay.pending().len(), 0);
    assert!(!replay.requests.borrow().iter().any(|entry| entry.url.contains("/snapshot")));
    assert_rejects(adapter.destroy(&api_key(), &reference(json!({})), &options).await, "instance reference has no instanceId");
}

/// listManaged: instances with the marker metadata or an orq- name
#[rt::test]
async fn list_managed_by_marker_or_name() {
    let replay = replay_fetch(vec![get(format!("{API}/instance"), recorded("instances-managed"))]);
    let managed = morph_adapter().list_managed(&api_key(), &replay_options(&replay)).await.unwrap();
    assert_same(
        managed,
        json!([
            {
                "ref": { "instanceId": "morphvm_11111111", "snapshotId": "snapshot_11111111" },
                "name": format!("orq-{TEST_BOX_ID}"),
                "boxId": TEST_BOX_ID,
                "createdAt": "2026-10-19T23:00:37.000Z",
                "state": "running"
            },
            {
                "ref": { "instanceId": "morphvm_22222222", "snapshotId": "snapshot_11111111" },
                "name": "orq-ffeeddccbbaa",
                "boxId": "ffeeddccbbaa",
                "createdAt": "2026-10-19T21:12:00.000Z",
                "state": "stopped"
            }
        ]),
    );
}

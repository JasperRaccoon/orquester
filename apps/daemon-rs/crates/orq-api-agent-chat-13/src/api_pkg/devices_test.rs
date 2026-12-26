//! Port of packages/api/src/devices.test.ts
//!
//! It lives here, not beside `devices.rs` (orq-api-3): it slims a payload through the agent-chat contracts.
use orq_api_3::api_pkg::devices::*;
use orq_api_agent_chat_8::api_pkg::agent_chat::slim::slim_activity_payload;
use rt::json::{deep_equal, from_value, parse, stringify, to_value};
use serde_json::{Value, json};

/// `assert.deepEqual(parsed, { ok: true, value })`.
#[track_caller]
fn assert_value<T: serde::Serialize>(parsed: DeviceParseResult<T>, value: Value) {
    let parsed = to_value(&parsed.map_err(|message| panic!("refused: {message}")).unwrap());
    assert!(deep_equal(&parsed, &value), "{parsed} is not {value}");
}

/// device keys and box host ids name their host
#[test]
fn device_keys_and_box_host_ids_name_their_host() {
    assert_eq!(device_key("local", "emulator-5554"), "local/emulator-5554");
    assert_eq!(box_device_host_id("ab12"), "box:ab12");
}

/// routes encode their parameters
#[test]
fn routes_encode_their_parameters() {
    use device_routes as routes;
    assert_eq!(routes::lease("a/b"), "/api/devices/leases/a%2Fb");
    assert_eq!(routes::hub("box:x1", "/vendor/serve-emu/ws"), "/api/devices/hosts/box%3Ax1/hub/vendor/serve-emu/ws");
    assert_eq!(routes::socket("local", "vendor/serve-sim/helper/ws"), "/ws-device/local/vendor/serve-sim/helper/ws");
    assert_eq!(routes::setup(DevicePlatform::Android), "/api/devices/setup/android");
    assert_eq!(routes::host_drain("box:x1"), "/api/devices/hosts/box%3Ax1/drain");
    assert_eq!(routes::POOL, "/api/devices/pool");
    assert_eq!(routes::CACHE_WARM, "/api/devices/pool/caches/warm");
    assert_eq!(routes::user_action("l/1"), "/api/devices/leases/l%2F1/user-action");
    assert_eq!(routes::thumbnail("l/1", None), "/api/devices/leases/l%2F1/thumbnail?w=320");
    assert_eq!(routes::thumbnail("l1", Some(200.4)), "/api/devices/leases/l1/thumbnail?w=200");
}

/// ?token= is accepted on GET/HEAD of the image routes only: never the hub proxy, a POST or another route
#[test]
fn the_query_token_is_accepted_on_get_of_the_image_routes_only() {
    let screenshot = Some("/api/devices/leases/:leaseId/screenshots/:screenshotId");
    let thumbnail = Some("/api/devices/leases/:leaseId/thumbnail");
    let hub = Some("/api/devices/hosts/:hostId/hub/*");
    for method in ["GET", "HEAD"] {
        assert!(device_query_token_allowed(method, screenshot));
        assert!(device_query_token_allowed(method, thumbnail));
        assert!(!device_query_token_allowed(method, hub));
    }
    for method in ["POST", "PUT", "DELETE"] {
        assert!(!device_query_token_allowed(method, screenshot));
        assert!(!device_query_token_allowed(method, thumbnail));
        assert!(!device_query_token_allowed(method, hub));
    }
    assert!(!device_query_token_allowed("GET", Some("/api/devices/leases/:leaseId/user-action")));
    assert!(!device_query_token_allowed("GET", None));
}

/// drain and cache-warm requests
#[test]
fn drain_and_cache_warm_requests() {
    assert_value(parse_device_host_drain_request(&json!({"draining": true})), json!({"draining": true}));
    assert!(parse_device_host_drain_request(&json!({"draining": "yes"})).is_err());
    assert!(parse_device_host_drain_request(&Value::Null).is_err());
    assert_value(parse_device_cache_warm_request(&json!({"platform": "android"})), json!({"platform": "android"}));
    assert!(parse_device_cache_warm_request(&json!({"platform": "windows"})).is_err());
    assert!(parse_device_cache_warm_request(&json!({})).is_err());
}

/// user action requests: each kind with its own field, nothing else
#[test]
fn user_action_requests_take_each_kind_with_its_own_field() {
    let parse = parse_device_user_action_request;
    assert_value(parse(&json!({"kind": "rotate", "orientation": "landscape"})), json!({"kind": "rotate", "orientation": "landscape"}));
    assert_value(
        parse(&json!({"kind": "appearance", "appearance": "dark", "extra": 1})),
        json!({"kind": "appearance", "appearance": "dark"}),
    );
    assert_value(parse(&json!({"kind": "restart_app"})), json!({"kind": "restart_app"}));
    assert_value(parse(&json!({"kind": "power_off"})), json!({"kind": "power_off"}));
    for bad in [
        json!({"kind": "rotate"}),
        json!({"kind": "rotate", "orientation": "sideways"}),
        json!({"kind": "appearance", "appearance": "sepia"}),
        json!({"kind": "tap"}),
        json!(null),
    ] {
        assert!(parse(&bad).is_err(), "{bad}");
    }
}

/// open request: platform-matched profile, deviceId needs hostId, junk refused
#[test]
fn open_request_checks_profile_device_and_junk() {
    let parse = parse_device_open_request;
    let good = json!({"threadId": "t", "platform": "android", "profile": "pixel-fold", "fresh": true});
    assert_value(parse(&good), good);
    assert!(parse(&json!({"threadId": "t", "platform": "ios", "profile": "pixel-9"})).is_err());
    assert!(parse(&json!({"threadId": "t", "platform": "android", "deviceId": "emulator-5554"})).is_err());
    assert!(
        parse(&json!({"threadId": "t", "platform": "android", "hostId": "local", "deviceId": "emulator-5554", "app": "com.example"}))
            .is_ok()
    );
    assert!(parse(&json!({"threadId": "t", "platform": "android", "app": "rm -rf /"})).is_err());
    assert!(parse(&json!({"platform": "android"})).is_err());
    assert!(parse(&json!({"threadId": "t", "platform": "windows"})).is_err());
    assert!(parse(&json!("x")).is_err());
}

/// controller and setup requests
#[test]
fn controller_and_setup_requests() {
    assert_value(parse_device_controller_request(&json!({"controller": "user"})), json!({"controller": "user"}));
    assert!(parse_device_controller_request(&json!({"controller": "robot"})).is_err());
    assert_value(parse_device_setup_request(&Value::Null), json!({}));
    assert_value(
        parse_device_setup_request(&json!({"actions": ["install-android-sdk", "install-android-sdk"]})),
        json!({"actions": ["install-android-sdk"]}),
    );
    assert!(parse_device_setup_request(&json!({"actions": ["; rm"]})).is_err());
    let hosted = json!({"hostId": "vphone:box1", "actions": ["vphone-template"]});
    assert_value(parse_device_setup_request(&hosted), hosted);
    assert!(parse_device_setup_request(&json!({"hostId": "../x"})).is_err());
}

/// settings patch: each field checked against its range; unknown fields refused
#[test]
fn settings_patch_checks_each_field_and_refuses_unknown_ones() {
    assert_value(
        parse_devices_settings_patch(&json!({
            "android": {"enabled": true, "maxLocalDevices": 4, "profiles": ["pixel-9", "pixel-9"]},
            "ios": {"rentWithoutAsking": true, "monthlyCapUsd": 12.5},
            "pool": {"placement": "pool-only", "provider": null, "minWarmHosts": {"android": 1}, "monthlyCapUsd": 50},
            "leaseIdleMinutes": 30
        })),
        json!({
            "android": {"enabled": true, "maxLocalDevices": 4, "profiles": ["pixel-9"]},
            "ios": {"rentWithoutAsking": true, "monthlyCapUsd": 12.5},
            "pool": {"placement": "pool-only", "provider": null, "minWarmHosts": {"android": 1}, "monthlyCapUsd": 50},
            "leaseIdleMinutes": 30
        }),
    );
    for bad in [
        json!({"android": {"maxLocalDevices": 0}}),
        json!({"android": {"maxLocalDevices": 2.5}}),
        json!({"android": {"profiles": ["iphone-17-pro"]}}),
        json!({"ios": {"enabled": "yes"}}),
        json!({"ios": {"size": ""}}),
        json!({"pool": {"placement": "anywhere"}}),
        json!({"pool": {"minWarmHosts": {"windows": 1}}}),
        json!({"pool": {"monthlyCapUsd": -1}}),
        json!({"agents": {"unknown": true}}),
        json!({"surprise": 1}),
        json!({"maxLeasesPerChat": 99}),
        json!([]),
    ] {
        assert!(parse_devices_settings_patch(&bad).is_err(), "{bad}");
    }
}

/// settings patch: refuses inherited property name ${name}
#[test]
fn settings_patch_refuses_inherited_property_names() {
    for (name, text) in [
        ("top-level __proto__", r#"{"__proto__":{}}"#),
        ("android constructor", r#"{"android":{"constructor":true}}"#),
        ("warm-host constructor", r#"{"pool":{"minWarmHosts":{"constructor":1}}}"#),
        ("research constructor", r#"{"research":{"constructor":{}}}"#),
        ("research host constructor", r#"{"research":{"vphoneHosts":{"box1":{"constructor":true}}}}"#),
    ] {
        let message = parse_devices_settings_patch(&parse(text).unwrap()).expect_err(name);
        assert!(message.contains("Unknown setting"), "{name}: {message}");
    }
}

/// settings patch: research.vphoneHosts takes per-machine entries field by field, null forgets one
#[test]
fn settings_patch_takes_vphone_hosts_field_by_field() {
    assert_value(
        parse_devices_settings_patch(&json!({
            "research": {"vphoneHosts": {"box1": {"enabled": true, "iphoneSource": " /Users/me/iPhone17,3.ipsw "}, "box2": null}}
        })),
        json!({"research": {"vphoneHosts": {"box1": {"enabled": true, "iphoneSource": "/Users/me/iPhone17,3.ipsw"}, "box2": null}}}),
    );
    for bad in [
        json!({"research": []}),
        json!({"research": {"other": {}}}),
        json!({"research": {"vphoneHosts": {"../x": {"enabled": true}}}}),
        json!({"research": {"vphoneHosts": {"box1": {"enabled": "yes"}}}}),
        json!({"research": {"vphoneHosts": {"box1": {"iphoneSource": ""}}}}),
        json!({"research": {"vphoneHosts": {"box1": {"iphoneSource": "a\nb"}}}}),
        json!({"research": {"vphoneHosts": {"box1": {"iphoneSource": "-rf"}}}}),
        json!({"research": {"vphoneHosts": {"box1": {"cloudosSource": "--help"}}}}),
        json!({"research": {"vphoneHosts": {"box1": {"cloudosSource": "http://example.test/cloudOS.ipsw"}}}}),
        json!({"research": {"vphoneHosts": {"box1": {"iphoneSource": "iPhone.ipsw"}}}}),
        json!({"research": {"vphoneHosts": {"box1": {"force": true}}}}),
        json!({"research": {"vphoneHosts": {"box1": 1}}}),
    ] {
        assert!(parse_devices_settings_patch(&bad).is_err(), "{bad}");
    }
}

/// device action input: each kind names what it needs
#[test]
fn device_action_input_each_kind_names_what_it_needs() {
    let problem = |input: Value| validate_device_action_input(&from_value(input).unwrap());
    for good in [
        json!({"action": "snapshot"}),
        json!({"action": "tap", "ref": "@e7"}),
        json!({"action": "tap", "x": 10, "y": 20}),
        json!({"action": "swipe", "from": {"x": 1, "y": 1}, "to": {"x": 1, "y": 100}}),
    ] {
        assert_eq!(problem(good.clone()), None, "{good}");
    }
    assert!(problem(json!({"action": "tap", "ref": "@e1", "x": 1, "y": 2})).is_some());
    for (bad, needs) in [
        (json!({"action": "tap"}), "ref"),
        (json!({"action": "tap", "x": 1}), "x"),
        (json!({"action": "fill", "ref": "@e1"}), "text"),
        (json!({"action": "press"}), "key"),
        (json!({"action": "swipe", "from": {"x": 1, "y": 1}}), "direction"),
        (json!({"action": "permissions", "app": "a", "permission": "camera"}), "grant"),
        (json!({"action": "wait"}), "text"),
    ] {
        let message = problem(bad.clone()).unwrap_or_default();
        assert!(message.contains(needs), "{bad}: {message}");
    }
}

/// deviceRef: kept through slimming, read back only from a marked session-tool row
#[test]
fn device_ref_is_kept_through_slimming_and_read_only_from_a_marked_row() {
    let text = stringify(&json!({
        "deviceRef": {"device": "local/emulator-5554", "screenshotId": "s1", "leaseId": "l1", "extra": 1}
    }));
    let result = json!({"content": [{"type": "text", "text": text}]});
    let row = json!({"itemType": "mcp_tool_call", "data": {"sessionTool": {"name": "device_action"}, "result": result}});
    let slimmed = slim_activity_payload(&row);
    assert_eq!(
        device_tool_reference_of_activity_data(slimmed.get("data").unwrap()),
        Some(DeviceToolReference {
            device: "local/emulator-5554".into(),
            lease_id: Some("l1".into()),
            screenshot_id: Some("s1".into()),
            ..Default::default()
        })
    );
    assert_eq!(
        read_device_tool_reference(&json!({"device": "local/x", "screenshotId": "../etc"})),
        Some(DeviceToolReference { device: "local/x".into(), ..Default::default() })
    );
    assert_eq!(read_device_tool_reference(&json!({"device": ""})), None);
    assert_eq!(read_device_tool_reference(&json!("x")), None);
    assert_eq!(device_tool_reference_of_activity_data(&json!({"result": result})), None);
}

/// deviceRef: the row's words (name, action, summary) are kept only when valid
#[test]
fn device_ref_keeps_the_rows_words_only_when_valid() {
    let bare = || Some(DeviceToolReference { device: "local/e".into(), ..Default::default() });
    assert_eq!(
        read_device_tool_reference(&json!({
            "device": "local/e", "leaseId": "l1", "name": " Pixel 9 ", "action": "tap", "summary": "Tapped @e7 “Search”"
        })),
        Some(DeviceToolReference {
            device: "local/e".into(),
            lease_id: Some("l1".into()),
            screenshot_id: None,
            name: Some("Pixel 9".into()),
            action: Some(DeviceActionKind::Tap),
            summary: Some("Tapped @e7 “Search”".into()),
        })
    );
    assert_eq!(read_device_tool_reference(&json!({"device": "local/e", "name": "Pixel\n9", "action": "hack"})), bare());
    assert_eq!(read_device_tool_reference(&json!({"device": "local/e", "name": "", "summary": "a\u{7}b", "action": 3})), bare());
}

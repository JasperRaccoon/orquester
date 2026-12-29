//! Port of apps/daemon/src/boxes/providers/oracle.test.ts
//!
//! Expected USD examples are fixed to the captured catalog and bundled currency/licence assumptions.
use super::super::fixtures::vm_replay::RecordedRequest;
use super::super::vm_providers::vm_test_support::*;
use super::{OciSigningKey, oci_key_fingerprint, oci_signed_headers, oracle_adapter};
use orq_boxes_1::boxes::contracts::ProviderCredentials;
use rt::base64;
use rt::crypto::{KeyFormat, KeyPair, create_private_key, generate_key_pair_rsa, sha256, verify};
use rt::uri::encode_uri_component as enc;
use rt::url::Url;
use std::collections::BTreeSet;
use std::sync::LazyLock;

const CORE: &str = "https://iaas.eu-frankfurt-1.oraclecloud.com/20160918";
const IDENTITY: &str = "https://identity.eu-frankfurt-1.oraclecloud.com/20160918";
const PRICE_LIST: &str = "https://apexapps.oracle.com/pls/apex/cetools/api/v1/products/?currencyCode=USD";
const TENANCY: &str = "ocid1.tenancy.oc1..aaaaaaaa11111111111111111111111111111111111111111111111111aa";
const USER: &str = "ocid1.user.oc1..aaaaaaaa22222222222222222222222222222222222222222222222222bb";
const AD1: &str = "Uocm:EU-FRANKFURT-1-AD-1";
const AD2: &str = "Uocm:EU-FRANKFURT-1-AD-2";
const AD3: &str = "Uocm:EU-FRANKFURT-1-AD-3";

static TEST_KEY: LazyLock<KeyPair> = LazyLock::new(|| generate_key_pair_rsa(2048).unwrap());

fn test_pem() -> String {
    TEST_KEY.private_key.export_pem(KeyFormat::Pkcs8).unwrap()
}
fn fingerprint() -> String {
    oci_key_fingerprint(&TEST_KEY.private_key).unwrap()
}
fn creds() -> ProviderCredentials {
    credentials(&[
        ("tenancyOcid", TENANCY),
        ("userOcid", USER),
        ("fingerprint", &fingerprint()),
        ("privateKey", &format!("{}OCI_API_KEY\n", test_pem())),
        ("region", "eu-frankfurt-1"),
        ("compartmentOcid", ""),
    ])
}
/// `{ ...credentials, [id]: value }`.
fn creds_with(id: &str, value: &str) -> ProviderCredentials {
    let mut all = creds();
    all.insert(id.into(), value.into());
    all
}
fn recorded(name: &str) -> Value {
    fixture("oracle", name)
}
/// The `id` of a value.
fn id(value: &Value) -> String {
    value["id"].as_str().unwrap().to_owned()
}
fn instance_id() -> String {
    id(&recorded("launch-instance"))
}
fn core(path: &str) -> String {
    format!("{CORE}/{path}")
}
fn instance_url() -> String {
    core(&format!("instances/{}", instance_id()))
}
fn ref_() -> ProviderInstanceRef {
    reference(json!({
        "instanceId": instance_id(), "region": "eu-frankfurt-1", "compartmentId": TENANCY, "availabilityDomain": AD1
    }))
}

/// Checks a recorded request's OCI signature against the test key, from its own headers.
#[track_caller]
fn assert_signed(request: &RecordedRequest) {
    let auth = request.headers.get("authorization").map_or("", String::as_str);
    let part = |name: &str| auth.split_once(&format!("{name}=\"")).and_then(|(_, rest)| rest.split_once('"')).map_or("", |(value, _)| value);
    let names: Vec<&str> = part("headers").split(' ').collect();
    assert_eq!(part("keyId"), format!("{TENANCY}/{USER}/{}", fingerprint()));
    let url = Url::parse(&request.url).unwrap();
    let lines: Vec<String> = names
        .iter()
        .map(|name| match *name {
            "(request-target)" => format!("(request-target): {} {}{}", request.method.to_lowercase(), url.pathname(), url.search()),
            "host" => format!("host: {}", url.host()),
            name => format!("{name}: {}", request.headers[name]),
        })
        .collect();
    if ["POST", "PUT", "PATCH"].contains(&request.method.as_str()) {
        let body = request.raw_body.as_deref().unwrap_or("");
        assert_eq!(names, ["date", "(request-target)", "host", "content-length", "content-type", "x-content-sha256"]);
        assert_eq!(request.headers["x-content-sha256"], sha256().update(body).digest_base64());
        assert_eq!(request.headers["content-length"], body.len().to_string());
    } else {
        assert_eq!(names, ["date", "(request-target)", "host"]);
    }
    let valid = verify(Some("sha256"), lines.join("\n").as_bytes(), &TEST_KEY.public_key, &base64::decode(part("signature")));
    assert!(valid.unwrap(), "signature of {} {}", request.method, request.url);
}
/// Every request to Oracle's own API is signed.
#[track_caller]
fn assert_all_signed(replay: &Replay) {
    for request in replay.requests.borrow().iter().filter(|entry| entry.url.contains("oraclecloud.com")) {
        assert_signed(request);
    }
}

fn shapes_routes() -> Vec<ReplayRoute> {
    let shapes = |ad: &str| core(&format!("shapes?compartmentId={TENANCY}&availabilityDomain={}&limit=100", enc(ad)));
    vec![
        get(format!("{IDENTITY}/availabilityDomains?compartmentId={TENANCY}"), recorded("availability-domains")),
        get(shapes(AD1), recorded("shapes-ad1-page1")).header("opc-next-page", "page-2-token"),
        get(format!("{}&page=page-2-token", shapes(AD1)), recorded("shapes-ad1-page2")),
        get(shapes(AD2), recorded("shapes-ad2")),
        get(shapes(AD3), recorded("shapes-ad3")),
    ]
}
fn images_url(os: &str) -> String {
    let order = "lifecycleState=AVAILABLE&sortBy=TIMECREATED&sortOrder=DESC&limit=100";
    core(&format!("images?compartmentId={TENANCY}&operatingSystem={}&{order}", enc(os)))
}
fn shape_image_url(os: &str, version: &str, shape: &str) -> String {
    let order = "lifecycleState=AVAILABLE&sortBy=TIMECREATED&sortOrder=DESC&limit=100";
    let (os, version) = (enc(os), enc(version));
    core(&format!("images?compartmentId={TENANCY}&operatingSystem={os}&operatingSystemVersion={version}&shape={shape}&{order}"))
}
fn price_list() -> ReplayRoute {
    get(PRICE_LIST, recorded("products"))
}
fn vcns_url() -> String {
    core(&format!("vcns?compartmentId={TENANCY}&displayName=orquester-boxes&limit=100"))
}
fn subnets_url(vcn: &str) -> String {
    core(&format!("subnets?compartmentId={TENANCY}&vcnId={vcn}&displayName=orquester-boxes&limit=100"))
}
/// A create into the existing shared subnet: the image read, the price list, the network reads, then `launch`.
fn create_routes(image_url: String, images: &str, launch: ReplayRoute) -> Vec<ReplayRoute> {
    let vcns = recorded("vcns");
    let subnets = get(subnets_url(&id(&vcns[0])), recorded("subnets"));
    vec![get(image_url, recorded(images)), price_list(), get(vcns_url(), vcns), subnets, launch]
}
fn ubuntu_e5_url() -> String {
    shape_image_url("Canonical Ubuntu", "24.04", "VM.Standard.E5.Flex")
}
fn launched() -> ReplayRoute {
    post(core("instances"), recorded("launch-instance"))
}

/// signing: matches the OCI SDK test vector for the documented sample key (GET and POST)
#[test]
fn signing_matches_the_oci_sdk_test_vector() {
    // Oracle's sample key from https://docs.oracle.com/en-us/iaas/Content/API/Concepts/signingrequests.htm and the
    // expected signatures from oci-go-sdk common/http_signer_test.go, which signs the documentation's sample requests.
    let sample_pem = [
        "-----BEGIN RSA PRIVATE KEY-----",
        "MIICXgIBAAKBgQDCFENGw33yGihy92pDjZQhl0C36rPJj+CvfSC8+q28hxA161QF",
        "NUd13wuCTUcq0Qd2qsBe/2hFyc2DCJJg0h1L78+6Z4UMR7EOcpfdUE9Hf3m/hs+F",
        "UR45uBJeDK1HSFHD8bHKD6kv8FPGfJTotc+2xjJwoYi+1hqp1fIekaxsyQIDAQAB",
        "AoGBAJR8ZkCUvx5kzv+utdl7T5MnordT1TvoXXJGXK7ZZ+UuvMNUCdN2QPc4sBiA",
        "QWvLw1cSKt5DsKZ8UETpYPy8pPYnnDEz2dDYiaew9+xEpubyeW2oH4Zx71wqBtOK",
        "kqwrXa/pzdpiucRRjk6vE6YY7EBBs/g7uanVpGibOVAEsqH1AkEA7DkjVH28WDUg",
        "f1nqvfn2Kj6CT7nIcE3jGJsZZ7zlZmBmHFDONMLUrXR/Zm3pR5m0tCmBqa5RK95u",
        "412jt1dPIwJBANJT3v8pnkth48bQo/fKel6uEYyboRtA5/uHuHkZ6FQF7OUkGogc",
        "mSJluOdc5t6hI1VsLn0QZEjQZMEOWr+wKSMCQQCC4kXJEsHAve77oP6HtG/IiEn7",
        "kpyUXRNvFsDE0czpJJBvL/aRFUJxuRK91jhjC68sA7NsKMGg5OXb5I5Jj36xAkEA",
        "gIT7aFOYBFwGgQAQkWNKLvySgKbAZRTeLBacpHMuQdl1DfdntvAyqpAZ0lY0RKmW",
        "G6aFKaqQfOXKCyWoUiVknQJAXrlgySFci/2ueKlIE1QqIiLSZ8V8OlpFLRnb1pzI",
        "7U1yQXnTAEFYM560yJlzUpOb1V4cScGd365tiSMvxLOvTA==",
        "-----END RSA PRIVATE KEY-----",
    ]
    .join("\n");
    let key_id = concat!(
        "ocid1.tenancy.oc1..aaaaaaaaba3pv6wkcr4jqae5f15p2b2m2yt2j6rx32uzr4h25vqstifsfdsq/",
        "ocid1.user.oc1..aaaaaaaat5nvwcna5j6aqzjcaty5eqbb6qt2jvpkanghtgdaqedqw3rynjq/",
        "20:3b:97:13:55:1c:5b:0d:d3:37:d8:50:4e:c5:3a:34"
    );
    let key = OciSigningKey { key_id: key_id.into(), private_key: create_private_key(&sample_pem).unwrap() };
    let date = "Thu, 05 Jan 2014 21:31:40 GMT";
    let authorization = |headers: &str, signature: &str| {
        format!(r#"Signature version="1",headers="{headers}",keyId="{key_id}",algorithm="rsa-sha256",signature="{signature}""#)
    };

    let get_url = concat!(
        "https://iaas.us-phoenix-1.oraclecloud.com/20160918/instances?availabilityDomain=Pjwf%3A%20PHX-AD-1&",
        "compartmentId=ocid1.compartment.oc1..aaaaaaaam3we6vgnherjq5q2idnccdflvjsnog7mlr6rtdb25gilchfeyjxa",
        "&displayName=TeamXInstances&volumeId=ocid1.volume.oc1.phx.abyhqljrgvttnlx73nmrwfaux7kcvzfs3s66izvxf2h4lgvyndsdsnoiwr5q"
    );
    let get = oci_signed_headers(&key, "GET", get_url, None, date).unwrap();
    assert_eq!(get.keys().collect::<BTreeSet<_>>().into_iter().collect::<Vec<_>>(), ["authorization", "date"]);
    let signature = concat!(
        "GBas7grhyrhSKHP6AVIj/h5/Vp8bd/peM79H9Wv8kjoaCivujVXlpbKLjMPeDUhxkFIWtTtLBj3sUzaFj34XE6YZAHc9r2DmE4pMwOAy/kiITcZxa1oHPOeRh",
        "eC0jP2dqbTll8fmTZVwKZOKHYPtrLJIJQHJjNvxFWeHQjMaR7M="
    );
    assert_eq!(get["authorization"], authorization("date (request-target) host", signature));

    let body = [
        "{",
        r#"    "compartmentId": "ocid1.compartment.oc1..aaaaaaaam3we6vgnherjq5q2idnccdflvjsnog7mlr6rtdb25gilchfeyjxa","#,
        r#"    "instanceId": "ocid1.instance.oc1.phx.abuw4ljrlsfiqw6vzzxb43vyypt4pkodawglp3wqxjqofakrwvou52gb6s5a","#,
        r#"    "volumeId": "ocid1.volume.oc1.phx.abyhqljrgvttnlx73nmrwfaux7kcvzfs3s66izvxf2h4lgvyndsdsnoiwr5q""#,
        "}",
    ]
    .join("\n");
    let post_url = "https://iaas.us-phoenix-1.oraclecloud.com/20160918/volumeAttachments";
    let post = oci_signed_headers(&key, "POST", post_url, Some(&body), date).unwrap();
    assert_eq!(post["content-length"], "316");
    assert_eq!(post["content-type"], "application/json");
    assert_eq!(post["x-content-sha256"], "V9Z20UJTvkvpJ50flBzKE32+6m2zJjweHpDMX/U4Uy0=");
    let signature = concat!(
        "Mje8vIDPlwIHmD/cTDwRxE7HaAvBg16JnVcsuqaNRim23fFPgQfLoOOxae6WqKb1uPjYEl0qIdazWaBy/Ml8DRhqlocMwoSXv0fbukP8J5N80LCmzT/FFBvI",
        "vTB91XuXI3hYfP9Zt1l7S6ieVadHUfqBedWH0itrtPJBgKmrWso="
    );
    let headers = "date (request-target) host content-length content-type x-content-sha256";
    assert_eq!(post["authorization"], authorization(headers, signature));
}

/// validate: ok with a working key, a message for a bad key, missing fields, malformed input
#[rt::test]
async fn validate_tells_a_working_key_from_bad_input() {
    let url = core(&format!("instances?compartmentId={TENANCY}&limit=1"));
    let replay = replay_fetch(vec![get(&url, json!([])), get(&url, recorded("error-not-authenticated")).status(401)]);
    let (adapter, options) = (oracle_adapter(), replay_options(&replay));
    assert_eq!(adapter.validate(&creds(), &options).await.unwrap(), Ok(()));
    assert_signed(&replay.request(0));

    let bad = refusal(adapter.validate(&creds(), &options).await);
    assert!(bad.starts_with("Oracle Cloud: The required information to complete authentication"), "{bad}");
    assert!(!bad.contains("PRIVATE KEY") && !bad.contains("MII"), "{bad}");

    let missing = refusal(adapter.validate(&creds_with("userOcid", ""), &options).await);
    assert_eq!(missing, "Oracle Cloud: User OCID is missing");
    for (field, value, message) in [
        ("privateKey", "not a key", "not a PEM private key"),
        ("privateKey", "-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----", "could not be read"),
        ("fingerprint", "00:11:22:33:44:55:66:77:88:99:aa:bb:cc:dd:ee:ff", "fingerprint does not belong"),
        ("fingerprint", "abc", "16 hex pairs"),
        ("region", "evil.example.com/x", "region identifier like eu-frankfurt-1"),
        ("tenancyOcid", USER, "Tenancy OCID must be an OCID starting with ocid1.tenancy."),
        ("compartmentOcid", "ocid1.compartment.oc2..aaaa", "not in the commercial realm"),
    ] {
        let answer = refusal(adapter.validate(&creds_with(field, value), &options).await);
        assert!(answer.contains(message), "{answer:?} does not say {message:?}");
    }
    assert_eq!(replay.requests.borrow().len(), 2);
}

/// validate: a PEM flattened onto one line still signs
#[rt::test]
async fn validate_a_flattened_pem_still_signs() {
    let replay = replay_fetch(vec![get(core(&format!("instances?compartmentId={TENANCY}&limit=1")), json!([]))]);
    let flattened = creds_with("privateKey", &test_pem().replace('\n', " "));
    assert_eq!(oracle_adapter().validate(&flattened, &replay_options(&replay)).await.unwrap(), Ok(()));
    assert_signed(&replay.request(0));
}

/// offers: flex shape configs per availability domain, live prices, Ubuntu LTS images
#[rt::test]
async fn offers_flex_shapes_per_availability_domain() {
    let mut routes = shapes_routes();
    routes.extend([get(images_url("Canonical Ubuntu"), recorded("images-ubuntu")), price_list()]);
    let replay = replay_fetch(routes);
    let offers = oracle_adapter().offers(&creds(), BoxKind::Linux, &replay_options(&replay)).await.unwrap();
    assert_eq!(offers.price_source.as_str(), "live");
    assert_all_signed(&replay);
    // The public price list is fetched unsigned.
    let price_read = replay.requests.borrow().iter().find(|entry| entry.url == PRICE_LIST).cloned().unwrap();
    assert_eq!(price_read.headers.get("authorization"), None);

    // Fixed shapes (E2.1.Micro, the GPU shape) are not offered; AD-3 lists nothing Orquester offers.
    let shapes: BTreeSet<&str> = size_ids(&offers).iter().map(|id| id.split(':').next().unwrap()).collect();
    assert_eq!(shapes, BTreeSet::from(["VM.Standard.E4.Flex", "VM.Standard.E5.Flex", "VM.Standard3.Flex", "VM.Standard.A1.Flex"]));
    assert_eq!(offers.sizes.len(), 4 * 8);

    let size = |id: &str| offers.sizes.iter().find(|size| size.id == id).unwrap();
    assert_same(
        size("VM.Standard.E5.Flex:2:16"),
        json!({
            "id": "VM.Standard.E5.Flex:2:16",
            "label": "VM.Standard.E5.Flex — 2 OCPU (4 vCPU AMD EPYC), 16 GB",
            "vcpu": 4,
            "ramGb": 16,
            "diskGb": 50,
            "gpu": null,
            "hourlyUsd": 0.0949,
            "regions": [AD1, AD2]
        }),
    );
    // A1 is Arm (1 vCPU per OCPU), priced at its paid tier, and only in AD-1 here.
    let a1 = size("VM.Standard.A1.Flex:1:8");
    assert_eq!((a1.vcpu, a1.hourly_usd), (1.0, Some(0.0249)));
    assert_eq!(a1.regions, [AD1]);

    assert_cheapest_first(&offers);

    assert_same(
        &offers.regions,
        json!([
            { "id": AD1, "label": "Frankfurt AD-1 (eu-frankfurt-1)", "country": null },
            { "id": AD2, "label": "Frankfurt AD-2 (eu-frankfurt-1)", "country": null }
        ]),
    );
    // Ubuntu 24.04 first, LTS only, one entry per version (x86/Arm/Minimal builds collapse).
    assert_same(
        &offers.images,
        json!([
            { "id": "ubuntu-24.04", "label": "Ubuntu 24.04 LTS" },
            { "id": "ubuntu-26.04", "label": "Ubuntu 26.04 LTS" },
            { "id": "ubuntu-22.04", "label": "Ubuntu 22.04 LTS" },
            { "id": "ubuntu-20.04", "label": "Ubuntu 20.04 LTS" }
        ]),
    );
}

/// offers: Windows has no Arm shapes, adds the licence per OCPU, falls back to the price table
#[rt::test]
async fn offers_windows_falls_back_to_the_price_table() {
    let mut routes = shapes_routes();
    let unavailable = get(PRICE_LIST, json!("Service Unavailable")).status(503).header("retry-after", "0").times(4.0);
    routes.extend([get(images_url("Windows"), recorded("images-windows")), unavailable]);
    let replay = replay_fetch(routes);
    let offers = oracle_adapter().offers(&creds(), BoxKind::Windows, &replay_options(&replay)).await.unwrap();
    assert_eq!(offers.price_source.as_str(), "table");
    assert!(!size_ids(&offers).iter().any(|id| id.starts_with("VM.Standard.A1.Flex")));
    let e5 = offers.sizes.iter().find(|size| size.id == "VM.Standard.E5.Flex:2:16").unwrap();
    assert_eq!((e5.disk_gb, e5.hourly_usd), (Some(256.0), Some(0.2909)));
    assert_eq!(image_ids(&offers), ["windows-2022", "windows-2025", "windows-2019"]);
    assert_eq!(offers.images[0].label, "Windows Server 2022 Standard");
    assert_eq!(replay.pending().len(), 0);
}

/// create: Linux into the existing shared subnet — one signed launch with name, tags, cloud-init and SSH key
#[rt::test]
async fn create_linux_into_the_existing_shared_subnet() {
    let replay = replay_fetch(create_routes(ubuntu_e5_url(), "images-ubuntu-e5", launched()));
    let request = test_create_request("VM.Standard.E5.Flex:2:16", AD1);
    let result = oracle_adapter().create(&creds(), &request, &replay_options(&replay)).await.unwrap();

    let post = replay.requests.borrow().iter().find(|entry| entry.method == "POST").cloned().unwrap();
    assert_signed(&post);
    let name = format!("orq-{TEST_BOX_ID}");
    assert_same(
        &post.body,
        json!({
            "availabilityDomain": AD1,
            "compartmentId": TENANCY,
            "displayName": name,
            "shape": "VM.Standard.E5.Flex",
            "shapeConfig": { "ocpus": 2, "memoryInGBs": 16 },
            // The newest non-GPU build of Ubuntu 24.04 for the shape.
            "sourceDetails": { "sourceType": "image", "imageId": recorded("images-ubuntu-e5")[1]["id"], "bootVolumeSizeInGBs": 50 },
            "createVnicDetails": { "subnetId": recorded("subnets")[0]["id"], "assignPublicIp": true, "displayName": name },
            "metadata": {
                "user_data": base64::encode(&request.bootstrap.cloud_init),
                "ssh_authorized_keys": request.ssh_public_key
            },
            "freeformTags": { "orquester-box": TEST_BOX_ID }
        }),
    );
    assert_same(&result.ref_, Value::Object(ref_()));
    assert_eq!(result.hourly_usd, Some(0.0949));
    assert_eq!(result.windows_password, None);
    assert_eq!(replay.pending().len(), 0);
}

/// create: sets up the shared network on first use, waiting for the VCN to become available
#[rt::test]
async fn create_sets_up_the_shared_network_on_first_use() {
    let vcn = recorded("vcn-available");
    let vcn_id = id(&vcn);
    let route_table = core(&format!("routeTables/{}", vcn["defaultRouteTableId"].as_str().unwrap()));
    let security_list = core(&format!("securityLists/{}", vcn["defaultSecurityListId"].as_str().unwrap()));
    let gateway = recorded("create-internet-gateway");
    let replay = replay_fetch(vec![
        get(shape_image_url("Canonical Ubuntu", "22.04", "VM.Standard.A1.Flex"), recorded("images-ubuntu-e5")),
        price_list(),
        get(vcns_url(), json!([])),
        post(core("vcns"), recorded("create-vcn")),
        get(core(&format!("vcns/{vcn_id}")), vcn.clone()),
        get(subnets_url(&vcn_id), json!([])),
        get(core(&format!("internetGateways?compartmentId={TENANCY}&vcnId={vcn_id}")), json!([])),
        post(core("internetGateways"), gateway.clone()),
        route("PUT", &route_table, recorded("route-table")),
        route("PUT", &security_list, recorded("security-list")),
        post(core("subnets"), recorded("create-subnet")),
        launched(),
    ]);
    let request = ProviderCreateRequest { image: Some("ubuntu-22.04".into()), ..test_create_request("VM.Standard.A1.Flex:1:8", AD2) };
    oracle_adapter().create(&creds(), &request, &replay_options(&replay)).await.unwrap();
    assert_eq!(replay.pending().len(), 0);
    assert_all_signed(&replay);

    let body = |method: &str, url: &str| {
        replay.requests.borrow().iter().find(|entry| entry.method == method && entry.url == url).expect("the request").body.clone()
    };
    assert_same(
        body("POST", &core("vcns")),
        json!({
            "compartmentId": TENANCY,
            "cidrBlocks": ["10.77.0.0/16"],
            "displayName": "orquester-boxes",
            "freeformTags": { "orquester-network": "boxes" }
        }),
    );
    assert_same(
        body("POST", &core("internetGateways")),
        json!({ "compartmentId": TENANCY, "vcnId": vcn_id, "isEnabled": true, "displayName": "orquester-boxes" }),
    );
    assert_same(
        body("PUT", &route_table),
        json!({ "routeRules": [{ "destination": "0.0.0.0/0", "destinationType": "CIDR_BLOCK", "networkEntityId": gateway["id"] }] }),
    );
    let rules = body("PUT", &security_list);
    assert_same(
        &rules["egressSecurityRules"],
        json!([{ "destination": "0.0.0.0/0", "destinationType": "CIDR_BLOCK", "protocol": "all", "isStateless": false }]),
    );
    assert_same(
        &rules["ingressSecurityRules"],
        json!([{
            "source": "0.0.0.0/0",
            "sourceType": "CIDR_BLOCK",
            "protocol": "1",
            "isStateless": false,
            "icmpOptions": { "type": 3, "code": 4 }
        }]),
    );
    assert_same(
        body("POST", &core("subnets")),
        json!({
            "compartmentId": TENANCY,
            "vcnId": vcn_id,
            "cidrBlock": "10.77.0.0/20",
            "displayName": "orquester-boxes",
            "routeTableId": vcn["defaultRouteTableId"],
            "securityListIds": [vcn["defaultSecurityListId"]],
            "prohibitPublicIpOnVnic": false
        }),
    );
    let launch = body("POST", &core("instances"));
    assert_eq!(launch["availabilityDomain"], AD2);
    assert_same(&launch["shapeConfig"], json!({ "ocpus": 1, "memoryInGBs": 8 }));
}

/// create: two first boxes at the same time set up one shared network
#[rt::test]
async fn two_first_boxes_set_up_one_shared_network() {
    let vcn = recorded("vcn-available");
    let vcn_id = id(&vcn);
    let twice = |mut route: ReplayRoute| {
        route.times = Some(2.0);
        route
    };
    let replay = replay_fetch(vec![
        twice(get(ubuntu_e5_url(), recorded("images-ubuntu-e5"))),
        twice(price_list()),
        get(vcns_url(), json!([])),
        post(core("vcns"), vcn.clone()),
        get(subnets_url(&vcn_id), json!([])),
        get(core(&format!("internetGateways?compartmentId={TENANCY}&vcnId={vcn_id}")), json!([])),
        post(core("internetGateways"), recorded("create-internet-gateway")),
        route("PUT", core(&format!("routeTables/{}", vcn["defaultRouteTableId"].as_str().unwrap())), recorded("route-table")),
        route("PUT", core(&format!("securityLists/{}", vcn["defaultSecurityListId"].as_str().unwrap())), recorded("security-list")),
        post(core("subnets"), recorded("create-subnet")),
        get(vcns_url(), json!([vcn])),
        get(subnets_url(&vcn_id), recorded("subnets")),
        twice(launched()),
    ]);
    let (credentials, options) = (creds(), replay_options(&replay));
    let request = test_create_request("VM.Standard.E5.Flex:2:16", AD1);
    let adapter = oracle_adapter();
    let (first, second) = futures::join!(adapter.create(&credentials, &request, &options), adapter.create(&credentials, &request, &options));
    first.unwrap();
    second.unwrap();
    assert_eq!(replay.pending().len(), 0);
    // The second create reads the network only once the first has finished it.
    let requests = replay.requests.borrow();
    let network: Vec<String> = requests
        .iter()
        .filter_map(|entry| {
            let url = Url::parse(&entry.url).unwrap();
            let resource = url.pathname().rsplit('/').next().unwrap().to_owned();
            ["vcns", "subnets"].contains(&resource.as_str()).then(|| format!("{} {resource}", entry.method))
        })
        .collect();
    assert_eq!(network, ["GET vcns", "POST vcns", "GET subnets", "POST subnets", "GET vcns", "GET subnets"]);
}

/// Not in the TS suite: ids Oracle leaves out are left out of the queries and bodies, never sent as null or "undefined".
#[rt::test]
async fn create_leaves_out_ids_oracle_lacks() {
    let without = |name: &str, key: &str| {
        let mut value = recorded(name);
        value.as_object_mut().unwrap().shift_remove(key);
        value
    };
    let mut images = recorded("images-ubuntu-e5");
    for image in images.as_array_mut().unwrap() {
        image.as_object_mut().unwrap().shift_remove("id");
    }
    let mut vcn = without("vcn-available", "id");
    vcn.as_object_mut().unwrap().shift_remove("defaultRouteTableId");
    let security_list = core(&format!("securityLists/{}", vcn["defaultSecurityListId"].as_str().unwrap()));
    let subnet = with(&without("create-subnet", "id"), &["lifecycleState"], "AVAILABLE");
    let gateway = with(&without("create-internet-gateway", "id"), &["lifecycleState"], "AVAILABLE");
    let replay = replay_fetch(vec![
        get(ubuntu_e5_url(), images),
        price_list(),
        get(vcns_url(), json!([vcn])),
        get(core(&format!("subnets?compartmentId={TENANCY}&displayName=orquester-boxes&limit=100")), json!([])),
        get(core(&format!("internetGateways?compartmentId={TENANCY}")), json!([])),
        post(core("internetGateways"), gateway),
        route("PUT", core("routeTables/undefined"), recorded("route-table")),
        route("PUT", security_list, recorded("security-list")),
        post(core("subnets"), subnet),
        launched(),
    ]);
    let request = test_create_request("VM.Standard.E5.Flex:2:16", AD1);
    oracle_adapter().create(&creds(), &request, &replay_options(&replay)).await.unwrap();
    assert_eq!(replay.pending().len(), 0);
    let requests = replay.requests.borrow();
    let bodies: Vec<&Value> = requests.iter().filter(|entry| entry.method != "GET").map(|entry| &entry.body).collect();
    let [gateway, route_table, _, subnet, launch] = bodies[..] else { panic!("five writes, not {}", bodies.len()) };
    assert_eq!(gateway.get("vcnId"), None);
    assert_same(&route_table["routeRules"], json!([{ "destination": "0.0.0.0/0", "destinationType": "CIDR_BLOCK" }]));
    assert_eq!((subnet.get("vcnId"), subnet.get("routeTableId")), (None, None));
    assert_same(&launch["sourceDetails"], json!({ "sourceType": "image", "bootVolumeSizeInGBs": 50 }));
    assert_same(&launch["createVnicDetails"], json!({ "assignPublicIp": true, "displayName": format!("orq-{TEST_BOX_ID}") }));
}

/// create: Windows gets cloudbase-init PowerShell user data, a 256 GB boot volume and no SSH key
#[rt::test]
async fn create_windows_gets_powershell_user_data() {
    let image = shape_image_url("Windows", "Server 2022 Standard", "VM.Standard.E5.Flex");
    let replay = replay_fetch(create_routes(image, "images-windows-e5", launched()));
    let request = ProviderCreateRequest { kind: BoxKind::Windows, ..test_create_request("VM.Standard.E5.Flex:2:16", AD1) };
    let result = oracle_adapter().create(&creds(), &request, &replay_options(&replay)).await.unwrap();
    let launch = replay.posted();
    let user_data = base64::encode(format!("#ps1_sysnative\r\n{}", request.bootstrap.powershell_script));
    assert_same(&launch["metadata"], json!({ "user_data": user_data }));
    assert_same(&launch["sourceDetails"]["bootVolumeSizeInGBs"], json!(256));
    assert_eq!(launch["sourceDetails"]["imageId"], recorded("images-windows-e5")[0]["id"]);
    assert_eq!(result.hourly_usd, Some(0.2909));
    assert_eq!(result.windows_password, None);
}

/// create: an out-of-capacity launch is never retried and surfaces Oracle's message
#[rt::test]
async fn an_out_of_capacity_launch_is_never_retried() {
    let refused = post(core("instances"), recorded("error-out-of-capacity")).status(500).times(2.0);
    let replay = replay_fetch(create_routes(ubuntu_e5_url(), "images-ubuntu-e5", refused));
    let request = test_create_request("VM.Standard.E5.Flex:2:16", AD1);
    let error = http_error(oracle_adapter().create(&creds(), &request, &replay_options(&replay)).await);
    assert_eq!(error.status, 500);
    assert_eq!(error.message, "Oracle Cloud: Out of host capacity.");
    assert_eq!(replay.count("POST"), 1);
}

/// create: refuses bad requests before calling Oracle
#[rt::test]
async fn create_refuses_bad_requests_before_calling_oracle() {
    let replay = replay_fetch(vec![]);
    let windows_on_arm = ProviderCreateRequest { kind: BoxKind::Windows, ..test_create_request("VM.Standard.A1.Flex:1:8", AD1) };
    let windows_image =
        ProviderCreateRequest { image: Some("windows-2022".into()), ..test_create_request("VM.Standard.E5.Flex:2:16", AD1) };
    for (request, message) in [
        (windows_on_arm, "VM.Standard.A1.Flex cannot run Windows"),
        (test_create_request("VM.Standard.E2.1.Micro", AD1), "unknown size VM.Standard.E2.1.Micro"),
        (windows_image, "image windows-2022 is not offered for linux boxes"),
        (test_create_request("VM.Standard.E5.Flex:2:16", ""), "availability domain is required"),
    ] {
        assert_rejects(oracle_adapter().create(&creds(), &request, &replay_options(&replay)).await, message);
    }
    assert_eq!(replay.requests.borrow().len(), 0);
}

/// status: maps lifecycle states, reads the public IP, 404 is gone, 429 is retried
#[rt::test]
async fn status_maps_lifecycle_states() {
    let running = recorded("instance-running");
    let url = instance_url();
    let attachments = recorded("vnic-attachments");
    let vnic = attachments[0]["vnicId"].as_str().unwrap().to_owned();
    let in_state = |state: &str| get(&url, with(&running, &["lifecycleState"], state));
    let replay = replay_fetch(vec![
        get(&url, recorded("error-rate-limit")).status(429).header("retry-after", "0"),
        get(&url, running.clone()),
        get(core(&format!("vnicAttachments?compartmentId={TENANCY}&instanceId={}", instance_id())), attachments),
        get(core(&format!("vnics/{vnic}")), recorded("vnic")),
        in_state("PROVISIONING"),
        in_state("STOPPED"),
        in_state("SOMETHING_NEW"),
        in_state("TERMINATED"),
        get(&url, recorded("error-not-found")).status(404),
        get(core(&format!("instances?compartmentId={TENANCY}&limit=100")), json!([])),
    ]);
    let (adapter, ref_, options, creds) = (oracle_adapter(), ref_(), replay_options(&replay), creds());
    let read = || async { adapter.status(&creds, &ref_, &options).await.unwrap() };
    assert_same(read().await, status("running", Value::Null, json!("203.0.113.20")));
    assert_eq!(read().await.state.as_str(), "pending");
    assert_same(read().await, status("stopped", json!("Oracle Cloud reports the instance STOPPED"), Value::Null));
    // A state the adapter does not know is transient (pending), never a failure that destroys the box.
    assert_eq!(read().await.state.as_str(), "pending");
    assert_eq!(read().await.state.as_str(), "gone");
    assert_same(read().await, status("gone", json!("The instance no longer exists in Oracle Cloud"), Value::Null));
    assert_eq!(replay.pending().len(), 0);
}

/// status: NotAuthorizedOrNotFound is gone only when the compartment's listing confirms it
#[rt::test]
async fn not_found_is_gone_only_when_the_listing_confirms_it() {
    let list_url = core(&format!("instances?compartmentId={TENANCY}&limit=100"));
    let not_found = || get(instance_url(), recorded("error-not-found")).status(404);
    let replay = replay_fetch(vec![
        // The key lost access to the compartment: nothing is confirmed.
        not_found(),
        get(&list_url, recorded("error-not-found")).status(404),
        // Still listed (stopped): not gone.
        not_found(),
        get(&list_url, json!([with(&recorded("instance-running"), &["lifecycleState"], "STOPPED")])),
    ]);
    let options = replay_options(&replay);
    assert_rejects(
        oracle_adapter().status(&creds(), &ref_(), &options).await,
        "Authorization failed or requested resource not found",
    );
    assert_eq!(oracle_adapter().status(&creds(), &ref_(), &options).await.unwrap().state.as_str(), "stopped");
    assert_eq!(replay.pending().len(), 0);
}

/// status: a failing public IP lookup does not fail the status
#[rt::test]
async fn a_failing_public_ip_lookup_does_not_fail_the_status() {
    let attachments = core(&format!("vnicAttachments?compartmentId={TENANCY}&instanceId={}", instance_id()));
    let replay = replay_fetch(vec![
        get(instance_url(), recorded("instance-running")),
        get(attachments, recorded("error-not-found")).status(404),
    ]);
    let status = oracle_adapter().status(&creds(), &ref_(), &replay_options(&replay)).await.unwrap();
    assert_eq!(status.state.as_str(), "running");
    assert_eq!(status.public_ip, None);
}

/// destroy: terminates with the boot volume and is idempotent
#[rt::test]
async fn destroy_terminates_with_the_boot_volume() {
    let delete_url = format!("{}?preserveBootVolume=false", instance_url());
    let replay = replay_fetch(vec![
        empty("DELETE", &delete_url, 204),
        route("DELETE", &delete_url, recorded("error-not-found")).status(404),
        route("DELETE", &delete_url, recorded("error-conflict")).status(409),
        get(instance_url(), with(&recorded("instance-running"), &["lifecycleState"], "TERMINATING")),
    ]);
    let (adapter, options) = (oracle_adapter(), replay_options(&replay));
    adapter.destroy(&creds(), &ref_(), &options).await.unwrap();
    assert_signed(&replay.request(0));
    adapter.destroy(&creds(), &ref_(), &options).await.unwrap();
    adapter.destroy(&creds(), &ref_(), &options).await.unwrap();
    assert_eq!(replay.pending().len(), 0);
    assert_rejects(adapter.destroy(&creds(), &reference(json!({})), &options).await, "instance reference has no instanceId");
}

/// destroy: a conflict on a running instance still fails
#[rt::test]
async fn a_conflict_on_a_running_instance_still_fails() {
    let replay = replay_fetch(vec![
        route("DELETE", format!("{}?preserveBootVolume=false", instance_url()), recorded("error-conflict")).status(409),
        get(instance_url(), recorded("instance-running")),
    ]);
    assert_rejects(oracle_adapter().destroy(&creds(), &ref_(), &replay_options(&replay)).await, "incorrect state");
}

/// listManaged: lists the compartment across pages, keeps marked instances that are not terminated
#[rt::test]
async fn list_managed_across_pages() {
    let list_url = core(&format!("instances?compartmentId={TENANCY}&limit=100"));
    let page2 = recorded("instances-page2");
    let replay = replay_fetch(vec![
        get(&list_url, recorded("instances-page1")).header("opc-next-page", "next/page+2"),
        get(format!("{list_url}&page={}", enc("next/page+2")), page2.clone()),
    ]);
    assert_same(
        oracle_adapter().list_managed(&creds(), &replay_options(&replay)).await.unwrap(),
        json!([
            {
                "ref": ref_(),
                "name": format!("orq-{TEST_BOX_ID}"),
                "boxId": TEST_BOX_ID,
                "createdAt": "2026-10-19T23:00:37.123Z",
                "state": "running"
            },
            {
                "ref": {
                    "instanceId": page2[0]["id"], "region": "eu-frankfurt-1", "compartmentId": TENANCY, "availabilityDomain": AD2
                },
                "name": "orq-ffeeddccbbaa",
                "boxId": "ffeeddccbbaa",
                "createdAt": "2026-10-19T21:12:00.000Z",
                "state": "pending"
            }
        ]),
    );
}

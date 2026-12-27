//! Port of apps/daemon/src/repo-identities/service.test.ts
use super::{RepoIdentitiesService, RepoIdentitiesServiceOptions, RepoIdentityError, publish_repo_identity_events};
use orq_api_5::api_pkg::{
    REPO_ICON_MAX_BYTES, REPO_IDENTITIES_CHANNEL, REPO_IDENTITY_CHANGED, RepoFaviconSource, RepoIcon, RepoIconStoredType, RepoIdentity,
    RepoIdentityChangedPayload,
};
use orq_root_3::broadcaster::EventPublisher;
use rt::console::silent;
use rt::fs::{self, MkdirOptions, RmOptions};
use rt::json::{self, Value};
use rt::testing::{TempDir, temp_dir};
use rt::{Result, date, re, time};
use serde_json::json;
use std::cell::RefCell;
use std::rc::Rc;

const KEY: &str = "github.com/acme/site";

const PNG: &[u8] = &[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3, 4];
const JPEG: &[u8] = &[0xff, 0xd8, 0xff, 0xe0, 5, 6, 7];
const ICO: &[u8] = &[0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 9, 9];
const SVG: &str = r#"<?xml version="1.0"?><svg xmlns="http://www.w3.org/2000/svg"><circle r="4"/></svg>"#;

struct Scratch {
    root: TempDir,
    file: String,
    icons_dir: String,
}
impl Scratch {
    async fn new() -> Self {
        let root = temp_dir("orquester-repo-identities-");
        fs::mkdir(&root.join("daemon"), MkdirOptions::RECURSIVE).await.unwrap();
        Self { file: root.join("daemon/repo-identities.json"), icons_dir: root.join("daemon/repo-icons"), root }
    }
    async fn loaded(&self) -> Rc<RepoIdentitiesService> {
        let service = RepoIdentitiesService::new(RepoIdentitiesServiceOptions {
            file: self.file.clone(),
            icons_dir: self.icons_dir.clone(),
            logger: Some(silent()),
        });
        service.load().await;
        service
    }
    async fn on_disk(&self) -> Value {
        json::parse(&fs::read_file_to_string(&self.file).await.unwrap()).unwrap()
    }
    async fn icons(&self) -> Vec<String> {
        let mut names = fs::readdir(&self.icons_dir).await.unwrap_or_default();
        names.sort();
        names
    }
    fn icon(&self, name: &str) -> String {
        format!("{}/{name}", self.icons_dir)
    }
    async fn with_icons(&self, names: &[&str]) {
        fs::mkdir(&self.icons_dir, MkdirOptions::RECURSIVE).await.unwrap();
        for name in names {
            fs::write_file(&self.icon(name), PNG).await.unwrap();
        }
    }
}

async fn mode(path: &str) -> i64 {
    fs::stat(path).await.unwrap().mode & 0o777
}

#[track_caller]
fn refused<T: std::fmt::Debug>(outcome: Result<T>, code: &str) {
    let error = outcome.unwrap_err();
    let error = error.downcast_ref::<RepoIdentityError>().unwrap_or_else(|| panic!("{error}"));
    assert_eq!(error.code.as_str(), code, "{}", error.message);
}

impl RepoIdentitiesService {
    async fn label(self: &Rc<Self>, key: &str, label: impl Into<Value>) -> Option<RepoIdentity> {
        self.set_label(&key.into(), &label.into()).await.unwrap()
    }
    async fn emoji(self: &Rc<Self>, key: &str, emoji: &str) -> Option<RepoIdentity> {
        self.set_emoji(&key.into(), &emoji.into()).await.unwrap()
    }
    async fn image(self: &Rc<Self>, bytes: &[u8], content_type: &str) -> Option<RepoIdentity> {
        self.set_image(&KEY.into(), bytes, &content_type.into(), None).await.unwrap()
    }
}

/// The icon's content type, version and source domain.
fn image_of(identity: &Option<RepoIdentity>) -> (RepoIconStoredType, String, Option<String>) {
    match identity.as_ref().and_then(|identity| identity.icon.clone()) {
        Some(RepoIcon::Image { content_type, version, source }) => (content_type, version, source.map(|source| source.domain)),
        icon => panic!("not an image: {icon:?}"),
    }
}

/// a missing file is an empty store, and nothing is written until a change
#[rt::test]
async fn a_missing_file_is_an_empty_store() {
    let s = Scratch::new().await;
    let service = s.loaded().await;
    assert_eq!(service.list(), []);
    assert_eq!(fs::read_file(&s.file).await.unwrap_err().code(), Some("ENOENT"));
}

/// label: set, trimmed, persisted 0600; clearing the last field removes the record
#[rt::test]
async fn label_is_trimmed_persisted_and_cleared() {
    let s = Scratch::new().await;
    let service = s.loaded().await;
    let events: Rc<RefCell<Vec<RepoIdentityChangedPayload>>> = Rc::default();
    let seen = events.clone();
    service.lifecycle.changed.on(move |payload| seen.borrow_mut().push(payload.clone()));

    let set = service.label(KEY, "  Acme site ").await;
    let identity = set.clone().unwrap();
    assert_eq!(identity.label.as_deref(), Some("Acme site"));
    assert_eq!(identity.repo_key, KEY);
    assert_eq!(mode(&s.file).await, 0o600);
    assert_eq!(s.on_disk().await["identities"], json!([{ "repoKey": KEY, "label": "Acme site", "updatedAt": identity.updated_at }]));

    // The same label again changes nothing: no write, no event.
    assert_eq!(service.label(KEY, "Acme site").await, set);
    assert_eq!(events.borrow().len(), 1);

    assert_eq!(service.label(KEY, "   ").await, None);
    assert_eq!(service.list(), []);
    assert_eq!(s.on_disk().await["identities"], json!([]));
    let expected =
        [RepoIdentityChangedPayload::Changed { identity }, RepoIdentityChangedPayload::Deleted { repo_key: KEY.to_owned(), deleted: true }];
    assert_eq!(*events.borrow(), expected);
    // Clearing what is not there: nothing happens.
    assert_eq!(service.label(KEY, Value::Null).await, None);
    assert_eq!(events.borrow().len(), 2);
}

/// label, emoji and repo key validation
#[rt::test]
async fn label_emoji_and_repo_key_validation() {
    let s = Scratch::new().await;
    let service = s.loaded().await;
    let key = json!(KEY);
    for label in [json!("x".repeat(81)), json!("a\u{7}b"), json!(5)] {
        refused(service.set_label(&key, &label).await, "INVALID_LABEL");
    }
    for bad in [json!(""), json!("ab"), json!("🦷🦷"), json!("a🦷"), json!(7), json!(null)] {
        refused(service.set_emoji(&key, &bad).await, "INVALID_EMOJI");
    }
    for key in
        ["", "/etc/passwd", "github.com/../x", "GitHub.com/a/b", "github.com/a"].map(Value::from).into_iter().chain([json!(5), json!(null)])
    {
        refused(service.set_label(&key, &json!("x")).await, "INVALID_REPO_KEY");
        refused(service.set_emoji(&key, &json!("🦷")).await, "INVALID_REPO_KEY");
        refused(service.set_image(&key, PNG, &json!("image/png"), None).await, "INVALID_REPO_KEY");
        refused(service.clear_icon(&key).await, "INVALID_REPO_KEY");
        refused(service.read_icon(&key).await, "INVALID_REPO_KEY");
    }
    assert_eq!(service.list(), []);
}

/// emoji is trimmed and replaces an image icon, whose file goes once the write landed
#[rt::test]
async fn emoji_replaces_an_image_icon_and_its_file() {
    let s = Scratch::new().await;
    let service = s.loaded().await;
    image_of(&service.image(PNG, "image/png").await);
    let icons = s.icons().await;
    assert!(re!(r"^[a-f0-9-]+\.png$").test(&icons[0]), "{}", icons[0]);
    assert_eq!(mode(&s.icons_dir).await, 0o700);
    assert_eq!(mode(&s.icon(&icons[0])).await, 0o600);

    let emoji = service.emoji(KEY, " 👨‍👩‍👧 ").await;
    assert_eq!(emoji.unwrap().icon, Some(RepoIcon::Emoji { value: "👨‍👩‍👧".to_owned() }));
    assert!(s.icons().await.is_empty());
    assert_eq!(service.read_icon(&KEY.into()).await.unwrap(), None);
}

/// image: stored with a version, served back; the wire never names the file
#[rt::test]
async fn image_is_stored_with_a_version_and_served_back() {
    let s = Scratch::new().await;
    let service = s.loaded().await;
    let identity = service.image(SVG.as_bytes(), "image/svg+xml").await;
    let (_, version, _) = image_of(&identity);
    assert!(!version.is_empty());
    assert!(!json::stringify(&identity).contains("file"));
    assert!(!json::stringify(&service.list()).contains(".svg"));
    let icon = service.read_icon(&KEY.into()).await.unwrap().unwrap();
    assert_eq!((icon.bytes.as_slice(), icon.content_type), (SVG.as_bytes(), RepoIconStoredType::Svg));

    // Replacing: a new file and version, the old file gone.
    let before = s.icons().await;
    let source = RepoFaviconSource { domain: "acme.com".to_owned() };
    let replaced = service.set_image(&KEY.into(), JPEG, &"image/jpeg".into(), Some(source)).await.unwrap();
    let after = s.icons().await;
    assert_eq!(after.len(), 1);
    assert_ne!(after, before);
    assert!(after[0].ends_with(".jpg"));
    let (content_type, new_version, domain) = image_of(&replaced);
    assert_eq!(content_type, RepoIconStoredType::Jpeg);
    assert_eq!(domain.as_deref(), Some("acme.com"));
    assert_eq!(json::to_value(&replaced)["icon"]["source"], json!({ "kind": "favicon", "domain": "acme.com" }));
    assert_ne!(new_version, version);
}

/// image refusals: wrong magic, declared ≠ sniffed, empty, over the cap, unknown type
#[rt::test]
async fn image_refusals() {
    let s = Scratch::new().await;
    let service = s.loaded().await;
    let mut big = PNG.to_vec();
    big.resize(PNG.len() + REPO_ICON_MAX_BYTES, 0);
    let refusals: [(&[u8], &str, &str); 6] = [
        (b"hello", "image/png", "INVALID_ICON"),
        (PNG, "image/jpeg", "INVALID_ICON"),
        (b"<svg><g>", "image/svg+xml", "INVALID_ICON"),
        (b"", "image/png", "INVALID_ICON"),
        (PNG, "image/gif", "INVALID_ICON"),
        (&big, "image/png", "ICON_TOO_LARGE"),
    ];
    for (bytes, content_type, code) in refusals {
        refused(service.set_image(&KEY.into(), bytes, &content_type.into(), None).await, code);
    }
    assert_eq!(service.list(), []);
    assert!(s.icons().await.is_empty());
    // ICO is a stored type (favicons); the routes keep it out of uploads.
    image_of(&service.image(ICO, "image/x-icon").await);
}

/// clearIcon: back to the label alone, or the record removed with its file
#[rt::test]
async fn clear_icon_leaves_the_label_or_removes_the_record() {
    let s = Scratch::new().await;
    let service = s.loaded().await;
    let key = json!(KEY);
    assert_eq!(service.clear_icon(&key).await.unwrap(), None, "nothing to clear");
    service.label(KEY, "Site").await;
    service.image(PNG, "image/png").await;
    let label_only = json::to_value(&service.clear_icon(&key).await.unwrap());
    let mut keys: Vec<&String> = label_only.as_object().unwrap().keys().collect();
    keys.sort();
    assert_eq!(keys, ["label", "repoKey", "updatedAt"]);
    assert!(s.icons().await.is_empty());

    service.label(KEY, Value::Null).await;
    service.image(PNG, "image/png").await;
    service.label(KEY, "Site").await;
    service.label(KEY, Value::Null).await;
    assert!(matches!(service.list()[0].icon, Some(RepoIcon::Image { .. })), "an icon alone keeps the record");
    assert_eq!(service.clear_icon(&key).await.unwrap(), None);
    assert_eq!(service.list(), []);
    assert!(s.icons().await.is_empty());
}

/// reload: unknown fields and rejected records survive a rewrite; orphan icons are swept
#[rt::test]
async fn unknown_fields_and_rejected_records_survive_a_rewrite() {
    let s = Scratch::new().await;
    let (kept_icon, rejected_icon, orphan) = ("aaaa-1111.png", "bbbb-2222.webp", "cccc-3333.svg");
    s.with_icons(&[kept_icon, rejected_icon, orphan, "notes.txt"]).await;
    let mut known = json!({
        "repoKey": KEY,
        "label": "Site",
        "icon": { "kind": "image", "file": kept_icon, "contentType": "image/png", "version": "v1", "tint": "red" },
        "updatedAt": "2026-10-18T10:00:00.000Z",
        "color": "teal"
    });
    let rejected = [
        json!({ "repoKey": "github.com/acme/new", "icon": { "kind": "lucide", "name": "x", "file": rejected_icon }, "updatedAt": "2026-10-18T10:00:00.000Z" }),
        json!({ "repoKey": KEY, "label": "duplicate", "updatedAt": "2026-10-18T10:00:00.000Z" }),
        json!("garbage"),
    ];
    let stored = json!({ "version": 1, "identities": [known, rejected[0], rejected[1], rejected[2]], "future": { "on": true } });
    fs::write_file(&s.file, json::stringify(&stored)).await.unwrap();

    let service = s.loaded().await;
    let listed = json!([
        { "repoKey": KEY, "label": "Site", "icon": { "kind": "image", "contentType": "image/png", "version": "v1" }, "updatedAt": known["updatedAt"] }
    ]);
    assert_eq!(json::to_value(&service.list()), listed);
    assert_eq!(s.icons().await, [kept_icon, rejected_icon, "notes.txt"], "only an unreferenced generated name is swept");

    let other = service.label("github.com/acme/other", "Other").await.unwrap();
    service.label(KEY, "Renamed").await;
    let disk = s.on_disk().await;
    assert_eq!(disk["future"], json!({ "on": true }));
    let identities = disk["identities"].as_array().unwrap();
    assert_eq!(identities[2..], rejected, "rejected records are written back verbatim");
    known["label"] = "Renamed".into();
    known["updatedAt"] = identities[0]["updatedAt"].clone();
    assert_eq!(identities[0], known);
    assert_eq!(identities[1], json!({ "repoKey": "github.com/acme/other", "label": "Other", "updatedAt": other.updated_at }));
}

fn at(time: &str) -> i64 {
    date::parse_ms(time).unwrap()
}

/// a corrupt file is moved aside byte for byte, its icons kept; the store starts empty
#[rt::test(paused)]
async fn a_corrupt_file_is_moved_aside() {
    let s = Scratch::new().await;
    s.with_icons(&["dddd.png"]).await;
    let wrong_version = json::stringify(&json!({ "version": 2, "identities": [] }));
    for (index, text) in ["{ not json", &wrong_version, "[]"].into_iter().enumerate() {
        time::mock_now(at("2026-10-18T10:11:12.345Z") + 60_000 * index as i64);
        fs::write_file(&s.file, text).await.unwrap();
        let service = s.loaded().await;
        assert_eq!(service.list(), []);
        let aside = s.root.join(&format!("daemon/repo-identities.json.corrupt-2026-10-18T10-1{}-12-345Z", 1 + index));
        assert_eq!(fs::read_file_to_string(&aside).await.unwrap(), text, "the corrupt file is recoverable, untouched");
        assert_eq!(s.icons().await, ["dddd.png"], "the moved-aside file's icons stay restorable");
        // The store works after the move; the next write creates a fresh file.
        service.label(KEY, "x").await;
        assert_eq!(s.on_disk().await["version"], 1);
        fs::rm(&s.file, RmOptions::new()).await.unwrap();
    }
}

/// later loads keep the icons a moved-aside file names, and still sweep true orphans
#[rt::test(paused)]
async fn later_loads_keep_the_icons_a_moved_aside_file_names() {
    let s = Scratch::new().await;
    let (newer_icon, truncated_icon, orphan) = ("eeee-1111.png", "ffff-2222.svg", "gggg-3333.ico");
    s.with_icons(&[newer_icon, orphan]).await;
    time::mock_now(at("2026-10-18T10:11:12.345Z"));

    // A newer build's file (a downgrade) reads as corrupt and is moved aside.
    let icon = json!({ "kind": "image", "file": newer_icon });
    let newer = json!({ "version": 2, "identities": [{ "repoKey": KEY, "icon": icon, "updatedAt": "2026-10-18T10:00:00.000Z" }] });
    fs::write_file(&s.file, json::stringify(&newer)).await.unwrap();
    s.loaded().await;
    s.loaded().await; // no file now: the sweep runs
    assert_eq!(s.icons().await, [newer_icon], "the moved-aside file's icon stays; the orphan goes");

    // A file that does not even parse still protects the names it mentions.
    fs::write_file(&s.icon(truncated_icon), SVG).await.unwrap();
    time::advance(60_000).await;
    let truncated = format!(r#"{{"version":1,"identities":[{{"repoKey":"{KEY}","icon":{{"kind":"image","file":"{truncated_icon}""#);
    fs::write_file(&s.file, truncated).await.unwrap();
    s.loaded().await;
    let service = s.loaded().await;
    service.label(KEY, "fresh").await;
    s.loaded().await; // a valid file now: the sweep runs again
    assert_eq!(s.icons().await, [newer_icon, truncated_icon]);
}

/// an unreadable file makes the store read-only: every mutation 503, nothing written
#[rt::test]
async fn an_unreadable_file_makes_the_store_read_only() {
    let s = Scratch::new().await;
    fs::mkdir(&s.file, MkdirOptions::new()).await.unwrap(); // a directory where the file should be: the read fails with EISDIR
    let service = s.loaded().await;
    let key = json!(KEY);
    assert_eq!(service.list(), []);
    refused(service.set_label(&key, &json!("x")).await, "REPO_IDENTITIES_UNAVAILABLE");
    refused(service.set_emoji(&key, &json!("🦷")).await, "REPO_IDENTITIES_UNAVAILABLE");
    refused(service.set_image(&key, PNG, &json!("image/png"), None).await, "REPO_IDENTITIES_UNAVAILABLE");
    refused(service.clear_icon(&key).await, "REPO_IDENTITIES_UNAVAILABLE");
    assert!(s.icons().await.is_empty());
    assert!(fs::stat(&s.file).await.unwrap().is_directory());
}

/// overlapping changes land in order: the last state is on disk
///
/// `setImage` stores its file before it changes the record, so which of two concurrent calls changes it last is up to the file system (in
/// Node too: about 1 in 30 swap). The second image starts once the first is in the record, its write still queued.
#[rt::test]
async fn overlapping_changes_land_in_order() {
    let s = Scratch::new().await;
    let service = s.loaded().await;
    let (a, b, c, d, e) = (service.clone(), service.clone(), service.clone(), service.clone(), service.clone());
    let changes = [
        rt::spawn(async move { a.label(KEY, "one").await }),
        rt::spawn(async move { b.image(PNG, "image/png").await }),
        rt::spawn(async move { c.label(KEY, "two").await }),
        rt::spawn(async move { d.emoji("github.com/acme/b", "🚀").await }),
        rt::spawn(async move {
            while e.get(KEY).is_none_or(|identity| identity.icon.is_none()) {
                rt::promise::tick().await;
            }
            e.image(JPEG, "image/jpeg").await
        }),
    ];
    for change in changes {
        change.await;
    }
    let disk = s.on_disk().await;
    let records = disk["identities"].as_array().unwrap();
    let mut keys: Vec<&str> = records.iter().filter_map(|record| record["repoKey"].as_str()).collect();
    keys.sort();
    assert_eq!(keys, ["github.com/acme/b", KEY]);
    let site = records.iter().find(|record| record["repoKey"] == KEY).unwrap();
    assert_eq!(site["label"], "two");
    assert_eq!(site["icon"]["contentType"], "image/jpeg");
    assert_eq!(json!(s.icons().await), json!([site["icon"]["file"]]), "every replaced file is gone");
}

#[derive(Default)]
struct Published(RefCell<Vec<Value>>);
impl EventPublisher for Published {
    fn publish(&self, channel: &str, r#type: &str, payload: Value) {
        self.0.borrow_mut().push(json!({ "channel": channel, "type": r#type, "payload": payload }));
    }
}

/// publishRepoIdentityEvents puts every change on the repo-identities channel
#[rt::test]
async fn every_change_goes_on_the_repo_identities_channel() {
    let s = Scratch::new().await;
    let service = s.loaded().await;
    let published = Rc::new(Published::default());
    publish_repo_identity_events(&service, published.clone());
    let identity = service.emoji(KEY, "🦷").await;
    service.clear_icon(&KEY.into()).await.unwrap();
    let expected = [
        json!({ "channel": REPO_IDENTITIES_CHANNEL, "type": REPO_IDENTITY_CHANGED, "payload": { "identity": json::to_value(&identity) } }),
        json!({ "channel": REPO_IDENTITIES_CHANNEL, "type": REPO_IDENTITY_CHANGED, "payload": { "repoKey": KEY, "deleted": true } }),
    ];
    assert_eq!(*published.0.borrow(), expected);
    assert_eq!(REPO_IDENTITIES_CHANNEL, "repo-identities");
    assert_eq!(REPO_IDENTITY_CHANGED, "repoIdentity.changed");
}

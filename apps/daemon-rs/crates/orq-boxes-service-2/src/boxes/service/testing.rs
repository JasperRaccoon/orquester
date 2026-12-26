//! Port of apps/daemon/src/boxes/service/testing.ts
//!
//! Fakes for the box service's tests: a provider adapter whose "cloud" is a map, a hub whose boxes connect on demand (a [`LocalBoxConnection`] each), and a
//! service factory wiring them with fake accounts. Nothing here touches the network or a real provider.
use super::{BoxService, BoxServiceDeps};
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{BoxChannelKind, BoxForwardSpec, BoxKind, BoxProviderCredentialField, BoxProviderId, BoxSizeOffer};
use orq_boxes_1::boxes::contracts::{
    BoxChannelHandler, BoxConnection, BoxForwardOutcome, BoxHub, BoxProviderAdapter, BoxRawRequestHandler, BoxSetForwardsOptions, BoxWaitConnectedOptions,
    BuildBootstrap, OkOrMessage, ProviderCallOptions, ProviderCreateRequest, ProviderCreateResult, ProviderCredentials, ProviderInstanceRef,
    ProviderInstanceState, ProviderInstanceStatus, ProviderManagedInstance, ProviderOffers,
};
use orq_boxes_client_1::boxes::testing::LocalBoxConnection;
use orq_boxes_service_1::boxes::service::lifecycle::BoxClock;
use rt::events::{Emitter, Subscription};
use rt::{Error, Promise, Result};
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// An instance of the fake cloud.
#[derive(Clone, Debug, PartialEq)]
pub struct FakeInstance {
    /// `ref.id`.
    pub id: String,
    pub name: String,
    pub box_id: Option<String>,
    pub state: ProviderInstanceState,
    pub created_at: String,
}
impl FakeInstance {
    /// TS `ref`: `{ id }`.
    pub fn ref_(&self) -> ProviderInstanceRef {
        ProviderInstanceRef::from_iter([("id".to_string(), Value::from(self.id.clone()))])
    }
    /// As `list_managed` lists it.
    pub fn managed(&self) -> ProviderManagedInstance {
        ProviderManagedInstance {
            ref_: self.ref_(),
            name: self.name.clone(),
            box_id: self.box_id.clone(),
            created_at: Some(self.created_at.clone()),
            state: self.state,
        }
    }
}

/// Options of [`FakeAdapter::new`]: what is `None` is the fake's own.
#[derive(Clone, Debug, Default)]
pub struct FakeAdapterOptions {
    /// Default `hetzner`.
    pub id: Option<BoxProviderId>,
    /// Default "Fake Cloud".
    pub label: Option<String>,
    /// Default `linux` only.
    pub kinds: Option<Vec<BoxKind>>,
    /// Default a big and a small one.
    pub sizes: Option<Vec<BoxSizeOffer>>,
    /// Default none.
    pub max_lifetime_minutes: Option<i64>,
    /// Default `apiKey`.
    pub credential_fields: Option<Vec<BoxProviderCredentialField>>,
}

/// A provider whose instances live in `instances`. Set the `fail_*` fields to make calls fail.
pub struct FakeAdapter {
    id: BoxProviderId,
    label: String,
    kinds: Vec<BoxKind>,
    credential_fields: Vec<BoxProviderCredentialField>,
    max_lifetime_minutes: Option<i64>,
    pub instances: RefCell<IndexMap<String, FakeInstance>>,
    pub creates: RefCell<Vec<ProviderCreateRequest>>,
    pub destroyed: RefCell<Vec<String>>,
    pub fail_create: RefCell<Option<Error>>,
    /// Failed with by `create` after the instance was made (the provider accepted; the answer was lost).
    pub fail_create_after_accept: RefCell<Option<Error>>,
    pub fail_destroy: RefCell<Option<Error>>,
    pub fail_list: RefCell<Option<Error>>,
    /// How many of the next `status` calls fail.
    pub fail_status_times: Cell<i64>,
    /// `create` waits for this before making the instance; then it honours its signal like a real HTTP call.
    pub hold_create: RefCell<Option<Promise<()>>>,
    /// Called inside `create` before the instance exists (assert the record is already written).
    pub on_create: RefCell<Option<Rc<dyn Fn(&ProviderCreateRequest)>>>,
    pub offers_calls: Cell<i64>,
    next: Cell<i64>,
    sizes: Vec<BoxSizeOffer>,
}
impl FakeAdapter {
    /// TS `validKey`.
    pub const VALID_KEY: &'static str = "good-key-1234";
    /// TS `rotatedKey`: another key of the same account (sees its instances).
    pub const ROTATED_KEY: &'static str = "good-key-5678";
    /// TS `otherAccountKey`: a valid key of another account: every instance reads as gone through it.
    pub const OTHER_ACCOUNT_KEY: &'static str = "other-account-9012";
    pub fn new(options: FakeAdapterOptions) -> Rc<Self> {
        let size = |id: &str, label: &str, vcpu: f64, ram_gb: f64, disk_gb: f64, hourly_usd: f64, regions: &[&str]| -> BoxSizeOffer {
            rt::json::from_value(serde_json::json!({
                "id": id, "label": label, "vcpu": vcpu, "ramGb": ram_gb, "diskGb": disk_gb, "gpu": null, "hourlyUsd": hourly_usd, "regions": regions
            }))
            .expect("a size offer")
        };
        Rc::new(Self {
            id: options.id.unwrap_or(BoxProviderId::Hetzner),
            label: options.label.unwrap_or_else(|| "Fake Cloud".into()),
            kinds: options.kinds.unwrap_or_else(|| vec![BoxKind::Linux]),
            credential_fields: options.credential_fields.unwrap_or_else(|| {
                rt::json::from_value(serde_json::json!([{ "id": "apiKey", "label": "API key", "secret": true }])).expect("a credential field")
            }),
            max_lifetime_minutes: options.max_lifetime_minutes,
            instances: RefCell::default(),
            creates: RefCell::default(),
            destroyed: RefCell::default(),
            fail_create: RefCell::default(),
            fail_create_after_accept: RefCell::default(),
            fail_destroy: RefCell::default(),
            fail_list: RefCell::default(),
            fail_status_times: Cell::new(0),
            hold_create: RefCell::default(),
            on_create: RefCell::default(),
            offers_calls: Cell::new(0),
            next: Cell::new(1),
            sizes: options.sizes.unwrap_or_else(|| {
                vec![size("big", "Big 8 vCPU", 8.0, 16.0, 160.0, 0.2, &[]), size("small", "Small 2 vCPU", 2.0, 4.0, 40.0, 0.05, &["fsn1"])]
            }),
        })
    }
}
#[async_trait(?Send)]
impl BoxProviderAdapter for FakeAdapter {
    fn id(&self) -> BoxProviderId {
        self.id
    }
    fn label(&self) -> &str {
        &self.label
    }
    fn kinds(&self) -> &[BoxKind] {
        &self.kinds
    }
    fn website(&self) -> &str {
        "https://example.test"
    }
    fn credentials_url(&self) -> &str {
        "https://example.test/keys"
    }
    fn credential_fields(&self) -> &[BoxProviderCredentialField] {
        &self.credential_fields
    }
    fn account_note(&self) -> Option<&str> {
        None
    }
    fn max_lifetime_minutes(&self) -> Option<i64> {
        self.max_lifetime_minutes
    }
    async fn validate(&self, credentials: &ProviderCredentials, _options: &ProviderCallOptions) -> Result<OkOrMessage> {
        todo!()
    }
    async fn offers(&self, _credentials: &ProviderCredentials, _kind: BoxKind, _options: &ProviderCallOptions) -> Result<ProviderOffers> {
        todo!()
    }
    async fn create(&self, _credentials: &ProviderCredentials, request: &ProviderCreateRequest, options: &ProviderCallOptions) -> Result<ProviderCreateResult> {
        todo!()
    }
    async fn status(&self, credentials: &ProviderCredentials, ref_: &ProviderInstanceRef, _options: &ProviderCallOptions) -> Result<ProviderInstanceStatus> {
        todo!()
    }
    async fn destroy(&self, _credentials: &ProviderCredentials, ref_: &ProviderInstanceRef, _options: &ProviderCallOptions) -> Result<()> {
        todo!()
    }
    async fn list_managed(&self, credentials: &ProviderCredentials, _options: &ProviderCallOptions) -> Result<Vec<ProviderManagedInstance>> {
        todo!()
    }
}

/// A hub whose boxes connect when [`Self::connect`] is called, or at once in `wait_connected` when `auto_connect` builds a connection for them.
/// `wait_connected` otherwise waits for that call (or the signal), never on a timer; `refuse_connect` makes it fail at once (a connect timeout).
#[derive(Default)]
pub struct FakeHub {
    pub connections: RefCell<IndexMap<String, Rc<LocalBoxConnection>>>,
    pub tokens: RefCell<IndexMap<String, String>>,
    pub revoked: RefCell<Vec<String>>,
    pub auto_connect: RefCell<Option<Rc<dyn Fn(&str) -> Rc<LocalBoxConnection>>>>,
    pub refuse_connect: RefCell<Option<Error>>,
    /// `change`: the box id and whether it is connected.
    events: Emitter<(String, bool)>,
}
impl FakeHub {
    pub fn new() -> Rc<Self> {
        Rc::new(Self::default())
    }
    /// The box connects.
    pub fn connect(&self, box_id: &str, connection: Rc<LocalBoxConnection>) -> Rc<LocalBoxConnection> {
        todo!()
    }
    /// The box's link drops.
    pub fn disconnect(&self, box_id: &str) {
        todo!()
    }
}
#[async_trait(?Send)]
impl BoxHub for FakeHub {
    fn get(&self, box_id: &str) -> Option<Rc<dyn BoxConnection>> {
        self.connections.borrow().get(box_id).map(|connection| connection.clone() as Rc<dyn BoxConnection>)
    }
    async fn wait_connected(&self, box_id: &str, options: BoxWaitConnectedOptions) -> Result<Rc<dyn BoxConnection>> {
        todo!()
    }
    async fn issue_bootstrap_token(&self, box_id: &str, _ttl_ms: i64) -> Result<String> {
        let token = format!("boot-{box_id}");
        self.tokens.borrow_mut().insert(box_id.into(), token.clone());
        Ok(token)
    }
    async fn revoke(&self, box_id: &str) -> Result<()> {
        self.revoked.borrow_mut().push(box_id.into());
        Ok(())
    }
    async fn set_forwards(&self, _box_id: &str, _forwards: Vec<BoxForwardSpec>, _options: BoxSetForwardsOptions) -> Result<Vec<BoxForwardOutcome>> {
        Ok(vec![])
    }
    fn handle_raw(&self, _method: &str, _handler: BoxRawRequestHandler) {}
    fn handle_channel(&self, _kind: BoxChannelKind, _handler: BoxChannelHandler) {}
    fn on_connection_change(&self, listener: Rc<dyn Fn(&str, bool)>) -> Subscription {
        self.events.on(move |(box_id, connected)| listener(box_id, *connected))
    }
}

/// A [`BuildBootstrap`] whose scripts do nothing.
pub fn fake_bootstrap() -> BuildBootstrap {
    todo!()
}

/// A clock whose `wait` resolves at once (provider polls in tests); `now` is real unless set.
pub fn test_clock(now: Option<Rc<dyn Fn() -> i64>>) -> Rc<dyn BoxClock> {
    todo!()
}

/// A local "box" whose git and HOME are confined to `home` (setup writes the box user's global git config).
pub fn isolated_box_connection(box_id: &str, home: &str) -> Rc<LocalBoxConnection> {
    todo!()
}

/// Options of [`test_box_service`]: [`Self::new`], then the optional fields.
pub struct TestServiceOptions {
    pub base_dir: String,
    pub adapters: Vec<Rc<dyn BoxProviderAdapter>>,
    /// Default a new one.
    pub hub: Option<Rc<FakeHub>>,
    /// Default true.
    pub enabled: Option<bool>,
    /// Changes the deps the service is made with.
    pub overrides: Option<Box<dyn FnOnce(&mut BoxServiceDeps)>>,
}
impl TestServiceOptions {
    /// No adapter, every optional one left to its default.
    pub fn new(base_dir: impl Into<String>) -> Self {
        Self { base_dir: base_dir.into(), adapters: vec![], hub: None, enabled: None, overrides: None }
    }
}

/// One event the service published.
#[derive(Clone, Debug, PartialEq)]
pub struct PublishedEvent {
    /// TS `type`.
    pub type_: String,
    pub payload: Value,
}

/// A service and its fakes.
#[derive(Clone)]
pub struct TestService {
    pub service: Rc<BoxService>,
    pub hub: Rc<FakeHub>,
    pub published: Rc<RefCell<Vec<PublishedEvent>>>,
    set_enabled: Rc<dyn Fn(bool)>,
}
impl TestService {
    /// Turn the plugin on or off, telling the service.
    pub fn set_enabled(&self, enabled: bool) {
        (self.set_enabled)(enabled);
    }
}

/// A service over the fakes, not started.
pub fn test_box_service(options: TestServiceOptions) -> TestService {
    todo!()
}

/// Store a provider's credentials straight through the service (validated by the fake adapter).
pub async fn connect_provider(service: &Rc<BoxService>, adapter: &FakeAdapter) -> Result<()> {
    let body = serde_json::json!({ "credentials": { "apiKey": FakeAdapter::VALID_KEY } });
    service.settings.set_credentials(adapter.id.as_str(), &body).await.map(drop)
}

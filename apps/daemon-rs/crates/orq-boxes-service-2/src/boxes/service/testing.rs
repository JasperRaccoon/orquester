//! Port of apps/daemon/src/boxes/service/testing.ts
//!
//! Fakes for the box service's tests: a provider adapter whose "cloud" is a map, a hub whose boxes connect on demand (a [`LocalBoxConnection`] each), and a
//! service factory wiring them with fake accounts. Nothing here touches the network or a real provider.
use super::{BoxService, BoxServiceDeps, create_box_service};
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    AccountSummary, BoxChannelKind, BoxForwardSpec, BoxKind, BoxPriceSource, BoxProviderCredentialField, BoxProviderId, BoxRegionOffer, BoxSizeOffer, GitProviderId,
};
use orq_boxes_1::boxes::contracts::{
    BoxBootstrap, BoxChannelHandler, BoxConnection, BoxExecOptions, BoxForwardOutcome, BoxHub, BoxProviderAdapter, BoxRawRequestHandler, BoxSetForwardsOptions, BoxWaitConnectedOptions,
    BuildBootstrap, OkOrMessage, ProviderCallOptions, ProviderCreateRequest, ProviderCreateResult, ProviderCredentials, ProviderInstanceRef,
    ProviderInstanceState, ProviderInstanceStatus, ProviderManagedInstance, ProviderOffers, TailscaleKeys, TailscaleMintAuthKeyOptions, TailscaleRemoveNodeOptions,
};
use orq_boxes_client_1::boxes::testing::{BoxSysInfoOverrides, LocalBoxConnection, LocalBoxConnectionOptions, local_box_connection};
use orq_boxes_remote_2::boxes::remote::git_auth::BoxGitEndpoint;
use orq_boxes_service_1::boxes::service::git_setup::BoxGitIdentity;
use orq_boxes_service_1::boxes::service::lifecycle::{BoxClock, BoxGitAccess};
use orq_boxes_service_1::boxes::service::settings::{BoxHostingAccounts, CreateBoxRepoOptions, ResolvedBoxClone};
use rt::abort::AbortSignal;
use rt::events::{Emitter, Subscription};
use rt::{Deferred, Error, Promise, Result};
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
fn ref_id(ref_: &ProviderInstanceRef) -> String {
    ref_.get("id").map_or_else(|| "undefined".into(), rt::json::string)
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
        let key = credentials.get("apiKey").map_or("", String::as_str);
        let known = [Self::VALID_KEY, Self::ROTATED_KEY, Self::OTHER_ACCOUNT_KEY].contains(&key);
        Ok(if known { Ok(()) } else { Err("invalid token".into()) })
    }
    async fn offers(&self, _credentials: &ProviderCredentials, _kind: BoxKind, _options: &ProviderCallOptions) -> Result<ProviderOffers> {
        self.offers_calls.set(self.offers_calls.get() + 1);
        let region = |id: &str, label: &str, country: &str| BoxRegionOffer { id: id.into(), label: label.into(), country: Some(country.into()) };
        Ok(ProviderOffers {
            sizes: self.sizes.clone(),
            regions: vec![region("fsn1", "Falkenstein", "DE"), region("ash", "Ashburn", "US")],
            images: vec![],
            price_source: BoxPriceSource::Table,
        })
    }
    async fn create(&self, _credentials: &ProviderCredentials, request: &ProviderCreateRequest, options: &ProviderCallOptions) -> Result<ProviderCreateResult> {
        let on_create = self.on_create.borrow().clone();
        if let Some(on_create) = on_create {
            on_create(request);
        }
        self.creates.borrow_mut().push(request.clone());
        if let Some(error) = self.fail_create.borrow().clone() {
            return Err(error);
        }
        let hold = self.hold_create.borrow().clone();
        if let Some(hold) = hold {
            hold.await;
        }
        let id = format!("i-{}", self.next.replace(self.next.get() + 1));
        let instance = FakeInstance {
            id: id.clone(),
            name: request.name.clone(),
            box_id: Some(request.box_id.clone()),
            state: ProviderInstanceState::Running,
            created_at: rt::date::now_iso(),
        };
        let ref_ = instance.ref_();
        self.instances.borrow_mut().insert(id, instance);
        if let Some(error) = self.fail_create_after_accept.borrow().clone() {
            return Err(error);
        }
        // An aborted request loses the answer, not the instance the provider already made.
        options.signal.throw_if_aborted()?;
        Ok(ProviderCreateResult { ref_, ..Default::default() })
    }
    async fn status(&self, credentials: &ProviderCredentials, ref_: &ProviderInstanceRef, _options: &ProviderCallOptions) -> Result<ProviderInstanceStatus> {
        if self.fail_status_times.get() > 0 {
            self.fail_status_times.set(self.fail_status_times.get() - 1);
            return Err(Error::new("status: 502 Bad Gateway"));
        }
        let other = credentials.get("apiKey").is_some_and(|key| key == Self::OTHER_ACCOUNT_KEY);
        let state = if other { None } else { self.instances.borrow().get(&ref_id(ref_)).map(|instance| instance.state) };
        Ok(ProviderInstanceStatus {
            state: state.unwrap_or(ProviderInstanceState::Gone),
            detail: state.is_none().then(|| "Not found".into()),
            public_ip: None,
            hourly_usd: None,
        })
    }
    async fn destroy(&self, _credentials: &ProviderCredentials, ref_: &ProviderInstanceRef, _options: &ProviderCallOptions) -> Result<()> {
        if let Some(error) = self.fail_destroy.borrow().clone() {
            return Err(error);
        }
        let id = ref_id(ref_);
        self.instances.borrow_mut().shift_remove(&id);
        self.destroyed.borrow_mut().push(id);
        Ok(())
    }
    async fn list_managed(&self, credentials: &ProviderCredentials, _options: &ProviderCallOptions) -> Result<Vec<ProviderManagedInstance>> {
        if let Some(error) = self.fail_list.borrow().clone() {
            return Err(error);
        }
        if credentials.get("apiKey").is_some_and(|key| key == Self::OTHER_ACCOUNT_KEY) {
            return Ok(vec![]);
        }
        Ok(self.instances.borrow().values().map(FakeInstance::managed).collect())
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
        self.connections.borrow_mut().insert(box_id.into(), connection.clone());
        self.events.emit(&(box_id.into(), true));
        connection
    }
    /// The box's link drops.
    pub fn disconnect(&self, box_id: &str) {
        let connection = self.connections.borrow().get(box_id).cloned();
        if let Some(connection) = connection {
            connection.set_connected(false);
        }
        self.events.emit(&(box_id.into(), false));
    }
}
#[async_trait(?Send)]
impl BoxHub for FakeHub {
    fn get(&self, box_id: &str) -> Option<Rc<dyn BoxConnection>> {
        self.connections.borrow().get(box_id).map(|connection| connection.clone() as Rc<dyn BoxConnection>)
    }
    async fn wait_connected(&self, box_id: &str, options: BoxWaitConnectedOptions) -> Result<Rc<dyn BoxConnection>> {
        if let Some(existing) = self.get(box_id).filter(|existing| existing.connected()) {
            return Ok(existing);
        }
        if let Some(error) = self.refuse_connect.borrow().clone() {
            return Err(error);
        }
        let auto_connect = self.auto_connect.borrow().clone();
        if let Some(auto_connect) = auto_connect {
            return Ok(self.connect(box_id, auto_connect(box_id)));
        }
        let change = Deferred::<Result<()>>::new();
        let (connected, id) = (change.clone(), box_id.to_owned());
        let listener = self.events.on(move |(changed, up)| {
            if *changed == id && *up {
                connected.resolve(Ok(()));
            }
        });
        let aborted = change.clone();
        let aborting = options.signal.as_ref().map(|signal| signal.on_abort(move |reason| _ = aborted.reject(reason.clone())));
        let changed = change.promise().await;
        listener.off();
        if let (Some(signal), Some(aborting)) = (&options.signal, aborting) {
            signal.off(aborting);
        }
        changed?;
        self.get(box_id).ok_or_else(|| Error::new("the box is connected without a connection"))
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
    Rc::new(|input| {
        Ok(BoxBootstrap {
            posix_script: format!("#!/bin/sh\n# box {}\n", input.box_id),
            powershell_script: "# windows".into(),
            container_command: vec!["/bin/sh".into(), "-c".into(), "true".into()],
            env: IndexMap::new(),
            cloud_init: "#cloud-config\n".into(),
            staged_posix_script: None,
        })
    })
}

struct TestClock(Rc<dyn Fn() -> i64>);
#[async_trait(?Send)]
impl BoxClock for TestClock {
    fn now(&self) -> i64 {
        (self.0)()
    }
    async fn wait(&self, _ms: i64, _signal: AbortSignal) -> Result<()> {
        Ok(())
    }
}

/// A clock whose `wait` resolves at once (provider polls in tests); `now` is real unless set.
pub fn test_clock(now: Option<Rc<dyn Fn() -> i64>>) -> Rc<dyn BoxClock> {
    Rc::new(TestClock(now.unwrap_or_else(|| Rc::new(rt::time::now_ms))))
}

/// A local "box" whose git and HOME are confined to `home` (setup writes the box user's global git config).
pub fn isolated_box_connection(box_id: &str, home: &str) -> Rc<LocalBoxConnection> {
    let sys = BoxSysInfoOverrides { home: Some(home.into()), ..Default::default() };
    let connection = local_box_connection(LocalBoxConnectionOptions { box_id: Some(box_id.into()), sys, ..Default::default() });
    let exec = connection.exec.borrow().clone();
    let home = home.to_owned();
    connection.exec.replace(Rc::new(move |options: BoxExecOptions| {
        let mut env = options.env.clone().unwrap_or_default();
        env.insert("HOME".into(), home.clone());
        env.insert("GIT_CONFIG_GLOBAL".into(), rt::path::join(&[&home, ".gitconfig"]));
        env.insert("GIT_CONFIG_NOSYSTEM".into(), "1".into());
        exec(BoxExecOptions { env: Some(env), ..options })
    }));
    connection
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

struct FakeTailscale;
#[async_trait(?Send)]
impl TailscaleKeys for FakeTailscale {
    async fn mint_auth_key(&self, _options: TailscaleMintAuthKeyOptions) -> Result<String> {
        Ok("tskey-auth-test".into())
    }
    async fn remove_node(&self, _options: TailscaleRemoveNodeOptions) -> Result<()> {
        Ok(())
    }
}

struct FakeAccounts;
#[async_trait(?Send)]
impl BoxHostingAccounts for FakeAccounts {
    async fn list(&self) -> Result<Vec<AccountSummary>> {
        Ok(vec![AccountSummary {
            id: "acct".into(),
            label: "Work".into(),
            provider: GitProviderId::Github,
            login: "octo".into(),
            github_login: "octo".into(),
            host: "github.com".into(),
            git_name: "Octo Cat".into(),
            git_email: "octo@example.com".into(),
            public_key: "ssh-ed25519 AAAA".into(),
            repo_access: true,
            token_expires_at: None,
            key_pending: None,
            manual_key_url: None,
            created_at: "2026-01-01T00:00:00.000Z".into(),
        }])
    }
    async fn token(&self, _account_id: &str) -> Result<Option<String>> {
        Ok(Some("ghp_testtoken".into()))
    }
    async fn resolve_clone(&self, _account_id: &str, input: &str) -> Result<ResolvedBoxClone> {
        let last = input.rsplit('/').next().unwrap_or_default();
        Ok(ResolvedBoxClone { url: input.into(), name: last.strip_suffix(".git").unwrap_or(last).into() })
    }
    async fn create_repo(&self, _account_id: &str, repo: CreateBoxRepoOptions) -> Result<String> {
        Ok(format!("git@github.com:{}/{}.git", repo.owner, repo.name))
    }
}

struct FakeGit;
#[async_trait(?Send)]
impl BoxGitAccess for FakeGit {
    async fn identity(&self, account_id: &str) -> Result<Option<BoxGitIdentity>> {
        Ok((account_id == "acct").then(|| BoxGitIdentity { name: "Octo Cat".into(), email: "octo@example.com".into() }))
    }
    async fn endpoint(&self, account_id: &str) -> Result<Option<BoxGitEndpoint>> {
        Ok((account_id == "acct").then(|| BoxGitEndpoint { provider: orq_config_3::config_pkg::GitProviderId::Github, login: "octo".into(), ..Default::default() }))
    }
    async fn known_hosts(&self, _host: &str, _port: Option<u16>) -> Result<String> {
        Ok("github.com ssh-ed25519 AAAAtest\n".into())
    }
}

/// A service over the fakes, not started.
pub fn test_box_service(options: TestServiceOptions) -> TestService {
    let TestServiceOptions { base_dir, adapters, hub, enabled, overrides } = options;
    let hub = hub.unwrap_or_default();
    let published: Rc<RefCell<Vec<PublishedEvent>>> = Rc::default();
    let switch: Emitter<bool> = Emitter::default();
    let enabled = Rc::new(Cell::new(enabled.unwrap_or(true)));
    let (is_enabled, changes, events) = (enabled.clone(), switch.clone(), published.clone());
    let mut deps = BoxServiceDeps {
        base_dir,
        providers: Rc::new(adapters.into_iter().map(|adapter| (adapter.id(), adapter)).collect()),
        hub: hub.clone(),
        build_bootstrap: fake_bootstrap(),
        tailscale: Rc::new(|_| Rc::new(FakeTailscale)),
        config_sync: None,
        tooling: None,
        accounts: Rc::new(FakeAccounts),
        git: Rc::new(FakeGit),
        managed_agent_homes: Rc::new(Vec::new),
        agent_clis: None,
        blacksmith: None,
        agent_builds: None,
        plugin_enabled: Rc::new(move || {
            let enabled = is_enabled.get();
            Box::pin(async move { Ok(enabled) })
        }),
        on_plugin_change: Rc::new(move |listener| changes.on(move |enabled| listener(*enabled))),
        publish: Rc::new(move |_channel, type_, payload| events.borrow_mut().push(PublishedEvent { type_: type_.into(), payload })),
        public_origin: Rc::new(|| Some("https://orq.example.test".into())),
        local_tailscale: None,
        daemon_http: None,
        clock: Some(test_clock(None)),
        logger: Some(rt::console::silent()),
    };
    if let Some(overrides) = overrides {
        overrides(&mut deps);
    }
    let set_enabled: Rc<dyn Fn(bool)> = Rc::new(move |next| {
        enabled.set(next);
        switch.emit(&next);
    });
    TestService { service: create_box_service(deps), hub, published, set_enabled }
}

/// Store a provider's credentials straight through the service (validated by the fake adapter).
pub async fn connect_provider(service: &Rc<BoxService>, adapter: &FakeAdapter) -> Result<()> {
    let body = serde_json::json!({ "credentials": { "apiKey": FakeAdapter::VALID_KEY } });
    service.settings.set_credentials(adapter.id.as_str(), &body).await.map(drop)
}

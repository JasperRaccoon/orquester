//! Port of apps/daemon/src/boxes/remote/gh-api.test.ts
use super::*;
use crate::boxes::remote::handler_hub_test::HandlerHub;
use orq_api_5::api_pkg::BoxChannelSpec;
use orq_boxes_remote_1::boxes::remote::exec::testing::box_record;
use orq_config_3::config_pkg::{StoredBox, StoredBoxProject};
use rt::http::Server;

const TOKEN: &str = "ghp_hostOnlyToken";

fn context(record: StoredBox) -> BoxRequestContext {
    BoxRequestContext { box_id: record.id.clone(), record: Rc::new(record) }
}
fn project_box(workspace: &str) -> BoxRequestContext {
    let project = StoredBoxProject { workspace: workspace.into(), name: "app".into(), path: format!("/srv/ws/{workspace}/app"), ..Default::default() };
    context(box_record("box-1", |record| record.project = Some(Some(project))))
}
fn temporary() -> BoxRequestContext {
    context(box_record("box-2", |record| {
        record.purpose = "temporary".into();
        record.thread_id = Some(Some("t-1".into()));
    }))
}
fn accounts() -> WorkspaceAccount<BoxGhAccount> {
    Rc::new(|workspace| {
        let account = |provider, login: &str, token: Option<&str>| Some(BoxGhAccount { provider, login: login.into(), token: token.map(Into::into) });
        let account = match workspace {
            "acme" => account(GitProviderId::Github, "octocat", Some(TOKEN)),
            "ssh-only" => account(GitProviderId::Github, "keys-only", None),
            "bitbucket" => account(GitProviderId::BitbucketCloud, "bb", Some("bb-token")),
            _ => None,
        };
        Box::pin(async move { Ok(account) })
    })
}

#[derive(Clone, Debug)]
struct Seen {
    method: String,
    url: String,
    headers: Rc<HttpHeaders>,
    body: String,
}
struct Reply {
    status: u16,
    headers: Rc<HttpHeaders>,
    body: String,
}
impl Reply {
    fn json(&self) -> Value {
        rt::json::parse(&self.body).unwrap()
    }
}

struct Fixture {
    /// Stands for every GitHub host: records what reached it and answers with a body that names the host.
    github: Server,
    seen: Rc<RefCell<Vec<Seen>>>,
    hub: HandlerHub,
}
impl Fixture {
    async fn new() -> Self {
        let seen: Rc<RefCell<Vec<Seen>>> = Rc::default();
        let record = seen.clone();
        let github = http::create_server(move |req, res| {
            let (body, record, res) = (Rc::new(RefCell::new(String::new())), record.clone(), res.clone());
            let (text, req_) = (body.clone(), req.clone());
            req.on_text(move |chunk| text.borrow_mut().push_str(chunk));
            req.once_end(move || {
                let (url, headers) = (req_.url(), req_.headers());
                res.write_head(if url == "/missing" { 404 } else { 200 }, [("content-type", "application/json"), ("x-github-request-id", "r1")]).unwrap();
                res.end_with(json!({ "via": headers.get("host") }).to_string());
                record.borrow_mut().push(Seen { method: req_.method(), url, headers, body: body.take() });
            });
        });
        github.listen((0, "127.0.0.1")).await.unwrap();
        let (port, hub) = (github.port(), HandlerHub::default());
        let origin: Rc<dyn Fn(&str) -> String> = Rc::new(move |_| format!("http://127.0.0.1:{port}"));
        register_box_gh_api(&hub, BoxGhApiDeps { workspace_account: accounts(), origin: Some(origin), logger: None });
        Self { github, seen, hub }
    }
    /// One `gh` request from a box: an HTTP client on the box's end of a `gh-api` channel.
    async fn gh(&self, context: BoxRequestContext, method: &str, host: &str, path: &str, body: &str) -> Reply {
        self.seen.borrow_mut().clear();
        let (box_end, host_end) = Duplex::pair();
        (self.hub.channel(BoxChannelKind::GhApi))(context, BoxChannelSpec::GhApi {}, host_end).unwrap();
        let req = http::request(RequestOptions {
            create_connection: Some(Rc::new(move |_| Ok(box_end.clone().into()))),
            method: Some(method.into()),
            path: Some(path.into()),
            headers: [("host", host), ("authorization", "token held-by-the-orquester-host"), ("connection", "close"), ("user-agent", "GitHub CLI 2.95.0")].into(),
            ..Default::default()
        })
        .unwrap();
        let response = req.response();
        if body.is_empty() { req.end() } else { req.end_with(body) }
        let res = response.await.unwrap();
        let mut text = Vec::new();
        for chunk in futures::StreamExt::collect::<Vec<_>>(res.iter()).await {
            text.extend_from_slice(&chunk.unwrap());
        }
        Reply { status: res.status_code(), headers: res.headers(), body: String::from_utf8(text).unwrap() }
    }
    fn seen(&self) -> Vec<Seen> {
        self.seen.borrow().clone()
    }
}

/// "gh in a project box reaches the GitHub API as the workspace account, and the box never sees the token"
#[rt::test]
async fn gh_in_a_project_box_reaches_the_api_as_the_workspace_account() {
    let f = Fixture::new().await;
    let query = json!({ "query": "{viewer{login}}" }).to_string();
    let reply = f.gh(project_box("acme"), "POST", "api.github.com", "/graphql", &query).await;
    assert_eq!(reply.status, 200);
    assert_eq!(reply.json(), json!({ "via": "api.github.com" }));
    assert_eq!(reply.headers.get("x-github-request-id"), Some("r1"));
    let seen = f.seen();
    let [seen] = &seen[..] else { panic!("{} requests", seen.len()) };
    assert_eq!((seen.method.as_str(), seen.url.as_str(), seen.body.as_str()), ("POST", "/graphql", query.as_str()));
    assert_eq!(seen.headers.get("authorization"), Some(format!("token {TOKEN}").as_str()));
    assert_eq!(seen.headers.get("user-agent"), Some("GitHub CLI 2.95.0"));
    assert!(!format!("{}{}", rt::json::stringify(&*reply.headers), reply.body).contains(TOKEN));

    // GitHub's own answer, errors included, is the box's answer.
    assert_eq!(f.gh(project_box("acme"), "GET", "api.github.com", "/missing", "").await.status, 404);
    let login = box_gh_login(&project_box("acme"), &accounts()).await.unwrap();
    assert_eq!(login, Some(BoxGhConfig { host: "github.com".into(), user: "octocat".into() }));
    f.github.close().await.unwrap();
}

/// "a box with no GitHub token to broker gets no gh login, and its requests stop at the host"
#[rt::test]
async fn a_box_without_a_github_token_gets_no_login() {
    let f = Fixture::new().await;
    for context in [temporary(), project_box("ssh-only"), project_box("bitbucket"), project_box("unbound")] {
        assert_eq!(box_gh_login(&context, &accounts()).await.unwrap(), None);
        let reply = f.gh(context, "GET", "api.github.com", "/user", "").await;
        assert_eq!(reply.status, 401);
        assert!(reply.json()["message"].as_str().unwrap().contains("GitHub"));
        assert!(f.seen().is_empty());
    }
    f.github.close().await.unwrap();
}

/// "the token goes to GitHub's API hosts only: download hosts get none, and any other host is refused"
#[rt::test]
async fn the_token_goes_to_the_api_hosts_only() {
    let f = Fixture::new().await;
    // A release asset or a run log: the API redirects gh to a signed URL on a storage host.
    for host in ["objects.githubusercontent.com", "productionresultssa1.blob.core.windows.net"] {
        let reply = f.gh(project_box("acme"), "GET", host, "/asset?sig=1", "").await;
        assert_eq!(reply.status, 200);
        assert_eq!(reply.json(), json!({ "via": host }));
        assert_eq!(f.seen()[0].headers.get("authorization"), None);
    }
    f.gh(project_box("acme"), "POST", "uploads.github.com", "/repos/o/r/releases/1/assets", "bytes").await;
    assert_eq!(f.seen()[0].headers.get("authorization"), Some(format!("token {TOKEN}").as_str()));

    for (host, path) in [
        ("attacker.example", "/"),
        ("api.github.com.attacker.example", "/"),
        ("127.0.0.1:8080", "/"),
        ("api.github.com", "http://attacker.example/"),
    ] {
        let reply = f.gh(project_box("acme"), "GET", host, path, "").await;
        assert!(reply.status == 403 || reply.status == 400, "{host} {path} → {}", reply.status);
        assert!(f.seen().is_empty(), "{host} {path} must not be forwarded");
    }
    f.github.close().await.unwrap();
}

//! Port of apps/daemon/src/repo-identities/favicon.test.ts
use super::{
    FaviconError, FaviconErrorCode, FetchFaviconOptions, IconLink, decode_data_url, fetch_favicon, normalize_favicon_domain,
    rank_icon_candidates, scan_icon_links,
};
use orq_api_5::api_pkg::{REPO_ICON_MAX_BYTES, RepoIconStoredType};
use orq_root_5::repo_identities::safe_fetch::UnsafeTestServer;
use rt::abort::AbortController;
use rt::dns::LookupAddress;
use rt::http::{IncomingMessage, Server, ServerResponse, create_server};
use rt::{Error, base64, re};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

const PNG: &[u8] = &[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13];
const ICO: &[u8] = &[0, 0, 1, 0, 1, 0, 16, 16, 0, 0];
const SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1 1"><rect width="1" height="1"/></svg>"#;

// normalizeFaviconDomain

/// normalizeFaviconDomain reduces accepted forms to the hostname
#[test]
fn normalize_reduces_accepted_forms_to_the_hostname() {
    let accepted = [
        ("matssmile.com", "matssmile.com"),
        ("  www.matssmile.com  ", "www.matssmile.com"),
        ("https://matssmile.com/any/path?q=1#x", "matssmile.com"),
        ("http://x.com", "x.com"),
        ("HTTPS://MatsSmile.COM", "matssmile.com"),
        ("matssmile.com.", "matssmile.com"),
        ("bücher.example", "xn--bcher-kva.example"),
        ("sub.domain.co.uk/path", "sub.domain.co.uk"),
    ];
    for (input, expected) in accepted {
        assert_eq!(normalize_favicon_domain(input).unwrap(), expected, "{input}");
    }
}

/// normalizeFaviconDomain refuses everything that is not a public domain
#[test]
fn normalize_refuses_everything_that_is_not_a_public_domain() {
    let long = format!("{}.com", "a".repeat(250));
    let refused = [
        "",
        "   ",
        &long,
        "127.0.0.1",
        "https://127.0.0.1/",
        "0x7f.1",
        "2130706433",
        "10.0.0.1",
        "[::1]",
        "https://[::1]/",
        "matssmile.com:8080",
        "https://matssmile.com:443/",
        "user@matssmile.com",
        "https://user:pw@matssmile.com/",
        "localhost",
        "app.localhost",
        "printer.local",
        "db.internal",
        "metadata.google.internal",
        "metadata",
        "intranet",
        "ftp://matssmile.com",
        "file:///etc/passwd",
        "javascript:alert(1)",
        "mailto:a@b.com",
        "a..b.com",
        "exa mple.com",
    ];
    for input in refused {
        let error = normalize_favicon_domain(input).unwrap_err();
        assert_eq!(error.downcast_ref::<FaviconError>().unwrap().code, FaviconErrorCode::FaviconBadDomain, "{input:?}");
    }
}

// The <link> scan and ranking

fn link(url: &str, apple: bool, size: Option<f64>, r#type: Option<&str>) -> IconLink {
    IconLink { url: url.to_owned(), apple, size, r#type: r#type.map(str::to_owned) }
}
fn urls(html: &str, page: &str) -> Vec<String> {
    scan_icon_links(html, page).into_iter().map(|link| link.url).collect()
}

/// scanIconLinks reads icon links tolerantly and resolves them against the page
#[test]
fn scan_reads_icon_links_tolerantly() {
    let html = r##"<!doctype html><html><head>
    <link rel="stylesheet" href="/site.css">
    <LINK REL='shortcut icon' HREF='/favicon-16.png?a=1&amp;b=2' sizes=16x16 type="image/png">
    <link rel=apple-touch-icon href=touch.png sizes="120x120 180x180">
    <link rel="apple-touch-icon-precomposed" href="//cdn.example.net/pre.png">
    <link rel="mask-icon" href="/mask.svg" color="#000">
    <link rel="icon" href="/anim.gif" type="image/gif">
    <link rel="icon" href="/vector.svg">
    <link rel="icon" href="javascript:alert(1)">
    <link rel="icon" href="">
    <link rel="fluid-icon" href="/fluid.png">
    <!-- <link rel="icon" href="/commented.png"> -->
    <script>document.write('<link rel="icon" href="/scripted.png">')</script>
    <link href="/any.png" sizes="any" rel="icon" title="a > b">
  </head><body></body></html>"##;
    let expected = [
        link("https://www.example.com/favicon-16.png?a=1&b=2", false, Some(16.0), Some("image/png")),
        link("https://www.example.com/blog/touch.png", true, Some(180.0), None),
        link("https://cdn.example.net/pre.png", true, None, None),
        link("https://www.example.com/vector.svg", false, None, None),
        link("https://www.example.com/any.png", false, Some(f64::INFINITY), None),
    ];
    assert_eq!(scan_icon_links(html, "https://www.example.com/blog/post"), expected);
}

/// Not in the TS suite: how `decodeEntities` reads an href, as Node prints it.
#[test]
fn scan_decodes_the_entities_of_an_href() {
    let cases = [
        ("/a&#38;b&#X26;c&QUOT;d&unknown;e", "/a&b&c%22d&unknown;e"),
        ("/&#xD83D;&#xDE00;.png", "/%F0%9F%98%80.png"),
        ("/&#xD83D;.png", "/%EF%BF%BD.png"),
        ("/&#128512;&#0;&#x110000;", "/%F0%9F%98%80&#0;&#x110000;"),
    ];
    for (href, expected) in cases {
        let html = format!(r#"<link rel=icon href="{href}">"#);
        assert_eq!(urls(&html, "https://example.com/"), [format!("https://example.com{expected}")], "{href}");
    }
}

/// scanIconLinks leaves an unknown entity of an href as written
#[test]
fn scan_leaves_an_unknown_entity_as_written() {
    let html = r#"<link rel=icon href="/i.png?&constructor;&unknown;">"#;
    assert_eq!(urls(html, "https://example.com/"), ["https://example.com/i.png?&constructor;&unknown;"]);
}

/// scanIconLinks keeps the links after a script that holds <!--, and after a comment that holds <script>
#[test]
fn scan_keeps_the_links_after_a_script_that_holds_a_comment_start() {
    for before in [r#"<script>var x="<!--";</script>"#, "<!-- <script> -->"] {
        let html = format!("{before}<link rel=icon href=/i.png>");
        assert_eq!(urls(&html, "https://example.com/"), ["https://example.com/i.png"], "{before}");
    }
}

/// scanIconLinks honours <base href>
#[test]
fn scan_honours_base_href() {
    assert_eq!(urls(r#"<base href="/static/"><link rel=icon href="i.png">"#, "https://example.com/a/b")[0], "https://example.com/static/i.png");
}

/// scanIconLinks skips <linkfoo>/<basement>, and an unclosed tag ends the scan
#[test]
fn scan_skips_longer_names_and_ends_at_an_unclosed_tag() {
    let page = "https://example.com/";
    let html = r#"<basement href="/x/"><linkage rel=icon href=/no.png><link rel=icon href=/yes.png>"#;
    assert_eq!(urls(html, page), ["https://example.com/yes.png"]);
    let html = r#"<link rel=icon href=/a.png><link rel=icon title="x> <link rel=icon href=/b.png>"#;
    assert_eq!(urls(html, page), ["https://example.com/a.png"], "an unclosed quoted value swallows the rest, as in a browser");
    assert_eq!(scan_icon_links(r#"<base href="/s/""#, page), []);
}

/// scanIconLinks scans a hostile 1 MB page in linear time
#[test]
fn scan_reads_a_hostile_page_in_linear_time() {
    const MB: usize = 1024 * 1024;
    let page = "https://example.com/";
    let pages = [
        "<link".repeat(MB / 5),
        "<base".repeat(MB / 5),
        "<link href='".repeat(MB / 12),
        "<!--".repeat(MB / 4),
        "<script".repeat(MB / 7),
        format!("<script>{}", "</script ".repeat(MB / 9)),
        format!("<link {}>", "a=\"".repeat(MB / 3)),
        format!("<link rel=icon href='{}'>", "&#x1".repeat(MB / 4)),
    ];
    // This thread's: the other tests of this process run beside it.
    let cpu = || Duration::from(nix::time::clock_gettime(nix::time::ClockId::CLOCK_THREAD_CPUTIME_ID).unwrap());
    // A same-size page of ordinary links is the parser's CPU baseline.
    let ordinary = "<link rel=stylesheet href=\"/site.css\">";
    let baseline_page = ordinary.repeat(MB.div_ceil(ordinary.len()));
    let started = cpu();
    assert_eq!(scan_icon_links(&baseline_page, page).len(), 0);
    let baseline = cpu() - started;
    for html in pages {
        let started = cpu();
        scan_icon_links(&html, page);
        let used = cpu() - started;
        assert!(used < baseline * 16, "{}... exceeds the same-size parser CPU baseline ({used:?}, {baseline:?})", &html[..16]);
    }
}

/// rankIconCandidates orders SVG, large sizes, apple, icon, then /favicon.ico, de-duplicated
#[test]
fn rank_orders_and_de_duplicates() {
    let html = r#"
    <link rel="icon" href="/small.png" sizes="16x16">
    <link rel="apple-touch-icon" href="/apple-plain.png">
    <link rel="icon" href="/big.png" sizes="96x96">
    <link rel="apple-touch-icon" href="/apple-180.png" sizes="180x180">
    <link rel="icon" href="/logo.svg" type="image/svg+xml">
    <link rel="icon" href="/any.png" sizes="any">
    <link rel="icon" href="/plain.ico">
    <link rel="icon" href="/favicon.ico">
    <link rel="icon" href="/small.png">"#;
    let page = "https://example.com/home";
    let expected = [
        "https://example.com/logo.svg",
        "https://example.com/any.png",
        "https://example.com/apple-180.png",
        "https://example.com/big.png",
        "https://example.com/apple-plain.png",
        "https://example.com/small.png",
        "https://example.com/plain.ico",
        "https://example.com/favicon.ico",
    ];
    assert_eq!(rank_icon_candidates(&scan_icon_links(html, page), page).unwrap(), expected);
    assert_eq!(rank_icon_candidates(&[], "https://example.com/x/y").unwrap(), ["https://example.com/favicon.ico"]);
}

/// data: icon URLs are candidates and decode locally
#[test]
fn data_urls_are_candidates_and_decode_locally() {
    let html = format!(r#"<link rel="icon" href="/a.png"><link rel="icon" href="data:image/svg+xml;base64,{}">"#, base64::encode(SVG));
    let ranked = rank_icon_candidates(&scan_icon_links(&html, "https://example.com/"), "https://example.com/").unwrap();
    assert!(ranked[0].starts_with("data:image/svg+xml;base64,"), "an SVG data: URL ranks first");
    assert_eq!(decode_data_url(&ranked[0]).unwrap(), SVG.as_bytes());

    let percent = format!("data:image/svg+xml,{}", rt::uri::encode_uri_component(SVG));
    assert_eq!(decode_data_url(&percent).unwrap(), SVG.as_bytes());
    assert_eq!(decode_data_url(&format!("data:image/png;base64,{}", base64::encode(PNG))).unwrap(), PNG);
    assert_eq!(decode_data_url("data:text/html;base64,PGh0bWw+"), None, "not an image type");
    assert_eq!(decode_data_url("data:image/png;base64,!!!"), None, "not base64");
    let huge = base64::encode(vec![0; REPO_ICON_MAX_BYTES + 10]);
    assert_eq!(decode_data_url(&format!("data:image/png;base64,{huge}")), None, "over the icon cap");
}

// End to end against a local server

type Handler = Rc<dyn Fn(&IncomingMessage, &ServerResponse)>;

#[derive(Default)]
struct Web {
    sites: RefCell<HashMap<String, HashMap<String, Handler>>>,
    requests: RefCell<Vec<String>>,
    lookups: RefCell<Vec<String>>,
    dns: RefCell<HashMap<String, Vec<LookupAddress>>>,
}
struct Harness {
    web: Rc<Web>,
    server: Server,
}
impl Drop for Harness {
    fn drop(&mut self) {
        self.server.close_all_connections();
        self.server.close().detach();
    }
}
impl Harness {
    async fn new() -> Self {
        let web = Rc::new(Web::default());
        let seen = web.clone();
        let server = create_server(move |req, res| {
            res.on_error(|_| {});
            let host = req.header("host").unwrap_or_default().to_lowercase();
            let path = req.url();
            seen.requests.borrow_mut().push(format!("{host}{path}"));
            let handler = seen.sites.borrow().get(&host).and_then(|site| site.get(&path)).cloned();
            match handler {
                Some(handler) => handler(req, res),
                None => {
                    res.write_head(404, [("content-type", "text/plain")]).unwrap();
                    res.end_with("nope");
                }
            }
        });
        server.listen((0, "127.0.0.1")).await.unwrap();
        Self { web, server }
    }
    fn site<const N: usize>(&self, host: &str, pages: [(&str, Handler); N]) {
        let pages = pages.into_iter().map(|(path, handler)| (path.to_owned(), handler)).collect();
        self.web.sites.borrow_mut().insert(host.to_owned(), pages);
    }
    fn page(&self, host: &str, path: &str, handler: Handler) {
        self.web.sites.borrow_mut().entry(host.to_owned()).or_default().insert(path.to_owned(), handler);
    }
    fn resolves(&self, host: &str, addresses: &[(&str, u8)]) {
        let addresses = addresses.iter().map(|(address, family)| LookupAddress { address: (*address).to_owned(), family: *family }).collect();
        self.web.dns.borrow_mut().insert(host.to_owned(), addresses);
    }
    fn options(&self) -> FetchFaviconOptions {
        let web = self.web.clone();
        FetchFaviconOptions {
            unsafe_test_server: Some(UnsafeTestServer { port: self.server.port() }),
            lookup: Some(Rc::new(move |hostname| {
                let web = web.clone();
                Box::pin(async move {
                    web.lookups.borrow_mut().push(hostname.clone());
                    let answer = web.dns.borrow().get(&hostname).cloned();
                    let answer = answer.unwrap_or_else(|| vec![LookupAddress { address: "93.184.216.34".to_owned(), family: 4 }]);
                    if answer.is_empty() { Err(Error::new("ENOTFOUND").with_code("ENOTFOUND")) } else { Ok(answer) }
                })
            })),
            ..Default::default()
        }
    }
    fn requests(&self) -> Vec<String> {
        self.web.requests.borrow().clone()
    }
    fn requested(&self, target: &str) -> bool {
        self.web.requests.borrow().iter().any(|request| request == target)
    }
    /// The content type of the icon a fetch with the default options finds.
    async fn fetched(&self, domain: &str) -> RepoIconStoredType {
        fetch_favicon(domain, self.options()).await.unwrap().content_type
    }
    /// The message a fetch with `options` fails with, with `code`.
    async fn fails(&self, domain: &str, options: FetchFaviconOptions, code: FaviconErrorCode) -> String {
        let error = fetch_favicon(domain, options).await.unwrap_err();
        let error = error.downcast_ref::<FaviconError>().unwrap_or_else(|| panic!("{error}"));
        assert_eq!(error.code, code, "{}", error.message);
        error.message.clone()
    }
}

fn html(body: impl Into<String>) -> Handler {
    let body = body.into();
    Rc::new(move |_, res| {
        res.write_head(200, [("content-type", "text/html")]).unwrap();
        res.end_with(body.as_str());
    })
}
fn typed(data: impl AsRef<[u8]>, content_type: &'static str) -> Handler {
    let data = data.as_ref().to_vec();
    Rc::new(move |_, res| {
        res.write_head(200, [("content-type", content_type)]).unwrap();
        res.end_with(data.clone());
    })
}
fn bytes(data: impl AsRef<[u8]>) -> Handler {
    typed(data, "application/octet-stream")
}
fn status(code: i64, body: &'static str) -> Handler {
    Rc::new(move |_, res| {
        res.write_head(code, ()).unwrap();
        res.end_with(body);
    })
}
fn redirect(location: &'static str, status: i64) -> Handler {
    Rc::new(move |_, res| {
        res.write_head(status, [("location", location)]).unwrap();
        res.end();
    })
}

/// fetchFavicon picks the best icon and reports its sniffed type
#[rt::test]
async fn picks_the_best_icon_and_reports_its_sniffed_type() {
    let h = Harness::new().await;
    let page = r#"<head>
      <link rel="icon" href="/fav-16.png" sizes="16x16">
      <link rel="apple-touch-icon" href="/touch.png" sizes="180x180">
      <link rel="icon" type="image/svg+xml" href="/logo.svg">
    </head>"#;
    // Declared as PNG; the sniff decides.
    h.site("site.test", [("/", html(page)), ("/logo.svg", typed(SVG, "image/png")), ("/touch.png", typed(PNG, "image/png"))]);
    let icon = fetch_favicon("https://site.test/some/page", h.options()).await.unwrap();
    assert_eq!(icon.domain, "site.test");
    assert_eq!(icon.content_type, RepoIconStoredType::Svg);
    assert_eq!(icon.bytes, SVG.as_bytes());
    assert_eq!(h.requests(), ["site.test/", "site.test/logo.svg"]);
}

/// fetchFavicon falls back to /favicon.ico
#[rt::test]
async fn falls_back_to_favicon_ico() {
    let h = Harness::new().await;
    h.site("site.test", [("/", html("<html><head><title>no icons</title></head></html>")), ("/favicon.ico", bytes(ICO))]);
    assert_eq!(h.fetched("site.test").await, RepoIconStoredType::Ico);
    assert_eq!(h.requests(), ["site.test/", "site.test/favicon.ico"]);
}

/// fetchFavicon uses a data: icon without fetching it
#[rt::test]
async fn uses_a_data_icon_without_fetching_it() {
    let h = Harness::new().await;
    h.site("site.test", [("/", html(format!(r#"<link rel="icon" href="data:image/png;base64,{}">"#, base64::encode(PNG))))]);
    let icon = fetch_favicon("site.test", h.options()).await.unwrap();
    assert_eq!((icon.content_type, icon.bytes.as_slice()), (RepoIconStoredType::Png, PNG));
    assert_eq!(h.requests(), ["site.test/"]);
}

/// fetchFavicon still tries /favicon.ico when the homepage answers non-2xx
#[rt::test]
async fn still_tries_favicon_ico_when_the_homepage_is_non_2xx() {
    let h = Harness::new().await;
    h.site("site.test", [("/", status(403, "<html>blocked bot</html>")), ("/favicon.ico", bytes(ICO))]);
    assert_eq!(h.fetched("site.test").await, RepoIconStoredType::Ico);

    h.site("site.test", [("/", status(503, "secret body"))]);
    let message = h.fails("site.test", h.options(), FaviconErrorCode::FaviconUnreachable).await;
    assert_eq!(message, "Couldn't reach site.test: it answered HTTP 503.");
}

/// fetchFavicon follows a redirect to another host, re-guarding it
#[rt::test]
async fn follows_a_redirect_to_another_host() {
    let h = Harness::new().await;
    h.site("site.test", [("/", redirect("http://www.other.test/landing", 301))]);
    h.site("www.other.test", [("/landing", html(r#"<link rel="icon" href="img/icon.png">"#)), ("/img/icon.png", bytes(PNG))]);
    let icon = fetch_favicon("site.test", h.options()).await.unwrap();
    assert_eq!(icon.domain, "site.test");
    assert_eq!(icon.content_type, RepoIconStoredType::Png);
    assert_eq!(h.requests(), ["site.test/", "www.other.test/landing", "www.other.test/img/icon.png"]);
    assert_eq!(*h.web.lookups.borrow(), ["site.test", "www.other.test", "www.other.test"], "every hop and fetch resolves once");
}

/// fetchFavicon refuses a redirect to a private or local address
#[rt::test]
async fn refuses_a_redirect_to_a_private_or_local_address() {
    let h = Harness::new().await;
    h.site("site.test", [("/", redirect("http://internal.test/", 302))]);
    h.resolves("internal.test", &[("10.0.0.7", 4)]);
    let message = h.fails("site.test", h.options(), FaviconErrorCode::FaviconBlocked).await;
    assert_eq!(message, "site.test points to a private or local address.");
    assert_eq!(h.requests(), ["site.test/"], "the private host is never contacted");

    for location in ["http://127.0.0.1/", "http://[::ffff:7f00:1]/", "http://localhost/", "http://metadata.google.internal/"] {
        h.site("site.test", [("/", redirect(location, 302))]);
        h.fails("site.test", h.options(), FaviconErrorCode::FaviconBlocked).await;
    }
}

/// fetchFavicon refuses a host when any DNS answer is private
#[rt::test]
async fn refuses_a_host_when_any_dns_answer_is_private() {
    let h = Harness::new().await;
    h.resolves("site.test", &[("93.184.216.34", 4), ("::ffff:192.168.1.10", 6)]);
    h.site("site.test", [("/", html("<p>hi</p>")), ("/favicon.ico", bytes(ICO))]);
    h.fails("site.test", h.options(), FaviconErrorCode::FaviconBlocked).await;
    assert!(h.requests().is_empty());
}

/// fetchFavicon skips icon candidates on blocked hosts and says so when nothing else works
#[rt::test]
async fn skips_candidates_on_blocked_hosts() {
    let h = Harness::new().await;
    h.resolves("evil.test", &[("169.254.169.254", 4)]);
    h.site("site.test", [("/", html(r#"<link rel="icon" href="http://evil.test/i.png"><link rel="icon" href="http://10.0.0.1/i.png">"#))]);
    h.fails("site.test", h.options(), FaviconErrorCode::FaviconBlocked).await;
    assert_eq!(h.requests(), ["site.test/", "site.test/favicon.ico"]);

    h.page("site.test", "/favicon.ico", bytes(ICO));
    assert_eq!(h.fetched("site.test").await, RepoIconStoredType::Ico);
}

/// fetchFavicon skips an oversized icon for the next candidate
#[rt::test]
async fn skips_an_oversized_icon_for_the_next_candidate() {
    let h = Harness::new().await;
    let mut huge = vec![0; REPO_ICON_MAX_BYTES + 1];
    huge[..PNG.len()].copy_from_slice(PNG);
    let huge = Rc::new(huge);
    let page = r#"<link rel="icon" href="/huge.svg"><link rel="apple-touch-icon" href="/declared.png"><link rel="icon" href="/ok.png">"#;
    // Streamed without a content-length: the cap cuts it off mid-body.
    let body = huge.clone();
    let streamed: Handler = Rc::new(move |_, res| {
        res.write_head(200, [("content-type", "image/png")]).unwrap();
        res.write(body[..REPO_ICON_MAX_BYTES / 2].to_vec());
        res.end_with(body[REPO_ICON_MAX_BYTES / 2..].to_vec());
    });
    // Declares its size: refused before reading.
    let declared: Handler = Rc::new(move |_, res| {
        res.write_head(200, [("content-length", huge.len())]).unwrap();
        res.end_with(huge.to_vec());
    });
    h.site("site.test", [("/", html(page)), ("/huge.svg", streamed), ("/declared.png", declared), ("/ok.png", bytes(PNG))]);
    let icon = fetch_favicon("site.test", h.options()).await.unwrap();
    assert_eq!(icon.bytes, PNG);
    assert_eq!(h.requests(), ["site.test/", "site.test/huge.svg", "site.test/declared.png", "site.test/ok.png"]);
}

/// fetchFavicon reads at most 1 MB of HTML
#[rt::test]
async fn reads_at_most_1_mb_of_html() {
    let h = Harness::new().await;
    let page: Handler = Rc::new(|_, res| {
        res.write_head(200, [("content-type", "text/html")]).unwrap();
        res.write(r#"<head><link rel="icon" href="/early.png">"#);
        res.write(format!("<!-- {} -->", "x".repeat(1024 * 1024)));
        res.end_with(r#"<link rel="icon" type="image/svg+xml" href="/late.svg"></head>"#);
    });
    h.site("site.test", [("/", page), ("/early.png", bytes(PNG)), ("/late.svg", bytes(SVG))]);
    assert_eq!(h.fetched("site.test").await, RepoIconStoredType::Png);
    assert!(!h.requested("site.test/late.svg"), "a link past the cap is never seen");
}

/// fetchFavicon rejects bytes that are not an image
#[rt::test]
async fn rejects_bytes_that_are_not_an_image() {
    let h = Harness::new().await;
    let fake = typed("<html>not an image</html>", "image/png");
    h.site("site.test", [("/", html(r#"<link rel="icon" href="/fake.png" type="image/png">"#)), ("/fake.png", fake)]);
    assert_eq!(h.fails("site.test", h.options(), FaviconErrorCode::FaviconNotFound).await, "No icon found on site.test.");
    assert_eq!(h.requests(), ["site.test/", "site.test/fake.png", "site.test/favicon.ico"]);
}

/// fetchFavicon makes at most 4 candidate fetches
#[rt::test]
async fn makes_at_most_4_candidate_fetches() {
    let h = Harness::new().await;
    let links: String = (1..=5).map(|n| format!(r#"<link rel="icon" href="/i{n}.png">"#)).collect();
    h.site("site.test", [("/", html(links)), ("/favicon.ico", bytes(ICO))]);
    h.fails("site.test", h.options(), FaviconErrorCode::FaviconNotFound).await;
    assert_eq!(h.requests(), ["site.test/", "site.test/i1.png", "site.test/i2.png", "site.test/i3.png", "site.test/i4.png"]);
}

/// fetchFavicon follows at most 3 redirects
#[rt::test]
async fn follows_at_most_3_redirects() {
    let h = Harness::new().await;
    h.site(
        "site.test",
        [
            ("/", redirect("/1", 302)),
            ("/1", redirect("/2", 302)),
            ("/2", redirect("/3", 302)),
            ("/3", html(r#"<link rel="icon" href="/i.png">"#)),
            ("/i.png", bytes(PNG)),
        ],
    );
    assert_eq!(h.fetched("site.test").await, RepoIconStoredType::Png);

    h.page("site.test", "/3", redirect("/4", 302));
    h.page("site.test", "/4", html("<p>too far</p>"));
    let message = h.fails("site.test", h.options(), FaviconErrorCode::FaviconUnreachable).await;
    assert!(re!("too many redirects").test(&message), "{message}");
    assert!(!h.requested("site.test/4"));
}

/// fetchFavicon reports an unresolvable host as unreachable
#[rt::test]
async fn reports_an_unresolvable_host_as_unreachable() {
    let h = Harness::new().await;
    h.resolves("gone.test", &[]);
    assert_eq!(h.fails("gone.test", h.options(), FaviconErrorCode::FaviconUnreachable).await, "Couldn't reach gone.test.");
}

/// fetchFavicon's deadline spans the whole operation
#[rt::test]
async fn the_deadline_spans_the_whole_operation() {
    let h = Harness::new().await;
    let deadline = AbortController::new();
    // The deadline passes while the icon is still being served.
    let passed = deadline.clone();
    let slow: Handler = Rc::new(move |_, res| {
        let passed = passed.clone();
        res.write_head(200, [("content-type", "image/png")]).unwrap();
        res.write_cb(PNG.to_vec(), move |_| passed.abort());
    });
    h.site("site.test", [("/", html(r#"<link rel="icon" href="/slow.png">"#)), ("/slow.png", slow), ("/favicon.ico", bytes(ICO))]);
    let options = FetchFaviconOptions { deadline: Some(deadline.signal()), ..h.options() };
    let message = h.fails("site.test", options, FaviconErrorCode::FaviconUnreachable).await;
    assert!(message.contains("took too long"), "{message}");
    assert!(!h.requested("site.test/favicon.ico"), "nothing more is tried after the deadline");

    let caller = AbortController::new();
    let gone = caller.clone();
    h.site("site.test", [("/", Rc::new(move |_, _| gone.abort()))]);
    let options = FetchFaviconOptions { signal: Some(caller.signal()), ..h.options() };
    h.fails("site.test", options, FaviconErrorCode::FaviconUnreachable).await;
}

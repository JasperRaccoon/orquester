//! Port of apps/daemon/src/agent-chat/visual-urls.test.ts
//!
//! Signed agent-page URLs (spec 2026-10-14 §2.2): minting, expiry, tampering.
use super::*;
use rt::url::Url;

const SESSION: &str = "s-1";
const PAGE: &str = "s-1-0f8fad5b-d9cb-469f-a165-70867728950e-html";
const NOW: i64 = 1_800_000_000_000;

fn query(path: &str) -> (String, String) {
    let params = Url::parse_with_base(path, "http://x").unwrap().search_params();
    (params.get("exp").unwrap_or("").to_string(), params.get("sig").unwrap_or("").to_string())
}

/// a minted URL names the page and expires at its advertised deadline, within 15 minutes
#[rt::test(paused)]
async fn a_minted_url_expires_at_its_deadline() {
    rt::time::mock_now(NOW);
    let signer = create_visual_url_signer();
    let minted = signer.mint(SESSION, PAGE);
    assert!(minted.path.starts_with(&format!("/api/agent-visuals/{SESSION}/{PAGE}?")));
    assert!(minted.expires_at > NOW && minted.expires_at <= NOW + 15 * 60_000);
    let (exp, sig) = query(&minted.path);
    assert_eq!(exp, minted.expires_at.to_string());
    assert!(signer.verify(SESSION, PAGE, Some(&exp), Some(&sig)));
    rt::time::mock_now(minted.expires_at);
    assert!(signer.verify(SESSION, PAGE, Some(&exp), Some(&sig)), "valid through its last millisecond");
    rt::time::mock_now(minted.expires_at + 1);
    assert!(!signer.verify(SESSION, PAGE, Some(&exp), Some(&sig)), "expired URLs are refused");
}

/// a tampered URL is refused: session, page, expiry and signature are all bound
#[test]
fn a_tampered_url_is_refused() {
    let signer = create_visual_url_signer();
    let (exp, sig) = query(&signer.mint(SESSION, PAGE).path);
    let sig = Some(sig.as_str());
    let verify = |session: &str, page: &str, exp: Option<&str>, sig: Option<&str>| signer.verify(session, page, exp, sig);
    assert!(verify(SESSION, PAGE, Some(&exp), sig));
    assert!(!verify("s-2", PAGE, Some(&exp), sig), "another session");
    assert!(!verify(SESSION, &PAGE.replace("0f8f", "1f8f"), Some(&exp), sig), "another page");
    assert!(!verify(SESSION, PAGE, Some(&(exp.parse::<i64>().unwrap() - 1).to_string()), sig), "another expiry");
    let given = sig.unwrap();
    let forged = format!("{}{}", &given[..given.len() - 1], if given.ends_with('A') { "B" } else { "A" });
    assert!(!verify(SESSION, PAGE, Some(&exp), Some(&forged)), "another signature");
    assert!(!verify(SESSION, PAGE, Some(&exp), Some("")));
    assert!(!verify(SESSION, PAGE, Some(&exp), None));
    // A repeated query parameter reaches `verify` as `None`: only one string counts.
    assert!(!verify(SESSION, PAGE, None, sig), "a repeated query parameter");
    assert!(!verify(SESSION, PAGE, Some("1e20"), sig));
    assert!(!create_visual_url_signer().verify(SESSION, PAGE, Some(&exp), sig), "another daemon's key");
}

/// a signature claiming more life than a minted URL has is refused
#[rt::test(paused)]
async fn a_signature_claiming_more_life_is_refused() {
    rt::time::mock_now(NOW + 60 * 60_000);
    let signer = create_visual_url_signer();
    // Minted "in the future": an expiry beyond now + lifetime never came from mint().
    let (exp, sig) = query(&signer.mint(SESSION, PAGE).path);
    rt::time::mock_now(NOW);
    assert!(!signer.verify(SESSION, PAGE, Some(&exp), Some(&sig)));
}

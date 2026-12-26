//! Port of apps/daemon/src/boxes/github/oidc.ts
//!
//! GitHub Actions OIDC tokens (spec §5 "Authentication", §11.2): macOS runners prove which dispatch they belong to with a JWT GitHub
//! signs for the job, so the control repo holds no secret.
//!
//! Where a runner sends it:
//! - Downloading `orq-agent`: `GET <daemonUrl>/api/boxes/agent/darwin-arm64` with `Authorization: GitHubOIDC <jwt>` and
//!   `X-Orq-Box-Id: <boxId>` ([`GITHUB_OIDC_AUTH_SCHEME`], [`BOX_ID_HEADER`], parsed by [`parse_github_oidc_authorization`]).
//! - Connecting: `orq-agent` with `ORQ_GITHUB_OIDC=1` requests its own JWT from the runner (`ACTIONS_ID_TOKEN_REQUEST_URL` +
//!   `&audience=<daemon origin>`, bearer `ACTIONS_ID_TOKEN_REQUEST_TOKEN`) for every connect and sends it in `hello` as
//!   `{ kind: "github-oidc", boxId, jwt }`.
//!
//! In both cases the audience is the daemon's origin (`https://host[:port]`, no path), and the daemon checks repository and run id
//! against the dispatch it recorded for the box (`StoredBox.provider_ref`).
use orq_boxes_1::boxes::contracts::VerifyGithubOidc;
use rt::Result;
use rt::url::Url;

pub const GITHUB_OIDC_ISSUER: &str = "https://token.actions.githubusercontent.com";
/// `Authorization: GitHubOIDC <jwt>` on box-authenticated HTTP routes.
pub const GITHUB_OIDC_AUTH_SCHEME: &str = "GitHubOIDC";
/// Names the box a GitHub OIDC request is for (the JWT itself only names the run).
pub const BOX_ID_HEADER: &str = "X-Orq-Box-Id";

/// Clock skew tolerated on exp/nbf/iat.
const CLOCK_SKEW_SECONDS: i64 = 60;
/// How long fetched signing keys are trusted before they are fetched again.
const JWKS_TTL_MS: i64 = 60 * 60 * 1000;
/// An unknown `kid` refetches the keys (GitHub rotates them), at most this often.
const JWKS_MIN_REFETCH_MS: i64 = 60 * 1000;
const FETCH_TIMEOUT_MS: i64 = 15_000;

/// What [`parse_github_oidc_authorization`] reads. Not `Debug`: the JWT is a credential.
#[derive(Clone, PartialEq, Eq)]
pub struct GithubOidcAuthorization {
    pub jwt: String,
    pub box_id: String,
}

/// The JWT and box id from `Authorization: GitHubOIDC <jwt>` + `X-Orq-Box-Id`; `None` when the scheme differs.
pub fn parse_github_oidc_authorization(authorization: Option<&str>, box_id_header: Option<&str>) -> Option<GithubOidcAuthorization> {
    todo!()
}

/// The daemon origin used as audience, from a daemon URL that may carry a base path. Fails on a malformed URL.
pub fn github_oidc_audience(daemon_url: &str) -> Result<String> {
    Ok(Url::parse(daemon_url)?.origin())
}

/// Options of [`create_github_oidc_verifier`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GithubOidcVerifierOptions {
    /// Default [`GITHUB_OIDC_ISSUER`].
    pub issuer: Option<String>,
}

/// A [`VerifyGithubOidc`] with its own signing-key cache (discovery → JWKS, cached for an hour, refetched early when a token names an
/// unknown key). Failure messages never quote the token. It fetches through the global `rt::fetch`; `Err` only once its signal aborted.
pub fn create_github_oidc_verifier(options: GithubOidcVerifierOptions) -> VerifyGithubOidc {
    todo!()
}

thread_local! {
    static DAEMON_VERIFIER: VerifyGithubOidc = create_github_oidc_verifier(GithubOidcVerifierOptions::default());
}

/// The daemon-wide verifier (one key cache), TS's `verifyGithubOidc` constant.
pub fn verify_github_oidc() -> VerifyGithubOidc {
    DAEMON_VERIFIER.with(Clone::clone)
}

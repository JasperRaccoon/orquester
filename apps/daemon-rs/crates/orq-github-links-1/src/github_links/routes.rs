//! Port of apps/daemon/src/github-links/routes.ts
use super::service::{GitHubLinkPreviewError, GitHubLinkPreviews};
use fastify::{Fastify, Payload};
use orq_api_5::api_pkg::{
    ForgeLink, GitHubLinkPreviewError as GitHubLinkPreviewErrorBody, GitHubLinkPreviewErrorCode, GitHubLinkPreviewResponse, github_link_routes,
    github_preview_target, parse_git_hub_link,
};
use rt::str16;
use std::rc::Rc;

/// What [`register_git_hub_link_routes`] needs.
#[derive(Clone)]
pub struct GitHubLinkRoutesDeps {
    /// The one shared service: both transports register against the same instance.
    pub service: Rc<dyn GitHubLinkPreviews>,
}

/// In UTF-16 units.
const URL_MAX: usize = 4096;
/// In UTF-16 units.
const PROJECT_PATH_MAX: usize = 4096;

/// `GET /api/github/link-preview?url=&projectPath=` (contracts in `api_pkg::forge_links`). Both transports; the bearer hook gates it on
/// HTTP like every `/api` route. The URL is re-parsed here with the UI's own parser, so the only GitHub reads a client can cause are the
/// PR, issue or commit a GitHub link names. Refusals are `{ code, message, retryAfterMs? }`; a 429 also carries `Retry-After`.
pub fn register_git_hub_link_routes(app: &Fastify, deps: GitHubLinkRoutesDeps) {
    let service = deps.service;
    app.get(github_link_routes::PREVIEW, move |request, reply| {
        let service = service.clone();
        async move {
            let query = request.query();
            let url = query.get("url").filter(|url| str16::len(url) <= URL_MAX).unwrap_or("");
            let Some(target) = parse_git_hub_link(url).and_then(|link| github_preview_target(&ForgeLink::GitHub(link))) else {
                return reply.code(400).send_json(&GitHubLinkPreviewErrorBody {
                    code: GitHubLinkPreviewErrorCode::InvalidLink,
                    message: "Only GitHub pull request, issue and commit links have a preview.".into(),
                    retry_after_ms: None,
                });
            };
            let project_path = query.get("projectPath").filter(|path| !path.is_empty() && str16::len(path) <= PROJECT_PATH_MAX);
            let error = match service.preview(&target, project_path).await {
                Ok(preview) => return Ok(Payload::json(&GitHubLinkPreviewResponse { preview })),
                Err(error) => error,
            };
            let refusal = error
                .downcast_ref::<GitHubLinkPreviewError>()
                .cloned()
                .unwrap_or_else(|| GitHubLinkPreviewError::new(GitHubLinkPreviewErrorCode::Upstream, "GitHub could not be read.", None));
            let GitHubLinkPreviewError { code, message, retry_after_ms, status } = refusal;
            if let Some(wait) = retry_after_ms {
                reply.header("retry-after", (wait as f64 / 1000.0).ceil().to_string());
            }
            reply.code(status).send_json(&GitHubLinkPreviewErrorBody { code, message, retry_after_ms })
        }
    });
}

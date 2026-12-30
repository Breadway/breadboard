//! GitHub App client: user sign-in, installation tokens, repository listing,
//! and the issue/PR REST calls the sync engine needs.
//!
//! Sync uses a short-lived installation token, never a user's personal OAuth
//! token. Tokens are cached in memory until shortly before expiry.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use anyhow::{anyhow, Context};
use jsonwebtoken::{encode, Algorithm, EncodingKey, Header};
use serde::{Deserialize, Serialize};

use crate::config::GitHubConfig;
use crate::forgejo::{RemoteComment, RemoteIssue, RemoteIssuePatch, RemoteLabel, RemoteUser};

#[derive(Clone)]
pub struct GitHubApp {
    http: reqwest::Client,
    cfg: GitHubConfig,
    key: Option<Arc<EncodingKey>>,
    tokens: Arc<Mutex<HashMap<i64, CachedToken>>>,
}

#[derive(Debug, Clone)]
struct CachedToken {
    token: String,
    expires_at: i64,
}

#[derive(Debug, Deserialize)]
struct TokenResponse {
    access_token: String,
}

#[derive(Debug, Deserialize)]
struct InstallationTokenResponse {
    token: String,
    #[serde(default)]
    expires_at: Option<String>,
    #[serde(default)]
    expires_in: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct GhUser {
    pub id: i64,
    pub login: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub avatar_url: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct GhInstallation {
    pub id: i64,
    pub account: GhAccountView,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GhAccountView {
    pub id: i64,
    pub login: String,
    #[serde(default, rename = "type")]
    pub kind: String,
}

#[derive(Debug, Deserialize)]
pub struct GhRepo {
    pub full_name: String,
    #[serde(default)]
    pub private: bool,
}

#[derive(Debug, Deserialize)]
struct GhRepoList {
    #[serde(default)]
    repositories: Vec<GhRepo>,
}

#[derive(Debug, Deserialize)]
struct GhLabel {
    id: i64,
    name: String,
}

#[derive(Debug, Deserialize)]
struct GhAssignee {
    id: i64,
    login: String,
    #[serde(default)]
    avatar_url: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GhMilestone {
    title: String,
}

#[derive(Debug, Deserialize)]
struct GhPullStub {
    #[serde(default)]
    merged_at: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GhIssue {
    number: i64,
    title: String,
    #[serde(default)]
    body: Option<String>,
    state: String,
    #[serde(default)]
    labels: Vec<GhLabel>,
    #[serde(default)]
    assignees: Vec<GhAssignee>,
    #[serde(default)]
    milestone: Option<GhMilestone>,
    #[serde(default)]
    user: Option<GhAssignee>,
    #[serde(default)]
    pull_request: Option<GhPullStub>,
    #[serde(default)]
    html_url: Option<String>,
    created_at: String,
    updated_at: String,
}

#[derive(Debug, Deserialize)]
struct GhComment {
    id: i64,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    user: Option<GhAssignee>,
    created_at: String,
    updated_at: String,
}

#[derive(Debug, Deserialize)]
struct GhPullDetail {
    #[serde(default)]
    merged: bool,
    #[serde(default)]
    head: Option<GhHeadRef>,
}

#[derive(Debug, Deserialize)]
struct GhHeadRef {
    #[serde(default)]
    sha: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GhReview {
    #[serde(default)]
    state: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GhCheckRun {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    conclusion: Option<String>,
    #[serde(default)]
    html_url: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GhCheckRunsResponse {
    #[serde(default)]
    check_runs: Vec<GhCheckRun>,
}

#[derive(Debug, Deserialize)]
struct GhLabelCreated {
    id: i64,
}

#[derive(Debug, Serialize)]
struct AppClaims {
    iat: i64,
    exp: i64,
    iss: String,
}

impl GitHubApp {
    pub fn new(http: reqwest::Client, cfg: &GitHubConfig) -> anyhow::Result<Self> {
        let key = if cfg.is_configured() {
            let pem = cfg.private_key()?;
            Some(Arc::new(
                EncodingKey::from_rsa_pem(pem.as_bytes())
                    .map_err(|e| anyhow!("github private key is not valid PEM: {e}"))?,
            ))
        } else {
            None
        };
        Ok(Self {
            http,
            cfg: cfg.clone(),
            key,
            tokens: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    pub fn is_configured(&self) -> bool {
        self.key.is_some() && self.cfg.is_configured()
    }

    pub fn client_id(&self) -> &str {
        &self.cfg.client_id
    }

    pub fn client_secret(&self) -> &str {
        &self.cfg.client_secret
    }

    pub fn webhook_secret(&self) -> &str {
        &self.cfg.webhook_secret
    }

    pub fn app_slug(&self) -> &str {
        &self.cfg.app_slug
    }

    pub fn api(&self) -> &str {
        self.cfg.api_url.trim_end_matches('/')
    }

    pub fn web(&self) -> &str {
        self.cfg.web_url.trim_end_matches('/')
    }

    fn app_jwt(&self) -> anyhow::Result<String> {
        let key = self
            .key
            .as_ref()
            .ok_or_else(|| anyhow!("GitHub App is not configured"))?;
        let now = chrono::Utc::now().timestamp();
        let claims = AppClaims {
            iat: now - 60,
            exp: now + 9 * 60,
            iss: self.cfg.app_id.clone(),
        };
        encode(&Header::new(Algorithm::RS256), &claims, key).context("signing GitHub App JWT")
    }

    fn req(&self, method: reqwest::Method, url: String) -> reqwest::RequestBuilder {
        self.http
            .request(method, url)
            .header("accept", "application/vnd.github+json")
            .header("x-github-api-version", "2022-11-28")
            .header(
                "user-agent",
                concat!("breadboard-server/", env!("CARGO_PKG_VERSION")),
            )
    }

    async fn json<T: serde::de::DeserializeOwned>(
        &self,
        rb: reqwest::RequestBuilder,
    ) -> anyhow::Result<T> {
        let resp = tokio::time::timeout(std::time::Duration::from_secs(20), rb.send())
            .await
            .context("github request timed out")?
            .context("github request failed")?;
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(anyhow!("github {status}: {body}"));
        }
        if body.trim().is_empty() {
            return serde_json::from_str("null").context("decoding empty github response");
        }
        serde_json::from_str(&body).with_context(|| format!("decoding github response: {body}"))
    }

    /// Decode a token response without ever putting the body in an error. Token
    /// endpoints return live credentials; a decoding failure must not leak them
    /// into the logs.
    async fn json_secret<T: serde::de::DeserializeOwned>(
        &self,
        rb: reqwest::RequestBuilder,
    ) -> anyhow::Result<T> {
        let resp = tokio::time::timeout(std::time::Duration::from_secs(20), rb.send())
            .await
            .context("github token request timed out")?
            .context("github token request failed")?;
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(anyhow!("github token endpoint returned {status}"));
        }
        serde_json::from_str(&body).context("decoding github token response")
    }

    /// Exchange an OAuth authorization code for a user access token. The token
    /// is used only to read the profile; it is not stored.
    pub async fn exchange_code(&self, code: &str, redirect_uri: &str) -> anyhow::Result<String> {
        let resp: TokenResponse = self
            .json_secret(
                self.req(
                    reqwest::Method::POST,
                    format!("{}/login/oauth/access_token", self.web()),
                )
                .json(&serde_json::json!({
                    "client_id": self.cfg.client_id,
                    "client_secret": self.cfg.client_secret,
                    "code": code,
                    "redirect_uri": redirect_uri,
                })),
            )
            .await?;
        Ok(resp.access_token)
    }

    pub async fn current_user(&self, token: &str) -> anyhow::Result<GhUser> {
        self.json(
            self.req(reqwest::Method::GET, format!("{}/user", self.api()))
                .bearer_auth(token),
        )
        .await
    }

    pub async fn get_installation(&self, installation_id: i64) -> anyhow::Result<GhInstallation> {
        let jwt = self.app_jwt()?;
        self.json(
            self.req(
                reqwest::Method::GET,
                format!("{}/app/installations/{installation_id}", self.api()),
            )
            .bearer_auth(jwt),
        )
        .await
    }

    pub async fn installation_token(&self, installation_id: i64) -> anyhow::Result<String> {
        let now = chrono::Utc::now().timestamp();
        if let Ok(tokens) = self.tokens.lock() {
            if let Some(cached) = tokens.get(&installation_id) {
                if cached.expires_at > now + 60 {
                    return Ok(cached.token.clone());
                }
            }
        }
        let jwt = self.app_jwt()?;
        let resp: InstallationTokenResponse = self
            .json_secret(
                self.req(
                    reqwest::Method::POST,
                    format!(
                        "{}/app/installations/{installation_id}/access_tokens",
                        self.api()
                    ),
                )
                .bearer_auth(jwt),
            )
            .await?;
        let expires_at = resp
            .expires_at
            .as_deref()
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
            .map(|d| d.timestamp())
            .or_else(|| resp.expires_in.map(|seconds| now + seconds))
            .unwrap_or(now + 3600);
        if let Ok(mut tokens) = self.tokens.lock() {
            tokens.insert(
                installation_id,
                CachedToken {
                    token: resp.token.clone(),
                    expires_at,
                },
            );
        }
        Ok(resp.token)
    }

    pub async fn installation_repos(&self, installation_id: i64) -> anyhow::Result<Vec<GhRepo>> {
        let token = self.installation_token(installation_id).await?;
        let out: GhRepoList = self
            .json(
                self.req(
                    reqwest::Method::GET,
                    format!("{}/installation/repositories?per_page=100", self.api()),
                )
                .bearer_auth(token),
            )
            .await?;
        Ok(out.repositories)
    }

    fn issue_url(&self, owner: &str, repo: &str) -> String {
        format!("{}/repos/{owner}/{repo}/issues", self.api())
    }

    fn with_token(&self, rb: reqwest::RequestBuilder, token: &str) -> reqwest::RequestBuilder {
        rb.bearer_auth(token)
    }

    fn map_issue(&self, issue: GhIssue, merged: bool, head_sha: Option<String>) -> RemoteIssue {
        let is_pr = issue.pull_request.is_some();
        RemoteIssue {
            number: issue.number,
            title: issue.title,
            body: issue.body.unwrap_or_default(),
            state: issue.state,
            labels: issue
                .labels
                .into_iter()
                .map(|l| RemoteLabel {
                    id: l.id,
                    name: l.name,
                })
                .collect(),
            assignees: Some(
                issue
                    .assignees
                    .into_iter()
                    .map(map_user)
                    .collect::<Vec<_>>(),
            ),
            milestone: issue
                .milestone
                .map(|m| crate::forgejo::RemoteMilestone { title: m.title }),
            user: issue.user.map(map_user),
            pull_request: if is_pr {
                Some(crate::forgejo::RemotePullRequestStub { merged })
            } else {
                None
            },
            head_sha,
            html_url: issue.html_url,
            created_at: issue.created_at,
            updated_at: issue.updated_at,
        }
    }

    /// Issues and PRs updated since `since`, all states, paginated.
    pub async fn issues_since(
        &self,
        installation_id: i64,
        owner: &str,
        repo: &str,
        since: Option<&str>,
    ) -> anyhow::Result<Vec<RemoteIssue>> {
        let token = self.installation_token(installation_id).await?;
        let mut out = Vec::new();
        for page in 1..=50u32 {
            let mut url = format!(
                "{}?state=all&per_page=100&page={page}",
                self.issue_url(owner, repo)
            );
            if let Some(s) = since {
                url.push_str(&format!("&since={}", urlencoding::encode(s)));
            }
            let batch: Vec<GhIssue> = self
                .json(self.with_token(self.req(reqwest::Method::GET, url), &token))
                .await?;
            let n = batch.len();
            for issue in batch {
                let (merged, head_sha) = if issue.pull_request.is_some() {
                    // PR detail carries merged + head SHA (BB-366 §4); the
                    // issues list alone has neither for open PRs.
                    self.pr_detail_or_stub(installation_id, owner, repo, issue.number, issue.pull_request.as_ref().is_some_and(|pr| pr.merged_at.is_some()))
                        .await
                } else {
                    (false, None)
                };
                out.push(self.map_issue(issue, merged, head_sha));
            }
            if n < 100 {
                break;
            }
        }
        Ok(out)
    }

    /// Full issues-and-PRs snapshot (all states), paginated, for reconcile
    /// deletion detection. Returns `(issues, complete)`; `complete` is false
    /// when the page cap was hit and absence therefore proves nothing.
    pub async fn issues_snapshot(
        &self,
        installation_id: i64,
        owner: &str,
        repo: &str,
    ) -> anyhow::Result<(Vec<RemoteIssue>, bool)> {
        const MAX_PAGES: u32 = 50;
        let token = self.installation_token(installation_id).await?;
        let mut out = Vec::new();
        for page in 1..=MAX_PAGES {
            let url = format!(
                "{}?state=all&per_page=100&page={page}",
                self.issue_url(owner, repo)
            );
            let batch: Vec<GhIssue> = self
                .json(self.with_token(self.req(reqwest::Method::GET, url), &token))
                .await?;
            let n = batch.len();
            for issue in batch {
                let (merged, head_sha) = if issue.pull_request.is_some() {
                    // PR detail carries merged + head SHA (BB-366 §4); the
                    // issues list alone has neither for open PRs.
                    self.pr_detail_or_stub(installation_id, owner, repo, issue.number, issue.pull_request.as_ref().is_some_and(|pr| pr.merged_at.is_some()))
                        .await
                } else {
                    (false, None)
                };
                out.push(self.map_issue(issue, merged, head_sha));
            }
            if n < 100 {
                return Ok((out, true));
            }
        }
        Ok((out, false))
    }

    /// Pull detail with list-stub fallback: a failed detail fetch keeps the
    /// list payload's `merged_at` verdict (never silently unmerged) and
    /// only loses the head SHA (BB-366 review).
    async fn pr_detail_or_stub(
        &self,
        installation_id: i64,
        owner: &str,
        repo: &str,
        number: i64,
        stub_merged: bool,
    ) -> (bool, Option<String>) {
        match self.pull_detail(installation_id, owner, repo, number).await {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(%owner, %repo, number, error = %e, "pull detail fetch failed; falling back to list stub");
                (stub_merged, None)
            }
        }
    }

    /// `(merged, head_sha)` for one PR (BB-366 §4): the issues list carries
    /// neither for open PRs.
    async fn pull_detail(
        &self,
        installation_id: i64,
        owner: &str,
        repo: &str,
        number: i64,
    ) -> anyhow::Result<(bool, Option<String>)> {
        let token = self.installation_token(installation_id).await?;
        let detail: GhPullDetail = self
            .json(self.with_token(
                self.req(
                    reqwest::Method::GET,
                    format!("{}/repos/{owner}/{repo}/pulls/{number}", self.api()),
                ),
                &token,
            ))
            .await?;
        let head_sha = detail.head.and_then(|h| h.sha);
        Ok((detail.merged, head_sha))
    }

    /// Issues updated since `since` with a conditional first page (BB-366
    /// §3): returns `(issues, etag, not_modified)`. A 304 on page one means
    /// nothing changed since `if_none_match` was stored.
    pub async fn issues_since_conditional(
        &self,
        installation_id: i64,
        owner: &str,
        repo: &str,
        since: Option<&str>,
        if_none_match: Option<&str>,
    ) -> anyhow::Result<(Vec<RemoteIssue>, Option<String>, bool)> {
        let token = self.installation_token(installation_id).await?;
        let mut out = Vec::new();
        let mut etag: Option<String> = None;
        for page in 1..=50u32 {
            let mut url = format!(
                "{}?state=all&per_page=100&page={page}",
                self.issue_url(owner, repo)
            );
            if let Some(s) = since {
                url.push_str(&format!("&since={}", urlencoding::encode(s)));
            }
            let mut rb = self.with_token(self.req(reqwest::Method::GET, url), &token);
            if page == 1 {
                if let Some(et) = if_none_match {
                    rb = rb.header("if-none-match", et.to_string());
                }
            }
            let resp = tokio::time::timeout(std::time::Duration::from_secs(20), rb.send())
                .await
                .context("github request timed out")?
                .context("github request failed")?;
            let status = resp.status();
            if status == reqwest::StatusCode::NOT_MODIFIED {
                return Ok((Vec::new(), if_none_match.map(str::to_string), true));
            }
            if page == 1 {
                etag = resp
                    .headers()
                    .get("etag")
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string);
            }
            let body = resp.text().await.unwrap_or_default();
            if !status.is_success() {
                // Status only: bodies on token-authenticated calls must
                // never land in errors/logs (see `json_secret`).
                return Err(anyhow!("github {status}"));
            }
            let batch: Vec<GhIssue> = serde_json::from_str(&body)
                .with_context(|| format!("decoding github issues: {body}"))?;
            let n = batch.len();
            for issue in batch {
                let (merged, head_sha) = if issue.pull_request.is_some() {
                    self.pr_detail_or_stub(installation_id, owner, repo, issue.number, issue.pull_request.as_ref().is_some_and(|pr| pr.merged_at.is_some()))
                        .await
                } else {
                    (false, None)
                };
                out.push(self.map_issue(issue, merged, head_sha));
            }
            if n < 100 {
                break;
            }
        }
        Ok((out, etag, false))
    }

    /// Check runs for one commit SHA (BB-366 §4, read-only).
    pub async fn check_runs_for_ref(
        &self,
        installation_id: i64,
        owner: &str,
        repo: &str,
        sha: &str,
    ) -> anyhow::Result<Vec<breadboard_core::CheckRun>> {
        let token = self.installation_token(installation_id).await?;
        let rsp: GhCheckRunsResponse = self
            .json(self.with_token(
                self.req(
                    reqwest::Method::GET,
                    format!(
                        "{}/repos/{owner}/{repo}/commits/{sha}/check-runs?per_page=100",
                        self.api()
                    ),
                ),
                &token,
            ))
            .await?;
        Ok(rsp.check_runs
            .into_iter()
            .map(|c| breadboard_core::CheckRun {
                name: c.name.unwrap_or_default(),
                status: c.status.unwrap_or_else(|| "completed".into()),
                conclusion: c.conclusion,
                url: c.html_url,
            })
            .collect())
    }

    /// Latest review decision for a PR, folded to breadboard wording
    /// (BB-366 §4): `approved` | `changes_requested` | `commented` | `pending`.
    pub async fn pull_review_decision(
        &self,
        installation_id: i64,
        owner: &str,
        repo: &str,
        number: i64,
    ) -> anyhow::Result<Option<String>> {
        let token = self.installation_token(installation_id).await?;
        let reviews: Vec<GhReview> = self
            .json(self.with_token(
                self.req(
                    reqwest::Method::GET,
                    format!(
                        "{}/repos/{owner}/{repo}/pulls/{number}/reviews?per_page=100",
                        self.api()
                    ),
                ),
                &token,
            ))
            .await?;
        Ok(fold_review_decision(&reviews))
    }

    pub async fn get_issue(
        &self,
        installation_id: i64,
        owner: &str,
        repo: &str,
        number: i64,
    ) -> anyhow::Result<RemoteIssue> {
        let token = self.installation_token(installation_id).await?;
        let issue: GhIssue = self
            .json(self.with_token(
                self.req(
                    reqwest::Method::GET,
                    format!("{}/{number}", self.issue_url(owner, repo)),
                ),
                &token,
            ))
            .await?;
        let (merged, head_sha) = if issue.pull_request.is_some() {
            self.pr_detail_or_stub(installation_id, owner, repo, number, issue.pull_request.as_ref().is_some_and(|pr| pr.merged_at.is_some()))
                .await
        } else {
            (false, None)
        };
        Ok(self.map_issue(issue, merged, head_sha))
    }

    /// See [`crate::forgejo::Forgejo::issue_is_gone`].
    pub async fn issue_is_gone(
        &self,
        installation_id: i64,
        owner: &str,
        repo: &str,
        number: i64,
        current_name: &str,
    ) -> anyhow::Result<bool> {
        let token = self.installation_token(installation_id).await?;
        let url = format!("{}/{number}", self.issue_url(owner, repo));
        let request = self.with_token(self.req(reqwest::Method::GET, url), &token);
        crate::forgejo::issue_is_gone(request, current_name, number).await
    }

    pub async fn repo_info(
        &self,
        installation_id: i64,
        owner: &str,
        repo: &str,
    ) -> anyhow::Result<crate::forgejo::RemoteRepoInfo> {
        let token = self.installation_token(installation_id).await?;
        let url = format!("{}/repos/{owner}/{repo}", self.api());
        self.json(self.with_token(self.req(reqwest::Method::GET, url), &token))
            .await
    }

    pub async fn find_import_issue(
        &self,
        installation_id: i64,
        owner: &str,
        repo: &str,
        marker: &str,
    ) -> anyhow::Result<Option<RemoteIssue>> {
        let token = self.installation_token(installation_id).await?;
        let issues: Vec<GhIssue> = self
            .json(self.with_token(
                self.req(
                    reqwest::Method::GET,
                    format!(
                        "{}?state=all&per_page=100&page=1",
                        self.issue_url(owner, repo)
                    ),
                ),
                &token,
            ))
            .await?;
        Ok(issues
            .into_iter()
            .find(|issue| issue.body.as_deref().is_some_and(|b| b.contains(marker)))
            .map(|issue| {
                let merged = issue
                    .pull_request
                    .as_ref()
                    .is_some_and(|p| p.merged_at.is_some());
                self.map_issue(issue, merged, None)
            }))
    }

    pub async fn issue_comments(
        &self,
        installation_id: i64,
        owner: &str,
        repo: &str,
        number: i64,
    ) -> anyhow::Result<Vec<RemoteComment>> {
        let token = self.installation_token(installation_id).await?;
        let mut out = Vec::new();
        for page in 1..=50u32 {
            let comments: Vec<GhComment> = self
                .json(self.with_token(
                    self.req(
                        reqwest::Method::GET,
                        format!(
                            "{}/{number}/comments?per_page=100&page={page}",
                            self.issue_url(owner, repo)
                        ),
                    ),
                    &token,
                ))
                .await?;
            let n = comments.len();
            out.extend(comments.into_iter().map(|c| RemoteComment {
                id: c.id,
                body: c.body.unwrap_or_default(),
                user: c.user.map(map_user),
                created_at: c.created_at,
                updated_at: c.updated_at,
            }));
            if n < 100 {
                break;
            }
        }
        Ok(out)
    }

    pub async fn patch_issue(
        &self,
        installation_id: i64,
        owner: &str,
        repo: &str,
        number: i64,
        patch: RemoteIssuePatch<'_>,
    ) -> anyhow::Result<()> {
        if patch.is_empty() {
            return Ok(());
        }
        let token = self.installation_token(installation_id).await?;
        let mut payload = serde_json::Map::new();
        if let Some(t) = patch.title {
            payload.insert("title".into(), t.into());
        }
        if let Some(b) = patch.body {
            payload.insert("body".into(), b.into());
        }
        if let Some(s) = patch.state {
            payload.insert("state".into(), s.into());
        }
        if let Some(a) = patch.assignees {
            payload.insert("assignees".into(), serde_json::json!(a));
        }
        let _: serde_json::Value = self
            .json(
                self.with_token(
                    self.req(
                        reqwest::Method::PATCH,
                        format!("{}/{number}", self.issue_url(owner, repo)),
                    )
                    .json(&serde_json::Value::Object(payload)),
                    &token,
                ),
            )
            .await?;
        Ok(())
    }

    pub async fn replace_labels(
        &self,
        installation_id: i64,
        owner: &str,
        repo: &str,
        number: i64,
        names: &[String],
    ) -> anyhow::Result<()> {
        let token = self.installation_token(installation_id).await?;
        let existing: Vec<GhLabel> = self
            .json(self.with_token(
                self.req(
                    reqwest::Method::GET,
                    format!("{}/labels?per_page=100", self.issue_url(owner, repo)),
                ),
                &token,
            ))
            .await?;
        let mut ids = Vec::new();
        for name in names {
            if let Some(l) = existing.iter().find(|l| l.name.eq_ignore_ascii_case(name)) {
                ids.push(l.id);
            } else {
                let created: GhLabelCreated = self
                    .json(
                        self.with_token(
                            self.req(
                                reqwest::Method::POST,
                                format!("{}/labels", self.issue_url(owner, repo)),
                            )
                            .json(&serde_json::json!({ "name": name, "color": "8a8a8a" })),
                            &token,
                        ),
                    )
                    .await?;
                ids.push(created.id);
            }
        }
        let _: serde_json::Value = self
            .json(
                self.with_token(
                    self.req(
                        reqwest::Method::PUT,
                        format!("{}/{number}/labels", self.issue_url(owner, repo)),
                    )
                    .json(&serde_json::json!({ "labels": ids })),
                    &token,
                ),
            )
            .await?;
        Ok(())
    }

    pub async fn create_issue(
        &self,
        installation_id: i64,
        owner: &str,
        repo: &str,
        title: &str,
        body: &str,
        assignees: &[String],
    ) -> anyhow::Result<RemoteIssue> {
        let token = self.installation_token(installation_id).await?;
        let mut payload = serde_json::json!({ "title": title, "body": body });
        if !assignees.is_empty() {
            payload["assignees"] = serde_json::json!(assignees);
        }
        let issue: GhIssue = self
            .json(
                self.with_token(
                    self.req(reqwest::Method::POST, self.issue_url(owner, repo))
                        .json(&payload),
                    &token,
                ),
            )
            .await?;
        Ok(self.map_issue(issue, false, None))
    }

    pub async fn create_comment(
        &self,
        installation_id: i64,
        owner: &str,
        repo: &str,
        number: i64,
        body: &str,
    ) -> anyhow::Result<RemoteComment> {
        let token = self.installation_token(installation_id).await?;
        let comment: GhComment = self
            .json(
                self.with_token(
                    self.req(
                        reqwest::Method::POST,
                        format!("{}/{number}/comments", self.issue_url(owner, repo)),
                    )
                    .json(&serde_json::json!({ "body": body })),
                    &token,
                ),
            )
            .await?;
        Ok(RemoteComment {
            id: comment.id,
            body: comment.body.unwrap_or_default(),
            user: comment.user.map(map_user),
            created_at: comment.created_at,
            updated_at: comment.updated_at,
        })
    }
}

/// Map one raw review state (`APPROVED`, ...) to breadboard wording.
pub fn review_decision_word(state: &str) -> Option<String> {
    match state {
        "APPROVED" => Some("approved".into()),
        "CHANGES_REQUESTED" => Some("changes_requested".into()),
        "COMMENTED" => Some("commented".into()),
        _ => None,
    }
}

/// Fold a review list into one decision word (BB-366 §4). The latest
/// non-pending outcome wins; a dismissed review clears an approval.
fn fold_review_decision(reviews: &[GhReview]) -> Option<String> {
    let mut decision: Option<String> = None;
    for review in reviews {
        match review.state.as_deref() {
            Some("APPROVED") => decision = Some("approved".into()),
            Some("CHANGES_REQUESTED") => decision = Some("changes_requested".into()),
            Some("COMMENTED") => {
                if decision.is_none() {
                    decision = Some("commented".into());
                }
            }
            Some("DISMISSED") => decision = None,
            _ => {}
        }
    }
    decision.or_else(|| Some("pending".into()))
}

fn map_user(u: GhAssignee) -> RemoteUser {
    RemoteUser {
        id: u.id,
        login: u.login,
        full_name: String::new(),
        avatar_url: u.avatar_url,
    }
}

#[cfg(test)]
mod tests {
    use super::InstallationTokenResponse;

    #[test]
    fn installation_token_uses_the_installation_response_field() {
        let response: InstallationTokenResponse = serde_json::from_str(
            r#"{
                "token": "ghs_example",
                "expires_at": "2026-12-04T10:48:44Z",
                "permissions": {"issues": "write"},
                "repository_selection": "all"
            }"#,
        )
        .unwrap();
        assert_eq!(response.token, "ghs_example");
        assert_eq!(
            response.expires_at.as_deref(),
            Some("2026-12-04T10:48:44Z")
        );
    }
}

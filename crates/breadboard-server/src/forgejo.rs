//! Thin typed wrapper over the Forgejo REST API (`/api/v1`), used by the sync
//! engine for the reconcile pass and for writeback. Authenticated with the
//! service PAT (`forgejo.api_token`).

use anyhow::{anyhow, Context};
use serde::Deserialize;

use crate::config::ForgejoConfig;

#[derive(Clone)]
pub struct Forgejo {
    http: reqwest::Client,
    base: String,
    token: String,
    /// Upper bound on pages per list walk; tests can lower it to exercise the
    /// loud pagination-cap error without generating hundreds of pages.
    max_pages: u32,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RemoteUser {
    pub id: i64,
    pub login: String,
    #[serde(default)]
    pub full_name: String,
    #[serde(default)]
    pub avatar_url: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RemoteLabel {
    pub id: i64,
    pub name: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RemoteMilestone {
    pub title: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RemotePullRequestStub {
    #[serde(default)]
    pub merged: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RemoteIssue {
    pub number: i64,
    pub title: String,
    #[serde(default)]
    pub body: String,
    /// "open" | "closed"
    pub state: String,
    #[serde(default)]
    pub labels: Vec<RemoteLabel>,
    #[serde(default)]
    pub assignees: Option<Vec<RemoteUser>>,
    #[serde(default)]
    pub milestone: Option<RemoteMilestone>,
    #[serde(default)]
    pub user: Option<RemoteUser>,
    /// Present (non-null) when this "issue" is actually a pull request.
    #[serde(default)]
    pub pull_request: Option<RemotePullRequestStub>,
    /// PR head SHA when the payload carries it (BB-366 §4; GitHub PR
    /// payloads and pull-detail fetches populate this, list payloads may not).
    #[serde(default)]
    pub head_sha: Option<String>,
    /// Canonical web URL of the issue/PR when the payload carries it.
    #[serde(default)]
    pub html_url: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

impl RemoteIssue {
    pub fn is_pr(&self) -> bool {
        self.pull_request.is_some()
    }
    pub fn is_closed(&self) -> bool {
        self.state == "closed"
    }
    pub fn is_merged(&self) -> bool {
        self.pull_request.as_ref().is_some_and(|p| p.merged)
    }
    pub fn label_names(&self) -> Vec<String> {
        self.labels.iter().map(|l| l.name.clone()).collect()
    }
    pub fn first_assignee(&self) -> Option<&RemoteUser> {
        self.assignees.as_ref().and_then(|a| a.first())
    }
}

/// Fields to PATCH onto a Forgejo issue; `None` = leave untouched.
#[derive(Debug, Default, Clone)]
pub struct RemoteIssuePatch<'a> {
    pub title: Option<&'a str>,
    pub body: Option<&'a str>,
    /// "open" | "closed"
    pub state: Option<&'a str>,
    /// Assignee logins (empty slice clears assignees).
    pub assignees: Option<&'a [String]>,
}

impl RemoteIssuePatch<'_> {
    pub fn is_empty(&self) -> bool {
        self.title.is_none()
            && self.body.is_none()
            && self.state.is_none()
            && self.assignees.is_none()
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct RemoteComment {
    pub id: i64,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub user: Option<RemoteUser>,
    pub created_at: String,
    pub updated_at: String,
}

/// Forgejo clamps `limit` to `max_response_items` (50 on the live instance).
const ISSUE_PAGE_SIZE: usize = 50;
const LABEL_PAGE_SIZE: usize = 50;
const MAX_PAGES: u32 = 1000;

/// What a repository says about itself, read before trusting that an issue is
/// missing from it. Both providers use these field names.
#[derive(Debug, Clone, Deserialize)]
pub struct RemoteRepoInfo {
    /// Current name. Differs from the one we asked for after a rename.
    pub full_name: String,
    pub has_issues: bool,
    #[serde(default)]
    external_tracker: Option<serde_json::Value>,
}

impl RemoteRepoInfo {
    /// With issues turned off or kept elsewhere, the list is empty and every
    /// lookup fails although nothing was deleted.
    pub fn tracks_issues(&self) -> bool {
        self.has_issues && self.external_tracker.is_none()
    }
}

/// Look one issue up directly. Gone means `404`, `410`, or an answer that
/// belongs to another repository or number, which is how a transferred issue
/// answers. `repo` is the repository's current full name.
pub(crate) async fn issue_is_gone(
    request: reqwest::RequestBuilder,
    repo: &str,
    number: i64,
) -> anyhow::Result<bool> {
    #[derive(Deserialize)]
    struct Repository {
        full_name: String,
    }
    #[derive(Deserialize)]
    struct Found {
        number: i64,
        /// GitHub: `https://api.github.com/repos/{owner}/{name}`.
        #[serde(default)]
        repository_url: Option<String>,
        /// Forgejo.
        #[serde(default)]
        repository: Option<Repository>,
    }
    let resp = request.send().await.context("issue lookup failed")?;
    let status = resp.status();
    if status == reqwest::StatusCode::NOT_FOUND {
        return Ok(true);
    }
    if status == reqwest::StatusCode::GONE {
        // GitHub also answers 410 when a repository has issues turned off.
        let body = resp.text().await.context("reading issue lookup")?;
        if body.to_lowercase().contains("disabled") {
            return Err(anyhow!("issues are turned off for {repo}"));
        }
        return Ok(true);
    }
    if !status.is_success() {
        return Err(anyhow!("issue lookup returned {status}"));
    }
    let found: Found = resp.json().await.context("decoding issue lookup")?;
    let home = found.repository.map(|r| r.full_name).or_else(|| {
        let url = found.repository_url?;
        url.split_once("/repos/").map(|(_, name)| name.to_string())
    });
    let moved = home.is_some_and(|home| !home.eq_ignore_ascii_case(repo));
    Ok(moved || found.number != number)
}

impl Forgejo {
    pub fn new(http: reqwest::Client, cfg: &ForgejoConfig) -> Self {
        Self {
            http,
            base: format!("{}/api/v1", cfg.base_url.trim_end_matches('/')),
            token: cfg.api_token.clone(),
            max_pages: MAX_PAGES,
        }
    }

    /// Override the pagination page cap (mainly for tests exercising the
    /// loud cap error path).
    pub fn with_max_pages(mut self, max_pages: u32) -> Self {
        self.max_pages = max_pages.max(1);
        self
    }

    pub fn is_configured(&self) -> bool {
        !self.token.is_empty()
    }

    fn req(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        self.http
            .request(method, format!("{}{path}", self.base))
            .header("Authorization", format!("token {}", self.token))
    }

    /// Validate and percent-encode the owner/repo pair before building a
    /// request path, so a stored or caller-supplied ref cannot reshape the
    /// request made with the service token.
    fn repo_base(owner: &str, repo: &str) -> anyhow::Result<String> {
        let full = format!("{owner}/{repo}");
        crate::git::validate_repo_ref(&full)?;
        Ok(format!(
            "/repos/{}/{}",
            urlencoding::encode(owner),
            urlencoding::encode(repo)
        ))
    }

    async fn json<T: serde::de::DeserializeOwned>(
        &self,
        rb: reqwest::RequestBuilder,
    ) -> anyhow::Result<T> {
        let resp = tokio::time::timeout(std::time::Duration::from_secs(20), rb.send())
            .await
            .context("forgejo request timed out")?
            .context("forgejo request failed")?;
        let status = resp.status();
        let body = tokio::time::timeout(std::time::Duration::from_secs(20), resp.text())
            .await
            .context("forgejo response body timed out")?
            .unwrap_or_default();
        if !status.is_success() {
            return Err(anyhow!("forgejo {status}: {body}"));
        }
        serde_json::from_str(&body).with_context(|| format!("decoding forgejo response: {body}"))
    }

    /// Issues **and PRs** updated since `since` (RFC3339), all states, paginated.
    /// Callers branch on [`RemoteIssue::is_pr`].
    pub async fn issues_since(
        &self,
        owner: &str,
        repo: &str,
        since: Option<&str>,
    ) -> anyhow::Result<Vec<RemoteIssue>> {
        let base = Self::repo_base(owner, repo)?;
        let mut out = Vec::new();
        for page in 1..=self.max_pages {
            let mut url = format!("{base}/issues?state=all&limit={ISSUE_PAGE_SIZE}&page={page}");
            if let Some(s) = since {
                url.push_str(&format!("&since={}", urlencoding::encode(s)));
            }
            let batch: Vec<RemoteIssue> = self.json(self.req(reqwest::Method::GET, &url)).await?;
            let n = batch.len();
            out.extend(batch);
            if n < ISSUE_PAGE_SIZE {
                return Ok(out);
            }
        }
        Err(anyhow!(
            "forgejo issue pagination exceeded {} pages for {owner}/{repo}",
            self.max_pages
        ))
    }

    /// Full issues-and-PRs snapshot (all states), paginated, for reconcile
    /// deletion detection. Returns `(issues, complete)`; `complete` is false
    /// when the page cap was hit and absence therefore proves nothing.
    pub async fn issues_snapshot(
        &self,
        owner: &str,
        repo: &str,
    ) -> anyhow::Result<(Vec<RemoteIssue>, bool)> {
        const MAX_PAGES: u32 = 50;
        let mut out = Vec::new();
        for page in 1..=MAX_PAGES {
            let url = format!("/repos/{owner}/{repo}/issues?state=all&limit=50&page={page}");
            let batch: Vec<RemoteIssue> = self.json(self.req(reqwest::Method::GET, &url)).await?;
            let n = batch.len();
            out.extend(batch);
            if n < 50 {
                return Ok((out, true));
            }
        }
        Ok((out, false))
    }

    pub async fn get_issue(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
    ) -> anyhow::Result<RemoteIssue> {
        let base = Self::repo_base(owner, repo)?;
        self.json(self.req(reqwest::Method::GET, &format!("{base}/issues/{number}")))
            .await
    }

    /// Whether the server says this issue no longer exists here. Anything but a
    /// clear answer is an error, so a failed lookup never counts as gone.
    pub async fn issue_is_gone(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
        current_name: &str,
    ) -> anyhow::Result<bool> {
        let base = Self::repo_base(owner, repo)?;
        let request = self.req(reqwest::Method::GET, &format!("{base}/issues/{number}"));
        issue_is_gone(request, current_name, number).await
    }

    pub async fn repo_info(&self, owner: &str, repo: &str) -> anyhow::Result<RemoteRepoInfo> {
        let base = Self::repo_base(owner, repo)?;
        self.json(self.req(reqwest::Method::GET, &base)).await
    }

    pub async fn find_import_issue(
        &self,
        owner: &str,
        repo: &str,
        marker: &str,
    ) -> anyhow::Result<Option<RemoteIssue>> {
        let base = Self::repo_base(owner, repo)?;
        for page in 1..=self.max_pages {
            let url = format!("{base}/issues?state=all&limit={ISSUE_PAGE_SIZE}&page={page}");
            let issues: Vec<RemoteIssue> = self.json(self.req(reqwest::Method::GET, &url)).await?;
            let complete = issues.len() < ISSUE_PAGE_SIZE;
            if let Some(found) = issues.into_iter().find(|issue| issue.body.contains(marker)) {
                return Ok(Some(found));
            }
            if complete {
                return Ok(None);
            }
        }
        Err(anyhow!(
            "forgejo issue pagination exceeded {} pages searching for import marker in {owner}/{repo}",
            self.max_pages
        ))
    }

    pub async fn issue_comments(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
    ) -> anyhow::Result<Vec<RemoteComment>> {
        let base = Self::repo_base(owner, repo)?;
        let mut out = Vec::new();
        for page in 1..=self.max_pages {
            let url =
                format!("{base}/issues/{number}/comments?limit={ISSUE_PAGE_SIZE}&page={page}");
            let batch: Vec<RemoteComment> = self.json(self.req(reqwest::Method::GET, &url)).await?;
            let n = batch.len();
            out.extend(batch);
            if n < ISSUE_PAGE_SIZE {
                return Ok(out);
            }
        }
        Err(anyhow!(
            "forgejo comment pagination exceeded {} pages for {owner}/{repo}#{number}",
            self.max_pages
        ))
    }

    /// PATCH title / body / state / assignees. `None` fields are left untouched.
    pub async fn patch_issue(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
        patch: RemoteIssuePatch<'_>,
    ) -> anyhow::Result<()> {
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
        if payload.is_empty() {
            return Ok(());
        }
        let base = Self::repo_base(owner, repo)?;
        let _: serde_json::Value = self
            .json(
                self.req(reqwest::Method::PATCH, &format!("{base}/issues/{number}"))
                    .json(&serde_json::Value::Object(payload)),
            )
            .await?;
        Ok(())
    }

    /// Replace the issue's labels by name, creating any that don't exist yet.
    pub async fn replace_labels(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
        names: &[String],
    ) -> anyhow::Result<()> {
        let base = Self::repo_base(owner, repo)?;
        let mut existing: Vec<RemoteLabel> = Vec::new();
        for page in 1..=self.max_pages {
            let url = format!("{base}/labels?limit={LABEL_PAGE_SIZE}&page={page}");
            let batch: Vec<RemoteLabel> = self.json(self.req(reqwest::Method::GET, &url)).await?;
            let n = batch.len();
            existing.extend(batch);
            if n < LABEL_PAGE_SIZE {
                break;
            }
            if page == self.max_pages {
                return Err(anyhow!(
                    "forgejo label pagination exceeded {} pages for {owner}/{repo}",
                    self.max_pages
                ));
            }
        }
        let mut ids = Vec::new();
        for name in names {
            if let Some(l) = existing.iter().find(|l| l.name.eq_ignore_ascii_case(name)) {
                ids.push(l.id);
            } else {
                let created: RemoteLabel = self
                    .json(
                        self.req(reqwest::Method::POST, &format!("{base}/labels"))
                            .json(&serde_json::json!({ "name": name, "color": "#8a8a8a" })),
                    )
                    .await?;
                ids.push(created.id);
            }
        }
        let _: serde_json::Value = self
            .json(
                self.req(
                    reqwest::Method::PUT,
                    &format!("{base}/issues/{number}/labels"),
                )
                .json(&serde_json::json!({ "labels": ids })),
            )
            .await?;
        Ok(())
    }

    /// Create an issue (bare; set labels afterward with [`Self::replace_labels`],
    /// since the create endpoint only takes label *ids*). Returns the new issue.
    pub async fn create_issue(
        &self,
        owner: &str,
        repo: &str,
        title: &str,
        body: &str,
        assignees: &[String],
    ) -> anyhow::Result<RemoteIssue> {
        let base = Self::repo_base(owner, repo)?;
        let mut payload = serde_json::json!({ "title": title, "body": body });
        if !assignees.is_empty() {
            payload["assignees"] = serde_json::json!(assignees);
        }
        self.json(
            self.req(reqwest::Method::POST, &format!("{base}/issues"))
                .json(&payload),
        )
        .await
    }

    pub async fn create_comment(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
        body: &str,
    ) -> anyhow::Result<RemoteComment> {
        let base = Self::repo_base(owner, repo)?;
        self.json(
            self.req(
                reqwest::Method::POST,
                &format!("{base}/issues/{number}/comments"),
            )
            .json(&serde_json::json!({ "body": body })),
        )
        .await
    }
}

/// Split and validate `"owner/repo"` into its parts.
pub fn split_repo(full: &str) -> anyhow::Result<(&str, &str)> {
    crate::git::validate_repo_ref(full)?;
    full.split_once('/')
        .ok_or_else(|| anyhow!("repo must be `owner/name`, got {full:?}"))
}

/// The `pull_request` object in a `pull_request` webhook payload: same fields
/// we care about as an issue, plus `merged`.
#[derive(Debug, Clone, Deserialize)]
pub struct FgPrObject {
    pub number: i64,
    pub title: String,
    #[serde(default)]
    pub body: String,
    /// "open" | "closed"
    pub state: String,
    #[serde(default)]
    pub merged: bool,
    #[serde(default)]
    pub labels: Vec<RemoteLabel>,
    #[serde(default)]
    pub assignees: Option<Vec<RemoteUser>>,
    #[serde(default)]
    pub milestone: Option<RemoteMilestone>,
    #[serde(default)]
    pub user: Option<RemoteUser>,
    pub created_at: String,
    pub updated_at: String,
}

impl FgPrObject {
    /// Present a PR as an [`RemoteIssue`] so the same apply path handles it.
    pub fn into_fg_issue(self) -> RemoteIssue {
        RemoteIssue {
            number: self.number,
            title: self.title,
            body: self.body,
            state: if self.merged {
                "closed".into()
            } else {
                self.state
            },
            labels: self.labels,
            assignees: self.assignees,
            milestone: self.milestone,
            user: self.user,
            pull_request: Some(RemotePullRequestStub {
                merged: self.merged,
            }),
            head_sha: None,
            html_url: None,
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }
}

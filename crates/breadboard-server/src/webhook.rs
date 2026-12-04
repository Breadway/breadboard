//! Inbound git host webhooks.
//!
//! - `POST /webhooks/forgejo`: HMAC-SHA256 in `X-Forgejo-Signature`.
//! - `POST /webhooks/github`: HMAC-SHA256 in `X-Hub-Signature-256`.
//!
//! Both are verified over the raw body with the configured shared secret, so
//! they need no session/token auth. Unknown or disabled repos return `200`
//! (nothing to do) so the host does not retry.

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use breadboard_core::GitProvider;
use hmac::{Hmac, Mac};
use serde::Deserialize;
use sha2::Sha256;

use crate::forgejo::{
    FgPrObject, RemoteComment, RemoteIssue, RemoteLabel, RemoteMilestone, RemotePullRequestStub,
    RemoteUser,
};
use crate::{store, sync, AppState};

type HmacSha256 = Hmac<Sha256>;

#[derive(Deserialize)]
struct Repository {
    full_name: String,
}

#[derive(Deserialize)]
struct IssuePayload {
    #[serde(default)]
    action: String,
    issue: RemoteIssue,
    repository: Repository,
}

#[derive(Deserialize)]
struct CommentPayload {
    #[serde(default)]
    action: String,
    issue: RemoteIssue,
    comment: RemoteComment,
    repository: Repository,
}

#[derive(Deserialize)]
struct PrPayload {
    #[serde(default)]
    action: String,
    pull_request: FgPrObject,
    repository: Repository,
}

pub async fn handle_forgejo(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> StatusCode {
    let secret = &state.config.forgejo.webhook_secret;
    if secret.is_empty() {
        tracing::warn!("webhook received but forgejo.webhook_secret is unset");
        return StatusCode::SERVICE_UNAVAILABLE;
    }
    if !verify(
        &headers,
        &body,
        secret,
        &["x-forgejo-signature", "x-gitea-signature"],
        None,
    ) {
        return StatusCode::UNAUTHORIZED;
    }

    let event = headers
        .get("x-forgejo-event")
        .or_else(|| headers.get("x-gitea-event"))
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();

    let result = match event.as_str() {
        "issues" => match serde_json::from_slice::<IssuePayload>(&body) {
            Ok(p) => apply_issue(&state, GitProvider::Forgejo, p).await,
            Err(e) => Err(e.into()),
        },
        "issue_comment" => match serde_json::from_slice::<CommentPayload>(&body) {
            Ok(p) => apply_comment(&state, GitProvider::Forgejo, p).await,
            Err(e) => Err(e.into()),
        },
        "pull_request" => match serde_json::from_slice::<PrPayload>(&body) {
            Ok(p) => apply_pr(&state, GitProvider::Forgejo, p).await,
            Err(e) => Err(e.into()),
        },
        other => {
            tracing::debug!(event = other, "ignoring unhandled webhook event");
            Ok(())
        }
    };

    finish(event, result)
}

pub async fn handle_github(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> StatusCode {
    let secret = &state.config.github.webhook_secret;
    if secret.is_empty() {
        tracing::warn!("webhook received but github.webhook_secret is unset");
        return StatusCode::SERVICE_UNAVAILABLE;
    }
    if !verify(
        &headers,
        &body,
        secret,
        &["x-hub-signature-256"],
        Some("sha256="),
    ) {
        return StatusCode::UNAUTHORIZED;
    }

    let event = headers
        .get("x-github-event")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();

    let result = match event.as_str() {
        "issues" => match serde_json::from_slice::<GhIssuePayload>(&body) {
            Ok(p) => apply_gh_issue(&state, p).await,
            Err(e) => Err(e.into()),
        },
        "issue_comment" => match serde_json::from_slice::<GhCommentPayload>(&body) {
            Ok(p) => apply_gh_comment(&state, p).await,
            Err(e) => Err(e.into()),
        },
        "pull_request" => match serde_json::from_slice::<GhPrPayload>(&body) {
            Ok(p) => apply_gh_pr(&state, p).await,
            Err(e) => Err(e.into()),
        },
        "installation" => match serde_json::from_slice::<GhInstallationPayload>(&body) {
            Ok(p) => apply_gh_installation(&state, p).await,
            Err(e) => Err(e.into()),
        },
        "ping" | "installation_repositories" => Ok(()),
        other => {
            tracing::debug!(event = other, "ignoring unhandled GitHub webhook event");
            Ok(())
        }
    };

    finish(event, result)
}

fn finish(event: String, result: anyhow::Result<()>) -> StatusCode {
    if let Err(e) = result {
        tracing::warn!(event = %event, error = %e, "webhook handling failed");
    }
    // Always 200 once authenticated; the reconcile pass is the safety net.
    StatusCode::OK
}

async fn apply_issue(
    state: &AppState,
    provider: GitProvider,
    p: IssuePayload,
) -> anyhow::Result<()> {
    if !store::repo_enabled(&state.db, provider, &p.repository.full_name).await? {
        return Ok(());
    }
    tracing::info!(repo = %p.repository.full_name, number = p.issue.number, action = %p.action, "webhook: issue");
    sync::apply_issue(
        state,
        provider,
        &p.repository.full_name,
        &p.issue,
        breadboard_core::SyncSource::ForgejoWebhook,
    )
    .await
}

async fn apply_pr(state: &AppState, provider: GitProvider, p: PrPayload) -> anyhow::Result<()> {
    if !store::repo_enabled(&state.db, provider, &p.repository.full_name).await? {
        return Ok(());
    }
    let fg = p.pull_request.into_fg_issue();
    tracing::info!(repo = %p.repository.full_name, number = fg.number, action = %p.action, "webhook: pull_request");
    sync::apply_issue(
        state,
        provider,
        &p.repository.full_name,
        &fg,
        breadboard_core::SyncSource::ForgejoWebhook,
    )
    .await
}

async fn apply_comment(
    state: &AppState,
    provider: GitProvider,
    p: CommentPayload,
) -> anyhow::Result<()> {
    if !store::repo_enabled(&state.db, provider, &p.repository.full_name).await? {
        return Ok(());
    }
    if p.action == "deleted" {
        // Comment deletes are rare; the reconcile pass doesn't cover them yet.
        return Ok(());
    }
    // Make sure the issue exists locally first (comment may arrive before we've
    // imported a brand-new issue).
    sync::apply_issue(
        state,
        provider,
        &p.repository.full_name,
        &p.issue,
        breadboard_core::SyncSource::ForgejoWebhook,
    )
    .await?;
    sync::apply_comment(
        state,
        provider,
        &p.repository.full_name,
        p.issue.number,
        &p.comment,
    )
    .await
}

// ---------------------------------------------------------------------------
// GitHub payloads
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct GhRepoPayload {
    full_name: String,
}

#[derive(Deserialize)]
struct GhUserPayload {
    id: i64,
    login: String,
    #[serde(default)]
    avatar_url: Option<String>,
}

#[derive(Deserialize)]
struct GhLabelPayload {
    id: i64,
    name: String,
}

#[derive(Deserialize)]
struct GhMilestonePayload {
    title: String,
}

#[derive(Deserialize)]
struct GhPullStubPayload {
    #[serde(default)]
    merged_at: Option<String>,
}

#[derive(Deserialize)]
struct GhIssuePayloadBody {
    number: i64,
    title: String,
    #[serde(default)]
    body: Option<String>,
    state: String,
    #[serde(default)]
    labels: Vec<GhLabelPayload>,
    #[serde(default)]
    assignees: Vec<GhUserPayload>,
    #[serde(default)]
    milestone: Option<GhMilestonePayload>,
    #[serde(default)]
    user: Option<GhUserPayload>,
    #[serde(default)]
    pull_request: Option<GhPullStubPayload>,
    created_at: String,
    updated_at: String,
}

impl GhIssuePayloadBody {
    fn into_remote(self, merged: bool) -> RemoteIssue {
        let is_pr = self.pull_request.is_some();
        RemoteIssue {
            number: self.number,
            title: self.title,
            body: self.body.unwrap_or_default(),
            state: self.state,
            labels: self
                .labels
                .into_iter()
                .map(|l| RemoteLabel {
                    id: l.id,
                    name: l.name,
                })
                .collect(),
            assignees: Some(self.assignees.into_iter().map(map_gh_user).collect()),
            milestone: self.milestone.map(|m| RemoteMilestone { title: m.title }),
            user: self.user.map(map_gh_user),
            pull_request: is_pr.then_some(RemotePullRequestStub { merged }),
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }
}

#[derive(Deserialize)]
struct GhIssuePayload {
    #[serde(default)]
    action: String,
    issue: GhIssuePayloadBody,
    repository: GhRepoPayload,
}

#[derive(Deserialize)]
struct GhCommentPayload {
    #[serde(default)]
    action: String,
    issue: GhIssuePayloadBody,
    comment: GhCommentBody,
    repository: GhRepoPayload,
}

#[derive(Deserialize)]
struct GhPrPayload {
    #[serde(default)]
    action: String,
    pull_request: GhPrBody,
    repository: GhRepoPayload,
}

#[derive(Deserialize)]
struct GhPrBody {
    number: i64,
    title: String,
    #[serde(default)]
    body: Option<String>,
    state: String,
    #[serde(default)]
    merged: bool,
    #[serde(default)]
    labels: Vec<GhLabelPayload>,
    #[serde(default)]
    assignees: Vec<GhUserPayload>,
    #[serde(default)]
    milestone: Option<GhMilestonePayload>,
    #[serde(default)]
    user: Option<GhUserPayload>,
    created_at: String,
    updated_at: String,
}

impl GhPrBody {
    fn into_remote(self) -> RemoteIssue {
        RemoteIssue {
            number: self.number,
            title: self.title,
            body: self.body.unwrap_or_default(),
            state: if self.merged {
                "closed".into()
            } else {
                self.state
            },
            labels: self
                .labels
                .into_iter()
                .map(|l| RemoteLabel {
                    id: l.id,
                    name: l.name,
                })
                .collect(),
            assignees: Some(self.assignees.into_iter().map(map_gh_user).collect()),
            milestone: self.milestone.map(|m| RemoteMilestone { title: m.title }),
            user: self.user.map(map_gh_user),
            pull_request: Some(RemotePullRequestStub {
                merged: self.merged,
            }),
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }
}

#[derive(Deserialize)]
struct GhCommentBody {
    id: i64,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    user: Option<GhUserPayload>,
    created_at: String,
    updated_at: String,
}

impl GhCommentBody {
    fn into_remote(self) -> RemoteComment {
        RemoteComment {
            id: self.id,
            body: self.body.unwrap_or_default(),
            user: self.user.map(map_gh_user),
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }
}

#[derive(Deserialize)]
struct GhInstallationPayload {
    #[serde(default)]
    action: String,
    installation: GhInstallationBody,
}

#[derive(Deserialize)]
struct GhInstallationBody {
    id: i64,
}

fn map_gh_user(u: GhUserPayload) -> RemoteUser {
    RemoteUser {
        id: u.id,
        login: u.login,
        full_name: String::new(),
        avatar_url: u.avatar_url,
    }
}

async fn apply_gh_issue(state: &AppState, p: GhIssuePayload) -> anyhow::Result<()> {
    if !store::repo_enabled(&state.db, GitProvider::Github, &p.repository.full_name).await? {
        return Ok(());
    }
    let merged = p
        .issue
        .pull_request
        .as_ref()
        .is_some_and(|pr| pr.merged_at.is_some());
    let issue = p.issue.into_remote(merged);
    tracing::info!(repo = %p.repository.full_name, number = issue.number, action = %p.action, "webhook: github issue");
    sync::apply_issue(
        state,
        GitProvider::Github,
        &p.repository.full_name,
        &issue,
        breadboard_core::SyncSource::ForgejoWebhook,
    )
    .await
}

async fn apply_gh_pr(state: &AppState, p: GhPrPayload) -> anyhow::Result<()> {
    if !store::repo_enabled(&state.db, GitProvider::Github, &p.repository.full_name).await? {
        return Ok(());
    }
    let issue = p.pull_request.into_remote();
    tracing::info!(repo = %p.repository.full_name, number = issue.number, action = %p.action, "webhook: github pull_request");
    sync::apply_issue(
        state,
        GitProvider::Github,
        &p.repository.full_name,
        &issue,
        breadboard_core::SyncSource::ForgejoWebhook,
    )
    .await
}

async fn apply_gh_comment(state: &AppState, p: GhCommentPayload) -> anyhow::Result<()> {
    if !store::repo_enabled(&state.db, GitProvider::Github, &p.repository.full_name).await? {
        return Ok(());
    }
    if p.action == "deleted" {
        return Ok(());
    }
    let issue = p.issue.into_remote(false);
    sync::apply_issue(
        state,
        GitProvider::Github,
        &p.repository.full_name,
        &issue,
        breadboard_core::SyncSource::ForgejoWebhook,
    )
    .await?;
    sync::apply_comment(
        state,
        GitProvider::Github,
        &p.repository.full_name,
        issue.number,
        &p.comment.into_remote(),
    )
    .await
}

async fn apply_gh_installation(state: &AppState, p: GhInstallationPayload) -> anyhow::Result<()> {
    match p.action.as_str() {
        "deleted" => {
            store::delete_github_installation(&state.db, p.installation.id).await?;
            tracing::info!(installation = p.installation.id, "GitHub App uninstalled");
        }
        "created" | "new_permissions_accepted" | "unsuspended" => {
            let info = state.github.get_installation(p.installation.id).await?;
            store::upsert_github_installation(
                &state.db,
                info.id,
                info.account.id,
                &info.account.login,
                &info.account.kind,
                None,
            )
            .await?;
            tracing::info!(installation = info.id, account = %info.account.login, "GitHub App installation recorded");
        }
        other => tracing::debug!(action = other, "ignoring GitHub installation action"),
    }
    Ok(())
}

fn verify(
    headers: &HeaderMap,
    body: &[u8],
    secret: &str,
    names: &[&str],
    prefix: Option<&str>,
) -> bool {
    let sig = names
        .iter()
        .find_map(|name| headers.get(*name).and_then(|v| v.to_str().ok()));
    let Some(sig) = sig else {
        tracing::warn!("webhook missing signature header");
        return false;
    };
    let sig = prefix.map_or(sig, |p| sig.strip_prefix(p).unwrap_or(sig));
    let Ok(sig_bytes) = hex::decode(sig.trim()) else {
        return false;
    };
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).expect("hmac accepts any key size");
    mac.update(body);
    mac.verify_slice(&sig_bytes).is_ok()
}

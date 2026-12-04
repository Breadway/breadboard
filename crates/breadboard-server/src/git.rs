//! Provider-neutral git host client used by the sync engine.
//!
//! Forgejo is a single service-token client. GitHub resolves a per-repository
//! App installation token before each call, so a GitHub client carries the
//! installation id it was built for.

use crate::forgejo::{Forgejo, RemoteComment, RemoteIssue, RemoteIssuePatch};
use crate::github::GitHubApp;

#[derive(Clone)]
pub enum GitClient {
    Forgejo(Forgejo),
    GitHub {
        app: GitHubApp,
        installation_id: i64,
    },
}

impl GitClient {
    pub fn is_configured(&self) -> bool {
        match self {
            GitClient::Forgejo(f) => f.is_configured(),
            GitClient::GitHub { app, .. } => app.is_configured(),
        }
    }

    pub async fn issues_since(
        &self,
        owner: &str,
        repo: &str,
        since: Option<&str>,
    ) -> anyhow::Result<Vec<RemoteIssue>> {
        match self {
            GitClient::Forgejo(f) => f.issues_since(owner, repo, since).await,
            GitClient::GitHub {
                app,
                installation_id,
            } => app.issues_since(*installation_id, owner, repo, since).await,
        }
    }

    pub async fn get_issue(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
    ) -> anyhow::Result<RemoteIssue> {
        match self {
            GitClient::Forgejo(f) => f.get_issue(owner, repo, number).await,
            GitClient::GitHub {
                app,
                installation_id,
            } => app.get_issue(*installation_id, owner, repo, number).await,
        }
    }

    pub async fn find_import_issue(
        &self,
        owner: &str,
        repo: &str,
        marker: &str,
    ) -> anyhow::Result<Option<RemoteIssue>> {
        match self {
            GitClient::Forgejo(f) => f.find_import_issue(owner, repo, marker).await,
            GitClient::GitHub {
                app,
                installation_id,
            } => {
                app.find_import_issue(*installation_id, owner, repo, marker)
                    .await
            }
        }
    }

    pub async fn issue_comments(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
    ) -> anyhow::Result<Vec<RemoteComment>> {
        match self {
            GitClient::Forgejo(f) => f.issue_comments(owner, repo, number).await,
            GitClient::GitHub {
                app,
                installation_id,
            } => {
                app.issue_comments(*installation_id, owner, repo, number)
                    .await
            }
        }
    }

    pub async fn patch_issue(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
        patch: RemoteIssuePatch<'_>,
    ) -> anyhow::Result<()> {
        match self {
            GitClient::Forgejo(f) => f.patch_issue(owner, repo, number, patch).await,
            GitClient::GitHub {
                app,
                installation_id,
            } => {
                app.patch_issue(*installation_id, owner, repo, number, patch)
                    .await
            }
        }
    }

    pub async fn replace_labels(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
        names: &[String],
    ) -> anyhow::Result<()> {
        match self {
            GitClient::Forgejo(f) => f.replace_labels(owner, repo, number, names).await,
            GitClient::GitHub {
                app,
                installation_id,
            } => {
                app.replace_labels(*installation_id, owner, repo, number, names)
                    .await
            }
        }
    }

    pub async fn create_issue(
        &self,
        owner: &str,
        repo: &str,
        title: &str,
        body: &str,
        assignees: &[String],
    ) -> anyhow::Result<RemoteIssue> {
        match self {
            GitClient::Forgejo(f) => f.create_issue(owner, repo, title, body, assignees).await,
            GitClient::GitHub {
                app,
                installation_id,
            } => {
                app.create_issue(*installation_id, owner, repo, title, body, assignees)
                    .await
            }
        }
    }

    pub async fn create_comment(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
        body: &str,
    ) -> anyhow::Result<RemoteComment> {
        match self {
            GitClient::Forgejo(f) => f.create_comment(owner, repo, number, body).await,
            GitClient::GitHub {
                app,
                installation_id,
            } => {
                app.create_comment(*installation_id, owner, repo, number, body)
                    .await
            }
        }
    }
}

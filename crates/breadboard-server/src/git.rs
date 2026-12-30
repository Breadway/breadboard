//! Provider-neutral git host client used by the sync engine.
//!
//! Forgejo is a single service-token client. GitHub resolves a per-repository
//! App installation token before each call, so a GitHub client carries the
//! installation id it was built for.

use anyhow::anyhow;
use breadboard_core::GitProvider;

use crate::forgejo::{Forgejo, RemoteComment, RemoteIssue, RemoteIssuePatch};
use crate::github::GitHubApp;

/// Parse an optional `github:` or `forgejo:` prefix from a repo reference.
/// Returns the bare `owner/name` plus the provider when one was written.
pub fn parse_repo_ref(input: &str) -> anyhow::Result<(Option<GitProvider>, String)> {
    let trimmed = input.trim();
    let (provider, repo) = if let Some(rest) = trimmed.strip_prefix("github:") {
        (Some(GitProvider::Github), rest.trim())
    } else if let Some(rest) = trimmed.strip_prefix("forgejo:") {
        (Some(GitProvider::Forgejo), rest.trim())
    } else {
        (None, trimmed)
    };
    validate_repo_ref(repo).map_err(|_| anyhow!("repo must be `owner/name`, got {input:?}"))?;
    Ok((provider, repo.to_string()))
}

/// Validate a bare `owner/name` repo reference. Segments are restricted to
/// characters that cannot reshape a URL path or inject query/fragment syntax.
pub fn validate_repo_ref(repo: &str) -> anyhow::Result<()> {
    let (owner, name) = repo
        .split_once('/')
        .ok_or_else(|| anyhow!("repo must be `owner/name`, got {repo:?}"))?;
    let valid_segment = |segment: &str| {
        !segment.is_empty()
            && segment != "."
            && segment != ".."
            && segment
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    if !valid_segment(owner) || !valid_segment(name) {
        return Err(anyhow!("repo must be `owner/name`, got {repo:?}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::parse_repo_ref;
    use breadboard_core::GitProvider;

    #[test]
    fn repo_prefix_selects_a_provider_and_is_not_stored() {
        assert_eq!(
            parse_repo_ref("acme/rocket").unwrap(),
            (None, "acme/rocket".to_string())
        );
        assert_eq!(
            parse_repo_ref("github:acme/rocket").unwrap(),
            (Some(GitProvider::Github), "acme/rocket".to_string())
        );
        assert_eq!(
            parse_repo_ref(" forgejo:acme/rocket ").unwrap(),
            (Some(GitProvider::Forgejo), "acme/rocket".to_string())
        );
        assert!(parse_repo_ref("rocket").is_err());
        assert!(parse_repo_ref("github:").is_err());
        assert!(parse_repo_ref("owner/name/extra").is_err());
        assert_eq!(
            parse_repo_ref("Owner_1/repo.name-2").unwrap(),
            (None, "Owner_1/repo.name-2".to_string())
        );
        for bad in [
            "owner/repo?x=1",
            "owner/repo#frag",
            "owner/repo%2Fx",
            "owner/repo name",
            "own er/repo",
            "../repo",
            "owner/..",
            "/repo",
            "owner/",
            "owner/name/extra",
        ] {
            assert!(parse_repo_ref(bad).is_err(), "must reject {bad:?}");
        }
    }
}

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

    /// Conditional variant (BB-366 §3): Forgejo has no ETag listing, so it
    /// degrades to a plain `issues_since` with no stored ETag.
    pub async fn issues_since_conditional(
        &self,
        owner: &str,
        repo: &str,
        since: Option<&str>,
        etag: Option<&str>,
    ) -> anyhow::Result<(Vec<RemoteIssue>, Option<String>, bool)> {
        match self {
            GitClient::Forgejo(f) => {
                let issues = f.issues_since(owner, repo, since).await?;
                Ok((issues, None, false))
            }
            GitClient::GitHub {
                app,
                installation_id,
            } => {
                app.issues_since_conditional(*installation_id, owner, repo, since, etag)
                    .await
            }
        }
    }

    /// Check runs for one commit SHA (BB-366 §4). Forgejo reports none on
    /// this path (its CI surfaces through agent events instead).
    pub async fn check_runs_for_ref(
        &self,
        owner: &str,
        repo: &str,
        sha: &str,
    ) -> anyhow::Result<Vec<breadboard_core::CheckRun>> {
        match self {
            GitClient::Forgejo(_) => Ok(Vec::new()),
            GitClient::GitHub {
                app,
                installation_id,
            } => {
                app.check_runs_for_ref(*installation_id, owner, repo, sha)
                    .await
            }
        }
    }

    /// Latest review decision for a PR (BB-366 §4). Forgejo reports none.
    pub async fn pull_review_decision(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
    ) -> anyhow::Result<Option<String>> {
        match self {
            GitClient::Forgejo(_) => Ok(None),
            GitClient::GitHub {
                app,
                installation_id,
            } => {
                app.pull_review_decision(*installation_id, owner, repo, number)
                    .await
            }
        }
    }

    pub async fn issues_snapshot(
        &self,
        owner: &str,
        repo: &str,
    ) -> anyhow::Result<(Vec<RemoteIssue>, bool)> {
        match self {
            GitClient::Forgejo(f) => f.issues_snapshot(owner, repo).await,
            GitClient::GitHub {
                app,
                installation_id,
            } => app.issues_snapshot(*installation_id, owner, repo).await,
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

    pub async fn issue_is_gone(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
        current_name: &str,
    ) -> anyhow::Result<bool> {
        match self {
            GitClient::Forgejo(f) => f.issue_is_gone(owner, repo, number, current_name).await,
            GitClient::GitHub {
                app,
                installation_id,
            } => {
                app.issue_is_gone(*installation_id, owner, repo, number, current_name)
                    .await
            }
        }
    }

    pub async fn repo_info(
        &self,
        owner: &str,
        repo: &str,
    ) -> anyhow::Result<crate::forgejo::RemoteRepoInfo> {
        match self {
            GitClient::Forgejo(f) => f.repo_info(owner, repo).await,
            GitClient::GitHub {
                app,
                installation_id,
            } => app.repo_info(*installation_id, owner, repo).await,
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

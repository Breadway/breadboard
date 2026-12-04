//! Project access rules.
//!
//! Public projects are readable by every signed-in user. Private projects are
//! readable by the owner and explicit members. Editing always requires the
//! owner or an `editor` share; sharing requires the owner.

use breadboard_core::{Issue, Project};
use sqlx::SqlitePool;

use crate::error::{AppError, AppResult};
use crate::store;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectRole {
    Owner,
    Editor,
    Viewer,
}

impl ProjectRole {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "owner" => Some(ProjectRole::Owner),
            "editor" => Some(ProjectRole::Editor),
            "viewer" => Some(ProjectRole::Viewer),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            ProjectRole::Owner => "owner",
            ProjectRole::Editor => "editor",
            ProjectRole::Viewer => "viewer",
        }
    }

    pub fn can_edit(self) -> bool {
        matches!(self, ProjectRole::Owner | ProjectRole::Editor)
    }

    pub fn can_share(self) -> bool {
        matches!(self, ProjectRole::Owner)
    }
}

/// The caller's role on a project, if any. A public project still returns
/// `None` for a user with no share: public grants read, not edit.
pub async fn role_for(
    db: &SqlitePool,
    user_id: i64,
    project_id: i64,
) -> AppResult<Option<ProjectRole>> {
    let owner: Option<Option<i64>> =
        sqlx::query_scalar("SELECT owner_id FROM projects WHERE id = ?1")
            .bind(project_id)
            .fetch_optional(db)
            .await?;
    let Some(owner_id) = owner else {
        return Ok(None);
    };
    if owner_id == Some(user_id) {
        return Ok(Some(ProjectRole::Owner));
    }
    let role: Option<String> = sqlx::query_scalar(
        "SELECT role FROM project_shares WHERE project_id = ?1 AND user_id = ?2",
    )
    .bind(project_id)
    .bind(user_id)
    .fetch_optional(db)
    .await?;
    Ok(role.as_deref().and_then(ProjectRole::parse))
}

pub async fn can_read_project(db: &SqlitePool, user_id: i64, project_id: i64) -> AppResult<bool> {
    if role_for(db, user_id, project_id).await?.is_some() {
        return Ok(true);
    }
    let visibility: Option<String> =
        sqlx::query_scalar("SELECT visibility FROM projects WHERE id = ?1")
            .bind(project_id)
            .fetch_optional(db)
            .await?;
    Ok(visibility.as_deref() == Some("public"))
}

pub async fn require_read_project(db: &SqlitePool, user_id: i64, project_id: i64) -> AppResult<()> {
    if can_read_project(db, user_id, project_id).await? {
        Ok(())
    } else {
        Err(AppError::Forbidden)
    }
}

pub async fn require_edit_project(db: &SqlitePool, user_id: i64, project_id: i64) -> AppResult<()> {
    match role_for(db, user_id, project_id).await? {
        Some(role) if role.can_edit() => Ok(()),
        // A legacy public project with no owner predates sharing. Keep it
        // editable rather than turning an upgrade into a lockout.
        None => {
            let (owner, visibility): (Option<i64>, String) =
                sqlx::query_as("SELECT owner_id, visibility FROM projects WHERE id = ?1")
                    .bind(project_id)
                    .fetch_optional(db)
                    .await?
                    .ok_or(AppError::NotFound)?;
            if owner.is_none() && visibility == "public" {
                Ok(())
            } else {
                Err(AppError::Forbidden)
            }
        }
        _ => Err(AppError::Forbidden),
    }
}

pub async fn require_owner_project(
    db: &SqlitePool,
    user_id: i64,
    project_id: i64,
) -> AppResult<()> {
    match role_for(db, user_id, project_id).await? {
        Some(role) if role.can_share() => Ok(()),
        _ => Err(AppError::Forbidden),
    }
}

pub async fn require_project_read(
    db: &SqlitePool,
    user_id: i64,
    project: &Project,
) -> AppResult<()> {
    require_read_project(db, user_id, project.id).await
}

pub async fn require_issue_read(db: &SqlitePool, user_id: i64, key: &str) -> AppResult<Issue> {
    let issue = store::get_issue_by_key(db, key).await?;
    if can_read_issue(db, user_id, issue.id).await? {
        Ok(issue)
    } else {
        Err(AppError::Forbidden)
    }
}

/// Read access to one issue. A review request grants read access to the issue
/// under review even when the reviewer is not a project member, otherwise the
/// review workflow would be unusable across a share boundary.
pub async fn can_read_issue(db: &SqlitePool, user_id: i64, issue_id: i64) -> AppResult<bool> {
    let project_id: Option<i64> = sqlx::query_scalar("SELECT project_id FROM issues WHERE id = ?1")
        .bind(issue_id)
        .fetch_optional(db)
        .await?;
    let Some(project_id) = project_id else {
        return Ok(false);
    };
    if can_read_project(db, user_id, project_id).await? {
        return Ok(true);
    }
    let reviewed: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM review_requests WHERE issue_id = ?1 AND reviewer_id = ?2",
    )
    .bind(issue_id)
    .bind(user_id)
    .fetch_one(db)
    .await?;
    Ok(reviewed > 0)
}

pub async fn require_issue_edit(db: &SqlitePool, user_id: i64, key: &str) -> AppResult<Issue> {
    let issue = store::get_issue_by_key(db, key).await?;
    require_edit_project(db, user_id, issue.project_id).await?;
    Ok(issue)
}

/// Every issue the user can read. Used to filter cross-project lists (reviews,
/// session back-links) that do not take a project id.
pub async fn accessible_issue_ids(
    db: &SqlitePool,
    user_id: i64,
) -> AppResult<std::collections::HashSet<i64>> {
    let ids: Vec<i64> = sqlx::query_scalar(
        "SELECT i.id FROM issues i JOIN projects p ON p.id = i.project_id \
         WHERE p.visibility = 'public' OR p.owner_id = ?1 \
            OR EXISTS (SELECT 1 FROM project_shares s WHERE s.project_id = p.id AND s.user_id = ?1) \
            OR EXISTS (SELECT 1 FROM review_requests r WHERE r.issue_id = i.id AND r.reviewer_id = ?1)",
    )
    .bind(user_id)
    .fetch_all(db)
    .await?;
    Ok(ids.into_iter().collect())
}

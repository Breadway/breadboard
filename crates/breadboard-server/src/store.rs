//! Database access + row→domain mapping.
//!
//! Runtime-checked `sqlx` queries (no compile-time macro, so the workspace
//! builds without a live database). Enums are stored as the snake/kebab-case
//! strings from `breadboard-core`; timestamps as RFC3339 UTC text.

use std::collections::{HashMap, HashSet};

use anyhow::Context;
use breadboard_core::{
    CheckRun, Comment, Cycle, Epic, ForgejoRef, GitProvider, HandoffNote, Issue, IssueLink,
    IssueSession, IssueType, LinkKind, Priority, Project, ProjectRemote, PrCiState, RemoteRole,
    Status, SyncSource, User,
};
use chrono::{DateTime, Utc};
use sqlx::{FromRow, SqliteConnection, SqlitePool};

use crate::config::ClaimLimits;
use crate::dto::{
    AgentDispatchQueueEntry, AgentLaunchRecord, AgentRegister, AgentRegistration, AgentRemoval,
    AgentRosterEntry, ChatIdentityCounts, ChatIdentityRepair, IssueDispatchRecord, IssueFilter,
    IssuePatch, NewCycle, NewEpic, NewIssue, NewProject,
};
use crate::error::{AppError, AppResult};
use crate::names;

fn now_rfc3339() -> String {
    crate::timestamps::now()
}

fn parse_ts(s: &str) -> DateTime<Utc> {
    match DateTime::parse_from_rfc3339(s) {
        Ok(dt) => dt.with_timezone(&Utc),
        Err(error) => {
            tracing::warn!(
                value = %s,
                %error,
                "store: invalid RFC3339 timestamp; using now"
            );
            Utc::now()
        }
    }
}

// ---------------------------------------------------------------------------
// users
// ---------------------------------------------------------------------------

#[derive(FromRow)]
struct UserRow {
    id: i64,
    forgejo_id: i64,
    login: String,
    display_name: String,
    avatar_url: Option<String>,
}

impl From<UserRow> for User {
    fn from(r: UserRow) -> Self {
        User {
            id: r.id,
            forgejo_id: r.forgejo_id,
            login: r.login,
            display_name: r.display_name,
            avatar_url: r.avatar_url,
        }
    }
}

pub async fn upsert_user(
    db: &SqlitePool,
    forgejo_id: i64,
    login: &str,
    display_name: &str,
    avatar_url: Option<&str>,
) -> AppResult<User> {
    let row: UserRow = sqlx::query_as(
        r#"
        INSERT INTO users (forgejo_id, login, display_name, avatar_url)
        VALUES (?1, ?2, ?3, ?4)
        ON CONFLICT(forgejo_id) DO UPDATE SET
            login = excluded.login,
            display_name = excluded.display_name,
            avatar_url = excluded.avatar_url
        RETURNING id, forgejo_id, login, display_name, avatar_url
        "#,
    )
    .bind(forgejo_id)
    .bind(login)
    .bind(display_name)
    .bind(avatar_url)
    .fetch_one(db)
    .await?;
    Ok(row.into())
}

pub async fn get_user(db: &SqlitePool, id: i64) -> AppResult<User> {
    let row: UserRow = sqlx::query_as(
        "SELECT id, forgejo_id, login, display_name, avatar_url FROM users WHERE id = ?1",
    )
    .bind(id)
    .fetch_optional(db)
    .await?
    .ok_or(AppError::NotFound)?;
    Ok(row.into())
}

/// Synthetic `forgejo_id` for a non-Forgejo account. The column is required by
/// the original schema and still drives Forgejo assignee mapping; negative
/// values keep the two id spaces apart.
fn synthetic_forgejo_id(provider: GitProvider, external_id: &str) -> i64 {
    let numeric = external_id.parse::<i64>().unwrap_or_else(|_| {
        external_id.bytes().fold(0i64, |acc, b| {
            acc.wrapping_mul(31).wrapping_add(i64::from(b))
        })
    });
    match provider {
        GitProvider::Github => -(1_000_000_000_000 + numeric.abs()),
        GitProvider::Forgejo => numeric.abs(),
    }
}

/// Resolve or create the user behind an external identity.
///
/// `link_user` attaches a new identity to an existing breadboard account
/// (the "connect GitHub" path). Without it, a new user is created.
pub async fn upsert_identity_user(
    db: &SqlitePool,
    provider: GitProvider,
    external_id: &str,
    login: &str,
    display_name: &str,
    avatar_url: Option<&str>,
    link_user: Option<i64>,
) -> AppResult<User> {
    let mut tx = crate::db::begin_write(db).await?;
    let existing: Option<(i64,)> =
        sqlx::query_as("SELECT user_id FROM identities WHERE provider = ?1 AND external_id = ?2")
            .bind(provider.as_str())
            .bind(external_id)
            .fetch_optional(&mut *tx)
            .await?;

    let user_id = if let Some((user_id,)) = existing {
        if let Some(link) = link_user {
            if link != user_id {
                return Err(AppError::Conflict(
                    "that account is already linked to another breadboard user".into(),
                ));
            }
        }
        sqlx::query(
            "UPDATE identities SET login = ?3, avatar_url = ?4, updated_at = ?5 \
             WHERE provider = ?1 AND external_id = ?2",
        )
        .bind(provider.as_str())
        .bind(external_id)
        .bind(login)
        .bind(avatar_url)
        .bind(now_rfc3339())
        .execute(&mut *tx)
        .await?;
        user_id
    } else if let Some(link) = link_user {
        sqlx::query(
            "INSERT INTO identities (user_id, provider, external_id, login, avatar_url, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
        )
        .bind(link)
        .bind(provider.as_str())
        .bind(external_id)
        .bind(login)
        .bind(avatar_url)
        .bind(now_rfc3339())
        .execute(&mut *tx)
        .await
        .map_err(|e| match e {
            sqlx::Error::Database(d) if d.is_unique_violation() => {
                AppError::Conflict("that account is already linked".into())
            }
            other => AppError::Db(other),
        })?;
        link
    } else {
        let forgejo_id = synthetic_forgejo_id(provider, external_id);
        let created: (i64,) = sqlx::query_as(
            "INSERT INTO users (forgejo_id, login, display_name, avatar_url) \
             VALUES (?1, ?2, ?3, ?4) RETURNING id",
        )
        .bind(forgejo_id)
        .bind(login)
        .bind(display_name)
        .bind(avatar_url)
        .fetch_one(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO identities (user_id, provider, external_id, login, avatar_url, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
        )
        .bind(created.0)
        .bind(provider.as_str())
        .bind(external_id)
        .bind(login)
        .bind(avatar_url)
        .bind(now_rfc3339())
        .execute(&mut *tx)
        .await?;
        created.0
    };

    // Keep the public profile current for the account that most recently
    // signed in. A linked Forgejo login may differ from a GitHub login; the
    // identity table is authoritative for per-provider mapping.
    sqlx::query("UPDATE users SET login = ?2, display_name = ?3, avatar_url = ?4 WHERE id = ?1")
        .bind(user_id)
        .bind(login)
        .bind(display_name)
        .bind(avatar_url)
        .execute(&mut *tx)
        .await?;

    tx.commit().await?;
    get_user(db, user_id).await
}

/// Login a user presents on a given host. Falls back to the public login when
/// no linked identity exists.
pub async fn login_for_provider(
    db: &SqlitePool,
    user_id: i64,
    provider: GitProvider,
) -> AppResult<String> {
    let login: Option<String> =
        sqlx::query_scalar("SELECT login FROM identities WHERE user_id = ?1 AND provider = ?2")
            .bind(user_id)
            .bind(provider.as_str())
            .fetch_optional(db)
            .await?;
    match login {
        Some(login) => Ok(login),
        None => Ok(get_user(db, user_id).await?.login),
    }
}

/// Look up a user by a login on any provider. Used by the share dialog.
pub async fn find_user_for_share(db: &SqlitePool, login: &str) -> AppResult<Option<User>> {
    let row: Option<UserRow> = sqlx::query_as(
        "SELECT u.id, u.forgejo_id, u.login, u.display_name, u.avatar_url \
         FROM users u \
         WHERE lower(u.login) = lower(?1) \
            OR EXISTS (SELECT 1 FROM identities i WHERE i.user_id = u.id AND lower(i.login) = lower(?1)) \
         ORDER BY u.id LIMIT 1",
    )
    .bind(login)
    .fetch_optional(db)
    .await?;
    Ok(row.map(Into::into))
}

/// Remove one provider identity from a user. The account remains usable through
/// any other linked provider.
pub async fn delete_identity(
    db: &SqlitePool,
    user_id: i64,
    provider: GitProvider,
) -> AppResult<()> {
    sqlx::query("DELETE FROM identities WHERE user_id = ?1 AND provider = ?2")
        .bind(user_id)
        .bind(provider.as_str())
        .execute(db)
        .await?;
    Ok(())
}

pub async fn search_users(db: &SqlitePool, query: &str, limit: i64) -> AppResult<Vec<User>> {
    let pattern = format!("%{}%", query.trim());
    let rows: Vec<UserRow> = sqlx::query_as(
        "SELECT u.id, u.forgejo_id, u.login, u.display_name, u.avatar_url \
         FROM users u \
         WHERE lower(u.login) LIKE lower(?1) OR lower(u.display_name) LIKE lower(?1) \
            OR EXISTS (SELECT 1 FROM identities i WHERE i.user_id = u.id AND lower(i.login) LIKE lower(?1)) \
         ORDER BY u.display_name, u.id LIMIT ?2",
    )
    .bind(pattern)
    .bind(limit.clamp(1, 50))
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().map(Into::into).collect())
}

// ---------------------------------------------------------------------------
// projects
// ---------------------------------------------------------------------------

#[derive(FromRow)]
struct ProjectRow {
    id: i64,
    key: String,
    name: String,
    forgejo_repo: Option<String>,
    provider: String,
    owner_id: Option<i64>,
    visibility: String,
    #[sqlx(default)]
    member_count: i64,
    #[sqlx(default)]
    mirror_comments: i64,
    #[sqlx(default)]
    mirror_labels: i64,
    next_number: i64,
    archived: i64,
}

impl From<ProjectRow> for Project {
    fn from(r: ProjectRow) -> Self {
        Project {
            id: r.id,
            key: r.key,
            name: r.name,
            forgejo_repo: r.forgejo_repo,
            provider: GitProvider::parse(&r.provider).unwrap_or_default(),
            owner_id: r.owner_id,
            visibility: r.visibility,
            member_count: r.member_count,
            remotes: Vec::new(),
            mirror_comments: r.mirror_comments != 0,
            mirror_labels: r.mirror_labels != 0,
            next_number: r.next_number,
            archived: r.archived != 0,
        }
    }
}

const PROJECT_COLS: &str = "id, key, name, forgejo_repo, provider, owner_id, visibility, \
    mirror_comments, mirror_labels, next_number, archived";

/// Project columns plus the share count used by the UI.
const PROJECT_SELECT: &str = "p.id, p.key, p.name, p.forgejo_repo, p.provider, p.owner_id, \
    p.visibility, p.next_number, p.archived, p.mirror_comments, p.mirror_labels, \
    (SELECT COUNT(*) FROM project_shares s WHERE s.project_id = p.id) AS member_count";

/// Attach a project's remotes (BB-366 §1) to a row-mapped project. Projects
/// are few, so the per-project query is fine.
async fn hydrate_project(db: &SqlitePool, mut project: Project) -> AppResult<Project> {
    project.remotes = list_project_remotes(db, project.id).await?;
    Ok(project)
}

pub async fn list_projects(db: &SqlitePool) -> AppResult<Vec<Project>> {
    let rows: Vec<ProjectRow> = sqlx::query_as(&format!(
        "SELECT {PROJECT_SELECT} FROM projects p ORDER BY p.key"
    ))
    .fetch_all(db)
    .await?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        out.push(hydrate_project(db, row.into()).await?);
    }
    Ok(out)
}

/// Projects the user can read: public ones plus private ones they own or are
/// a member of.
pub async fn list_projects_for(db: &SqlitePool, user_id: i64) -> AppResult<Vec<Project>> {
    let rows: Vec<ProjectRow> = sqlx::query_as(&format!(
        "SELECT {PROJECT_SELECT} FROM projects p \
         WHERE p.visibility = 'public' OR p.owner_id = ?1 \
            OR EXISTS (SELECT 1 FROM project_shares s WHERE s.project_id = p.id AND s.user_id = ?1) \
         ORDER BY p.key"
    ))
    .bind(user_id)
    .fetch_all(db)
    .await?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        out.push(hydrate_project(db, row.into()).await?);
    }
    Ok(out)
}

/// True when the user owns or has been explicitly shared into at least one
/// project. Used to decide whether a first GitHub sign-in should be pushed
/// toward App installation: a viewer with a shared project should not be.
pub async fn user_has_own_or_shared_project(db: &SqlitePool, user_id: i64) -> AppResult<bool> {
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM projects p \
         WHERE p.owner_id = ?1 \
            OR EXISTS (SELECT 1 FROM project_shares s WHERE s.project_id = p.id AND s.user_id = ?1)",
    )
    .bind(user_id)
    .fetch_one(db)
    .await?;
    Ok(count > 0)
}

pub async fn get_project(db: &SqlitePool, id: i64) -> AppResult<Project> {
    let row: ProjectRow = sqlx::query_as(&format!(
        "SELECT {PROJECT_SELECT} FROM projects p WHERE p.id = ?1"
    ))
    .bind(id)
    .fetch_optional(db)
    .await?
    .ok_or(AppError::NotFound)?;
    hydrate_project(db, row.into()).await
}

pub async fn get_project_by_key(db: &SqlitePool, key: &str) -> AppResult<Project> {
    let row: ProjectRow = sqlx::query_as(&format!(
        "SELECT {PROJECT_SELECT} FROM projects p WHERE p.key = ?1"
    ))
    .bind(key)
    .fetch_optional(db)
    .await?
    .ok_or(AppError::NotFound)?;
    hydrate_project(db, row.into()).await
}

/// Resolve a project by numeric id or by key, same convention as
/// `NewIssue::project`.
pub async fn find_project(db: &SqlitePool, s: &str) -> AppResult<Project> {
    if let Ok(id) = s.parse::<i64>() {
        if let Ok(p) = get_project(db, id).await {
            return Ok(p);
        }
    }
    get_project_by_key(db, s).await
}

pub async fn get_project_by_repo(
    db: &SqlitePool,
    provider: GitProvider,
    repo: &str,
) -> AppResult<Project> {
    let row: Option<ProjectRow> = sqlx::query_as(&format!(
        "SELECT {PROJECT_SELECT} FROM projects p WHERE p.forgejo_repo = ?1 AND p.provider = ?2"
    ))
    .bind(repo)
    .bind(provider.as_str())
    .fetch_optional(db)
    .await?;
    if let Some(row) = row {
        return hydrate_project(db, row.into()).await;
    }
    // BB-366: a mirror remote's repo resolves its project too, so mirror
    // webhooks/reconcile land on the primary card instead of being dropped.
    let row: ProjectRow = sqlx::query_as(&format!(
        "SELECT {PROJECT_SELECT} FROM projects p \
         JOIN project_remotes r ON r.project_id = p.id AND r.provider = ?2 AND r.repo = ?1 AND r.enabled = 1 \
         LIMIT 1"
    ))
    .bind(repo)
    .bind(provider.as_str())
    .fetch_optional(db)
    .await?
    .ok_or(AppError::NotFound)?;
    hydrate_project(db, row.into()).await
}

/// The project a `(provider, repo)` remote belongs to, if any (BB-366 §1).
pub async fn get_project_by_remote(
    db: &SqlitePool,
    provider: GitProvider,
    repo: &str,
) -> AppResult<Project> {
    let remote = get_remote(db, provider, repo)
        .await?
        .ok_or(AppError::NotFound)?;
    get_project(db, remote.project_id).await
}

// --- project remotes (BB-366 §1) ------------------------------------------

#[derive(FromRow)]
struct ProjectRemoteRow {
    id: i64,
    project_id: i64,
    provider: String,
    repo: String,
    role: String,
    base_branch: Option<String>,
    enabled: i64,
}

impl From<ProjectRemoteRow> for ProjectRemote {
    fn from(r: ProjectRemoteRow) -> Self {
        ProjectRemote {
            id: r.id,
            project_id: r.project_id,
            provider: GitProvider::parse(&r.provider).unwrap_or_default(),
            repo: r.repo,
            role: RemoteRole::parse(&r.role).unwrap_or(RemoteRole::Primary),
            base_branch: r.base_branch,
            enabled: r.enabled != 0,
        }
    }
}

const REMOTE_COLS: &str = "id, project_id, provider, repo, role, base_branch, enabled";

pub async fn list_project_remotes(
    db: &SqlitePool,
    project_id: i64,
) -> AppResult<Vec<ProjectRemote>> {
    let rows: Vec<ProjectRemoteRow> = sqlx::query_as(&format!(
        "SELECT {REMOTE_COLS} FROM project_remotes WHERE project_id = ?1 ORDER BY provider, repo"
    ))
    .bind(project_id)
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().map(Into::into).collect())
}

pub async fn get_remote(
    db: &SqlitePool,
    provider: GitProvider,
    repo: &str,
) -> AppResult<Option<ProjectRemote>> {
    let row: Option<ProjectRemoteRow> = sqlx::query_as(&format!(
        "SELECT {REMOTE_COLS} FROM project_remotes WHERE provider = ?1 AND repo = ?2"
    ))
    .bind(provider.as_str())
    .bind(repo)
    .fetch_optional(db)
    .await?;
    Ok(row.map(Into::into))
}

/// The primary remote for a project, when one is attached.
pub async fn get_primary_remote(
    db: &SqlitePool,
    project_id: i64,
) -> AppResult<Option<ProjectRemote>> {
    let row: Option<ProjectRemoteRow> = sqlx::query_as(&format!(
        "SELECT {REMOTE_COLS} FROM project_remotes WHERE project_id = ?1 AND role = 'primary' LIMIT 1"
    ))
    .bind(project_id)
    .fetch_optional(db)
    .await?;
    Ok(row.map(Into::into))
}

/// Keep the legacy primary columns (`projects.provider` / `forgejo_repo`)
/// pointing at the project's primary remote. Runs on a transaction
/// executor so flips stay atomic.
async fn sync_primary_columns(
    exec: &mut SqliteConnection,
    project_id: i64,
) -> AppResult<()> {
    let primary: Option<(String, String)> = sqlx::query_as(
        "SELECT provider, repo FROM project_remotes WHERE project_id = ?1 AND role = 'primary' LIMIT 1",
    )
    .bind(project_id)
    .fetch_optional(&mut *exec)
    .await?;
    match primary {
        Some((provider, repo)) => {
            sqlx::query("UPDATE projects SET provider = ?2, forgejo_repo = ?3 WHERE id = ?1")
                .bind(project_id)
                .bind(provider)
                .bind(repo)
                .execute(&mut *exec)
                .await?;
        }
        None => {
            sqlx::query("UPDATE projects SET forgejo_repo = NULL WHERE id = ?1")
                .bind(project_id)
                .execute(&mut *exec)
                .await?;
        }
    }
    Ok(())
}

/// Attach (or update) a remote. `role = primary` demotes any previous
/// primary to mirror in the same transaction and repoints the legacy
/// primary columns. Also ensures the provider-aware sync-state row exists
/// and is enabled.
pub async fn upsert_remote(
    db: &SqlitePool,
    project_id: i64,
    provider: GitProvider,
    repo: &str,
    role: RemoteRole,
    base_branch: Option<&str>,
) -> AppResult<ProjectRemote> {
    let ts = now_rfc3339();
    let mut tx = crate::db::begin_write(db).await?;
    // Never steal another project's remote via the ON CONFLICT upsert below:
    // a (provider, repo) belongs to at most one project.
    let owner: Option<i64> = sqlx::query_scalar(
        "SELECT project_id FROM project_remotes WHERE provider = ?1 AND repo = ?2",
    )
    .bind(provider.as_str())
    .bind(repo)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(other) = owner {
        if other != project_id {
            tx.rollback().await.ok();
            return Err(AppError::Conflict(format!(
                "{repo} is already a {} remote of project {other}",
                provider.label()
            )));
        }
    }
    if role == RemoteRole::Primary {
        sqlx::query(
            "UPDATE project_remotes SET role = 'mirror', updated_at = ?2 WHERE project_id = ?1 AND role = 'primary'",
        )
        .bind(project_id)
        .bind(&ts)
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query(
        "INSERT INTO project_remotes (project_id, provider, repo, role, base_branch, enabled, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6, ?6)
         ON CONFLICT(provider, repo) DO UPDATE SET
             project_id = excluded.project_id, role = excluded.role,
             base_branch = COALESCE(excluded.base_branch, project_remotes.base_branch),
             enabled = 1, updated_at = excluded.updated_at",
    )
    .bind(project_id)
    .bind(provider.as_str())
    .bind(repo)
    .bind(role.as_str())
    .bind(base_branch)
    .bind(&ts)
    .execute(&mut *tx)
    .await
    .map_err(|e| match e {
        sqlx::Error::Database(dbe) if dbe.is_unique_violation() => AppError::Conflict(
            "that repo is already a remote of another project".into(),
        ),
        other => AppError::Db(other),
    })?;
    sqlx::query(
        "INSERT INTO repo_sync_state (provider, forgejo_repo, enabled) VALUES (?1, ?2, 1)
         ON CONFLICT(provider, forgejo_repo) DO UPDATE SET enabled = 1",
    )
    .bind(provider.as_str())
    .bind(repo)
    .execute(&mut *tx)
    .await?;
    sync_primary_columns(&mut tx, project_id).await?;
    tx.commit().await?;
    get_remote(db, provider, repo)
        .await?
        .ok_or(AppError::Db(sqlx::Error::RowNotFound))
}

/// Refuse when `(provider, repo)` already belongs to another project.
/// Legacy repo-mapping writes validate with this BEFORE touching the
/// legacy columns, so a conflict can never leave columns/remotes desynced.
pub async fn validate_remote_owner(
    db: &SqlitePool,
    project_id: i64,
    provider: GitProvider,
    repo: &str,
) -> AppResult<()> {
    if let Some(existing) = get_remote(db, provider, repo).await? {
        if existing.project_id != project_id {
            return Err(AppError::Conflict(format!(
                "{repo} is already a {} remote of project {}",
                provider.label(),
                existing.project_id
            )));
        }
    }
    Ok(())
}

/// Ensure a primary remote row exists for `(project, provider, repo)`,
/// creating it as primary when the project has no primary yet, mirror
/// otherwise. Used by every legacy repo-mapping write path so the remotes
/// table stays in step with `projects.provider`/`forgejo_repo`.
pub async fn ensure_primary_remote(
    db: &SqlitePool,
    project_id: i64,
    provider: GitProvider,
    repo: &str,
) -> AppResult<ProjectRemote> {
    if let Some(existing) = get_remote(db, provider, repo).await? {
        if existing.project_id == project_id {
            return Ok(existing);
        }
    }
    let role = match get_primary_remote(db, project_id).await? {
        None => RemoteRole::Primary,
        Some(_) => RemoteRole::Mirror,
    };
    upsert_remote(db, project_id, provider, repo, role, None).await
}

/// Flip a project's primary provider (BB-366 §9): demote the current
/// primary to mirror, promote the target provider's remote, repoint the
/// legacy primary columns, and swap canonical/secondary refs on cards
/// that already carry a target-provider ref. Card keys never change;
/// each swapped card gets a `canonical_provider` audit row. Returns the
/// updated project and how many cards were swapped. When several remotes
/// exist for the target provider, the earliest attached one is promoted.
pub async fn flip_project_primary(
    db: &SqlitePool,
    project_id: i64,
    to_provider: GitProvider,
) -> AppResult<(Project, i64)> {
    let target_id: Option<i64> = sqlx::query_scalar(
        "SELECT id FROM project_remotes WHERE project_id = ?1 AND provider = ?2 AND enabled = 1 ORDER BY id LIMIT 1",
    )
    .bind(project_id)
    .bind(to_provider.as_str())
    .fetch_optional(db)
    .await?;
    let Some(remote_id) = target_id else {
        return Err(AppError::Conflict(format!(
            "project has no enabled {} remote to flip to; attach one first (POST /api/projects/{}/remotes)",
            to_provider.label(),
            project_id
        )));
    };
    flip_to_remote(db, project_id, remote_id, to_provider).await
}

/// Promote one specific remote row to primary (see
/// [`flip_project_primary`]). Exactly that row becomes primary — never
/// every remote of the provider, so same-provider multi-mirror projects
/// keep the one-primary invariant.
pub async fn flip_to_remote(
    db: &SqlitePool,
    project_id: i64,
    remote_id: i64,
    to_provider: GitProvider,
) -> AppResult<(Project, i64)> {
    let ts = now_rfc3339();
    let mut tx = crate::db::begin_write(db).await?;
    let target: Option<(i64, String)> = sqlx::query_as(
        "SELECT id, role FROM project_remotes WHERE id = ?1 AND project_id = ?2 AND provider = ?3 AND enabled = 1 LIMIT 1",
    )
    .bind(remote_id)
    .bind(project_id)
    .bind(to_provider.as_str())
    .fetch_optional(&mut *tx)
    .await?;
    let Some((_id, _role)) = target else {
        tx.rollback().await.ok();
        return Err(AppError::NotFound);
    };
    // Same-provider repoint (e.g. detach promotes the remaining mirror on
    // the same host): remote roles move, but canonical refs do not swap
    // and no audit rows are written (from == to would mislabel them).
    let current_primary: Option<String> =
        sqlx::query_scalar("SELECT provider FROM projects WHERE id = ?1")
            .bind(project_id)
            .fetch_optional(&mut *tx)
            .await?;
    let do_swap = current_primary.as_deref() != Some(to_provider.as_str());
    sqlx::query(
        "UPDATE project_remotes SET role = 'mirror', updated_at = ?2 WHERE project_id = ?1 AND role = 'primary'",
    )
    .bind(project_id)
    .bind(&ts)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE project_remotes SET role = 'primary', updated_at = ?2 WHERE id = ?1",
    )
    .bind(remote_id)
    .bind(&ts)
    .execute(&mut *tx)
    .await?;

    // Swap canonical/secondary on cards known on the target provider.
    // The canonical UNIQUE(forgejo_repo, forgejo_number) has NO provider
    // column, so on same-slug pilots a swapped pair can collide with an
    // *unaffected* card's canonical pair (and likewise for the alt index).
    // Compute every card's final pairs in memory, null all of them first
    // (NULLs are distinct in both indexes), then assign finals.
    #[derive(FromRow, Clone)]
    struct FlipRow {
        id: i64,
        provider: String,
        forgejo_repo: Option<String>,
        forgejo_number: Option<i64>,
        alt_provider: Option<String>,
        alt_repo: Option<String>,
        alt_number: Option<i64>,
    }
    let all: Vec<FlipRow> = sqlx::query_as(
        "SELECT id, provider, forgejo_repo, forgejo_number, alt_provider, alt_repo, alt_number \
         FROM issues WHERE project_id = ?1 \
         AND (forgejo_repo IS NOT NULL OR alt_repo IS NOT NULL)",
    )
    .bind(project_id)
    .fetch_all(&mut *tx)
    .await?;
    let from_provider = match to_provider {
        GitProvider::Forgejo => GitProvider::Github,
        GitProvider::Github => GitProvider::Forgejo,
    };
    struct FlipFinal {
        id: i64,
        provider: String,
        canonical: Option<(String, i64)>,
        alt: Option<(String, String, i64)>,
        swapped: bool,
    }
    let mut finals: Vec<FlipFinal> = Vec::with_capacity(all.len());
    for row in &all {
        let swapped = do_swap
            && row.alt_provider.as_deref() == Some(to_provider.as_str())
            && row.alt_repo.is_some()
            && row.alt_number.is_some();
        if swapped {
            finals.push(FlipFinal {
                id: row.id,
                provider: to_provider.as_str().to_string(),
                canonical: row.alt_repo.clone().zip(row.alt_number),
                alt: row
                    .forgejo_repo
                    .clone()
                    .zip(row.forgejo_number)
                    .map(|(r, n)| (from_provider.as_str().to_string(), r, n)),
                swapped: true,
            });
        } else {
            finals.push(FlipFinal {
                id: row.id,
                provider: row.provider.clone(),
                canonical: row.forgejo_repo.clone().zip(row.forgejo_number),
                alt: row
                    .alt_provider
                    .clone()
                    .zip(row.alt_repo.clone())
                    .zip(row.alt_number)
                    .map(|((p, r), n)| (p, r, n)),
                swapped: false,
            });
        }
    }
    for row in &all {
        sqlx::query(
            "UPDATE issues SET forgejo_repo = NULL, forgejo_number = NULL, \
                 alt_provider = NULL, alt_repo = NULL, alt_number = NULL, updated_at = ?2 WHERE id = ?1",
        )
        .bind(row.id)
        .bind(&ts)
        .execute(&mut *tx)
        .await?;
    }
    let mut count: i64 = 0;
    for fin in &finals {
        let (canon_repo, canon_number) = match &fin.canonical {
            Some((r, n)) => (Some(r.as_str()), Some(*n)),
            None => (None, None),
        };
        let (alt_provider, alt_repo, alt_number) = match &fin.alt {
            Some((p, r, n)) => (Some(p.as_str()), Some(r.as_str()), Some(*n)),
            None => (None, None, None),
        };
        sqlx::query(
            "UPDATE issues SET provider = ?2, forgejo_repo = ?3, forgejo_number = ?4, \
                 alt_provider = ?5, alt_repo = ?6, alt_number = ?7, updated_at = ?8 WHERE id = ?1",
        )
        .bind(fin.id)
        .bind(&fin.provider)
        .bind(canon_repo)
        .bind(canon_number)
        .bind(alt_provider)
        .bind(alt_repo)
        .bind(alt_number)
        .bind(&ts)
        .execute(&mut *tx)
        .await?;
        if fin.swapped {
            count += 1;
            sqlx::query(
                "INSERT INTO sync_log (issue_id, field, old_value, new_value, source, actor_id, at)
                 VALUES (?1, 'canonical_provider', ?2, ?3, 'breadboard', NULL, ?4)",
            )
            .bind(fin.id)
            .bind(from_provider.as_str())
            .bind(to_provider.as_str())
            .bind(&ts)
            .execute(&mut *tx)
            .await?;
        }
    }
    sync_primary_columns(&mut tx, project_id).await?;
    tx.commit().await?;
    Ok((get_project(db, project_id).await?, count))
}

/// Patch one remote. Setting the primary role flips (see
/// [`flip_project_primary`]); disabling stops its sync without detaching it.
pub async fn update_remote(
    db: &SqlitePool,
    project_id: i64,
    remote_id: i64,
    role: Option<RemoteRole>,
    base_branch: Option<Option<String>>,
    enabled: Option<bool>,
) -> AppResult<ProjectRemote> {
    let remote: Option<ProjectRemoteRow> = sqlx::query_as(&format!(
        "SELECT {REMOTE_COLS} FROM project_remotes WHERE id = ?1 AND project_id = ?2"
    ))
    .bind(remote_id)
    .bind(project_id)
    .fetch_optional(db)
    .await?;
    let Some(row) = remote else {
        return Err(AppError::NotFound);
    };
    let remote: ProjectRemote = row.into();
    if let Some(enabled) = enabled {
        sqlx::query("UPDATE project_remotes SET enabled = ?2, updated_at = ?3 WHERE id = ?1")
            .bind(remote_id)
            .bind(enabled as i64)
            .bind(now_rfc3339())
            .execute(db)
            .await?;
        sqlx::query(
            "UPDATE repo_sync_state SET enabled = ?2 WHERE provider = ?3 AND forgejo_repo = ?4",
        )
        .bind(enabled as i64)
        .bind(remote.provider.as_str())
        .bind(&remote.repo)
        .execute(db)
        .await?;
    }
    if let Some(base) = &base_branch {
        sqlx::query("UPDATE project_remotes SET base_branch = ?2, updated_at = ?3 WHERE id = ?1")
            .bind(remote_id)
            .bind(base.as_deref())
            .bind(now_rfc3339())
            .execute(db)
            .await?;
    }
    if role == Some(RemoteRole::Primary) {
        let (project, _) = flip_to_remote(db, project_id, remote_id, remote.provider).await?;
        return project
            .remotes
            .into_iter()
            .find(|r| r.id == remote_id)
            .ok_or(AppError::NotFound);
    }
    if role == Some(RemoteRole::Mirror) && remote.role == RemoteRole::Primary {
        return Err(AppError::Conflict(
            "cannot demote the only primary; flip to the other remote instead".into(),
        ));
    }
    get_project(db, project_id)
        .await?
        .remotes
        .into_iter()
        .find(|r| r.id == remote_id)
        .ok_or(AppError::NotFound)
}

/// Detach a remote (and disable its sync). Refuses to detach the sole
/// primary while other remotes remain: flip first, then detach.
pub async fn delete_remote(db: &SqlitePool, project_id: i64, remote_id: i64) -> AppResult<()> {
    let mut tx = crate::db::begin_write(db).await?;
    let row: Option<ProjectRemoteRow> = sqlx::query_as(&format!(
        "SELECT {REMOTE_COLS} FROM project_remotes WHERE id = ?1 AND project_id = ?2"
    ))
    .bind(remote_id)
    .bind(project_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(row) = row else {
        return Err(AppError::NotFound);
    };
    let remote: ProjectRemote = row.into();
    if remote.role == RemoteRole::Primary {
        let others: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM project_remotes WHERE project_id = ?1 AND id != ?2",
        )
        .bind(project_id)
        .bind(remote_id)
        .fetch_one(&mut *tx)
        .await?;
        if others > 0 {
            return Err(AppError::Conflict(
                "cannot detach the primary remote while other remotes remain; flip primary first"
                    .into(),
            ));
        }
    }
    sqlx::query("DELETE FROM project_remotes WHERE id = ?1")
        .bind(remote_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "UPDATE repo_sync_state SET enabled = 0 WHERE provider = ?1 AND forgejo_repo = ?2",
    )
    .bind(remote.provider.as_str())
    .bind(&remote.repo)
    .execute(&mut *tx)
    .await?;
    sync_primary_columns(&mut tx, project_id).await?;
    tx.commit().await?;
    Ok(())
}

/// Create the project if its key is free, or attach the repo to the existing
/// one. Used by `POST /api/repos`.
pub async fn upsert_project_for_repo(
    db: &SqlitePool,
    key: &str,
    name: &str,
    repo: &str,
    provider: GitProvider,
    owner_id: Option<i64>,
) -> AppResult<Project> {
    let (prefix, repo) = crate::git::parse_repo_ref(repo).map_err(|e| AppError::bad_request(e.to_string()))?;
    let provider = prefix.unwrap_or(provider);
    let repo = repo.as_str();
    if let Ok(p) = get_project_by_key(db, key).await {
        // Validate remote ownership BEFORE the legacy column writes so a
        // conflict cannot leave columns/remotes desynced (BB-366 review).
        validate_remote_owner(db, p.id, provider, repo).await?;
        if p.forgejo_repo.as_deref() != Some(repo) || p.provider != provider {
            sqlx::query("UPDATE projects SET forgejo_repo = ?2, provider = ?3 WHERE id = ?1")
                .bind(p.id)
                .bind(repo)
                .bind(provider.as_str())
                .execute(db)
                .await?;
        }
        // Keep the remotes table in step with the legacy columns (BB-366):
        // the mapped repo becomes the primary remote (demoting any prior
        // primary to mirror) so cols and remotes never desync.
        upsert_remote(db, p.id, provider, repo, RemoteRole::Primary, None).await?;
        if p.owner_id.is_none() {
            sqlx::query("UPDATE projects SET owner_id = ?2 WHERE id = ?1")
                .bind(p.id)
                .bind(owner_id)
                .execute(db)
                .await?;
        }
        return get_project(db, p.id).await;
    }
    create_project(
        db,
        &NewProject {
            key: key.to_string(),
            name: name.to_string(),
            forgejo_repo: Some(repo.to_string()),
            provider,
            visibility: None,
        },
        owner_id,
    )
    .await
}

fn normalize_visibility(value: Option<&str>) -> AppResult<String> {
    match value.map(str::trim).filter(|v| !v.is_empty()) {
        None => Ok("private".to_string()),
        Some("public" | "private") => Ok(value.unwrap().trim().to_string()),
        Some(_) => Err(AppError::bad_request(
            "visibility must be `public` or `private`",
        )),
    }
}

pub async fn create_project(
    db: &SqlitePool,
    new: &NewProject,
    owner_id: Option<i64>,
) -> AppResult<Project> {
    new.validate().map_err(AppError::BadRequest)?;
    let visibility = normalize_visibility(new.visibility.as_deref())?;
    let (prefix, repo) = match new.forgejo_repo.as_deref() {
        Some(repo) => {
            let (prefix, bare) =
                crate::git::parse_repo_ref(repo).map_err(|e| AppError::bad_request(e.to_string()))?;
            (prefix, Some(bare))
        }
        None => (None, None),
    };
    let provider = prefix.unwrap_or(new.provider);
    // Validate remote ownership BEFORE the insert so a conflict cannot
    // leave an orphan project row with legacy columns but zero remotes
    // (BB-366 round-4 finding; project_id -1 matches no owner).
    if let Some(repo) = &repo {
        validate_remote_owner(db, -1, provider, repo).await?;
    }
    let row: ProjectRow = sqlx::query_as(&format!(
        "INSERT INTO projects (key, name, forgejo_repo, provider, owner_id, visibility) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6) RETURNING {PROJECT_COLS}"
    ))
    .bind(&new.key)
    .bind(&new.name)
    .bind(&repo)
    .bind(provider.as_str())
    .bind(owner_id)
    .bind(&visibility)
    .fetch_one(db)
    .await
    .map_err(|e| match e {
        sqlx::Error::Database(dbe) if dbe.is_unique_violation() => {
            AppError::Conflict(format!("project key `{}` or repo already exists", new.key))
        }
        other => AppError::Db(other),
    })?;
    let project: Project = row.into();
    if let Some(repo) = &project.forgejo_repo {
        ensure_primary_remote(db, project.id, provider, repo).await?;
    }
    hydrate_project(db, project).await
}

pub async fn update_project(
    db: &SqlitePool,
    id: i64,
    patch: &crate::dto::ProjectPatch,
) -> AppResult<Project> {
    if patch.is_empty() {
        return get_project(db, id).await;
    }
    // Validate any repo-mapping change BEFORE the field writes below, so
    // a combined patch (name + repo switch) cannot partially apply when
    // the remote-upsert later conflicts (BB-366 round-4 finding).
    if patch.forgejo_repo.is_some() || patch.provider.is_some() {
        let current = get_project(db, id).await?;
        let (target_repo, effective) = match &patch.forgejo_repo {
            Some(Some(raw)) => {
                let (prefix, bare) = crate::git::parse_repo_ref(raw)
                    .map_err(|e| AppError::bad_request(e.to_string()))?;
                (
                    Some(bare),
                    prefix.or(patch.provider).unwrap_or(current.provider),
                )
            }
            Some(None) => (None, current.provider),
            None => (
                current.forgejo_repo.clone(),
                patch.provider.unwrap_or(current.provider),
            ),
        };
        if let Some(repo) = &target_repo {
            validate_remote_owner(db, id, effective, repo).await?;
        }
    }
    if let Some(name) = &patch.name {
        if name.trim().is_empty() {
            return Err(AppError::bad_request("name must not be empty"));
        }
        sqlx::query("UPDATE projects SET name = ?2 WHERE id = ?1")
            .bind(id)
            .bind(name.trim())
            .execute(db)
            .await?;
    }
    if let Some(archived) = patch.archived {
        sqlx::query("UPDATE projects SET archived = ?2 WHERE id = ?1")
            .bind(id)
            .bind(archived as i64)
            .execute(db)
            .await?;
    }
    if let Some(visibility) = &patch.visibility {
        let visibility = normalize_visibility(Some(visibility))?;
        sqlx::query("UPDATE projects SET visibility = ?2 WHERE id = ?1")
            .bind(id)
            .bind(visibility)
            .execute(db)
            .await?;
    }
    let mut resolved_provider = patch.provider;
    if let Some(repo) = &patch.forgejo_repo {
        let (prefix, bare) = match repo {
            Some(repo) => {
                let (prefix, bare) =
                    crate::git::parse_repo_ref(repo).map_err(|e| AppError::bad_request(e.to_string()))?;
                (prefix, Some(bare))
            }
            None => (None, None),
        };
        if prefix.is_some() {
            resolved_provider = prefix;
        }
        // Validate remote ownership BEFORE the legacy column writes below
        // (and before the later remote upsert can fail), so a conflict
        // leaves columns and remotes unchanged (BB-366 review).
        if let Some(bare_repo) = &bare {
            let effective = match resolved_provider {
                Some(p) => p,
                None => get_project(db, id).await?.provider,
            };
            validate_remote_owner(db, id, effective, bare_repo).await?;
        }
        sqlx::query("UPDATE projects SET forgejo_repo = ?2 WHERE id = ?1")
            .bind(id)
            .bind(bare.as_deref())
            .execute(db)
            .await
            .map_err(|e| match e {
                sqlx::Error::Database(d) if d.is_unique_violation() => {
                    AppError::Conflict("that repo is already mapped to another project".into())
                }
                other => AppError::Db(other),
            })?;
    }
    if let Some(provider) = resolved_provider {
        // Provider-only switch: validate the (new provider, current repo)
        // remote ownership before the column write (see forgejo_repo arm).
        if patch.forgejo_repo.is_none() {
            if let Some(current_repo) =
                sqlx::query_scalar::<_, Option<String>>("SELECT forgejo_repo FROM projects WHERE id = ?1")
                    .bind(id)
                    .fetch_optional(db)
                    .await?
                    .flatten()
            {
                validate_remote_owner(db, id, provider, &current_repo).await?;
            }
        }
        sqlx::query("UPDATE projects SET provider = ?2 WHERE id = ?1")
            .bind(id)
            .bind(provider.as_str())
            .execute(db)
            .await?;
    }
    if let Some(mirror) = patch.mirror_comments {
        sqlx::query("UPDATE projects SET mirror_comments = ?2 WHERE id = ?1")
            .bind(id)
            .bind(mirror as i64)
            .execute(db)
            .await?;
    }
    if let Some(mirror) = patch.mirror_labels {
        sqlx::query("UPDATE projects SET mirror_labels = ?2 WHERE id = ?1")
            .bind(id)
            .bind(mirror as i64)
            .execute(db)
            .await?;
    }
    // Keep remotes in step with the legacy primary columns (BB-366):
    // a repo mapping patch makes that (provider, repo) the primary remote;
    // detaching removes the project's remotes for the old repo.
    if patch.forgejo_repo.is_some() || patch.provider.is_some() {
        let project = get_project(db, id).await?;
        match &project.forgejo_repo {
            Some(repo) => {
                // Legacy repo switch: the newly mapped repo becomes the
                // primary remote (prior primary demotes to mirror), so
                // projects.provider/forgejo_repo and remotes agree.
                upsert_remote(db, id, project.provider, repo, RemoteRole::Primary, None).await?;
            }
            None => {
                sqlx::query(
                    "DELETE FROM project_remotes WHERE project_id = ?1 AND role = 'primary'",
                )
                .bind(id)
                .execute(db)
                .await?;
                // Keep legacy columns + remotes in step: the first ENABLED
                // remaining remote (by row) becomes primary so the project
                // stays syncable. Disabled rows are never promoted; with
                // none enabled the project simply has no primary (native).
                let next = list_project_remotes(db, id)
                    .await?
                    .into_iter()
                    .filter(|r| r.enabled)
                    .min_by_key(|r| r.id);
                if let Some(next) = next {
                    flip_to_remote(db, id, next.id, next.provider).await?;
                }
            }
        }
    }
    get_project(db, id).await
}

// ---------------------------------------------------------------------------
// project shares
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, sqlx::FromRow, serde::Serialize)]
pub struct ProjectShareView {
    pub user_id: i64,
    pub login: String,
    pub display_name: String,
    pub avatar_url: Option<String>,
    pub role: String,
}

pub async fn list_project_shares(
    db: &SqlitePool,
    project_id: i64,
) -> AppResult<Vec<ProjectShareView>> {
    let rows = sqlx::query_as::<_, ProjectShareView>(
        "SELECT s.user_id, u.login, u.display_name, u.avatar_url, s.role \
         FROM project_shares s JOIN users u ON u.id = s.user_id \
         WHERE s.project_id = ?1 ORDER BY s.role, u.display_name",
    )
    .bind(project_id)
    .fetch_all(db)
    .await?;
    Ok(rows)
}

pub async fn upsert_project_share(
    db: &SqlitePool,
    project_id: i64,
    user_id: i64,
    role: &str,
) -> AppResult<()> {
    if !matches!(role, "editor" | "viewer") {
        return Err(AppError::bad_request("role must be `editor` or `viewer`"));
    }
    sqlx::query(
        "INSERT INTO project_shares (project_id, user_id, role, created_at) \
         VALUES (?1, ?2, ?3, ?4) \
         ON CONFLICT(project_id, user_id) DO UPDATE SET role = excluded.role",
    )
    .bind(project_id)
    .bind(user_id)
    .bind(role)
    .bind(now_rfc3339())
    .execute(db)
    .await?;
    Ok(())
}

pub async fn remove_project_share(db: &SqlitePool, project_id: i64, user_id: i64) -> AppResult<()> {
    sqlx::query("DELETE FROM project_shares WHERE project_id = ?1 AND user_id = ?2")
        .bind(project_id)
        .bind(user_id)
        .execute(db)
        .await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// epics
// ---------------------------------------------------------------------------

#[derive(FromRow)]
struct EpicRow {
    id: i64,
    key: String,
    title: String,
    description: Option<String>,
    project_id: Option<i64>,
    archived: i64,
    created_at: String,
    updated_at: String,
}

impl From<EpicRow> for Epic {
    fn from(r: EpicRow) -> Self {
        Epic {
            id: r.id,
            key: r.key,
            title: r.title,
            description: r.description,
            project_id: r.project_id,
            archived: r.archived != 0,
            created_at: parse_ts(&r.created_at),
            updated_at: parse_ts(&r.updated_at),
        }
    }
}

const EPIC_COLS: &str = "id, key, title, description, project_id, archived, created_at, updated_at";

pub async fn list_epics(db: &SqlitePool) -> AppResult<Vec<Epic>> {
    let rows: Vec<EpicRow> = sqlx::query_as(&format!("SELECT {EPIC_COLS} FROM epics ORDER BY key"))
        .fetch_all(db)
        .await?;
    Ok(rows.into_iter().map(Into::into).collect())
}

pub async fn list_epics_for(
    db: &SqlitePool,
    user_id: i64,
    is_owner: bool,
) -> AppResult<Vec<Epic>> {
    if is_owner {
        return list_epics(db).await;
    }
    let rows: Vec<EpicRow> = sqlx::query_as(&format!(
        "SELECT {EPIC_COLS} FROM epics e \
         WHERE e.project_id IS NOT NULL AND EXISTS ( \
            SELECT 1 FROM projects p WHERE p.id = e.project_id AND ( \
                p.visibility = 'public' OR p.owner_id = ?1 \
                OR EXISTS (SELECT 1 FROM project_shares s WHERE s.project_id = p.id AND s.user_id = ?1))) \
         ORDER BY e.key"
    ))
    .bind(user_id)
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().map(Into::into).collect())
}

pub async fn get_epic(db: &SqlitePool, id: i64) -> AppResult<Epic> {
    let row: EpicRow = sqlx::query_as(&format!("SELECT {EPIC_COLS} FROM epics WHERE id = ?1"))
        .bind(id)
        .fetch_optional(db)
        .await?
        .ok_or(AppError::NotFound)?;
    Ok(row.into())
}

pub async fn get_epic_by_key(db: &SqlitePool, key: &str) -> AppResult<Epic> {
    let row: EpicRow = sqlx::query_as(&format!("SELECT {EPIC_COLS} FROM epics WHERE key = ?1"))
        .bind(key)
        .fetch_optional(db)
        .await?
        .ok_or(AppError::NotFound)?;
    Ok(row.into())
}

pub async fn create_epic(db: &SqlitePool, new: &NewEpic) -> AppResult<Epic> {
    if new.key.trim().is_empty() || new.title.trim().is_empty() {
        return Err(AppError::bad_request("key and title are required"));
    }
    if let Some(project_id) = new.project_id {
        let exists: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM projects WHERE id = ?1")
            .bind(project_id)
            .fetch_one(db)
            .await?;
        if exists == 0 {
            return Err(AppError::bad_request("unknown project_id"));
        }
    }
    let ts = now_rfc3339();
    let row: EpicRow = sqlx::query_as(&format!(
        "INSERT INTO epics (key, title, description, project_id, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?5) RETURNING {EPIC_COLS}"
    ))
    .bind(&new.key)
    .bind(&new.title)
    .bind(&new.description)
    .bind(new.project_id)
    .bind(&ts)
    .fetch_one(db)
    .await
    .map_err(|e| match e {
        sqlx::Error::Database(dbe) if dbe.is_unique_violation() => {
            AppError::Conflict(format!("epic key `{}` already exists", new.key))
        }
        sqlx::Error::Database(dbe) if dbe.is_foreign_key_violation() => {
            AppError::bad_request("unknown project_id")
        }
        other => AppError::Db(other),
    })?;
    Ok(row.into())
}

pub async fn update_epic(
    db: &SqlitePool,
    id: i64,
    patch: &crate::dto::EpicPatch,
) -> AppResult<Epic> {
    let mut did = false;
    if let Some(title) = &patch.title {
        if title.trim().is_empty() {
            return Err(AppError::bad_request("title must not be empty"));
        }
        sqlx::query("UPDATE epics SET title = ?2 WHERE id = ?1")
            .bind(id)
            .bind(title.trim())
            .execute(db)
            .await?;
        did = true;
    }
    if let Some(desc) = &patch.description {
        sqlx::query("UPDATE epics SET description = ?2 WHERE id = ?1")
            .bind(id)
            .bind(desc.as_deref())
            .execute(db)
            .await?;
        did = true;
    }
    if let Some(archived) = patch.archived {
        sqlx::query("UPDATE epics SET archived = ?2 WHERE id = ?1")
            .bind(id)
            .bind(archived as i64)
            .execute(db)
            .await?;
        did = true;
    }
    if did {
        sqlx::query("UPDATE epics SET updated_at = ?2 WHERE id = ?1")
            .bind(id)
            .bind(now_rfc3339())
            .execute(db)
            .await?;
    }
    get_epic(db, id).await
}

pub async fn delete_epic(db: &SqlitePool, id: i64) -> AppResult<()> {
    let n = sqlx::query("DELETE FROM epics WHERE id = ?1")
        .bind(id)
        .execute(db)
        .await?
        .rows_affected();
    if n == 0 {
        return Err(AppError::NotFound);
    }
    Ok(())
}

pub(crate) fn empty_epic_progress() -> [(String, i64); 5] {
    [
        ("backlog".into(), 0),
        ("todo".into(), 0),
        ("doing".into(), 0),
        ("review".into(), 0),
        ("done".into(), 0),
    ]
}

fn fill_epic_progress(
    mut counts: [(String, i64); 5],
    rows: &[(String, i64)],
) -> [(String, i64); 5] {
    for (status, n) in rows {
        if let Some((_, slot)) = counts.iter_mut().find(|(name, _)| name == status) {
            *slot = *n;
        }
    }
    counts
}

/// Per-status child-issue counts for an epic (or, with `epic_id = None`, for
/// issues with no epic; the backlog).
pub async fn epic_progress(db: &SqlitePool, epic_id: i64) -> AppResult<[(String, i64); 5]> {
    let rows: Vec<(String, i64)> =
        sqlx::query_as("SELECT status, COUNT(*) FROM issues WHERE epic_id = ?1 GROUP BY status")
            .bind(epic_id)
            .fetch_all(db)
            .await?;
    Ok(fill_epic_progress(empty_epic_progress(), &rows))
}

/// Per-status child-issue counts for many epics in one grouped query. Every
/// requested id is present in the map, with zero counts when it has no
/// children.
pub async fn epic_progress_for(
    db: &SqlitePool,
    epic_ids: &[i64],
) -> AppResult<HashMap<i64, [(String, i64); 5]>> {
    let mut out: HashMap<i64, [(String, i64); 5]> = epic_ids
        .iter()
        .map(|id| (*id, empty_epic_progress()))
        .collect();
    if epic_ids.is_empty() {
        return Ok(out);
    }
    let ids_json = serde_json::to_string(epic_ids)
        .map_err(|error| AppError::Other(anyhow::anyhow!("encoding epic ids: {error}")))?;
    let rows: Vec<(i64, String, i64)> = sqlx::query_as(
        "SELECT epic_id, status, COUNT(*)
           FROM issues
          WHERE epic_id IN (SELECT value FROM json_each(?1))
          GROUP BY epic_id, status",
    )
    .bind(&ids_json)
    .fetch_all(db)
    .await?;
    let mut grouped: HashMap<i64, Vec<(String, i64)>> = HashMap::new();
    for (epic_id, status, n) in rows {
        grouped.entry(epic_id).or_default().push((status, n));
    }
    for (epic_id, counts) in grouped {
        if let Some(slot) = out.get_mut(&epic_id) {
            *slot = fill_epic_progress(empty_epic_progress(), &counts);
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// cycles
// ---------------------------------------------------------------------------

#[derive(FromRow)]
struct CycleRow {
    id: i64,
    name: String,
    starts_on: String,
    ends_on: String,
    closed: i64,
}

async fn hydrate_cycle(db: &SqlitePool, r: CycleRow) -> AppResult<Cycle> {
    let project_ids = sqlx::query_scalar(
        "SELECT project_id FROM cycle_projects WHERE cycle_id = ?1 ORDER BY project_id",
    )
    .bind(r.id)
    .fetch_all(db)
    .await?;
    Ok(Cycle {
        id: r.id,
        name: r.name,
        starts_on: r.starts_on.parse().unwrap_or_default(),
        ends_on: r.ends_on.parse().unwrap_or_default(),
        closed: r.closed != 0,
        project_ids,
    })
}

const CYCLE_COLS: &str = "id, name, starts_on, ends_on, closed";

pub async fn list_cycles(db: &SqlitePool) -> AppResult<Vec<Cycle>> {
    let rows: Vec<CycleRow> = sqlx::query_as(&format!(
        "SELECT {CYCLE_COLS} FROM cycles ORDER BY starts_on DESC"
    ))
    .fetch_all(db)
    .await?;
    let mut cycles = Vec::with_capacity(rows.len());
    for row in rows {
        cycles.push(hydrate_cycle(db, row).await?);
    }
    Ok(cycles)
}

pub async fn list_cycles_for(
    db: &SqlitePool,
    user_id: i64,
    is_owner: bool,
) -> AppResult<Vec<Cycle>> {
    if is_owner {
        return list_cycles(db).await;
    }
    let rows: Vec<CycleRow> = sqlx::query_as(&format!(
        "SELECT {CYCLE_COLS} FROM cycles c \
         WHERE EXISTS ( \
            SELECT 1 FROM cycle_projects cp JOIN projects p ON p.id = cp.project_id \
             WHERE cp.cycle_id = c.id AND ( \
                p.visibility = 'public' OR p.owner_id = ?1 \
                OR EXISTS (SELECT 1 FROM project_shares s WHERE s.project_id = p.id AND s.user_id = ?1))) \
         ORDER BY c.starts_on DESC"
    ))
    .bind(user_id)
    .fetch_all(db)
    .await?;
    let mut cycles = Vec::with_capacity(rows.len());
    for row in rows {
        cycles.push(hydrate_cycle(db, row).await?);
    }
    Ok(cycles)
}

pub async fn get_cycle(db: &SqlitePool, id: i64) -> AppResult<Cycle> {
    let row: CycleRow = sqlx::query_as(&format!("SELECT {CYCLE_COLS} FROM cycles WHERE id = ?1"))
        .bind(id)
        .fetch_optional(db)
        .await?
        .ok_or(AppError::NotFound)?;
    hydrate_cycle(db, row).await
}

pub async fn create_cycle(db: &SqlitePool, new: &NewCycle) -> AppResult<Cycle> {
    if new.name.trim().is_empty() {
        return Err(AppError::bad_request("name is required"));
    }
    if new.ends_on < new.starts_on {
        return Err(AppError::bad_request(
            "ends_on must be on or after starts_on",
        ));
    }
    let mut tx = crate::db::begin_write(db).await?;
    let row: CycleRow = sqlx::query_as(&format!(
        "INSERT INTO cycles (name, starts_on, ends_on) VALUES (?1, ?2, ?3) RETURNING {CYCLE_COLS}"
    ))
    .bind(&new.name)
    .bind(new.starts_on.to_string())
    .bind(new.ends_on.to_string())
    .fetch_one(&mut *tx)
    .await?;
    for project_id in new
        .project_ids
        .iter()
        .copied()
        .collect::<std::collections::BTreeSet<_>>()
    {
        let exists: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM projects WHERE id = ?1")
            .bind(project_id)
            .fetch_one(&mut *tx)
            .await?;
        if exists == 0 {
            return Err(AppError::bad_request("unknown project id"));
        }
        sqlx::query("INSERT INTO cycle_projects (cycle_id, project_id) VALUES (?1, ?2)")
            .bind(row.id)
            .bind(project_id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    get_cycle(db, row.id).await
}

pub async fn update_cycle_projects(
    db: &SqlitePool,
    id: i64,
    project_ids: &[i64],
) -> AppResult<Cycle> {
    let mut tx = crate::db::begin_write(db).await?;
    let exists: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM cycles WHERE id = ?1")
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    if exists == 0 {
        return Err(AppError::NotFound);
    }
    for project_id in project_ids
        .iter()
        .copied()
        .collect::<std::collections::BTreeSet<_>>()
    {
        let exists: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM projects WHERE id = ?1")
            .bind(project_id)
            .fetch_one(&mut *tx)
            .await?;
        if exists == 0 {
            return Err(AppError::bad_request("unknown project id"));
        }
    }
    sqlx::query("DELETE FROM cycle_projects WHERE cycle_id = ?1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    for project_id in project_ids
        .iter()
        .copied()
        .collect::<std::collections::BTreeSet<_>>()
    {
        sqlx::query("INSERT INTO cycle_projects (cycle_id, project_id) VALUES (?1, ?2)")
            .bind(id)
            .bind(project_id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    get_cycle(db, id).await
}

pub async fn set_cycle_closed(db: &SqlitePool, id: i64, closed: bool) -> AppResult<Cycle> {
    let affected = sqlx::query("UPDATE cycles SET closed = ?2 WHERE id = ?1")
        .bind(id)
        .bind(closed as i64)
        .execute(db)
        .await?
        .rows_affected();
    if affected == 0 {
        return Err(AppError::NotFound);
    }
    get_cycle(db, id).await
}

pub async fn count_cycle_issues(db: &SqlitePool, id: i64) -> AppResult<i64> {
    let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM issues WHERE cycle_id = ?1")
        .bind(id)
        .fetch_one(db)
        .await?;
    Ok(n)
}

// ---------------------------------------------------------------------------
// issues
// ---------------------------------------------------------------------------

#[derive(FromRow)]
struct IssueRow {
    id: i64,
    key: String,
    project_id: i64,
    title: String,
    body: String,
    status: String,
    priority: String,
    #[sqlx(rename = "type")]
    issue_type: String,
    estimate: Option<i64>,
    assignee_id: Option<i64>,
    reporter_id: Option<i64>,
    epic_id: Option<i64>,
    cycle_id: Option<i64>,
    forgejo_repo: Option<String>,
    forgejo_number: Option<i64>,
    provider: String,
    alt_provider: Option<String>,
    alt_repo: Option<String>,
    alt_number: Option<i64>,
    milestone: Option<String>,
    created_at: String,
    updated_at: String,
}

const ISSUE_COLS: &str = "id, key, project_id, title, body, status, priority, type, estimate, \
    assignee_id, reporter_id, epic_id, cycle_id, forgejo_repo, forgejo_number, provider, \
    alt_provider, alt_repo, alt_number, milestone, \
    created_at, updated_at";

/// Fields whose changes are recorded in `sync_log`. Of these, `title` / `body` /
/// `status` / `assignee_id` / `labels` also drive Forgejo writeback;
/// `milestone` is inbound-only.
pub const SYNCED_FIELDS: &[&str] = &[
    "title",
    "body",
    "status",
    "assignee_id",
    "labels",
    "milestone",
];

/// Audited values longer than this keep a bounded preview plus the full
/// value's SHA-256 and character count instead of duplicating whole documents.
const SYNC_LOG_VALUE_CHARS: usize = 1000;

fn sync_log_value(value: Option<&str>) -> Option<String> {
    let value = value?;
    let chars = value.chars().count();
    if chars <= SYNC_LOG_VALUE_CHARS {
        return Some(value.to_string());
    }
    let preview: String = value.chars().take(SYNC_LOG_VALUE_CHARS).collect();
    Some(format!(
        "{preview}... [truncated: {chars} chars, sha256:{}]",
        crate::auth::sha256_hex(value)
    ))
}

async fn hydrate(db: &SqlitePool, r: IssueRow) -> AppResult<Issue> {
    let labels: Vec<String> =
        sqlx::query_scalar("SELECT label FROM issue_labels WHERE issue_id = ?1 ORDER BY label")
            .bind(r.id)
            .fetch_all(db)
            .await?;

    let link_rows: Vec<(i64, String)> =
        sqlx::query_as("SELECT target_id, kind FROM issue_links WHERE issue_id = ?1")
            .bind(r.id)
            .fetch_all(db)
            .await?;

    let last_handoff = latest_handoff(db, r.id).await?;
    let mut issue = finish_issue(r, labels, link_rows);
    issue.last_handoff = last_handoff;
    if let Some(ci) = get_pr_ci_state(db, issue.id).await? {
        apply_ci(&mut issue, &ci);
    }
    Ok(issue)
}

/// Copy a PR CI snapshot onto an issue's read-only visibility fields.
fn apply_ci(issue: &mut Issue, ci: &PrCiState) {
    issue.pr_state = Some(ci.pr_state.clone());
    issue.review_decision = ci.review_decision.clone();
    issue.head_sha = ci.head_sha.clone();
    issue.checks = ci.checks.clone();
}

/// [`hydrate`] on a caller-held connection so a write transaction reads the
/// row, labels, links and latest handoff within its lock.
async fn hydrate_conn(conn: &mut SqliteConnection, r: IssueRow) -> AppResult<Issue> {
    let labels: Vec<String> =
        sqlx::query_scalar("SELECT label FROM issue_labels WHERE issue_id = ?1 ORDER BY label")
            .bind(r.id)
            .fetch_all(&mut *conn)
            .await?;

    let link_rows: Vec<(i64, String)> =
        sqlx::query_as("SELECT target_id, kind FROM issue_links WHERE issue_id = ?1")
            .bind(r.id)
            .fetch_all(&mut *conn)
            .await?;

    let last_handoff = latest_handoff_conn(conn, r.id).await?;
    let mut issue = finish_issue(r, labels, link_rows);
    issue.last_handoff = last_handoff;
    Ok(issue)
}

/// Hydrate a page in two grouped queries instead of two per row. A list of N
/// issues costs 3 queries total (base select, labels, links), so the request
/// cost no longer grows with the page size (BB-126).
async fn hydrate_rows(db: &SqlitePool, rows: Vec<IssueRow>) -> AppResult<Vec<Issue>> {
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<i64> = rows.iter().map(|r| r.id).collect();

    let mut labels_qb: sqlx::QueryBuilder<sqlx::Sqlite> =
        sqlx::QueryBuilder::new("SELECT issue_id, label FROM issue_labels WHERE issue_id IN (");
    {
        let mut separated = labels_qb.separated(", ");
        for id in &ids {
            separated.push_bind(*id);
        }
    }
    labels_qb.push(") ORDER BY issue_id, label");
    let label_rows: Vec<(i64, String)> = labels_qb.build_query_as().fetch_all(db).await?;

    let mut links_qb: sqlx::QueryBuilder<sqlx::Sqlite> = sqlx::QueryBuilder::new(
        "SELECT issue_id, target_id, kind FROM issue_links WHERE issue_id IN (",
    );
    {
        let mut separated = links_qb.separated(", ");
        for id in &ids {
            separated.push_bind(*id);
        }
    }
    links_qb.push(") ORDER BY issue_id");
    let link_rows: Vec<(i64, i64, String)> = links_qb.build_query_as().fetch_all(db).await?;

    // Latest handoff per issue for the page, one grouped query. Ordered newest
    // first so the first row seen for an id wins.
    let mut handoff_qb: sqlx::QueryBuilder<sqlx::Sqlite> = sqlx::QueryBuilder::new(format!(
        "SELECT {} FROM handoff_notes h JOIN issues i ON i.id = h.issue_id WHERE h.issue_id IN (",
        HANDOFF_COLS
    ));
    {
        let mut separated = handoff_qb.separated(", ");
        for id in &ids {
            separated.push_bind(*id);
        }
    }
    handoff_qb.push(") ORDER BY h.created_at DESC, h.id DESC");
    let handoff_rows: Vec<HandoffRow> = handoff_qb.build_query_as().fetch_all(db).await?;
    let mut handoff_by_issue: std::collections::HashMap<i64, HandoffNote> =
        std::collections::HashMap::new();
    for row in handoff_rows {
        handoff_by_issue
            .entry(row.issue_id)
            .or_insert_with(|| row.into());
    }

    #[derive(FromRow)]
    struct CiRow {
        issue_id: i64,
        provider: String,
        pr_state: String,
        review_decision: Option<String>,
        head_sha: Option<String>,
        checks_json: String,
        updated_at: String,
    }
    let mut ci_qb: sqlx::QueryBuilder<sqlx::Sqlite> = sqlx::QueryBuilder::new(
        "SELECT issue_id, provider, pr_state, review_decision, head_sha, checks_json, updated_at \
         FROM pr_ci_state WHERE issue_id IN (",
    );
    {
        let mut separated = ci_qb.separated(", ");
        for id in &ids {
            separated.push_bind(*id);
        }
    }
    ci_qb.push(")");
    let ci_rows: Vec<CiRow> = ci_qb.build_query_as().fetch_all(db).await?;
    let mut ci_by_issue: std::collections::HashMap<i64, PrCiState> =
        std::collections::HashMap::new();
    for row in ci_rows {
        ci_by_issue.insert(
            row.issue_id,
            PrCiState {
                issue_id: row.issue_id,
                provider: GitProvider::parse(&row.provider).unwrap_or_default(),
                pr_state: row.pr_state,
                review_decision: row.review_decision,
                head_sha: row.head_sha,
                checks: serde_json::from_str(&row.checks_json).unwrap_or_default(),
                updated_at: parse_ts(&row.updated_at),
            },
        );
    }

    let mut labels_by_issue: std::collections::HashMap<i64, Vec<String>> =
        std::collections::HashMap::new();
    for (issue_id, label) in label_rows {
        labels_by_issue.entry(issue_id).or_default().push(label);
    }
    let mut links_by_issue: std::collections::HashMap<i64, Vec<(i64, String)>> =
        std::collections::HashMap::new();
    for (issue_id, target_id, kind) in link_rows {
        links_by_issue
            .entry(issue_id)
            .or_default()
            .push((target_id, kind));
    }

    Ok(rows
        .into_iter()
        .map(|r| {
            let labels = labels_by_issue.remove(&r.id).unwrap_or_default();
            let links = links_by_issue.remove(&r.id).unwrap_or_default();
            let last_handoff = handoff_by_issue.remove(&r.id);
            let ci = ci_by_issue.remove(&r.id);
            let mut issue = finish_issue(r, labels, links);
            issue.last_handoff = last_handoff;
            if let Some(ci) = &ci {
                apply_ci(&mut issue, ci);
            }
            issue
        })
        .collect())
}

fn finish_issue(r: IssueRow, labels: Vec<String>, link_rows: Vec<(i64, String)>) -> Issue {
    let links = link_rows
        .into_iter()
        .filter_map(|(target_id, kind)| {
            LinkKind::parse(&kind).map(|kind| IssueLink { kind, target_id })
        })
        .collect();

    Issue {
        id: r.id,
        key: r.key,
        project_id: r.project_id,
        title: r.title,
        body: r.body,
        status: Status::parse(&r.status).unwrap_or(Status::Backlog),
        priority: Priority::parse(&r.priority).unwrap_or(Priority::None),
        issue_type: IssueType::parse(&r.issue_type).unwrap_or(IssueType::Issue),
        estimate: r.estimate,
        assignee_id: r.assignee_id,
        reporter_id: r.reporter_id,
        epic_id: r.epic_id,
        cycle_id: r.cycle_id,
        labels,
        links,
        provider: GitProvider::parse(&r.provider).unwrap_or_default(),
        last_handoff: None,
        forgejo_ref: match (r.forgejo_repo, r.forgejo_number) {
            (Some(repo), Some(number)) => Some(breadboard_core::ForgejoRef {
                repo,
                number,
                provider: GitProvider::parse(&r.provider).unwrap_or_default(),
            }),
            _ => None,
        },
        secondary_ref: match (r.alt_provider, r.alt_repo, r.alt_number) {
            (Some(p), Some(repo), Some(number)) => Some(breadboard_core::ForgejoRef {
                repo,
                number,
                provider: GitProvider::parse(&p).unwrap_or_default(),
            }),
            _ => None,
        },
        pr_state: None,
        review_decision: None,
        head_sha: None,
        checks: Vec::new(),
        milestone: r.milestone,
        created_at: parse_ts(&r.created_at),
        updated_at: parse_ts(&r.updated_at),
    }
}

/// Columns for a hydrated handoff note joined with its issue key.
const HANDOFF_COLS: &str = "h.id, h.issue_id, i.key AS key, h.session_id, \
    h.agent_name, h.mode, h.state, h.note, h.created_at";

#[derive(FromRow)]
struct HandoffRow {
    id: i64,
    issue_id: i64,
    key: String,
    session_id: Option<String>,
    agent_name: String,
    mode: String,
    state: String,
    note: String,
    created_at: String,
}

impl From<HandoffRow> for HandoffNote {
    fn from(r: HandoffRow) -> Self {
        HandoffNote {
            id: r.id,
            issue_id: r.issue_id,
            key: r.key,
            session_id: r.session_id,
            agent_name: r.agent_name,
            mode: ClaimMode::parse(&r.mode).unwrap_or(ClaimMode::Exclusive),
            state: AgentState::parse(&r.state).unwrap_or(AgentState::Implementing),
            note: r.note,
            created_at: parse_ts(&r.created_at),
        }
    }
}

/// Most recent handoff note for one issue, if any. This is what a resuming
/// session reads as context.
pub async fn latest_handoff(db: &SqlitePool, issue_id: i64) -> AppResult<Option<HandoffNote>> {
    let row: Option<HandoffRow> = sqlx::query_as(&format!(
        "SELECT {HANDOFF_COLS} FROM handoff_notes h JOIN issues i ON i.id = h.issue_id \
          WHERE h.issue_id = ?1 ORDER BY h.created_at DESC, h.id DESC LIMIT 1"
    ))
    .bind(issue_id)
    .fetch_optional(db)
    .await?;
    Ok(row.map(Into::into))
}

async fn latest_handoff_conn(
    conn: &mut SqliteConnection,
    issue_id: i64,
) -> AppResult<Option<HandoffNote>> {
    let row: Option<HandoffRow> = sqlx::query_as(&format!(
        "SELECT {HANDOFF_COLS} FROM handoff_notes h JOIN issues i ON i.id = h.issue_id \
          WHERE h.issue_id = ?1 ORDER BY h.created_at DESC, h.id DESC LIMIT 1"
    ))
    .bind(issue_id)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(row.map(Into::into))
}

/// Handoff history for an issue, newest first.
pub async fn list_issue_handoffs(
    db: &SqlitePool,
    issue_id: i64,
    limit: i64,
) -> AppResult<Vec<HandoffNote>> {
    let rows: Vec<HandoffRow> = sqlx::query_as(&format!(
        "SELECT {HANDOFF_COLS} FROM handoff_notes h JOIN issues i ON i.id = h.issue_id \
          WHERE h.issue_id = ?1 ORDER BY h.created_at DESC, h.id DESC LIMIT ?2"
    ))
    .bind(issue_id)
    .bind(limit.clamp(1, 200))
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().map(Into::into).collect())
}

#[derive(FromRow)]
struct IssueSessionRow {
    issue_id: i64,
    key: String,
    title: String,
    status: String,
    session_id: String,
    agent_name: String,
    first_seen: String,
    last_seen: String,
    last_state: Option<String>,
}

const ISSUE_SESSION_COLS: &str = "s.issue_id, i.key AS key, i.title AS title, \
    i.status AS status, s.session_id, s.agent_name, s.first_seen, s.last_seen, s.last_state";

impl From<IssueSessionRow> for IssueSession {
    fn from(r: IssueSessionRow) -> Self {
        IssueSession {
            issue_id: r.issue_id,
            key: r.key,
            title: r.title,
            status: Status::parse(&r.status).unwrap_or(Status::Backlog),
            session_id: r.session_id,
            agent_name: r.agent_name,
            first_seen: parse_ts(&r.first_seen),
            last_seen: parse_ts(&r.last_seen),
            last_state: r.last_state.as_deref().and_then(AgentState::parse),
        }
    }
}

/// Sessions that touched one issue, most recent action first.
pub async fn list_issue_sessions(db: &SqlitePool, issue_id: i64) -> AppResult<Vec<IssueSession>> {
    let rows: Vec<IssueSessionRow> = sqlx::query_as(&format!(
        "SELECT {ISSUE_SESSION_COLS} FROM issue_sessions s JOIN issues i ON i.id = s.issue_id \
          WHERE s.issue_id = ?1 ORDER BY s.last_seen DESC, s.session_id"
    ))
    .bind(issue_id)
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().map(Into::into).collect())
}

/// The issue links for one session (issue -> sessions and back).
pub async fn list_session_issues(
    db: &SqlitePool,
    session_id: &str,
) -> AppResult<Vec<IssueSession>> {
    let rows: Vec<IssueSessionRow> = sqlx::query_as(&format!(
        "SELECT {ISSUE_SESSION_COLS} FROM issue_sessions s JOIN issues i ON i.id = s.issue_id \
          WHERE s.session_id = ?1 ORDER BY s.last_seen DESC, i.key"
    ))
    .bind(session_id)
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().map(Into::into).collect())
}

/// Upsert a session link. `first_seen` is preserved on later heartbeats; the
/// release path deliberately calls this rather than deleting, so the link
/// outlives the claim.
pub async fn link_issue_session(
    db: &SqlitePool,
    issue_id: i64,
    session_id: &str,
    agent_name: &str,
    state: AgentState,
    at: &str,
) -> AppResult<()> {
    let session_id = session_id.trim();
    if session_id.is_empty() {
        return Ok(());
    }
    sqlx::query(
        "INSERT INTO issue_sessions
            (issue_id, session_id, agent_name, first_seen, last_seen, last_state)
         VALUES (?1, ?2, ?3, ?4, ?4, ?5)
         ON CONFLICT(issue_id, session_id) DO UPDATE SET
            agent_name = excluded.agent_name,
            last_seen = excluded.last_seen,
            last_state = excluded.last_state",
    )
    .bind(issue_id)
    .bind(session_id)
    .bind(crate::names::normalize(agent_name))
    .bind(at)
    .bind(state.as_str())
    .execute(db)
    .await?;
    Ok(())
}

pub async fn get_issue(db: &SqlitePool, id: i64) -> AppResult<Issue> {
    let row: IssueRow = sqlx::query_as(&format!("SELECT {ISSUE_COLS} FROM issues WHERE id = ?1"))
        .bind(id)
        .fetch_optional(db)
        .await?
        .ok_or(AppError::NotFound)?;
    hydrate(db, row).await
}

pub async fn get_issue_by_key(db: &SqlitePool, key: &str) -> AppResult<Issue> {
    let row: IssueRow = sqlx::query_as(&format!("SELECT {ISSUE_COLS} FROM issues WHERE key = ?1"))
        .bind(key)
        .fetch_optional(db)
        .await?
        .ok_or(AppError::NotFound)?;
    hydrate(db, row).await
}

/// [`get_issue_by_key`] on a caller-held connection so a write transaction
/// snapshots the before row after acquiring its write lock.
pub async fn get_issue_by_key_conn(conn: &mut SqliteConnection, key: &str) -> AppResult<Issue> {
    let row: Option<IssueRow> =
        sqlx::query_as(&format!("SELECT {ISSUE_COLS} FROM issues WHERE key = ?1"))
            .bind(key)
            .fetch_optional(&mut *conn)
            .await?;
    let row = row.ok_or(AppError::NotFound)?;
    hydrate_conn(conn, row).await
}

/// Default page size for `GET /api/issues`; keeps a browser tab or CLI from
/// pulling the whole history in one response.
pub const DEFAULT_ISSUE_PAGE: u32 = 500;
/// Hard ceiling on a single page.
pub const MAX_ISSUE_PAGE: u32 = 2000;

pub async fn list_issues(db: &SqlitePool, filter: &IssueFilter) -> AppResult<Vec<Issue>> {
    let limit = Some(
        filter
            .limit
            .unwrap_or(DEFAULT_ISSUE_PAGE)
            .clamp(1, MAX_ISSUE_PAGE),
    );
    list_issues_page(db, filter, limit).await
}

/// Every matching issue, ignoring `limit`. Only for internal callers that need
/// the full set (import title matching); HTTP callers page with `limit`/`offset`.
pub async fn list_issues_all(db: &SqlitePool, filter: &IssueFilter) -> AppResult<Vec<Issue>> {
    list_issues_page(db, filter, None).await
}

async fn list_issues_page(
    db: &SqlitePool,
    filter: &IssueFilter,
    limit: Option<u32>,
) -> AppResult<Vec<Issue>> {
    let mut qb: sqlx::QueryBuilder<sqlx::Sqlite> =
        sqlx::QueryBuilder::new(format!("SELECT {ISSUE_COLS} FROM issues WHERE 1=1"));

    if let Some(project) = &filter.project {
        // Accept a key or a numeric id.
        if let Ok(id) = project.parse::<i64>() {
            qb.push(" AND project_id = ").push_bind(id);
        } else {
            let pid = get_project_by_key(db, project).await?.id;
            qb.push(" AND project_id = ").push_bind(pid);
        }
    }
    if let Some(status) = filter.status {
        qb.push(" AND status = ").push_bind(status.as_str());
    }
    if let Some(cycle_id) = filter.cycle_id {
        qb.push(" AND cycle_id = ").push_bind(cycle_id);
    }
    if let Some(epic_id) = filter.epic_id {
        qb.push(" AND epic_id = ").push_bind(epic_id);
    }
    if let Some(assignee_id) = filter.assignee_id {
        qb.push(" AND assignee_id = ").push_bind(assignee_id);
    }
    if let Some(user_id) = filter.visible_to_user {
        qb.push(
            " AND EXISTS (SELECT 1 FROM projects p WHERE p.id = issues.project_id AND ( \
                p.visibility = 'public' OR p.owner_id = ",
        )
        .push_bind(user_id)
        .push(
            " OR EXISTS (SELECT 1 FROM project_shares s WHERE s.project_id = p.id AND s.user_id = ",
        )
        .push_bind(user_id)
        .push(") OR EXISTS (SELECT 1 FROM review_requests r WHERE r.issue_id = issues.id AND r.reviewer_id = ")
        .push_bind(user_id)
        .push(")))");
    }
    // `id` breaks updated_at ties so LIMIT/OFFSET pages cannot overlap or skip
    // a row when several issues share a timestamp.
    qb.push(" ORDER BY updated_at DESC, id DESC");

    if let Some(limit) = limit {
        qb.push(" LIMIT ").push_bind(i64::from(limit));
    }
    let offset = i64::from(filter.offset.unwrap_or(0));
    if offset > 0 {
        if limit.is_none() {
            // SQLite needs a LIMIT before OFFSET; -1 means no limit.
            qb.push(" LIMIT -1");
        }
        qb.push(" OFFSET ").push_bind(offset);
    }

    let rows: Vec<IssueRow> = qb.build_query_as().fetch_all(db).await?;
    hydrate_rows(db, rows).await
}

/// Create an issue. Only `title` is guaranteed; the key is allocated from the
/// project's counter inside a transaction.
pub async fn create_issue(
    db: &SqlitePool,
    new: &NewIssue,
    reporter_id: Option<i64>,
) -> AppResult<Issue> {
    new.validate().map_err(AppError::BadRequest)?;

    let mut tx = crate::db::begin_write(db).await?;

    let project: ProjectRow = match &new.project {
        Some(p) if p.parse::<i64>().is_ok() => sqlx::query_as(&format!(
            "SELECT {PROJECT_COLS} FROM projects WHERE id = ?1"
        ))
        .bind(p.parse::<i64>().unwrap())
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(AppError::bad_request("unknown project"))?,
        Some(p) => sqlx::query_as(&format!(
            "SELECT {PROJECT_COLS} FROM projects WHERE key = ?1"
        ))
        .bind(p)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(AppError::bad_request("unknown project"))?,
        // No silent default once there is a choice. Filing into whichever
        // project happens to be first is how unrelated work ends up in a
        // repo's tracker or in the catch-all roadmap project.
        None => {
            let candidates: Vec<ProjectRow> = sqlx::query_as(&format!(
                "SELECT {PROJECT_COLS} FROM projects WHERE archived = 0 ORDER BY key"
            ))
            .fetch_all(&mut *tx)
            .await?;
            match candidates.len() {
                // Unambiguous: the only project there is.
                1 => candidates.into_iter().next().unwrap(),
                0 => {
                    return Err(AppError::bad_request(
                        "no project exists yet: create one first (POST /api/projects). \
                         Use a repo-backed project for that repo's code, or a native \
                         project for work that has no repo yet.",
                    ))
                }
                _ => {
                    let keys: Vec<&str> = candidates.iter().map(|p| p.key.as_str()).collect();
                    return Err(AppError::bad_request(format!(
                        "project is required: file the issue where the work actually lives. \
                         Available: {}. Use a repo-backed project only for that repo's code; \
                         create a native project for local config, tooling, or a project not \
                         yet on Forgejo.",
                        keys.join(", ")
                    )));
                }
            }
        }
    };

    let cycle_id = if let Some(explicit) = new.cycle_id {
        Some(explicit)
    } else {
        let matches: Vec<i64> = sqlx::query_scalar(
            "SELECT c.id FROM cycles c JOIN cycle_projects cp ON cp.cycle_id = c.id \
             WHERE cp.project_id = ?1 AND c.closed = 0 ORDER BY c.id",
        )
        .bind(project.id)
        .fetch_all(&mut *tx)
        .await?;
        match matches.as_slice() {
            [] => None,
            [id] => Some(*id),
            _ => {
                return Err(AppError::Conflict(format!(
                    "project {} is selected by multiple open cycles; specify cycle_id explicitly",
                    project.key
                )))
            }
        }
    };

    if let Some(assignee_id) = new.assignee_id {
        let exists: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE id = ?1")
            .bind(assignee_id)
            .fetch_one(&mut *tx)
            .await?;
        if exists == 0 {
            return Err(AppError::bad_request("unknown assignee_id"));
        }
    }
    if let Some(epic_id) = new.epic_id {
        let exists: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM epics WHERE id = ?1")
            .bind(epic_id)
            .fetch_one(&mut *tx)
            .await?;
        if exists == 0 {
            return Err(AppError::bad_request("unknown epic_id"));
        }
    }
    if let Some(cycle_id) = cycle_id {
        let exists: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM cycles WHERE id = ?1")
            .bind(cycle_id)
            .fetch_one(&mut *tx)
            .await?;
        if exists == 0 {
            return Err(AppError::bad_request("unknown cycle_id"));
        }
    }

    let number: i64 = project.next_number;
    sqlx::query("UPDATE projects SET next_number = next_number + 1 WHERE id = ?1")
        .bind(project.id)
        .execute(&mut *tx)
        .await?;
    let key = format!("{}-{}", project.key, number);
    let ts = now_rfc3339();

    let row: IssueRow = sqlx::query_as(&format!(
        "INSERT INTO issues
            (key, project_id, title, body, status, priority, type, estimate,
             assignee_id, reporter_id, epic_id, cycle_id, provider, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'issue', ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?13)
         RETURNING {ISSUE_COLS}"
    ))
    .bind(&key)
    .bind(project.id)
    .bind(new.title.trim())
    .bind(&new.body)
    .bind(new.status.unwrap_or(Status::Backlog).as_str())
    .bind(new.priority.unwrap_or(Priority::None).as_str())
    .bind(new.estimate)
    .bind(new.assignee_id)
    .bind(reporter_id)
    .bind(new.epic_id)
    .bind(cycle_id)
    .bind(project.provider.as_str())
    .bind(&ts)
    .fetch_one(&mut *tx)
    .await?;

    for label in dedup(&new.labels) {
        sqlx::query("INSERT OR IGNORE INTO issue_labels (issue_id, label) VALUES (?1, ?2)")
            .bind(row.id)
            .bind(&label)
            .execute(&mut *tx)
            .await?;
    }

    sqlx::query(
        "INSERT INTO sync_log (issue_id, field, old_value, new_value, source, actor_id, at)
         VALUES (?1, 'created', NULL, ?2, 'breadboard', ?3, ?4)",
    )
    .bind(row.id)
    .bind(&row.key)
    .bind(reporter_id)
    .bind(&ts)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;
    hydrate(db, row).await
}

/// Apply a partial update. Writes a `sync_log` row per changed synced field.
pub async fn update_issue(
    db: &SqlitePool,
    key: &str,
    patch: &IssuePatch,
    actor_id: Option<i64>,
    source: SyncSource,
) -> AppResult<Issue> {
    // Take the write lock before reading the before row so the diff and the
    // review gate are computed from the row as it exists under the lock.
    let mut tx = crate::db::begin_write(db).await?;
    if source == SyncSource::Breadboard {
        patch.validate().map_err(AppError::BadRequest)?;
    }
    let before = get_issue_by_key_conn(&mut tx, key).await?;

    // Review requests gate `done` the same way CI does: only an approved
    // request clears the card. A user-facing mutation is refused with a
    // conflict; the sync cascade leaves the card where it is so a Forgejo
    // close cannot bypass an outstanding review.
    let review_hold = patch.status == Some(Status::Done)
        && before.status != Status::Done
        && crate::reviews::has_outstanding_on(&mut tx, before.id).await?;
    if review_hold && source == SyncSource::Breadboard {
        let reviewer = crate::reviews::first_outstanding_on(&mut tx, before.id)
            .await?
            .map(|r| format!("{} ({})", r.reviewer, r.state.as_str()))
            .unwrap_or_else(|| "a reviewer".to_string());
        return Err(AppError::Conflict(format!(
            "{} has an outstanding review request from {}; resolve it before marking done",
            before.key, reviewer
        )));
    }

    if let Some(Some(assignee_id)) = patch.assignee_id {
        let exists: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE id = ?1")
            .bind(assignee_id)
            .fetch_one(&mut *tx)
            .await?;
        if exists == 0 {
            return Err(AppError::bad_request("unknown assignee_id"));
        }
    }
    if let Some(Some(epic_id)) = patch.epic_id {
        let exists: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM epics WHERE id = ?1")
            .bind(epic_id)
            .fetch_one(&mut *tx)
            .await?;
        if exists == 0 {
            return Err(AppError::bad_request("unknown epic_id"));
        }
    }
    if let Some(Some(cycle_id)) = patch.cycle_id {
        let exists: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM cycles WHERE id = ?1")
            .bind(cycle_id)
            .fetch_one(&mut *tx)
            .await?;
        if exists == 0 {
            return Err(AppError::bad_request("unknown cycle_id"));
        }
    }
    if let Some(links) = &patch.links {
        for link in links {
            let exists: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM issues WHERE id = ?1")
                .bind(link.target_id)
                .fetch_one(&mut *tx)
                .await?;
            if exists == 0 {
                return Err(AppError::bad_request("unknown link target_id"));
            }
        }
    }
    let mut changed: Vec<(&str, Option<String>, Option<String>)> = Vec::new();

    macro_rules! set_col {
        ($col:literal, $val:expr, $old:expr, $new:expr) => {{
            sqlx::query(concat!("UPDATE issues SET ", $col, " = ?2 WHERE id = ?1"))
                .bind(before.id)
                .bind($val)
                .execute(&mut *tx)
                .await?;
            changed.push(($col, $old, $new));
        }};
    }

    if let Some(title) = &patch.title {
        if title.trim().is_empty() {
            return Err(AppError::bad_request("title must not be empty"));
        }
        if *title != before.title {
            set_col!(
                "title",
                title.trim(),
                Some(before.title.clone()),
                Some(title.clone())
            );
        }
    }
    if let Some(body) = &patch.body {
        if *body != before.body {
            set_col!(
                "body",
                body.as_str(),
                Some(before.body.clone()),
                Some(body.clone())
            );
        }
    }
    if let Some(status) = patch.status {
        if status != before.status && !(review_hold && status == Status::Done) {
            set_col!(
                "status",
                status.as_str(),
                Some(before.status.as_str().to_string()),
                Some(status.as_str().to_string())
            );
        }
    }
    if let Some(priority) = patch.priority {
        if priority != before.priority {
            set_col!(
                "priority",
                priority.as_str(),
                Some(before.priority.as_str().to_string()),
                Some(priority.as_str().to_string())
            );
        }
    }
    if let Some(estimate) = patch.estimate {
        if estimate != before.estimate {
            set_col!(
                "estimate",
                estimate,
                before.estimate.map(|v| v.to_string()),
                estimate.map(|v| v.to_string())
            );
        }
    }
    if let Some(assignee_id) = patch.assignee_id {
        if assignee_id != before.assignee_id {
            set_col!(
                "assignee_id",
                assignee_id,
                before.assignee_id.map(|v| v.to_string()),
                assignee_id.map(|v| v.to_string())
            );
        }
    }
    if let Some(epic_id) = patch.epic_id {
        if epic_id != before.epic_id {
            set_col!(
                "epic_id",
                epic_id,
                before.epic_id.map(|v| v.to_string()),
                epic_id.map(|v| v.to_string())
            );
        }
    }
    if let Some(milestone) = &patch.milestone {
        if *milestone != before.milestone {
            set_col!(
                "milestone",
                milestone.clone(),
                before.milestone.clone(),
                milestone.clone()
            );
        }
    }
    if let Some(cycle_id) = patch.cycle_id {
        if cycle_id != before.cycle_id {
            set_col!(
                "cycle_id",
                cycle_id,
                before.cycle_id.map(|v| v.to_string()),
                cycle_id.map(|v| v.to_string())
            );
        }
    }

    if let Some(labels) = &patch.labels {
        let next = dedup(labels);
        if next != before.labels {
            sqlx::query("DELETE FROM issue_labels WHERE issue_id = ?1")
                .bind(before.id)
                .execute(&mut *tx)
                .await?;
            for label in &next {
                sqlx::query("INSERT INTO issue_labels (issue_id, label) VALUES (?1, ?2)")
                    .bind(before.id)
                    .bind(label)
                    .execute(&mut *tx)
                    .await?;
            }
            changed.push((
                "labels",
                Some(before.labels.join(",")),
                Some(next.join(",")),
            ));
        }
    }

    if let Some(links) = &patch.links {
        sqlx::query("DELETE FROM issue_links WHERE issue_id = ?1")
            .bind(before.id)
            .execute(&mut *tx)
            .await?;
        for link in links {
            sqlx::query(
                "INSERT OR IGNORE INTO issue_links (issue_id, target_id, kind) VALUES (?1, ?2, ?3)",
            )
            .bind(before.id)
            .bind(link.target_id)
            .bind(link.kind.as_str())
            .execute(&mut *tx)
            .await?;
        }
    }

    if changed.is_empty() && patch.links.is_none() {
        return Ok(before);
    }

    let ts = now_rfc3339();
    sqlx::query("UPDATE issues SET updated_at = ?2 WHERE id = ?1")
        .bind(before.id)
        .bind(&ts)
        .execute(&mut *tx)
        .await?;

    for (field, old, new) in &changed {
        if SYNCED_FIELDS.contains(field) {
            sqlx::query(
                "INSERT INTO sync_log (issue_id, field, old_value, new_value, source, actor_id, at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            )
            .bind(before.id)
            .bind(field)
            .bind(sync_log_value(old.as_deref()))
            .bind(sync_log_value(new.as_deref()))
            .bind(source.as_str())
            .bind(actor_id)
            .bind(&ts)
            .execute(&mut *tx)
            .await?;
        }
    }

    tx.commit().await?;
    let after = get_issue_by_key(db, key).await?;
    if after.status != before.status {
        let _ = sqlx::query(
            "UPDATE agent_claims SET board_status = ?2, updated_at = ?3 WHERE issue_id = ?1",
        )
        .bind(after.id)
        .bind(after.status.as_str())
        .bind(&ts)
        .execute(db)
        .await;
    }
    Ok(after)
}

/// Move an issue to a different project: allocate a fresh key from the
/// target project's counter and clear any Forgejo link (it belonged to the
/// old project's repo). Returns the moved issue and the link it had before
/// the move, so the caller can close it out on Forgejo and re-sync into the
/// new project's repo if one is mapped.
pub async fn move_issue_project(
    db: &SqlitePool,
    key: &str,
    new_project: &Project,
) -> AppResult<(Issue, Option<ForgejoRef>, Option<ForgejoRef>)> {
    let before = get_issue_by_key(db, key).await?;
    if before.project_id == new_project.id {
        // Same project: no key allocation and no old remote link to close.
        return Ok((before, None, None));
    }
    let old_ref = before.forgejo_ref.clone();
    let old_secondary_ref = before.secondary_ref.clone();

    let mut tx = crate::db::begin_write(db).await?;
    let n: i64 = sqlx::query_scalar(
        "UPDATE projects SET next_number = next_number + 1 WHERE id = ?1 RETURNING next_number",
    )
    .bind(new_project.id)
    .fetch_optional(&mut *tx)
    .await?
    .map(|next: i64| next - 1)
    .ok_or(AppError::NotFound)?;
    let new_key = format!("{}-{}", new_project.key, n);
    let ts = now_rfc3339();

    sqlx::query(
        "UPDATE issues SET project_id = ?2, key = ?3, forgejo_repo = NULL,
            forgejo_number = NULL, alt_provider = NULL, alt_repo = NULL, alt_number = NULL,
            provider = ?5, milestone = NULL, updated_at = ?4 WHERE id = ?1",
    )
    .bind(before.id)
    .bind(new_project.id)
    .bind(&new_key)
    .bind(&ts)
    .bind(new_project.provider.as_str())
    .execute(&mut *tx)
    .await?;

    sqlx::query(
        "INSERT INTO sync_log (issue_id, field, old_value, new_value, source, actor_id, at)
         VALUES (?1, 'project', ?2, ?3, 'breadboard', NULL, ?4)",
    )
    .bind(before.id)
    .bind(&before.key)
    .bind(&new_key)
    .bind(&ts)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;
    let after = get_issue_by_key(db, &new_key).await?;
    Ok((after, old_ref, old_secondary_ref))
}

/// Add a single link if it doesn't already exist, without touching the
/// issue's other links (unlike `IssuePatch.links`, which replaces the whole
/// set; this is for sync-driven links like `closes`/`closed-by`).
pub async fn add_link(
    db: &SqlitePool,
    issue_id: i64,
    target_id: i64,
    kind: LinkKind,
) -> AppResult<()> {
    sqlx::query(
        "INSERT OR IGNORE INTO issue_links (issue_id, target_id, kind) VALUES (?1, ?2, ?3)",
    )
    .bind(issue_id)
    .bind(target_id)
    .bind(kind.as_str())
    .execute(db)
    .await?;
    Ok(())
}

/// Record a PR's `closes`/`closed-by` links to one target and, when `status`
/// differs, apply the cascaded status move in the same transaction.
///
/// Links and closing status are written atomically: a busy database or a
/// mid-write error can never leave a card linked but not closed (or closed
/// without the link that explains why). Returns the updated target only when a
/// status change was applied.
pub async fn sync_pr_close_target(
    db: &SqlitePool,
    pr_issue_id: i64,
    target_id: i64,
    status: Option<Status>,
    source: SyncSource,
) -> AppResult<Option<Issue>> {
    // Reconcile calls this repeatedly for unchanged PRs. Skip taking the write
    // lock when both links and the status already match.
    let links: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM issue_links \
         WHERE (issue_id = ?1 AND target_id = ?2 AND kind = 'closes') \
            OR (issue_id = ?2 AND target_id = ?1 AND kind = 'closed-by')",
    )
    .bind(pr_issue_id)
    .bind(target_id)
    .fetch_one(db)
    .await?;
    let current: Option<String> = sqlx::query_scalar("SELECT status FROM issues WHERE id = ?1")
        .bind(target_id)
        .fetch_optional(db)
        .await?;
    let Some(current) = current else {
        return Ok(None);
    };
    // A merged PR cannot complete a target that still owes a review. Hold it
    // in review, matching the `verify-before-done` cascade.
    let status = match status {
        Some(Status::Done) if crate::reviews::has_outstanding(db, target_id).await? => {
            Some(Status::Review)
        }
        other => other,
    };
    let needs_status = status.is_some_and(|s| s.as_str() != current);
    if links >= 2 && !needs_status {
        return Ok(None);
    }

    let mut tx = crate::db::begin_write(db).await?;
    sqlx::query(
        "INSERT OR IGNORE INTO issue_links (issue_id, target_id, kind) VALUES (?1, ?2, 'closes')",
    )
    .bind(pr_issue_id)
    .bind(target_id)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT OR IGNORE INTO issue_links (issue_id, target_id, kind) VALUES (?1, ?2, 'closed-by')",
    )
    .bind(target_id)
    .bind(pr_issue_id)
    .execute(&mut *tx)
    .await?;

    let Some(status) = status else {
        tx.commit().await?;
        return Ok(None);
    };
    // Re-read inside the write transaction: a concurrent writer may have moved
    // the target between the optimistic check above and acquiring the lock.
    let (key, current): (String, String) =
        sqlx::query_as("SELECT key, status FROM issues WHERE id = ?1")
            .bind(target_id)
            .fetch_one(&mut *tx)
            .await?;
    if current == status.as_str() {
        tx.commit().await?;
        return Ok(None);
    }

    let ts = now_rfc3339();
    sqlx::query("UPDATE issues SET status = ?2, updated_at = ?3 WHERE id = ?1")
        .bind(target_id)
        .bind(status.as_str())
        .bind(&ts)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO sync_log (issue_id, field, old_value, new_value, source, actor_id, at)
         VALUES (?1, 'status', ?2, ?3, ?4, NULL, ?5)",
    )
    .bind(target_id)
    .bind(&current)
    .bind(status.as_str())
    .bind(source.as_str())
    .bind(&ts)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    let _ = sqlx::query(
        "UPDATE agent_claims SET board_status = ?2, updated_at = ?3 WHERE issue_id = ?1",
    )
    .bind(target_id)
    .bind(status.as_str())
    .bind(&ts)
    .execute(db)
    .await;

    let after = get_issue_by_key(db, &key).await?;
    Ok(Some(after))
}

pub async fn find_issue_by_forgejo(
    db: &SqlitePool,
    provider: GitProvider,
    repo: &str,
    number: i64,
) -> AppResult<Option<Issue>> {
    let row: Option<IssueRow> = sqlx::query_as(&format!(
        "SELECT {ISSUE_COLS} FROM issues WHERE provider = ?1 AND forgejo_repo = ?2 AND forgejo_number = ?3"
    ))
    .bind(provider.as_str())
    .bind(repo)
    .bind(number)
    .fetch_optional(db)
    .await?;
    match row {
        Some(r) => Ok(Some(hydrate(db, r).await?)),
        None => Ok(None),
    }
}

/// Find a card by its secondary (mirror-provider) ref (BB-366 §2).
pub async fn find_issue_by_secondary(
    db: &SqlitePool,
    provider: GitProvider,
    repo: &str,
    number: i64,
) -> AppResult<Option<Issue>> {
    let row: Option<IssueRow> = sqlx::query_as(&format!(
        "SELECT {ISSUE_COLS} FROM issues WHERE alt_provider = ?1 AND alt_repo = ?2 AND alt_number = ?3"
    ))
    .bind(provider.as_str())
    .bind(repo)
    .bind(number)
    .fetch_optional(db)
    .await?;
    match row {
        Some(r) => Ok(Some(hydrate(db, r).await?)),
        None => Ok(None),
    }
}

/// Find a card by a ref on either provider slot (sync dedupe entry point):
/// canonical first, then secondary.
pub async fn find_issue_for_sync(
    db: &SqlitePool,
    provider: GitProvider,
    repo: &str,
    number: i64,
) -> AppResult<Option<Issue>> {
    if let Some(issue) = find_issue_by_forgejo(db, provider, repo, number).await? {
        return Ok(Some(issue));
    }
    find_issue_by_secondary(db, provider, repo, number).await
}

/// Attach the secondary (mirror-provider) ref to an existing card
/// (dedupe merge / flip backfill). Idempotent: attaching the ref the card
/// already carries as secondary is a no-op; a different secondary ref is a
/// conflict. Logs a `secondary_ref` audit row on first attach.
pub async fn attach_secondary_ref(
    db: &SqlitePool,
    issue_id: i64,
    provider: GitProvider,
    repo: &str,
    number: i64,
    source: SyncSource,
) -> AppResult<Issue> {
    if let Some(existing) = find_issue_by_secondary(db, provider, repo, number).await? {
        if existing.id == issue_id {
            return Ok(existing);
        }
        return Err(AppError::Conflict(format!(
            "{}#{number} already belongs to {}",
            provider.label(),
            existing.key
        )));
    }
    let ts = now_rfc3339();
    let current = get_issue(db, issue_id).await?;
    if let Some(sec) = &current.secondary_ref {
        if sec.provider == provider && sec.repo == repo && sec.number == number {
            return Ok(current);
        }
        return Err(AppError::Conflict(format!(
            "{} already linked to {} {}#{}; refusing to relink to {repo}#{number}",
            current.key,
            sec.provider.label(),
            sec.repo,
            sec.number
        )));
    }
    let mut tx = crate::db::begin_write(db).await?;
    let result = sqlx::query(
        "UPDATE issues SET alt_provider = ?2, alt_repo = ?3, alt_number = ?4, updated_at = ?5 \
         WHERE id = ?1 AND alt_repo IS NULL",
    )
    .bind(issue_id)
    .bind(provider.as_str())
    .bind(repo)
    .bind(number)
    .bind(&ts)
    .execute(&mut *tx)
    .await;
    if let Err(error) = result {
        tx.rollback().await.ok();
        if let Some(already) = find_issue_by_secondary(db, provider, repo, number).await? {
            return Ok(already);
        }
        return Err(error.into());
    }
    if result.unwrap().rows_affected() == 0 {
        tx.rollback().await.ok();
        return get_issue(db, issue_id).await;
    }
    sqlx::query(
        "INSERT INTO sync_log (issue_id, field, old_value, new_value, source, actor_id, at) \
         VALUES (?1, 'secondary_ref', NULL, ?2, ?3, NULL, ?4)",
    )
    .bind(issue_id)
    .bind(format!("{}:{repo}#{number}", provider.as_str()))
    .bind(source.as_str())
    .bind(&ts)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    get_issue(db, issue_id).await
}

/// Promote a card's canonical provider to `to_provider` for the incoming
/// primary ref `(repo, number)` (BB-366 §2 post-flip completion): cards
/// that were canonical-only on the old provider (or known there via their
/// secondary ref) become canonical on the new primary the first time the
/// primary host reports them, so writeback follows the flip. The former
/// canonical ref is demoted to the secondary slot. A secondary ref pointing
/// at a *different* mirror issue is left untouched (no clobbering).
pub async fn promote_card_to_provider(
    db: &SqlitePool,
    issue_id: i64,
    to_provider: GitProvider,
    repo: &str,
    number: i64,
    source: SyncSource,
) -> AppResult<Issue> {
    let current = get_issue(db, issue_id).await?;
    if current.provider == to_provider {
        return Ok(current);
    }
    let from = current.provider;
    match &current.secondary_ref {
        Some(sec) if sec.provider == to_provider && sec.repo == repo && sec.number == number => {
            // Swap slots (two-phase per row for the provider-less unique).
            let (old_repo, old_number) = match &current.forgejo_ref {
                Some(r) => (Some(r.repo.clone()), Some(r.number)),
                None => (None, None),
            };
            let ts = now_rfc3339();
            let mut tx = crate::db::begin_write(db).await?;
            sqlx::query(
                "UPDATE issues SET forgejo_repo = NULL, forgejo_number = NULL, \
                     alt_provider = NULL, alt_repo = NULL, alt_number = NULL, updated_at = ?2 WHERE id = ?1",
            )
            .bind(issue_id)
            .bind(&ts)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "UPDATE issues SET provider = ?2, forgejo_repo = ?3, forgejo_number = ?4, \
                     alt_provider = ?5, alt_repo = ?6, alt_number = ?7, updated_at = ?8 WHERE id = ?1",
            )
            .bind(issue_id)
            .bind(to_provider.as_str())
            .bind(repo)
            .bind(number)
            .bind(from.as_str())
            .bind(old_repo.as_deref())
            .bind(old_number)
            .bind(&ts)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "INSERT INTO sync_log (issue_id, field, old_value, new_value, source, actor_id, at) \
                 VALUES (?1, 'canonical_provider', ?2, ?3, ?4, NULL, ?5)",
            )
            .bind(issue_id)
            .bind(from.as_str())
            .bind(to_provider.as_str())
            .bind(source.as_str())
            .bind(&ts)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            get_issue(db, issue_id).await
        }
        None => {
            // No mirror ref yet: demote the old canonical (if any) to the
            // secondary slot and make the incoming ref canonical.
            let (old_repo, old_number) = match &current.forgejo_ref {
                Some(r) => (Some(r.repo.clone()), Some(r.number)),
                None => (None, None),
            };
            let ts = now_rfc3339();
            let mut tx = crate::db::begin_write(db).await?;
            sqlx::query(
                "UPDATE issues SET provider = ?2, forgejo_repo = ?3, forgejo_number = ?4, \
                     alt_provider = ?5, alt_repo = ?6, alt_number = ?7, updated_at = ?8 WHERE id = ?1",
            )
            .bind(issue_id)
            .bind(to_provider.as_str())
            .bind(repo)
            .bind(number)
            .bind(if old_repo.is_some() { Some(from.as_str()) } else { None })
            .bind(old_repo.as_deref())
            .bind(old_number)
            .bind(&ts)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "INSERT INTO sync_log (issue_id, field, old_value, new_value, source, actor_id, at) \
                 VALUES (?1, 'canonical_provider', ?2, ?3, ?4, NULL, ?5)",
            )
            .bind(issue_id)
            .bind(from.as_str())
            .bind(to_provider.as_str())
            .bind(source.as_str())
            .bind(&ts)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            get_issue(db, issue_id).await
        }
        Some(_) => Ok(current),
    }
}

/// Clear a card's secondary ref (mirror issue deleted, BB-366 §8 symmetry).
pub async fn clear_secondary_ref(
    db: &SqlitePool,
    issue_id: i64,
    provider: GitProvider,
    repo: &str,
    number: i64,
) -> AppResult<bool> {
    let affected = sqlx::query(
        "UPDATE issues SET alt_provider = NULL, alt_repo = NULL, alt_number = NULL, updated_at = ?5 \
         WHERE id = ?1 AND alt_provider = ?2 AND alt_repo = ?3 AND alt_number = ?4",
    )
    .bind(issue_id)
    .bind(provider.as_str())
    .bind(repo)
    .bind(number)
    .bind(now_rfc3339())
    .execute(db)
    .await?
    .rows_affected();
    Ok(affected > 0)
}

/// Cross-provider dedupe heuristic (BB-366 §2): find a card in a project by
/// exact title that has no ref on the incoming provider yet. Prefers cards
/// linked on the other provider (a flipped card seen again via its mirror),
/// then fully unlinked local cards.
pub async fn find_issue_by_title(
    db: &SqlitePool,
    project_id: i64,
    title: &str,
    incoming: GitProvider,
    is_pr: bool,
    body_norm: &str,
) -> AppResult<Option<Issue>> {
    // NULL-safe: `NOT (a OR alt)` is NULL (not true) when alt_provider IS
    // NULL, which would hide every not-yet-mirrored card.
    let (incoming_null, other_not_null) = match incoming {
        GitProvider::Github => (
            "(provider != 'github' AND (alt_provider IS NULL OR alt_provider != 'github'))",
            "(provider = 'forgejo' OR alt_provider = 'forgejo')",
        ),
        GitProvider::Forgejo => (
            "(provider != 'forgejo' AND (alt_provider IS NULL OR alt_provider != 'forgejo'))",
            "(provider = 'github' OR alt_provider = 'github')",
        ),
    };
    // Title alone is not identity (BB-366 review): require the same issue
    // type and a matching body (exact, or both empty), and refuse outright
    // when more than one card matches — an ambiguous merge must never
    // silently swallow a distinct card.
    let type_str = if is_pr { "pr" } else { "issue" };
    let q1 = format!(
        "SELECT {ISSUE_COLS} FROM issues WHERE project_id = ?1 AND title = ?2 AND type = ?3 \
         AND (trim(replace(body, char(13), ''), char(10) || ' ') = trim(?4, char(10) || ' ')) \
         AND {incoming_null} AND {other_not_null} ORDER BY updated_at DESC, id DESC LIMIT 2"
    );
    let rows: Vec<IssueRow> = sqlx::query_as(&q1)
        .bind(project_id)
        .bind(title)
        .bind(type_str)
        .bind(body_norm)
        .fetch_all(db)
        .await?;
    if rows.len() > 1 {
        return Ok(None);
    }
    if let Some(r) = rows.into_iter().next() {
        return Ok(Some(hydrate(db, r).await?));
    }
    let q2 = format!(
        "SELECT {ISSUE_COLS} FROM issues WHERE project_id = ?1 AND title = ?2 AND type = ?3 \
         AND (trim(replace(body, char(13), ''), char(10) || ' ') = trim(?4, char(10) || ' ')) \
         AND {incoming_null} AND forgejo_repo IS NULL AND alt_repo IS NULL ORDER BY created_at DESC, id DESC LIMIT 2"
    );
    let rows: Vec<IssueRow> = sqlx::query_as(&q2)
        .bind(project_id)
        .bind(title)
        .bind(type_str)
        .bind(body_norm)
        .fetch_all(db)
        .await?;
    if rows.len() > 1 {
        return Ok(None);
    }
    Ok(match rows.into_iter().next() {
        Some(r) => Some(hydrate(db, r).await?),
        None => None,
    })
}

/// Import a remote issue/PR as a new breadboard issue: allocate a key from the
/// mapped project, set the remote ref, and log the creation to `sync_log`.
#[allow(clippy::too_many_arguments)]
pub async fn import_issue(
    db: &SqlitePool,
    project: &Project,
    provider: GitProvider,
    repo: &str,
    number: i64,
    title: &str,
    body: &str,
    status: Status,
    is_pr: bool,
    labels: &[String],
    assignee_id: Option<i64>,
    milestone: Option<&str>,
    created_at: &str,
    updated_at: &str,
    source: SyncSource,
) -> AppResult<Issue> {
    let mut tx = crate::db::begin_write(db).await?;
    // Only genuinely new, current issues inherit defaults. Reconcile imports
    // of older backlog are historical and must not be retroactively scheduled;
    // PRs are read-mostly and never inherit issue scheduling defaults.
    let cycle_id = if !is_pr && is_current_external_issue(created_at, updated_at) {
        let matches: Vec<i64> = sqlx::query_scalar(
            "SELECT c.id FROM cycles c JOIN cycle_projects cp ON cp.cycle_id = c.id \
             WHERE cp.project_id = ?1 AND c.closed = 0 ORDER BY c.id",
        )
        .bind(project.id)
        .fetch_all(&mut *tx)
        .await?;
        match matches.as_slice() {
            [] => None,
            [id] => Some(*id),
            _ => None, // Ambiguous defaults require an explicit local choice.
        }
    } else {
        None
    };
    let n: i64 = sqlx::query_scalar(
        "UPDATE projects SET next_number = next_number + 1 WHERE id = ?1 RETURNING next_number",
    )
    .bind(project.id)
    .fetch_optional(&mut *tx)
    .await?
    .map(|next: i64| next - 1)
    .ok_or(AppError::NotFound)?;
    let key = format!("{}-{}", project.key, n);

    let row: IssueRow = sqlx::query_as(&format!(
        "INSERT INTO issues
            (key, project_id, title, body, status, priority, type, assignee_id, cycle_id,
             forgejo_repo, forgejo_number, provider, milestone, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, 'none', ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
         RETURNING {ISSUE_COLS}"
    ))
    .bind(&key)
    .bind(project.id)
    .bind(title)
    .bind(body)
    .bind(status.as_str())
    .bind(if is_pr { "pr" } else { "issue" })
    .bind(assignee_id)
    .bind(cycle_id)
    .bind(repo)
    .bind(number)
    .bind(provider.as_str())
    .bind(milestone)
    .bind(created_at)
    .bind(updated_at)
    .fetch_one(&mut *tx)
    .await?;

    for label in dedup(labels) {
        sqlx::query("INSERT OR IGNORE INTO issue_labels (issue_id, label) VALUES (?1, ?2)")
            .bind(row.id)
            .bind(&label)
            .execute(&mut *tx)
            .await?;
    }

    sqlx::query(
        "INSERT INTO sync_log (issue_id, field, old_value, new_value, source, actor_id, at)
         VALUES (?1, 'created', NULL, ?2, ?3, NULL, ?4)",
    )
    .bind(row.id)
    .bind(format!("{repo}#{number}"))
    .bind(source.as_str())
    .bind(updated_at)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;
    hydrate(db, row).await
}

fn is_current_external_issue(created_at: &str, updated_at: &str) -> bool {
    let Ok(created) = chrono::DateTime::parse_from_rfc3339(created_at) else {
        return false;
    };
    let Ok(updated) = chrono::DateTime::parse_from_rfc3339(updated_at) else {
        return false;
    };
    let now = chrono::Utc::now();
    created.with_timezone(&chrono::Utc) >= now - chrono::Duration::days(30)
        && updated.with_timezone(&chrono::Utc) >= now - chrono::Duration::days(30)
}

/// Insert or update a synced comment. `provider` selects the slot: comments
/// from the issue's canonical provider (`issues.provider`) key on
/// `external_id`; comments from the secondary provider key on
/// `secondary_external_id` (BB-366 §5). Either way a not-yet-linked local
/// comment with the same body (our own writeback echo) is claimed first.
#[allow(clippy::too_many_arguments)]
pub async fn upsert_synced_comment(
    db: &SqlitePool,
    provider: GitProvider,
    issue_id: i64,
    external_id: i64,
    author_id: Option<i64>,
    body: &str,
    url: Option<&str>,
    created_at: &str,
    updated_at: &str,
) -> AppResult<()> {
    let canonical: String = sqlx::query_scalar("SELECT provider FROM issues WHERE id = ?1")
        .bind(issue_id)
        .fetch_optional(db)
        .await?
        .unwrap_or_default();
    let secondary = GitProvider::parse(&canonical).unwrap_or_default() != provider;
    let id_col = if secondary {
        "secondary_external_id"
    } else {
        "external_id"
    };

    // If a matching not-yet-linked local comment exists (our own writeback that
    // hasn't recorded its external id yet), claim it instead of inserting a dup.
    let claimed = sqlx::query(&format!(
        "UPDATE comments SET {id_col} = ?2, source_provider = ?5, external_url = COALESCE(?6, external_url), updated_at = ?3 \
         WHERE id = ( \
             SELECT id FROM comments \
             WHERE issue_id = ?1 AND {id_col} IS NULL AND body = ?4 \
             ORDER BY id DESC LIMIT 1 \
         )",
    ))
    .bind(issue_id)
    .bind(external_id)
    .bind(updated_at)
    .bind(body)
    .bind(provider.as_str())
    .bind(url)
    .execute(db)
    .await?
    .rows_affected();
    if claimed > 0 {
        return Ok(());
    }

    if secondary {
        sqlx::query(
            "INSERT INTO comments (issue_id, author_id, body, secondary_external_id, source_provider, external_url, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8) \
             ON CONFLICT(issue_id, secondary_external_id) DO UPDATE SET \
                 body = excluded.body, updated_at = excluded.updated_at, \
                 external_url = COALESCE(excluded.external_url, comments.external_url)",
        )
    } else {
        sqlx::query(
            "INSERT INTO comments (issue_id, author_id, body, external_id, source_provider, external_url, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8) \
             ON CONFLICT(issue_id, external_id) DO UPDATE SET \
                 body = excluded.body, updated_at = excluded.updated_at, \
                 external_url = COALESCE(excluded.external_url, comments.external_url)",
        )
    }
    .bind(issue_id)
    .bind(author_id)
    .bind(body)
    .bind(external_id)
    .bind(provider.as_str())
    .bind(url)
    .bind(created_at)
    .bind(updated_at)
    .execute(db)
    .await?;
    Ok(())
}

/// Create a breadboard-authored comment (no `external_id` until it is pushed).
pub async fn create_comment(
    db: &SqlitePool,
    issue_id: i64,
    author_id: Option<i64>,
    body: &str,
) -> AppResult<Comment> {
    let ts = now_rfc3339();
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO comments (issue_id, author_id, body, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?4) RETURNING id",
    )
    .bind(issue_id)
    .bind(author_id)
    .bind(body)
    .bind(&ts)
    .fetch_one(db)
    .await?;
    Ok(Comment {
        id,
        issue_id,
        author_id,
        author_login: None,
        author_display_name: None,
        body: body.to_string(),
        external_id: None,
        secondary_external_id: None,
        source_provider: None,
        external_url: None,
        created_at: parse_ts(&ts),
        updated_at: parse_ts(&ts),
    })
}

/// Attach a `forgejo_ref` to a breadboard-native issue after it has been
/// created on Forgejo, and log it.
pub async fn link_issue(
    db: &SqlitePool,
    issue_id: i64,
    provider: GitProvider,
    repo: &str,
    number: i64,
) -> AppResult<Issue> {
    let ts = now_rfc3339();
    let mut tx = crate::db::begin_write(db).await?;
    let result = sqlx::query(
        "UPDATE issues SET forgejo_repo = ?2, forgejo_number = ?3, provider = ?4, updated_at = ?5 WHERE id = ?1 AND forgejo_repo IS NULL",
    ).bind(issue_id).bind(repo).bind(number).bind(provider.as_str()).bind(&ts).execute(&mut *tx).await;
    // A concurrent webhook may have linked the exact same remote issue. Only
    // interpret a uniqueness conflict as success when that link exists.
    if let Err(error) = result {
        tx.rollback().await?;
        if let Some(already) = find_issue_by_forgejo(db, provider, repo, number).await? {
            return Ok(already);
        }
        return Err(error.into());
    }
    let affected = result.unwrap().rows_affected();
    if affected == 0 {
        tx.rollback().await?;
        if let Some(already) = find_issue_by_forgejo(db, provider, repo, number).await? {
            return Ok(already);
        }
        return Err(AppError::Conflict("issue was linked concurrently".into()));
    }
    sqlx::query(
        "INSERT INTO sync_log (issue_id, field, old_value, new_value, source, actor_id, at)
         SELECT ?1, 'created', NULL, ?2, 'breadboard', NULL, ?3
         WHERE NOT EXISTS (SELECT 1 FROM sync_log WHERE issue_id = ?1 AND field = 'created')",
    )
    .bind(issue_id)
    .bind(format!("{repo}#{number}"))
    .bind(&ts)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let row: IssueRow = sqlx::query_as(&format!("SELECT {ISSUE_COLS} FROM issues WHERE id = ?1"))
        .bind(issue_id)
        .fetch_one(db)
        .await?;
    hydrate(db, row).await
}

/// Claim a local, not-yet-linked issue that matches an incoming Forgejo issue
/// by project + exact title, regardless of age. This closes a race between
/// `writeback_new_issue`'s own `link_issue` call and the webhook for the issue
/// it just created arriving back at us first: without this, both paths insert
/// their own row for the same Forgejo issue, producing a duplicate.
pub async fn claim_unlinked_issue(
    db: &SqlitePool,
    project_id: i64,
    title: &str,
    provider: GitProvider,
    repo: &str,
    number: i64,
) -> AppResult<Option<Issue>> {
    let mut rows: Vec<IssueRow> = sqlx::query_as(&format!(
        "SELECT {ISSUE_COLS} FROM issues
         WHERE project_id = ?1 AND forgejo_repo IS NULL AND title = ?2
         ORDER BY created_at DESC"
    ))
    .bind(project_id)
    .bind(title)
    .fetch_all(db)
    .await?;
    if rows.is_empty() {
        return Ok(None);
    }
    rows.truncate(1);
    match link_issue(db, rows[0].id, provider, repo, number).await {
        Ok(issue) => Ok(Some(issue)),
        Err(_) => find_issue_by_forgejo(db, provider, repo, number).await,
    }
}

pub async fn set_comment_external_id(
    db: &SqlitePool,
    comment_id: i64,
    external_id: i64,
) -> AppResult<()> {
    sqlx::query("UPDATE comments SET external_id = ?2 WHERE id = ?1 AND external_id IS NULL")
        .bind(comment_id)
        .bind(external_id)
        .execute(db)
        .await?;
    Ok(())
}

pub async fn set_comment_secondary_external_id(
    db: &SqlitePool,
    comment_id: i64,
    external_id: i64,
) -> AppResult<()> {
    sqlx::query(
        "UPDATE comments SET secondary_external_id = ?2 WHERE id = ?1 AND secondary_external_id IS NULL",
    )
    .bind(comment_id)
    .bind(external_id)
    .execute(db)
    .await?;
    Ok(())
}

/// Find a comment on an issue by identical body (whitespace-normalized),
/// for mirror echo suppression (BB-366 §5): a comment already on the card
/// from the primary must not be duplicated when the mirror reports its
/// counterpart.
pub async fn find_comment_by_body(
    db: &SqlitePool,
    issue_id: i64,
    body: &str,
) -> AppResult<Option<Comment>> {
    let want = body.replace("\r\n", "\n").trim().to_string();
    for comment in list_comments(db, issue_id).await? {
        if comment.body.replace("\r\n", "\n").trim() == want {
            return Ok(Some(comment));
        }
    }
    Ok(None)
}

/// Record the other provider's external id on an existing comment row
/// (echo suppression bookkeeping, BB-366 §5).
pub async fn attach_comment_ref(
    db: &SqlitePool,
    comment_id: i64,
    secondary: bool,
    external_id: i64,
    url: Option<&str>,
) -> AppResult<()> {
    let col = if secondary {
        "secondary_external_id"
    } else {
        "external_id"
    };
    sqlx::query(&format!(
        "UPDATE comments SET {col} = ?2, external_url = COALESCE(?3, external_url) \
         WHERE id = ?1 AND {col} IS NULL"
    ))
    .bind(comment_id)
    .bind(external_id)
    .bind(url)
    .execute(db)
    .await?;
    Ok(())
}

// --- repo sync state ---------------------------------------------------

pub struct RepoSyncView {
    pub provider: GitProvider,
    pub repo: String,
    pub role: RemoteRole,
    pub project_key: Option<String>,
    pub enabled: bool,
    pub last_synced_at: Option<String>,
    pub last_event_at: Option<String>,
    pub last_reconcile_at: Option<String>,
    pub last_error: Option<String>,
    pub head_sha: Option<String>,
}

/// One enabled remote's reconcile cursor + health row (BB-366 §3/§10).
pub struct RemoteSyncRow {
    pub provider: GitProvider,
    pub repo: String,
    pub role: RemoteRole,
    pub project_id: Option<i64>,
    pub last_synced_at: Option<String>,
    pub etag: Option<String>,
}

type RepoViewRow = (
    String,
    String,
    Option<String>,
    i64,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
);

fn repo_view_from(row: RepoViewRow) -> RepoSyncView {
    let (provider, repo, role, enabled, last, last_event, last_recon, last_err, head, key) = row;
    RepoSyncView {
        provider: GitProvider::parse(&provider).unwrap_or_default(),
        repo,
        role: role.as_deref().and_then(RemoteRole::parse).unwrap_or(RemoteRole::Primary),
        project_key: key,
        enabled: enabled != 0,
        last_synced_at: last,
        last_event_at: last_event,
        last_reconcile_at: last_recon,
        last_error: last_err,
        head_sha: head,
    }
}

pub async fn list_repos(db: &SqlitePool) -> AppResult<Vec<RepoSyncView>> {
    let rows: Vec<RepoViewRow> = sqlx::query_as(
        "SELECT r.provider, r.forgejo_repo, pr.role, r.enabled, r.last_synced_at,
                r.last_event_at, r.last_reconcile_at, r.last_error, r.head_sha, p.key
         FROM repo_sync_state r
         LEFT JOIN project_remotes pr ON pr.provider = r.provider AND pr.repo = r.forgejo_repo
         LEFT JOIN projects p ON p.id = COALESCE(pr.project_id, \
             (SELECT id FROM projects WHERE forgejo_repo = r.forgejo_repo AND provider = r.provider LIMIT 1))
         ORDER BY r.provider, r.forgejo_repo",
    )
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().map(repo_view_from).collect())
}

/// Repos mapped to projects the user can read.
pub async fn list_repos_for(db: &SqlitePool, user_id: i64) -> AppResult<Vec<RepoSyncView>> {
    let rows: Vec<RepoViewRow> = sqlx::query_as(
        "SELECT r.provider, r.forgejo_repo, pr.role, r.enabled, r.last_synced_at,
                r.last_event_at, r.last_reconcile_at, r.last_error, r.head_sha, p.key
         FROM repo_sync_state r
         LEFT JOIN project_remotes pr ON pr.provider = r.provider AND pr.repo = r.forgejo_repo
         JOIN projects p ON p.id = COALESCE(pr.project_id, \
             (SELECT id FROM projects WHERE forgejo_repo = r.forgejo_repo AND provider = r.provider LIMIT 1))
         WHERE p.visibility = 'public' OR p.owner_id = ?1
            OR EXISTS (SELECT 1 FROM project_shares s WHERE s.project_id = p.id AND s.user_id = ?1)
         ORDER BY r.provider, r.forgejo_repo",
    )
    .bind(user_id)
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().map(repo_view_from).collect())
}

pub async fn upsert_repo(
    db: &SqlitePool,
    provider: GitProvider,
    repo: &str,
    enabled: bool,
) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO repo_sync_state (provider, forgejo_repo, enabled) VALUES (?1, ?2, ?3)
         ON CONFLICT(provider, forgejo_repo) DO UPDATE SET enabled = excluded.enabled",
    )
    .bind(provider.as_str())
    .bind(repo)
    .bind(enabled as i64)
    .execute(db)
    .await?;
    Ok(())
}

pub async fn enabled_repos(
    db: &SqlitePool,
) -> AppResult<Vec<(GitProvider, String, Option<String>)>> {
    let rows: Vec<(String, String, Option<String>)> = sqlx::query_as(
        "SELECT provider, forgejo_repo, last_synced_at FROM repo_sync_state WHERE enabled = 1",
    )
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(provider, repo, last)| {
            (
                GitProvider::parse(&provider).unwrap_or_default(),
                repo,
                last,
            )
        })
        .collect())
}

pub async fn repo_enabled(db: &SqlitePool, provider: GitProvider, repo: &str) -> AppResult<bool> {
    let v: Option<i64> = sqlx::query_scalar(
        "SELECT enabled FROM repo_sync_state WHERE provider = ?1 AND forgejo_repo = ?2",
    )
    .bind(provider.as_str())
    .bind(repo)
    .fetch_optional(db)
    .await?;
    Ok(v == Some(1))
}

/// Every enabled remote with its reconcile cursor (BB-366 §3). Rows without
/// a remotes-table entry (legacy `upsert_repo` path) reconcile as primary,
/// matching pre-BB-366 behavior.
pub async fn enabled_remotes(db: &SqlitePool) -> AppResult<Vec<RemoteSyncRow>> {
    #[derive(FromRow)]
    struct Row {
        provider: String,
        repo: String,
        role: Option<String>,
        project_id: Option<i64>,
        last_synced_at: Option<String>,
        etag: Option<String>,
    }
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT s.provider, s.forgejo_repo AS repo, pr.role, \
                COALESCE(pr.project_id, p.id) AS project_id, s.last_synced_at, s.etag \
         FROM repo_sync_state s \
         LEFT JOIN project_remotes pr ON pr.provider = s.provider AND pr.repo = s.forgejo_repo AND pr.enabled = 1 \
         LEFT JOIN projects p ON p.forgejo_repo = s.forgejo_repo AND p.provider = s.provider \
         WHERE s.enabled = 1 \
         ORDER BY s.provider, s.forgejo_repo",
    )
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| RemoteSyncRow {
            provider: GitProvider::parse(&r.provider).unwrap_or_default(),
            repo: r.repo,
            role: r
                .role
                .as_deref()
                .and_then(RemoteRole::parse)
                .unwrap_or(RemoteRole::Primary),
            project_id: r.project_id,
            last_synced_at: r.last_synced_at,
            etag: r.etag,
        })
        .collect())
}

/// Local issues in mapped, enabled projects that never got a remote link.
/// The reconcile loop retries these so a failed create writeback is durable
/// without a separate queue table (BB-132, generalized by BB-366).
pub async fn list_unlinked_for_writeback(db: &SqlitePool, limit: i64) -> AppResult<Vec<Issue>> {
    // Qualified columns: unqualified ISSUE_COLS is ambiguous next to the joins.
    let rows: Vec<IssueRow> = sqlx::query_as(
        "SELECT i.id, i.key, i.project_id, i.title, i.body, i.status, i.priority, i.type, \
            i.estimate, i.assignee_id, i.reporter_id, i.epic_id, i.cycle_id, i.forgejo_repo, \
            i.forgejo_number, i.provider, i.alt_provider, i.alt_repo, i.alt_number, \
            i.milestone, i.created_at, i.updated_at \
         FROM issues i \
         JOIN project_remotes r ON r.project_id = i.project_id AND r.role = 'primary' AND r.enabled = 1 \
         JOIN repo_sync_state s ON s.provider = r.provider AND s.forgejo_repo = r.repo AND s.enabled = 1 \
         WHERE i.forgejo_repo IS NULL AND i.alt_repo IS NULL \
         ORDER BY i.updated_at ASC LIMIT ?1",
    )
    .bind(limit)
    .fetch_all(db)
    .await?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        out.push(hydrate(db, row).await?);
    }
    Ok(out)
}

pub async fn set_remote_synced_at(
    db: &SqlitePool,
    provider: GitProvider,
    repo: &str,
    ts: &str,
    etag: Option<&str>,
) -> AppResult<()> {
    sqlx::query(
        "UPDATE repo_sync_state SET last_synced_at = ?3, last_reconcile_at = ?3, \
             etag = COALESCE(?4, etag), last_error = NULL \
         WHERE provider = ?1 AND forgejo_repo = ?2",
    )
    .bind(provider.as_str())
    .bind(repo)
    .bind(ts)
    .bind(etag)
    .execute(db)
    .await?;
    Ok(())
}

/// Legacy wrapper (no ETag bookkeeping).
pub async fn set_repo_synced_at(
    db: &SqlitePool,
    provider: GitProvider,
    repo: &str,
    ts: &str,
) -> AppResult<()> {
    set_remote_synced_at(db, provider, repo, ts, None).await
}

/// Stamp the last provider-event time for a remote (health, §10).
pub async fn record_remote_event(
    db: &SqlitePool,
    provider: GitProvider,
    repo: &str,
) -> AppResult<()> {
    sqlx::query(
        "UPDATE repo_sync_state SET last_event_at = ?3 WHERE provider = ?1 AND forgejo_repo = ?2",
    )
    .bind(provider.as_str())
    .bind(repo)
    .bind(now_rfc3339())
    .execute(db)
    .await?;
    Ok(())
}

/// Record a reconcile failure loudly (§10): stored on the remote's health
/// row and surfaced by `GET /api/sync/health`, never silently stale.
pub async fn set_remote_error(
    db: &SqlitePool,
    provider: GitProvider,
    repo: &str,
    error: Option<&str>,
) -> AppResult<()> {
    sqlx::query(
        "UPDATE repo_sync_state SET last_error = ?3, last_reconcile_at = ?4 \
         WHERE provider = ?1 AND forgejo_repo = ?2",
    )
    .bind(provider.as_str())
    .bind(repo)
    .bind(error)
    .bind(now_rfc3339())
    .execute(db)
    .await?;
    Ok(())
}

/// Record the latest head SHA seen on a remote (mirror-lag signal, §10).
pub async fn set_remote_head_sha(
    db: &SqlitePool,
    provider: GitProvider,
    repo: &str,
    head_sha: &str,
) -> AppResult<()> {
    sqlx::query(
        "UPDATE repo_sync_state SET head_sha = ?3 WHERE provider = ?1 AND forgejo_repo = ?2",
    )
    .bind(provider.as_str())
    .bind(repo)
    .bind(head_sha)
    .execute(db)
    .await?;
    Ok(())
}

/// Whether a webhook delivery was already applied (§3). Handlers check
/// first, apply, and only then record — a failed apply stays retryable by
/// host redelivery instead of being burned by a premature record.
pub async fn has_webhook_delivery(
    db: &SqlitePool,
    provider: GitProvider,
    delivery_id: &str,
) -> AppResult<bool> {
    let seen: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM webhook_deliveries WHERE provider = ?1 AND delivery_id = ?2",
    )
    .bind(provider.as_str())
    .bind(delivery_id)
    .fetch_one(db)
    .await?;
    Ok(seen > 0)
}

/// Atomically claim a webhook delivery for idempotency (§3): inserts the
/// delivery row and returns `true` to exactly one concurrent caller.
/// Handlers claim first, apply, and release the claim on failure
/// ([`delete_webhook_delivery`]) so redelivery can retry.
pub async fn claim_webhook_delivery(
    db: &SqlitePool,
    provider: GitProvider,
    delivery_id: &str,
) -> AppResult<bool> {
    let inserted = sqlx::query(
        "INSERT OR IGNORE INTO webhook_deliveries (provider, delivery_id, received_at) VALUES (?1, ?2, ?3)",
    )
    .bind(provider.as_str())
    .bind(delivery_id)
    .bind(now_rfc3339())
    .execute(db)
    .await?
    .rows_affected();
    Ok(inserted > 0)
}

/// Release a delivery claim after a failed apply (see
/// [`claim_webhook_delivery`]).
pub async fn delete_webhook_delivery(
    db: &SqlitePool,
    provider: GitProvider,
    delivery_id: &str,
) -> AppResult<()> {
    sqlx::query("DELETE FROM webhook_deliveries WHERE provider = ?1 AND delivery_id = ?2")
        .bind(provider.as_str())
        .bind(delivery_id)
        .execute(db)
        .await?;
    Ok(())
}

/// Record a webhook delivery for idempotency (§3). Returns `true` when the
/// delivery is new, `false` when it was already applied.
pub async fn record_webhook_delivery(
    db: &SqlitePool,
    provider: GitProvider,
    delivery_id: &str,
) -> AppResult<bool> {
    let inserted = sqlx::query(
        "INSERT OR IGNORE INTO webhook_deliveries (provider, delivery_id, received_at) VALUES (?1, ?2, ?3)",
    )
    .bind(provider.as_str())
    .bind(delivery_id)
    .bind(now_rfc3339())
    .execute(db)
    .await?
    .rows_affected();
    Ok(inserted > 0)
}

// --- PR CI state (BB-366 §4) ----------------------------------------------

/// Upsert a PR card's read-only CI snapshot. `None` fields keep the stored
/// value, so a `check_run` event never wipes the review decision and a
/// review event never wipes checks.
#[allow(clippy::too_many_arguments)]
pub async fn upsert_pr_ci_state(
    db: &SqlitePool,
    issue_id: i64,
    provider: GitProvider,
    pr_state: Option<&str>,
    review_decision: Option<&str>,
    head_sha: Option<&str>,
    checks: Option<&[CheckRun]>,
) -> AppResult<PrCiState> {
    let existing = get_pr_ci_state(db, issue_id).await?;
    let (cur_state, cur_review, cur_head, cur_checks) = match &existing {
        Some(ci) => (
            ci.pr_state.clone(),
            ci.review_decision.clone(),
            ci.head_sha.clone(),
            ci.checks.clone(),
        ),
        None => ("open".to_string(), None, None, Vec::new()),
    };
    let next_state = pr_state.map(str::to_string).unwrap_or(cur_state);
    let next_review = review_decision.map(str::to_string).or(cur_review);
    let next_head = head_sha.map(str::to_string).or(cur_head);
    let next_checks = checks.map(<[CheckRun]>::to_vec).unwrap_or(cur_checks);
    let ts = now_rfc3339();
    sqlx::query(
        "INSERT INTO pr_ci_state (issue_id, provider, pr_state, review_decision, head_sha, checks_json, updated_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) \
         ON CONFLICT(issue_id) DO UPDATE SET \
             provider = excluded.provider, pr_state = excluded.pr_state, \
             review_decision = excluded.review_decision, head_sha = excluded.head_sha, \
             checks_json = excluded.checks_json, updated_at = excluded.updated_at",
    )
    .bind(issue_id)
    .bind(provider.as_str())
    .bind(&next_state)
    .bind(&next_review)
    .bind(&next_head)
    .bind(serde_json::to_string(&next_checks).unwrap_or_else(|_| "[]".into()))
    .bind(&ts)
    .execute(db)
    .await?;
    Ok(PrCiState {
        issue_id,
        provider,
        pr_state: next_state,
        review_decision: next_review,
        head_sha: next_head,
        checks: next_checks,
        updated_at: parse_ts(&ts),
    })
}

pub async fn get_pr_ci_state(db: &SqlitePool, issue_id: i64) -> AppResult<Option<PrCiState>> {
    #[derive(FromRow)]
    struct Row {
        provider: String,
        pr_state: String,
        review_decision: Option<String>,
        head_sha: Option<String>,
        checks_json: String,
        updated_at: String,
    }
    let row: Option<Row> = sqlx::query_as(
        "SELECT provider, pr_state, review_decision, head_sha, checks_json, updated_at \
         FROM pr_ci_state WHERE issue_id = ?1",
    )
    .bind(issue_id)
    .fetch_optional(db)
    .await?;
    Ok(row.map(|r| PrCiState {
        issue_id,
        provider: GitProvider::parse(&r.provider).unwrap_or_default(),
        pr_state: r.pr_state,
        review_decision: r.review_decision,
        head_sha: r.head_sha,
        checks: serde_json::from_str(&r.checks_json).unwrap_or_default(),
        updated_at: parse_ts(&r.updated_at),
    }))
}

/// Find the PR card whose recorded head SHA matches (check_run routing).
pub async fn find_issue_by_head_sha(
    db: &SqlitePool,
    provider: GitProvider,
    head_sha: &str,
) -> AppResult<Option<Issue>> {
    // Qualified columns: unqualified ISSUE_COLS is ambiguous next to
    // pr_ci_state.updated_at.
    let row: Option<IssueRow> = sqlx::query_as(
        "SELECT i.id, i.key, i.project_id, i.title, i.body, i.status, i.priority, i.type, \
            i.estimate, i.assignee_id, i.reporter_id, i.epic_id, i.cycle_id, i.forgejo_repo, \
            i.forgejo_number, i.provider, i.alt_provider, i.alt_repo, i.alt_number, \
            i.milestone, i.created_at, i.updated_at \
         FROM issues i JOIN pr_ci_state c ON c.issue_id = i.id \
         WHERE c.provider = ?1 AND c.head_sha = ?2 LIMIT 1",
    )
    .bind(provider.as_str())
    .bind(head_sha)
    .fetch_optional(db)
    .await?;
    match row {
        Some(r) => Ok(Some(hydrate(db, r).await?)),
        None => Ok(None),
    }
}

/// Append one audit/activity row to `sync_log` (provider events that are
/// not field patches: mirror sightings, PR state transitions, flips).
pub async fn append_sync_log(
    db: &SqlitePool,
    issue_id: i64,
    field: &str,
    old_value: Option<&str>,
    new_value: Option<&str>,
    source: SyncSource,
) -> AppResult<()> {
    let ts = now_rfc3339();
    sqlx::query(
        "INSERT INTO sync_log (issue_id, field, old_value, new_value, source, actor_id, at) \
         VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?6)",
    )
    .bind(issue_id)
    .bind(field)
    .bind(sync_log_value(old_value))
    .bind(sync_log_value(new_value))
    .bind(source.as_str())
    .bind(&ts)
    .execute(db)
    .await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// GitHub App installations
// ---------------------------------------------------------------------------

pub async fn upsert_github_installation(
    db: &SqlitePool,
    installation_id: i64,
    account_id: i64,
    account_login: &str,
    account_type: &str,
    user_id: Option<i64>,
) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO github_installations
            (installation_id, account_id, account_login, account_type, user_id, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)
         ON CONFLICT(installation_id) DO UPDATE SET
            account_id = excluded.account_id,
            account_login = excluded.account_login,
            account_type = excluded.account_type,
            user_id = COALESCE(excluded.user_id, github_installations.user_id),
            updated_at = excluded.updated_at",
    )
    .bind(installation_id)
    .bind(account_id)
    .bind(account_login)
    .bind(account_type)
    .bind(user_id)
    .bind(now_rfc3339())
    .execute(db)
    .await?;
    Ok(())
}

pub async fn assign_github_installation(
    db: &SqlitePool,
    installation_id: i64,
    user_id: i64,
) -> AppResult<()> {
    sqlx::query(
        "UPDATE github_installations SET user_id = ?2, updated_at = ?3 WHERE installation_id = ?1",
    )
    .bind(installation_id)
    .bind(user_id)
    .bind(now_rfc3339())
    .execute(db)
    .await?;
    Ok(())
}

pub async fn delete_github_installation(db: &SqlitePool, installation_id: i64) -> AppResult<()> {
    sqlx::query("DELETE FROM github_installations WHERE installation_id = ?1")
        .bind(installation_id)
        .execute(db)
        .await?;
    Ok(())
}

pub async fn list_github_installations_for_user(
    db: &SqlitePool,
    user_id: i64,
) -> AppResult<Vec<(i64, String, String)>> {
    let rows: Vec<(i64, String, String)> = sqlx::query_as(
        "SELECT installation_id, account_login, account_type
         FROM github_installations WHERE user_id = ?1 ORDER BY account_login",
    )
    .bind(user_id)
    .fetch_all(db)
    .await?;
    Ok(rows)
}

/// Installation that covers `owner/name`: the installation account is the
/// repository owner (user or org). GitHub does not expose a reverse lookup
/// without iterating installations, and the owner match is exact for the
/// repos this app can see.
pub async fn github_installation_for_repo(db: &SqlitePool, repo: &str) -> AppResult<Option<i64>> {
    let owner = repo.split('/').next().unwrap_or(repo);
    let id: Option<i64> = sqlx::query_scalar(
        "SELECT installation_id FROM github_installations WHERE lower(account_login) = lower(?1) LIMIT 1",
    )
    .bind(owner)
    .fetch_optional(db)
    .await?;
    Ok(id)
}

/// Delete an issue, returning the stored paths of its artifacts so the
/// caller can remove the files after the transaction commits.
pub async fn delete_issue(db: &SqlitePool, key: &str) -> AppResult<Vec<String>> {
    #[derive(sqlx::FromRow)]
    struct Row {
        id: i64,
        provider: String,
        forgejo_repo: Option<String>,
        forgejo_number: Option<i64>,
    }
    let mut tx = crate::db::begin_write(db).await?;
    let row: Option<Row> = sqlx::query_as(
        "SELECT id, provider, forgejo_repo, forgejo_number FROM issues WHERE key = ?1",
    )
    .bind(key)
    .fetch_optional(&mut *tx)
    .await?;
    let row = row.ok_or(AppError::NotFound)?;
    let paths: Vec<String> =
        sqlx::query_scalar("SELECT path FROM issue_artifacts WHERE issue_id = ?1")
            .bind(row.id)
            .fetch_all(&mut *tx)
            .await?;
    sqlx::query(
        "INSERT OR REPLACE INTO issue_tombstones
            (key, provider, forgejo_repo, forgejo_number, deleted_at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
    )
    .bind(key)
    .bind(&row.provider)
    .bind(&row.forgejo_repo)
    .bind(row.forgejo_number)
    .bind(now_rfc3339())
    .execute(&mut *tx)
    .await?;
    sqlx::query("DELETE FROM issues WHERE id = ?1")
        .bind(row.id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(paths)
}

/// True when the remote ref belongs to an issue deleted locally. A tombstone
/// suppresses re-import from webhooks, reconcile, or a repo re-add.
pub async fn issue_tombstoned(
    db: &SqlitePool,
    provider: GitProvider,
    repo: &str,
    number: i64,
) -> AppResult<bool> {
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM issue_tombstones
          WHERE provider = ?1 AND forgejo_repo = ?2 AND forgejo_number = ?3",
    )
    .bind(provider.as_str())
    .bind(repo)
    .bind(number)
    .fetch_one(db)
    .await?;
    Ok(count > 0)
}

/// Synced local cards for one repo as `(issue id, key, remote number)`.
pub async fn synced_issue_refs(
    db: &SqlitePool,
    provider: GitProvider,
    repo: &str,
) -> AppResult<Vec<(i64, String, i64)>> {
    let rows: Vec<(i64, String, i64)> = sqlx::query_as(
        "SELECT id, key, forgejo_number FROM issues
          WHERE provider = ?1 AND forgejo_repo = ?2 AND forgejo_number IS NOT NULL",
    )
    .bind(provider.as_str())
    .bind(repo)
    .fetch_all(db)
    .await?;
    Ok(rows)
}

/// Delete a synced local row whose remote issue vanished or was deleted.
/// Guards the remote ref in the DELETE so a concurrent project move cannot
/// remove a card that now points at a different ref. No tombstone is written:
/// a restored or recreated remote issue should be importable again.
pub async fn delete_synced_issue(
    db: &SqlitePool,
    id: i64,
    provider: GitProvider,
    repo: &str,
    number: i64,
) -> AppResult<bool> {
    let affected = sqlx::query(
        "DELETE FROM issues
          WHERE id = ?1 AND provider = ?2 AND forgejo_repo = ?3 AND forgejo_number = ?4",
    )
    .bind(id)
    .bind(provider.as_str())
    .bind(repo)
    .bind(number)
    .execute(db)
    .await?
    .rows_affected();
    Ok(affected > 0)
}

/// Delete one remote-synced comment by its external id, in either provider
/// slot (BB-366 §5). Local comments without an external id are never touched.
pub async fn delete_synced_comment(
    db: &SqlitePool,
    issue_id: i64,
    external_id: i64,
) -> AppResult<bool> {
    let affected = sqlx::query(
        "DELETE FROM comments WHERE issue_id = ?1 AND (external_id = ?2 OR secondary_external_id = ?2)",
    )
    .bind(issue_id)
    .bind(external_id)
    .execute(db)
    .await?
    .rows_affected();
    Ok(affected > 0)
}

pub async fn list_comments(db: &SqlitePool, issue_id: i64) -> AppResult<Vec<Comment>> {
    #[derive(FromRow)]
    struct Row {
        id: i64,
        issue_id: i64,
        author_id: Option<i64>,
        author_login: Option<String>,
        author_display_name: Option<String>,
        body: String,
        external_id: Option<i64>,
        secondary_external_id: Option<i64>,
        source_provider: Option<String>,
        external_url: Option<String>,
        created_at: String,
        updated_at: String,
    }
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT c.id, c.issue_id, c.author_id, u.login AS author_login,
                u.display_name AS author_display_name, c.body, c.external_id,
                c.secondary_external_id, c.source_provider, c.external_url,
                c.created_at, c.updated_at
         FROM comments c LEFT JOIN users u ON u.id = c.author_id
         WHERE c.issue_id = ?1 ORDER BY c.created_at",
    )
    .bind(issue_id)
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| Comment {
            id: r.id,
            issue_id: r.issue_id,
            author_id: r.author_id,
            author_login: r.author_login,
            author_display_name: r.author_display_name,
            body: r.body,
            external_id: r.external_id,
            secondary_external_id: r.secondary_external_id,
            source_provider: r.source_provider.as_deref().and_then(GitProvider::parse),
            external_url: r.external_url,
            created_at: parse_ts(&r.created_at),
            updated_at: parse_ts(&r.updated_at),
        })
        .collect())
}

pub const DEFAULT_ACTIVITY_PAGE: u32 = 500;
pub const MAX_ACTIVITY_PAGE: u32 = 2000;

/// One `sync_log` entry with the actor's login resolved, oldest first.
#[derive(serde::Serialize)]
pub struct ActivityEntry {
    pub field: String,
    pub old_value: Option<String>,
    pub new_value: Option<String>,
    pub source: String,
    pub actor: Option<String>,
    pub at: chrono::DateTime<chrono::Utc>,
}

pub async fn issue_activity(
    db: &SqlitePool,
    issue_id: i64,
    limit: u32,
    offset: u32,
) -> AppResult<Vec<ActivityEntry>> {
    #[derive(FromRow)]
    struct Row {
        field: String,
        old_value: Option<String>,
        new_value: Option<String>,
        source: String,
        actor: Option<String>,
        at: String,
    }
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT s.field, s.old_value, s.new_value, s.source,
                COALESCE(u.login, CASE WHEN s.field = 'created' THEN r.login END) AS actor,
                s.at
         FROM sync_log s
         LEFT JOIN users u ON u.id = s.actor_id
         LEFT JOIN issues i ON i.id = s.issue_id
         LEFT JOIN users r ON r.id = i.reporter_id
         WHERE s.issue_id = ?1 ORDER BY s.at, s.id
         LIMIT ?2 OFFSET ?3",
    )
    .bind(issue_id)
    .bind(i64::from(limit))
    .bind(i64::from(offset))
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| ActivityEntry {
            field: r.field,
            old_value: r.old_value,
            new_value: r.new_value,
            source: r.source,
            actor: r.actor,
            at: parse_ts(&r.at),
        })
        .collect())
}

// ---------------------------------------------------------------------------
// notifications
// ---------------------------------------------------------------------------

use breadboard_core::{Notification, NotificationKind};

pub async fn create_notification(
    db: &SqlitePool,
    user_id: i64,
    kind: NotificationKind,
    issue_id: Option<i64>,
    body: &str,
) -> AppResult<i64> {
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO notifications (user_id, kind, issue_id, body, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5) RETURNING id",
    )
    .bind(user_id)
    .bind(kind.as_str())
    .bind(issue_id)
    .bind(body)
    .bind(now_rfc3339())
    .fetch_one(db)
    .await?;
    Ok(id)
}

pub async fn list_notifications(
    db: &SqlitePool,
    user_id: i64,
    unread_only: bool,
) -> AppResult<Vec<Notification>> {
    #[derive(FromRow)]
    struct Row {
        id: i64,
        user_id: i64,
        kind: String,
        issue_id: Option<i64>,
        body: String,
        read: i64,
        created_at: String,
    }
    let sql = format!(
        "SELECT id, user_id, kind, issue_id, body, read, created_at FROM notifications
         WHERE user_id = ?1 {} ORDER BY created_at DESC LIMIT 100",
        if unread_only { "AND read = 0" } else { "" }
    );
    let rows: Vec<Row> = sqlx::query_as(&sql).bind(user_id).fetch_all(db).await?;
    Ok(rows
        .into_iter()
        .map(|r| Notification {
            id: r.id,
            user_id: r.user_id,
            kind: NotificationKind::parse(&r.kind).unwrap_or(NotificationKind::Mention),
            issue_id: r.issue_id,
            body: r.body,
            read: r.read != 0,
            created_at: parse_ts(&r.created_at),
        })
        .collect())
}

pub async fn unread_count(db: &SqlitePool, user_id: i64) -> AppResult<i64> {
    Ok(
        sqlx::query_scalar("SELECT COUNT(*) FROM notifications WHERE user_id = ?1 AND read = 0")
            .bind(user_id)
            .fetch_one(db)
            .await?,
    )
}

pub async fn mark_notification_read(db: &SqlitePool, user_id: i64, id: i64) -> AppResult<()> {
    sqlx::query("UPDATE notifications SET read = 1 WHERE id = ?1 AND user_id = ?2")
        .bind(id)
        .bind(user_id)
        .execute(db)
        .await?;
    Ok(())
}

pub async fn mark_all_read(db: &SqlitePool, user_id: i64) -> AppResult<()> {
    sqlx::query("UPDATE notifications SET read = 1 WHERE user_id = ?1")
        .bind(user_id)
        .execute(db)
        .await?;
    Ok(())
}

#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NotificationPrefs {
    pub assigned: bool,
    pub mention: bool,
    pub cycle: bool,
    pub digest: bool,
    /// Receive Gotify pings for urgent and incident approval asks.
    #[serde(default = "default_true")]
    pub approvals: bool,
}

fn default_true() -> bool {
    true
}

impl Default for NotificationPrefs {
    fn default() -> Self {
        Self {
            assigned: true,
            mention: true,
            cycle: true,
            digest: false,
            approvals: true,
        }
    }
}

pub async fn get_prefs(db: &SqlitePool, user_id: i64) -> AppResult<NotificationPrefs> {
    let row: Option<(i64, i64, i64, i64, i64)> = sqlx::query_as(
        "SELECT assigned, mention, cycle, digest, approvals
           FROM notification_prefs WHERE user_id = ?1",
    )
    .bind(user_id)
    .fetch_optional(db)
    .await?;
    Ok(match row {
        Some((a, m, c, d, ap)) => NotificationPrefs {
            assigned: a != 0,
            mention: m != 0,
            cycle: c != 0,
            digest: d != 0,
            approvals: ap != 0,
        },
        None => NotificationPrefs::default(),
    })
}

pub async fn set_prefs(
    db: &SqlitePool,
    user_id: i64,
    p: NotificationPrefs,
) -> AppResult<NotificationPrefs> {
    sqlx::query(
        "INSERT INTO notification_prefs (user_id, assigned, mention, cycle, digest, approvals)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(user_id) DO UPDATE SET
            assigned = excluded.assigned, mention = excluded.mention,
            cycle = excluded.cycle, digest = excluded.digest,
            approvals = excluded.approvals",
    )
    .bind(user_id)
    .bind(p.assigned as i64)
    .bind(p.mention as i64)
    .bind(p.cycle as i64)
    .bind(p.digest as i64)
    .bind(p.approvals as i64)
    .execute(db)
    .await?;
    Ok(p)
}

/// A user who opted into the daily digest, with the timestamp of their last
/// one (`None` if they have never had one).
pub struct DigestRecipient {
    pub user_id: i64,
    pub last_digest_at: Option<String>,
}

pub async fn digest_recipients(db: &SqlitePool) -> AppResult<Vec<DigestRecipient>> {
    let rows: Vec<(i64, Option<String>)> =
        sqlx::query_as("SELECT user_id, last_digest_at FROM notification_prefs WHERE digest = 1")
            .fetch_all(db)
            .await?;
    Ok(rows
        .into_iter()
        .map(|(user_id, last_digest_at)| DigestRecipient {
            user_id,
            last_digest_at,
        })
        .collect())
}

/// Unread notifications for a user created strictly after `since` (rfc3339),
/// oldest first. Digest rows themselves are excluded so a digest never
/// summarises earlier digests. `since = None` covers every unread item.
pub async fn unread_notifications_since(
    db: &SqlitePool,
    user_id: i64,
    since: Option<&str>,
) -> AppResult<Vec<Notification>> {
    #[derive(FromRow)]
    struct Row {
        id: i64,
        user_id: i64,
        kind: String,
        issue_id: Option<i64>,
        body: String,
        read: i64,
        created_at: String,
    }
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT id, user_id, kind, issue_id, body, read, created_at FROM notifications
         WHERE user_id = ?1 AND read = 0 AND kind != 'digest'
           AND (?2 IS NULL OR created_at > ?2)
         ORDER BY created_at ASC",
    )
    .bind(user_id)
    .bind(since)
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| Notification {
            id: r.id,
            user_id: r.user_id,
            kind: NotificationKind::parse(&r.kind).unwrap_or(NotificationKind::Mention),
            issue_id: r.issue_id,
            body: r.body,
            read: r.read != 0,
            created_at: parse_ts(&r.created_at),
        })
        .collect())
}

/// Record that a digest was just sent to `user_id`. Creates the prefs row if
/// somehow absent (it should already exist, since only `digest = 1` users get
/// here).
pub async fn set_last_digest_at(db: &SqlitePool, user_id: i64, at: &str) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO notification_prefs (user_id, last_digest_at) VALUES (?1, ?2)
         ON CONFLICT(user_id) DO UPDATE SET last_digest_at = excluded.last_digest_at",
    )
    .bind(user_id)
    .bind(at)
    .execute(db)
    .await?;
    Ok(())
}

pub async fn find_user_by_login(db: &SqlitePool, login: &str) -> AppResult<Option<i64>> {
    Ok(
        sqlx::query_scalar("SELECT id FROM users WHERE login = ?1 COLLATE NOCASE")
            .bind(login)
            .fetch_optional(db)
            .await?,
    )
}

pub async fn issue_assignees_in_cycle(db: &SqlitePool, cycle_id: i64) -> AppResult<Vec<i64>> {
    Ok(sqlx::query_scalar(
        "SELECT DISTINCT assignee_id FROM issues WHERE cycle_id = ?1 AND assignee_id IS NOT NULL",
    )
    .bind(cycle_id)
    .fetch_all(db)
    .await?)
}

fn dedup(labels: &[String]) -> Vec<String> {
    let mut seen = std::collections::BTreeSet::new();
    labels
        .iter()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty() && seen.insert(l.clone()))
        .collect()
}

// ---------------------------------------------------------------------------
// agent claims (exclusive work + soft intents)
// ---------------------------------------------------------------------------

use breadboard_core::{AgentClaim, AgentState, ClaimMode};

#[derive(FromRow)]
struct AgentClaimRow {
    id: i64,
    issue_id: i64,
    key: String,
    issue_title: String,
    issue_status: String,
    claimed_by: i64,
    claimed_by_login: String,
    agent_name: String,
    agent_message: Option<String>,
    mode: String,
    session_id: Option<String>,
    state: String,
    note: Option<String>,
    branch: Option<String>,
    worktree: Option<String>,
    repo: Option<String>,
    pr_url: Option<String>,
    pr_number: Option<i64>,
    head_sha: Option<String>,
    board_status: String,
    claimed_at: String,
    updated_at: String,
    last_heartbeat: String,
}

impl From<AgentClaimRow> for AgentClaim {
    fn from(r: AgentClaimRow) -> Self {
        AgentClaim {
            id: r.id,
            issue_id: r.issue_id,
            key: r.key,
            issue_title: r.issue_title,
            issue_status: Status::parse(&r.issue_status).unwrap_or(Status::Doing),
            claimed_by: r.claimed_by,
            claimed_by_login: r.claimed_by_login,
            agent_name: r.agent_name,
            message: r.agent_message,
            mode: ClaimMode::parse(&r.mode).unwrap_or(ClaimMode::Exclusive),
            session_id: r.session_id,
            state: AgentState::parse(&r.state).unwrap_or(AgentState::Implementing),
            note: r.note,
            branch: r.branch,
            worktree: r.worktree,
            repo: r.repo,
            pr_url: r.pr_url,
            pr_number: r.pr_number,
            head_sha: r.head_sha,
            board_status: Status::parse(&r.board_status).unwrap_or(Status::Doing),
            claimed_at: parse_ts(&r.claimed_at),
            updated_at: parse_ts(&r.updated_at),
            last_heartbeat: parse_ts(&r.last_heartbeat),
        }
    }
}

const AGENT_CLAIM_COLS: &str = "c.id, c.issue_id, i.key AS key, i.title AS issue_title, \
    i.status AS issue_status, c.claimed_by, u.login AS claimed_by_login, \
    c.agent_name, p.message AS agent_message, c.mode, c.session_id, c.state, c.note, c.branch, c.worktree, c.repo, \
    c.pr_url, c.pr_number, c.head_sha, c.board_status, c.claimed_at, c.updated_at, \
    c.last_heartbeat";

fn agent_claim_join() -> String {
    format!(
        "SELECT {AGENT_CLAIM_COLS} FROM agent_claims c \
         JOIN issues i ON i.id = c.issue_id \
         JOIN users u ON u.id = c.claimed_by \
         LEFT JOIN agent_profiles p ON p.user_id = c.claimed_by AND p.agent_name = c.agent_name"
    )
}

/// True when the issue currently has an exclusive claim.
pub async fn has_exclusive_claim(db: &SqlitePool, issue_id: i64) -> AppResult<bool> {
    let mut conn = db.acquire().await?;
    has_exclusive_claim_conn(&mut conn, issue_id).await
}

/// [`has_exclusive_claim`] on a caller-held connection, so the claim
/// transaction can re-check exclusivity under its write lock (BB-176).
async fn has_exclusive_claim_conn(conn: &mut SqliteConnection, issue_id: i64) -> AppResult<bool> {
    let n: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM agent_claims WHERE issue_id = ?1 AND mode = 'exclusive'",
    )
    .bind(issue_id)
    .fetch_one(&mut *conn)
    .await?;
    Ok(n > 0)
}

/// One `agent_sessions` hierarchy row: lowercased name, session id, explicit
/// parent name and raw parent session id. Shared by the claim-tree rollup and
/// cycle detection so both read the mixed graph the same way.
type AgentHierarchyRow = (String, Option<String>, Option<String>, Option<String>);

/// Live exclusive claim usage plus the resolved orchestrator tree (BB-154).
///
/// The tree comes from `agent_sessions`: an explicit `parent_agent_name` wins,
/// then `parent_session_id` matching another registered session's `session_id`.
/// An unlinked name (or a parent that resolves to nothing) is its own root,
/// which matches the roster's resolution rules.
#[derive(Debug, Default)]
pub struct ClaimUsage {
    /// Lowercased agent name -> live exclusive claims.
    pub counts: HashMap<String, i64>,
    /// Lowercased agent name -> orchestrator tree root name.
    pub roots: HashMap<String, String>,
    /// Root name -> live exclusive claims across the whole tree.
    pub totals: HashMap<String, i64>,
}

impl ClaimUsage {
    pub fn root_of(&self, name: &str) -> String {
        let key = name.trim().to_lowercase();
        self.roots.get(&key).cloned().unwrap_or(key)
    }

    pub fn own_count(&self, name: &str) -> i64 {
        self.counts
            .get(&name.trim().to_lowercase())
            .copied()
            .unwrap_or(0)
    }

    pub fn tree_count(&self, name: &str) -> i64 {
        self.totals.get(&self.root_of(name)).copied().unwrap_or(0)
    }
}

/// Walk up `parent_session_id` until a name has no registered parent. A
/// repeated name in one chain is a cycle and stops the walk at the repeat.
fn tree_root(name: &str, parents: &HashMap<String, String>) -> String {
    let mut current = name.to_string();
    let mut seen = HashSet::new();
    while let Some(parent) = parents.get(&current) {
        if !seen.insert(current.clone()) {
            break;
        }
        current = parent.clone();
    }
    current
}

/// Snapshot exclusive claim counts and the orchestrator forest in one pass.
pub async fn claim_usage(db: &SqlitePool) -> AppResult<ClaimUsage> {
    let mut conn = db.acquire().await?;
    claim_usage_conn(&mut conn).await
}

/// [`claim_usage`] on a caller-held connection, so the claim transaction
/// reads the budget counts under its write lock (BB-176).
async fn claim_usage_conn(conn: &mut SqliteConnection) -> AppResult<ClaimUsage> {
    let count_rows: Vec<(String, i64)> = sqlx::query_as(
        "SELECT lower(agent_name) AS name, COUNT(*) AS n
           FROM agent_claims
          WHERE mode = 'exclusive'
          GROUP BY lower(agent_name)",
    )
    .fetch_all(&mut *conn)
    .await?;
    let counts: HashMap<String, i64> = count_rows.into_iter().collect();

    let sessions: Vec<AgentHierarchyRow> = sqlx::query_as(
        "SELECT lower(agent_name), session_id, parent_agent_name, parent_session_id
           FROM agent_sessions",
    )
    .fetch_all(&mut *conn)
    .await?;
    let by_session: HashMap<String, String> = sessions
        .iter()
        .filter_map(|(name, session, _, _)| session.clone().map(|id| (id, name.clone())))
        .collect();
    let known_names: HashSet<String> = sessions
        .iter()
        .map(|(name, _, _, _)| name.clone())
        .chain(counts.keys().cloned())
        .collect();
    let mut parents: HashMap<String, String> = HashMap::new();
    for (name, _, parent_name, parent_session) in &sessions {
        // Name edge wins, matching roster display; only a resolvable parent
        // rolls up, otherwise the name is its own root.
        if let Some(parent_name) = parent_name
            .as_deref()
            .map(str::trim)
            .filter(|parent| !parent.is_empty())
            .map(str::to_lowercase)
        {
            if &parent_name != name && known_names.contains(&parent_name) {
                parents.insert(name.clone(), parent_name);
                continue;
            }
        }
        if let Some(parent_name) = parent_session.as_ref().and_then(|id| by_session.get(id)) {
            if parent_name != name {
                parents.insert(name.clone(), parent_name.clone());
            }
        }
    }

    let mut roots: HashMap<String, String> = HashMap::new();
    // A name can appear in both `counts` and `sessions`, so resolve each name
    // once instead of summing its claims once per source.
    for name in sessions
        .iter()
        .map(|(name, _, _, _)| name)
        .chain(counts.keys())
    {
        if !roots.contains_key(name) {
            roots.insert(name.clone(), tree_root(name, &parents));
        }
    }
    let mut totals: HashMap<String, i64> = HashMap::new();
    for (name, n) in &counts {
        let root = roots.get(name).cloned().unwrap_or_else(|| name.clone());
        *totals.entry(root).or_insert(0) += n;
    }

    Ok(ClaimUsage {
        counts,
        roots,
        totals,
    })
}

/// Refuse a new exclusive claim when either live budget is already full.
/// Intents never call this: only exclusive claims are capped.
pub async fn ensure_claim_budget(
    db: &SqlitePool,
    agent_name: &str,
    limits: &ClaimLimits,
) -> AppResult<()> {
    let mut conn = db.acquire().await?;
    ensure_claim_budget_conn(&mut conn, agent_name, limits).await
}

/// [`ensure_claim_budget`] on a caller-held connection. The check is only
/// as strong as the transaction around it: callers that pair it with an
/// INSERT must hold the write lock across both (BB-176).
async fn ensure_claim_budget_conn(
    conn: &mut SqliteConnection,
    agent_name: &str,
    limits: &ClaimLimits,
) -> AppResult<()> {
    let usage = claim_usage_conn(conn).await?;
    let name = agent_name.trim().to_lowercase();
    let own = usage.own_count(&name);
    if own >= limits.per_agent {
        return Err(AppError::Conflict(format!(
            "'{name}' already holds {own} live exclusive claims (limit {} per agent); \
             release a claim before claiming another",
            limits.per_agent
        )));
    }
    let root = usage.root_of(&name);
    let total = usage.tree_count(&name);
    if total >= limits.per_orchestrator {
        return Err(AppError::Conflict(format!(
            "orchestrator '{root}' and its subagents already hold {total} live exclusive claims \
             (limit {} per orchestrator); release a claim before claiming another",
            limits.per_orchestrator
        )));
    }
    Ok(())
}

pub async fn get_claim_by_id(db: &SqlitePool, id: i64) -> AppResult<Option<AgentClaim>> {
    let row: Option<AgentClaimRow> =
        sqlx::query_as(&format!("{} WHERE c.id = ?1", agent_claim_join()))
            .bind(id)
            .fetch_optional(db)
            .await?;
    Ok(row.map(Into::into))
}

/// Every claim (exclusive first) for one issue.
pub async fn list_issue_claims(db: &SqlitePool, issue_id: i64) -> AppResult<Vec<AgentClaim>> {
    let rows: Vec<AgentClaimRow> = sqlx::query_as(&format!(
        "{} WHERE c.issue_id = ?1 ORDER BY c.mode = 'intent', c.id",
        agent_claim_join()
    ))
    .bind(issue_id)
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().map(Into::into).collect())
}

pub async fn list_claims(db: &SqlitePool) -> AppResult<Vec<AgentClaim>> {
    list_claims_filtered(db, None).await
}

async fn list_claims_filtered(db: &SqlitePool, agent: Option<&str>) -> AppResult<Vec<AgentClaim>> {
    let rows: Vec<AgentClaimRow> = sqlx::query_as(&format!(
        "{} WHERE lower(c.agent_name) = COALESCE(?1, lower(c.agent_name))
            ORDER BY c.mode = 'intent', c.last_heartbeat DESC",
        agent_claim_join()
    ))
    .bind(agent)
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().map(Into::into).collect())
}

/// Claims owned by `user_id` on an issue, optionally narrowed to one agent.
pub async fn find_user_claims(
    db: &SqlitePool,
    issue_id: i64,
    user_id: i64,
    agent: Option<&str>,
) -> AppResult<Vec<AgentClaim>> {
    let mut claims = list_issue_claims(db, issue_id).await?;
    claims.retain(|c| c.claimed_by == user_id);
    if let Some(agent) = agent {
        claims.retain(|c| c.agent_name.eq_ignore_ascii_case(agent));
    }
    Ok(claims)
}

/// One `issue_dispatches` row joined with its issue key.
#[derive(Debug, Clone, FromRow)]
struct IssueDispatchRow {
    id: i64,
    issue_id: i64,
    issue_key: String,
    agent_name: String,
    note: String,
    status: String,
    dispatched_by_login: Option<String>,
    dispatched_by_agent_name: Option<String>,
    cleared_reason: Option<String>,
    created_at: String,
    updated_at: String,
}

impl From<IssueDispatchRow> for IssueDispatchRecord {
    fn from(row: IssueDispatchRow) -> Self {
        Self {
            dispatch_id: row.id,
            issue_id: row.issue_id,
            issue_key: row.issue_key,
            agent_name: row.agent_name,
            note: row.note,
            status: row.status,
            dispatched_by_login: row.dispatched_by_login,
            dispatched_by_agent_name: row.dispatched_by_agent_name,
            cleared_reason: row.cleared_reason,
            created_at: parse_ts(&row.created_at),
            updated_at: parse_ts(&row.updated_at),
        }
    }
}

const DISPATCH_SELECT: &str = "SELECT d.id, d.issue_id, i.key AS issue_key, d.agent_name, d.note,
        d.status, d.dispatched_by_login, d.dispatched_by_agent_name, d.cleared_reason,
        d.created_at, d.updated_at
   FROM issue_dispatches d JOIN issues i ON i.id = d.issue_id";

pub(crate) async fn dispatch_by_id(db: &SqlitePool, id: i64) -> AppResult<IssueDispatchRecord> {
    let row: IssueDispatchRow =
        sqlx::query_as(&format!("{DISPATCH_SELECT} WHERE d.id = ?1"))
            .bind(id)
            .fetch_one(db)
            .await?;
    Ok(row.into())
}

/// The newest dispatch row for an issue, whatever its status.
pub async fn dispatch_for_issue(
    db: &SqlitePool,
    issue_id: i64,
) -> AppResult<Option<IssueDispatchRecord>> {
    let row: Option<IssueDispatchRow> =
        sqlx::query_as(&format!("{DISPATCH_SELECT} WHERE d.issue_id = ?1 ORDER BY d.id DESC LIMIT 1"))
            .bind(issue_id)
            .fetch_optional(db)
            .await?;
    Ok(row.map(Into::into))
}

/// Active dispatches queueing work for one agent, oldest first.
pub async fn dispatches_for_agent(
    db: &SqlitePool,
    agent_name: &str,
) -> AppResult<Vec<IssueDispatchRecord>> {
    let rows: Vec<IssueDispatchRow> = sqlx::query_as(&format!(
        "{DISPATCH_SELECT} WHERE d.status = 'active' AND lower(d.agent_name) = lower(?1) ORDER BY d.id ASC"
    ))
    .bind(agent_name.trim())
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().map(Into::into).collect())
}

/// Who dispatched: the authenticated user always, plus the dispatching
/// agent's name when an agent dispatched (see `IssueDispatchRequest` for the
/// trust rules per credential kind).
#[derive(Debug, Clone)]
pub struct DispatchActor {
    pub user_id: i64,
    pub login: String,
    pub agent_name: Option<String>,
}

/// Create (or replace) the active dispatch for an issue. Fail-closed gates,
/// in order: the target must be a known roster name, the `dispatch_rate`
/// automation gate must allow a run slot (BB-164; disabled means exactly
/// the legacy path with nothing written), the target must not be paused,
/// the issue must not already hold an exclusive claim, and the target must
/// be below both live claim budgets (the same atomic budget check a claim
/// runs, reused read-only here). Any refusal is a conflict naming the gate;
/// no dispatch row is written, and a cap or cooldown refusal is recorded
/// in `automation_runs` instead of falling back to the claim pool. A
/// successful dispatch replaces any active one (the old row is kept as
/// `cleared`, reason `replaced by a newer dispatch`).
pub async fn create_issue_dispatch(
    db: &SqlitePool,
    issue: &Issue,
    target: &str,
    actor: &DispatchActor,
    note: &str,
    limits: &ClaimLimits,
) -> AppResult<IssueDispatchRecord> {
    let agent_name = names::normalize(target);
    validate_agent_name(&agent_name)?;
    if !known_agent_names(db).await?.contains(&agent_name) {
        return Err(AppError::Conflict(format!(
            "'{agent_name}' is not a known roster name; launch or register that agent before dispatching to it"
        )));
    }

    // Rate gate (BB-164): claim a dispatch_rate slot before creating the
    // dispatch. Disabled falls through with no run id and no rows written.
    let outcome = crate::automation::try_acquire(
        db,
        "dispatch_rate",
        &format!("dispatch {} to {}", issue.key, agent_name),
        Some(issue.id),
    )
    .await?;
    let rate_run_id = match outcome.decision {
        crate::automation::AcquireDecision::Disabled => None,
        crate::automation::AcquireDecision::Allowed => outcome.run_id,
        crate::automation::AcquireDecision::CapReached => {
            return Err(AppError::Conflict(
                "dispatch rate limit reached for today; no dispatch was created (see automation runs)"
                    .to_string(),
            ));
        }
        crate::automation::AcquireDecision::Cooldown => {
            return Err(AppError::Conflict(
                "dispatch rate cooldown is active; no dispatch was created (see automation runs)"
                    .to_string(),
            ));
        }
    };

    let result = create_issue_dispatch_inner(db, issue, &agent_name, actor, note, limits).await;
    if let Some(run_id) = rate_run_id {
        let _ = crate::automation::finish_run(
            db,
            run_id,
            result.is_ok(),
            if result.is_ok() {
                "dispatch created"
            } else {
                "dispatch refused after the rate slot was acquired"
            },
        )
        .await;
    }
    result
}

/// The dispatch creation itself, after the known-name and rate gates: pause,
/// already-claimed and budget checks run inside the write transaction.
async fn create_issue_dispatch_inner(
    db: &SqlitePool,
    issue: &Issue,
    agent_name: &str,
    actor: &DispatchActor,
    note: &str,
    limits: &ClaimLimits,
) -> AppResult<IssueDispatchRecord> {
    let mut tx = crate::db::begin_write(db).await?;
    let paused: Option<i64> =
        sqlx::query_scalar("SELECT paused FROM agent_sessions WHERE agent_name = ?1")
            .bind(agent_name)
            .fetch_optional(&mut *tx)
            .await?;
    if paused == Some(1) {
        return Err(AppError::Conflict(format!(
            "'{agent_name}' is paused and cannot receive dispatches; resume it first"
        )));
    }
    let claimant: Option<String> = sqlx::query_scalar(
        "SELECT agent_name FROM agent_claims
          WHERE issue_id = ?1 AND mode = 'exclusive' LIMIT 1",
    )
    .bind(issue.id)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(claimant) = claimant {
        return Err(AppError::Conflict(format!(
            "issue is already claimed by '{claimant}'; release the claim before dispatching it"
        )));
    }
    ensure_claim_budget_conn(&mut tx, agent_name, limits).await?;

    let ts = now_rfc3339();
    sqlx::query(
        "UPDATE issue_dispatches SET status = 'cleared', cleared_reason = ?2, updated_at = ?3
          WHERE issue_id = ?1 AND status = 'active'",
    )
    .bind(issue.id)
    .bind("replaced by a newer dispatch")
    .bind(&ts)
    .execute(&mut *tx)
    .await?;
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO issue_dispatches
            (issue_id, agent_name, note, status, dispatched_by, dispatched_by_login,
             dispatched_by_agent_name, created_at, updated_at)
         VALUES (?1, ?2, ?3, 'active', ?4, ?5, ?6, ?7, ?7)
         RETURNING id",
    )
    .bind(issue.id)
    .bind(agent_name)
    .bind(note.trim())
    .bind(actor.user_id)
    .bind(&actor.login)
    .bind(actor.agent_name.as_deref())
    .bind(&ts)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    dispatch_by_id(db, id).await
}

/// Clear the active dispatch for an issue (unassign). Returns the cleared
/// record, or None when nothing was active.
pub async fn clear_issue_dispatch(
    db: &SqlitePool,
    issue_id: i64,
    reason: &str,
) -> AppResult<Option<IssueDispatchRecord>> {
    let mut tx = crate::db::begin_write(db).await?;
    let id: Option<i64> = sqlx::query_scalar(
        "UPDATE issue_dispatches SET status = 'cleared', cleared_reason = ?2, updated_at = ?3
          WHERE issue_id = ?1 AND status = 'active' RETURNING id",
    )
    .bind(issue_id)
    .bind(reason)
    .bind(now_rfc3339())
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    match id {
        Some(id) => Ok(Some(dispatch_by_id(db, id).await?)),
        None => Ok(None),
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn insert_claim(
    db: &SqlitePool,
    issue: &Issue,
    claimed_by: i64,
    input: &crate::dto::ClaimUpsert,
    limits: &ClaimLimits,
) -> AppResult<AgentClaim> {
    input.validate().map_err(AppError::BadRequest)?;
    let mode = input.mode.unwrap_or(ClaimMode::Exclusive);
    let ts = now_rfc3339();
    let state = input.state.unwrap_or(AgentState::Implementing);
    // Usage stats: a claim without a session id cannot be tied to the tokens a
    // session spent on it. If the caller did not send one, reuse the session id
    // this agent already registered on the roster.
    let session_id = match input
        .session_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    {
        Some(id) => Some(id.to_string()),
        None => crate::usage::session_for_agent(db, claimed_by, &input.agent_name).await?,
    };

    // The exclusivity check, the live-budget check, the intent cleanup and
    // the INSERT below are one atomic unit (BB-176). As separate autocommit
    // statements, two concurrent claims under one agent could both pass
    // the budget reads and both insert, exceeding the cap by the number in
    // flight. BEGIN IMMEDIATE takes the writer lock before the first read,
    // so rival claimants queue behind this transaction and only re-read
    // the counts after it commits (or rolls back when a check refuses).
    let mut tx = crate::db::begin_write(db).await?;

    if mode == ClaimMode::Exclusive && has_exclusive_claim_conn(&mut tx, issue.id).await? {
        return Err(AppError::Conflict("issue is already claimed".into()));
    }

    // Dispatch gate (BB-155): while a dispatch is active, only the named
    // agent may take the exclusive claim. The check runs inside this same
    // BEGIN IMMEDIATE transaction as the exclusivity and budget checks, so a
    // dispatched issue cannot be won by a rival claimant racing the named
    // agent. Intents are not gated: they reserve interest, they do not claim.
    if mode == ClaimMode::Exclusive {
        let dispatched_to: Option<String> = sqlx::query_scalar(
            "SELECT agent_name FROM issue_dispatches
              WHERE issue_id = ?1 AND status = 'active'",
        )
        .bind(issue.id)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(target) = dispatched_to {
            if names::normalize(&input.agent_name) != target {
                return Err(AppError::Conflict(format!(
                    "issue is dispatched to '{target}'; only that agent can claim it while the dispatch stands. Unassign it to return the issue to the claim pool"
                )));
            }
        }
    }

    // Budgets cover new exclusive work and promoting a queued intent into an
    // exclusive claim: both arrive here as `mode = exclusive`. The intent is
    // still in place, so a refusal leaves the soft reservation untouched.
    if mode == ClaimMode::Exclusive {
        ensure_claim_budget_conn(&mut tx, &input.agent_name, limits).await?;
    }

    // Taking the work makes the same agent's queued intent redundant, and
    // leaving both would make "resolve my claim by key" ambiguous.
    if mode == ClaimMode::Exclusive {
        sqlx::query(
            "DELETE FROM agent_claims
              WHERE issue_id = ?1 AND claimed_by = ?2 AND mode = 'intent'
                AND lower(agent_name) = lower(?3)",
        )
        .bind(issue.id)
        .bind(claimed_by)
        .bind(input.agent_name.trim())
        .execute(&mut *tx)
        .await?;
    }

    // An intent re-claimed by the same agent is an update, not a duplicate.
    if mode == ClaimMode::Intent {
        let existing: Option<i64> = sqlx::query_scalar(
            "SELECT id FROM agent_claims
              WHERE issue_id = ?1 AND claimed_by = ?2 AND agent_name = ?3 AND mode = 'intent'",
        )
        .bind(issue.id)
        .bind(claimed_by)
        .bind(input.agent_name.trim())
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(id) = existing {
            // End this transaction before update_claim_row opens its own
            // BEGIN IMMEDIATE on another pooled connection; holding the
            // write lock across that call would stall it on busy_timeout.
            tx.commit().await?;
            // A re-claim refreshes the fields it carries and leaves the rest.
            let upd = crate::dto::ClaimUpdate {
                agent_name: Some(input.agent_name.trim().to_string()),
                state: input.state,
                session_id: session_id.clone().map(Some),
                note: input.note.clone().map(Some),
                branch: input.branch.clone().map(Some),
                worktree: input.worktree.clone().map(Some),
                repo: input.repo.clone().map(Some),
                pr_url: input.pr_url.clone().map(Some),
                pr_number: input.pr_number.map(Some),
                head_sha: input.head_sha.clone().map(Some),
                message: input.message.clone().map(Some),
            };
            let claim = update_claim_row(db, id, &upd, &ts).await?;
            // Same auxiliary-write rule as the insert path below (BB-122):
            // the re-claim refresh already committed, so a busy failure in
            // this usage link must not report the claim as failed.
            if let Err(error) = crate::db::retry_transient(AppError::is_busy, || {
                crate::usage::link_session_issue(db, session_id.as_deref(), issue.id)
            })
            .await
            {
                tracing::warn!(claim_id = id, error = %error, "usage session link after intent re-claim failed");
            }
            return Ok(claim);
        }
    }

    let res = sqlx::query(
        "INSERT INTO agent_claims (issue_id, claimed_by, agent_name, mode, session_id, state,
             note, branch, worktree, repo, pr_url, pr_number, head_sha, board_status,
             claimed_at, updated_at, last_heartbeat)
          VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?15, ?15)",
    )
    .bind(issue.id)
    .bind(claimed_by)
    .bind(input.agent_name.trim().to_lowercase())
    .bind(mode.as_str())
    .bind(session_id.clone())
    .bind(state.as_str())
    .bind(input.note.clone())
    .bind(input.branch.clone())
    .bind(input.worktree.clone())
    .bind(input.repo.clone())
    .bind(input.pr_url.clone())
    .bind(input.pr_number)
    .bind(input.head_sha.clone())
    .bind(issue.status.as_str())
    .bind(&ts)
    .execute(&mut *tx)
    .await;
    match res {
        Ok(done) => {
            // The dispatched agent taking the work completes its dispatch in
            // the same transaction, so the queue never shows claimed work.
            if mode == ClaimMode::Exclusive {
                sqlx::query(
                    "UPDATE issue_dispatches SET status = 'claimed', updated_at = ?2
                      WHERE issue_id = ?1 AND status = 'active'",
                )
                .bind(issue.id)
                .bind(&ts)
                .execute(&mut *tx)
                .await?;
            }
            tx.commit().await?;
            // The claim row is already written. The message and session
            // links below are auxiliary refreshes, so a lock-contention
            // failure there must not report the claim as failed: the
            // caller would skip arming its keepalive for a claim that
            // exists, and it goes stale (BB-122). Retry transient
            // contention, then warn and continue.
            let claim_id = done.last_insert_rowid();
            if let Some(message) = &input.message {
                let normalized = breadboard_core::dto::normalize_agent_message(message)
                    .map_err(AppError::BadRequest)?;
                let agent_key = input.agent_name.trim().to_lowercase();
                if let Err(error) = crate::db::retry_transient(AppError::is_busy, || {
                    set_agent_message(db, claimed_by, &agent_key, normalized.as_deref())
                })
                .await
                {
                    tracing::warn!(claim_id, error = %error, "agent message write after claim insert failed");
                }
            }
            if let Err(error) = crate::db::retry_transient(AppError::is_busy, || {
                crate::usage::link_session_issue(db, session_id.as_deref(), issue.id)
            })
            .await
            {
                tracing::warn!(claim_id, error = %error, "usage session link after claim insert failed");
            }
            let claim = get_claim_by_id(db, claim_id)
                .await?
                .ok_or(AppError::NotFound)?;
            if let Some(session) = claim.session_id.as_deref() {
                if let Err(error) = crate::db::retry_transient(AppError::is_busy, || {
                    link_issue_session(db, issue.id, session, &claim.agent_name, claim.state, &ts)
                })
                .await
                {
                    tracing::warn!(claim_id, error = %error, "session link write after claim insert failed");
                }
            }
            // Timeline: a new claim (not an intent re-claim, which returns
            // through update_claim_row above).
            crate::agent_events::record_best_effort(
                db,
                crate::agent_events::AgentEventInsert::new(
                    &claim.agent_name,
                    breadboard_core::AgentEventKind::Claimed,
                )
                .issue(issue.id, &issue.key)
                .summary(format!("Claimed {} ({})", issue.key, claim.mode.as_str()))
                .detail(format!("state: {}", claim.state.as_str()))
                .actor(Some(claimed_by)),
            )
            .await;
            if claim.pr_url.is_some() {
                crate::agent_events::record_best_effort(
                    db,
                    crate::agent_events::AgentEventInsert::new(
                        &claim.agent_name,
                        breadboard_core::AgentEventKind::PrOpened,
                    )
                    .issue(issue.id, &issue.key)
                    .pr(claim.pr_url.as_deref(), claim.pr_number)
                    .summary(match &claim.pr_url {
                        Some(url) => format!("Opened {url}"),
                        None => "Opened a pull request".to_string(),
                    })
                    .actor(Some(claimed_by)),
                )
                .await;
            }
            Ok(claim)
        }
        Err(sqlx::Error::Database(dbe)) if dbe.is_unique_violation() => {
            // Roll the claim transaction back before the loser path reads
            // and updates through the pool: update_claim_row opens its own
            // BEGIN IMMEDIATE, which cannot proceed while this transaction
            // still holds the write lock.
            drop(tx);
            // Two concurrent intent claims: the loser updates the winner's
            // row instead of surfacing a conflict for a soft reservation.
            if mode == ClaimMode::Intent {
                let existing: Option<i64> = sqlx::query_scalar(
                    "SELECT id FROM agent_claims
                      WHERE issue_id = ?1 AND claimed_by = ?2
                        AND lower(agent_name) = lower(?3) AND mode = 'intent'",
                )
                .bind(issue.id)
                .bind(claimed_by)
                .bind(input.agent_name.trim())
                .fetch_optional(db)
                .await?;
                if let Some(id) = existing {
                    let upd = crate::dto::ClaimUpdate {
                        agent_name: Some(input.agent_name.trim().to_string()),
                        state: input.state,
                        session_id: session_id.clone().map(Some),
                        note: input.note.clone().map(Some),
                        branch: input.branch.clone().map(Some),
                        worktree: input.worktree.clone().map(Some),
                        repo: input.repo.clone().map(Some),
                        pr_url: input.pr_url.clone().map(Some),
                        pr_number: input.pr_number.map(Some),
                        head_sha: input.head_sha.clone().map(Some),
                        message: input.message.clone().map(Some),
                    };
                    // Auxiliary usage link, as at the insert site (BB-122):
                    // retry transient contention, then warn and proceed to
                    // the claim update instead of failing the re-claim.
                    if let Err(error) = crate::db::retry_transient(AppError::is_busy, || {
                        crate::usage::link_session_issue(db, session_id.as_deref(), issue.id)
                    })
                    .await
                    {
                        tracing::warn!(claim_id = id, error = %error, "usage session link before intent loser update failed");
                    }
                    return update_claim_row(db, id, &upd, &ts).await;
                }
            }
            Err(AppError::Conflict("issue is already claimed".into()))
        }
        Err(other) => Err(AppError::Db(other)),
    }
}

/// Apply claim fields to one row. `ts` is the heartbeat timestamp.
async fn update_claim_row(
    db: &SqlitePool,
    id: i64,
    input: &crate::dto::ClaimUpdate,
    ts: &str,
) -> AppResult<AgentClaim> {
    // Validate the optional roster message before the transaction opens so an
    // over-length message cannot fail with 400 after the claim fields and
    // heartbeat have already committed.
    let normalized_message = match &input.message {
        Some(message) => Some(
            breadboard_core::dto::normalize_agent_message(message.as_deref().unwrap_or_default())
                .map_err(AppError::BadRequest)?,
        ),
        None => None,
    };
    // One transaction so a partial multi-column update can never leave a
    // half-applied claim behind, and the heartbeat is always refreshed with
    // the changes it accompanies.
    let mut tx = crate::db::begin_write(db).await?;
    // Snapshot the fields the timeline reports as transitions. Read inside
    // the write transaction so the comparison cannot race another writer.
    let (before_state, before_pr_url): (String, Option<String>) =
        sqlx::query_as("SELECT state, pr_url FROM agent_claims WHERE id = ?1")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;

    if let Some(agent_name) = &input.agent_name {
        let name = agent_name.trim();
        if name.is_empty() {
            return Err(AppError::bad_request("agent_name must not be empty"));
        }
        if name.len() > 64 {
            return Err(AppError::bad_request(
                "agent_name must be 64 chars or fewer",
            ));
        }
        sqlx::query("UPDATE agent_claims SET agent_name = ?2 WHERE id = ?1")
            .bind(id)
            .bind(name.to_lowercase())
            .execute(&mut *tx)
            .await
            .map_err(|e| match e {
                sqlx::Error::Database(dbe) if dbe.is_unique_violation() => {
                    AppError::Conflict("another claim already uses that agent name".into())
                }
                other => AppError::Db(other),
            })?;
    }
    if let Some(state) = input.state {
        sqlx::query("UPDATE agent_claims SET state = ?2 WHERE id = ?1")
            .bind(id)
            .bind(state.as_str())
            .execute(&mut *tx)
            .await?;
    }
    // Nullable fields: Some(None) clears, Some(Some(v)) sets, None leaves alone.
    macro_rules! set_nullable {
        ($col:literal, $val:expr) => {
            if let Some(v) = $val {
                sqlx::query(concat!(
                    "UPDATE agent_claims SET ",
                    $col,
                    " = ?2 WHERE id = ?1"
                ))
                .bind(id)
                .bind(v.clone())
                .execute(&mut *tx)
                .await?;
            }
        };
    }
    set_nullable!("session_id", &input.session_id);
    set_nullable!("note", &input.note);
    set_nullable!("branch", &input.branch);
    set_nullable!("worktree", &input.worktree);
    set_nullable!("repo", &input.repo);
    set_nullable!("pr_url", &input.pr_url);
    set_nullable!("pr_number", &input.pr_number);
    set_nullable!("head_sha", &input.head_sha);

    // Refresh board_status from the live issue + heartbeat in the same tx.
    let (issue_id, issue_key, claimed_by, agent_name): (i64, String, i64, String) = sqlx::query_as(
        "SELECT c.issue_id, i.key, c.claimed_by, c.agent_name
               FROM agent_claims c JOIN issues i ON i.id = c.issue_id
              WHERE c.id = ?1",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    let status: String = sqlx::query_scalar("SELECT status FROM issues WHERE id = ?1")
        .bind(issue_id)
        .fetch_one(&mut *tx)
        .await?;
    sqlx::query(
        "UPDATE agent_claims SET board_status = ?2, updated_at = ?3, last_heartbeat = ?3 WHERE id = ?1",
    )
    .bind(id)
    .bind(&status)
    .bind(ts)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    // The heartbeat and field updates committed above. The roster-message
    // and session-link writes below are auxiliary: they refresh display
    // state that the next heartbeat rewrites anyway. Failing the request
    // when one of them loses a lock race (a renewal burst serializes on
    // the single writer) would tell a resuming client its heartbeat did
    // not persist, so it never re-arms its keepalive and the claim goes
    // stale for real. Retry transient contention, then warn and move on
    // (BB-122).
    if let Some(normalized) = &normalized_message {
        if let Err(error) = crate::db::retry_transient(AppError::is_busy, || {
            set_agent_message(db, claimed_by, &agent_name, normalized.as_deref())
        })
        .await
        {
            tracing::warn!(claim_id = id, error = %error, "agent message write after heartbeat commit failed");
        }
    }

    let claim = get_claim_by_id(db, id).await?.ok_or(AppError::NotFound)?;

    if let Some(session) = claim.session_id.as_deref() {
        if let Err(error) = crate::db::retry_transient(AppError::is_busy, || {
            link_issue_session(db, claim.issue_id, session, &claim.agent_name, claim.state, ts)
        })
        .await
        {
            tracing::warn!(claim_id = id, error = %error, "session link write after heartbeat commit failed");
        }
    }

    if claim.state.as_str() != before_state {
        crate::agent_events::record_best_effort(
            db,
            crate::agent_events::AgentEventInsert::new(
                &claim.agent_name,
                breadboard_core::AgentEventKind::StateChange,
            )
            .issue(issue_id, &issue_key)
            .summary(format!(
                "{}: {} -> {}",
                issue_key,
                before_state,
                claim.state.as_str()
            ))
            .actor(Some(claimed_by)),
        )
        .await;
    }
    if let Some(url) = &claim.pr_url {
        if before_pr_url.as_deref() != Some(url.as_str()) {
            crate::agent_events::record_best_effort(
                db,
                crate::agent_events::AgentEventInsert::new(
                    &claim.agent_name,
                    breadboard_core::AgentEventKind::PrOpened,
                )
                .issue(issue_id, &issue_key)
                .pr(Some(url.as_str()), claim.pr_number)
                .summary(format!("Opened {url}"))
                .actor(Some(claimed_by)),
            )
            .await;
        }
    }
    Ok(claim)
}

pub async fn update_claim(
    db: &SqlitePool,
    claim_id: i64,
    input: &crate::dto::ClaimUpdate,
) -> AppResult<AgentClaim> {
    update_claim_row(db, claim_id, input, &now_rfc3339()).await
}

/// Exact message shown when a release omits the required handoff note. Kept
/// as one string so the REST API, CLI and MCP all surface the same rule.
pub const RELEASE_NOTE_REQUIRED: &str = "release requires a handoff note: pass note=\"done: ...; next: ...; risky: ...\" (one line, 500 characters max). Use no_note=true only when the claim never held work: an intent claim, or an exclusive claim still in planned state with no branch, worktree, repo, PR or head commit.";

/// Exact message when `no_note` is used on a claim that did hold work.
pub const NO_NOTE_NOT_ALLOWED: &str = "no_note is only allowed for a claim that never held work: an intent claim, or an exclusive claim still in planned state with no branch, worktree, repo, PR or head commit. This claim held work, so it needs a handoff note covering what is done, what is next and what is risky.";

fn normalize_handoff_note(raw: &str) -> Option<String> {
    let one_line = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    (!one_line.is_empty()).then_some(one_line)
}

fn claim_never_held_work(claim: &AgentClaim) -> bool {
    if claim.mode == ClaimMode::Intent {
        return true;
    }
    claim.state == AgentState::Planned
        && claim.branch.is_none()
        && claim.worktree.is_none()
        && claim.repo.is_none()
        && claim.pr_url.is_none()
        && claim.pr_number.is_none()
        && claim.head_sha.is_none()
}

/// Release one claim by id, enforcing the handoff-note rule and preserving
/// the session link. Returns the claim that was removed.
///
/// `note` is the required one-line handoff. `no_note` is an explicit opt-out
/// for a claim that never held work; it is never inferred from a missing note.
/// The handoff row, the session's last-seen refresh and the claim deletion
/// commit together, so a refused or failed note cannot silently drop the claim.
pub async fn release_claim_with_handoff(
    db: &SqlitePool,
    id: i64,
    actor_id: Option<i64>,
    note: Option<&str>,
    no_note: bool,
) -> AppResult<AgentClaim> {
    let claim = get_claim_by_id(db, id).await?.ok_or(AppError::NotFound)?;

    let normalized = note.and_then(normalize_handoff_note);
    if let Some(text) = &normalized {
        if text.chars().count() > 500 {
            return Err(AppError::bad_request(
                "handoff note must be 500 characters or fewer (one line: what is done, what is next, what is risky)",
            ));
        }
    } else if !no_note {
        return Err(AppError::BadRequest(RELEASE_NOTE_REQUIRED.into()));
    } else if !claim_never_held_work(&claim) {
        return Err(AppError::BadRequest(NO_NOTE_NOT_ALLOWED.into()));
    }

    let ts = now_rfc3339();
    let mut tx = crate::db::begin_write(db).await?;
    if let Some(text) = &normalized {
        sqlx::query(
            "INSERT INTO handoff_notes
                (issue_id, session_id, agent_name, mode, state, note, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        )
        .bind(claim.issue_id)
        .bind(claim.session_id.as_deref())
        .bind(&claim.agent_name)
        .bind(claim.mode.as_str())
        .bind(claim.state.as_str())
        .bind(text)
        .bind(&ts)
        .execute(&mut *tx)
        .await?;
    }
    if let Some(session) = claim.session_id.as_deref() {
        // Preserve the linkage: refresh rather than delete, so the issue still
        // lists every session that touched it after the claim is gone.
        sqlx::query(
            "UPDATE issue_sessions SET last_seen = ?3, last_state = ?4
              WHERE issue_id = ?1 AND session_id = ?2",
        )
        .bind(claim.issue_id)
        .bind(session)
        .bind(&ts)
        .bind(claim.state.as_str())
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query("DELETE FROM agent_claims WHERE id = ?1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;

    if let Some(text) = &normalized {
        crate::agent_events::record_best_effort(
            db,
            crate::agent_events::AgentEventInsert::new(
                &claim.agent_name,
                breadboard_core::AgentEventKind::Handoff,
            )
            .issue(claim.issue_id, &claim.key)
            .summary(text.clone())
            .detail(format!(
                "released {} ({}) at state {}",
                claim.key,
                claim.mode.as_str(),
                claim.state.as_str()
            ))
            .actor(actor_id),
        )
        .await;
    }
    crate::agent_events::record_best_effort(
        db,
        crate::agent_events::AgentEventInsert::new(
            &claim.agent_name,
            breadboard_core::AgentEventKind::Released,
        )
        .issue(claim.issue_id, &claim.key)
        .summary(format!("Released {} ({})", claim.key, claim.mode.as_str()))
        .actor(actor_id),
    )
    .await;
    Ok(claim)
}

pub async fn refresh_claim_board_status(
    db: &SqlitePool,
    issue_id: i64,
    status: Status,
) -> AppResult<()> {
    sqlx::query("UPDATE agent_claims SET board_status = ?2, updated_at = ?3 WHERE issue_id = ?1")
        .bind(issue_id)
        .bind(status.as_str())
        .bind(now_rfc3339())
        .execute(db)
        .await?;
    Ok(())
}

/// Upsert or clear an agent's one-liner. `agent_name` is normalised lowercase.
pub async fn set_agent_message(
    db: &SqlitePool,
    user_id: i64,
    agent_name: &str,
    message: Option<&str>,
) -> AppResult<()> {
    let name = agent_name.trim().to_lowercase();
    match message.filter(|m| !m.trim().is_empty()) {
        Some(message) => {
            sqlx::query(
                "INSERT INTO agent_profiles (user_id, agent_name, message, updated_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(user_id, agent_name) DO UPDATE SET
                    message = excluded.message, updated_at = excluded.updated_at",
            )
            .bind(user_id)
            .bind(&name)
            .bind(message.trim())
            .bind(now_rfc3339())
            .execute(db)
            .await?;
        }
        None => {
            sqlx::query("DELETE FROM agent_profiles WHERE user_id = ?1 AND agent_name = ?2")
                .bind(user_id)
                .bind(&name)
                .execute(db)
                .await?;
        }
    }
    Ok(())
}

pub async fn get_agent_message(
    db: &SqlitePool,
    user_id: i64,
    agent_name: &str,
) -> AppResult<Option<String>> {
    Ok(sqlx::query_scalar(
        "SELECT message FROM agent_profiles WHERE user_id = ?1 AND agent_name = ?2",
    )
    .bind(user_id)
    .bind(agent_name.trim().to_lowercase())
    .fetch_optional(db)
    .await?)
}

// ---------------------------------------------------------------------------
// agent roster: sessions, remove/pause, rename
// ---------------------------------------------------------------------------

/// A session with no heartbeat for longer than this is stale on the roster.
/// The claim grid keeps its own 5-minute threshold; this is only the session
/// liveness signal the human asked for.
pub const AGENT_LIVE_SECS: i64 = 120;

#[derive(FromRow)]
struct AgentSessionRow {
    agent_name: String,
    session_id: Option<String>,
    session_title: Option<String>,
    parent_session_id: Option<String>,
    parent_agent_name: Option<String>,
    host: Option<String>,
    pid: Option<i64>,
    note: Option<String>,
    user_id: Option<i64>,
    login: Option<String>,
    first_seen: String,
    last_seen: String,
    paused: i64,
    paused_by: Option<i64>,
    paused_by_login: Option<String>,
    paused_at: Option<String>,
    pinned: i64,
    pinned_by: Option<i64>,
    pinned_by_login: Option<String>,
    pinned_at: Option<String>,
}

#[derive(FromRow)]
struct AgentProfileRow {
    agent_name: String,
    message: String,
    user_id: i64,
    login: String,
}

#[derive(FromRow)]
struct AgentHiddenRow {
    agent_name: String,
    hidden_by: Option<i64>,
    hidden_by_login: Option<String>,
    hidden_at: String,
}

const AGENT_SESSION_COLS: &str =
    "s.agent_name, s.session_id, s.session_title, s.parent_session_id, s.parent_agent_name, \
    s.host, s.pid, s.note, s.user_id, u.login AS login, s.first_seen, s.last_seen, s.paused, \
    s.paused_by, p.login AS paused_by_login, s.paused_at, s.pinned, s.pinned_by, \
    pb.login AS pinned_by_login, s.pinned_at";

fn agent_session_join() -> String {
    format!(
        "SELECT {AGENT_SESSION_COLS} FROM agent_sessions s \
         LEFT JOIN users u ON u.id = s.user_id \
         LEFT JOIN users p ON p.id = s.paused_by \
         LEFT JOIN users pb ON pb.id = s.pinned_by"
    )
}

fn empty_roster_entry(name: &str) -> AgentRosterEntry {
    AgentRosterEntry {
        agent_name: name.to_string(),
        session_id: None,
        session_title: None,
        host: None,
        pid: None,
        note: None,
        first_seen: None,
        last_seen: None,
        live: false,
        paused: false,
        status: "stale".to_string(),
        abandoned: false,
        abandoned_reason: None,
        message: None,
        state: None,
        claim_count: 0,
        exclusive_count: 0,
        intent_count: 0,
        exclusive_limit: 0,
        orchestrator_exclusive_count: 0,
        orchestrator_exclusive_limit: 0,
        user_id: None,
        login: None,
        paused_by: None,
        paused_by_login: None,
        paused_at: None,
        pinned: false,
        pinned_by: None,
        pinned_by_login: None,
        pinned_at: None,
        hidden: false,
        hidden_by: None,
        hidden_by_login: None,
        hidden_at: None,
        parent_session_id: None,
        parent_agent_name: None,
        orchestrator: None,
        orchestrator_session_id: None,
        dispatches: Vec::new(),
        launch_id: None,
        launch_machine: None,
        launch_area: None,
        launch_model: None,
        persistent: false,
        restart_policy: None,
        launch_status: None,
        launch_error: None,
    }
}

pub(crate) fn validate_agent_name(name: &str) -> AppResult<()> {
    if name.is_empty() {
        return Err(AppError::bad_request("agent_name must not be empty"));
    }
    if name.chars().count() > 64 {
        return Err(AppError::bad_request(
            "agent_name must be 64 chars or fewer",
        ));
    }
    Ok(())
}

/// Names already visible anywhere on the roster, lowercased.
pub async fn known_agent_names(db: &SqlitePool) -> AppResult<HashSet<String>> {
    let mut out = HashSet::new();
    let sessions: Vec<String> = sqlx::query_scalar("SELECT lower(agent_name) FROM agent_sessions")
        .fetch_all(db)
        .await?;
    let profiles: Vec<String> = sqlx::query_scalar("SELECT lower(agent_name) FROM agent_profiles")
        .fetch_all(db)
        .await?;
    let claims: Vec<String> =
        sqlx::query_scalar("SELECT DISTINCT lower(agent_name) FROM agent_claims")
            .fetch_all(db)
            .await?;
    out.extend(sessions);
    out.extend(profiles);
    out.extend(claims);
    Ok(out)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SessionUpsertMode {
    /// Registration and writable identity paths: enforce canonical ownership
    /// and adopt unowned legacy rows only with matching session proof.
    Claim,
    /// Administrative ensure paths (pause, pin, launch): refresh or create a
    /// session row without claiming ownership or refusing another user's row.
    Preserve,
}

#[allow(clippy::too_many_arguments)]
async fn upsert_agent_session(
    db: &SqlitePool,
    user_id: i64,
    name: &str,
    session_id: Option<&str>,
    session_title: Option<&str>,
    parent_session_id: Option<&str>,
    parent_agent_name: Option<&str>,
    host: Option<&str>,
    pid: Option<i64>,
    note: Option<&str>,
    ts: &str,
) -> AppResult<bool> {
    upsert_agent_session_inner(
        db,
        user_id,
        name,
        session_id,
        session_title,
        parent_session_id,
        parent_agent_name,
        host,
        pid,
        note,
        ts,
        SessionUpsertMode::Claim,
    )
    .await
}

/// Ensure a session row exists for an administrative action (pause, pin,
/// launch) without changing an existing owner or refusing a row owned by
/// another user. New rows inherit an existing canonical owner when there is
/// one, otherwise the caller becomes the owner.
#[allow(clippy::too_many_arguments)]
async fn ensure_agent_session_admin(
    db: &SqlitePool,
    user_id: i64,
    name: &str,
    session_id: Option<&str>,
    session_title: Option<&str>,
    parent_session_id: Option<&str>,
    parent_agent_name: Option<&str>,
    host: Option<&str>,
    pid: Option<i64>,
    note: Option<&str>,
    ts: &str,
) -> AppResult<bool> {
    upsert_agent_session_inner(
        db,
        user_id,
        name,
        session_id,
        session_title,
        parent_session_id,
        parent_agent_name,
        host,
        pid,
        note,
        ts,
        SessionUpsertMode::Preserve,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn upsert_agent_session_inner(
    db: &SqlitePool,
    user_id: i64,
    name: &str,
    session_id: Option<&str>,
    session_title: Option<&str>,
    parent_session_id: Option<&str>,
    parent_agent_name: Option<&str>,
    host: Option<&str>,
    pid: Option<i64>,
    note: Option<&str>,
    ts: &str,
    mode: SessionUpsertMode,
) -> AppResult<bool> {
    // The conflict guard is atomic: the UPDATE only applies when the caller
    // owns the row, does not identify itself (older clients), or the holder
    // has stopped heartbeating past the live window. A false WHERE clause
    // leaves the row untouched and rows_affected() == 0, which callers turn
    // into a name-taken refusal.
    let mut tx = crate::db::begin_write(db).await?;
    // Canonical uniqueness (BB-307): a space/hyphen variant of an identity
    // owned by another user must not create a second owned name. Same-user
    // updates of the same canonical identity remain allowed. Unowned legacy
    // rows are adopted only by presenting their existing session_id; absent
    // that proof they fail closed with a distinct message.
    let canonical = canonical_agent_identity(name);
    let owners = canonical_agent_owners_conn(&mut tx, &canonical).await?;
    let insert_user_id: Option<i64> = match mode {
        SessionUpsertMode::Claim => {
            if canonical_owners_have_other(&owners, user_id) {
                return Err(AppError::Conflict(format!(
                    "agent identity '{canonical}' is already owned by another user"
                )));
            }
            if canonical_owners_have_unowned(&owners) {
                if !adopt_unowned_agent_identity_conn(&mut tx, user_id, &canonical, session_id)
                    .await?
                {
                    return Err(unowned_agent_identity_error(&canonical));
                }
                let after = canonical_agent_owners_conn(&mut tx, &canonical).await?;
                if canonical_owners_have_other(&after, user_id) {
                    return Err(AppError::Conflict(format!(
                        "agent identity '{canonical}' is already owned by another user"
                    )));
                }
                if canonical_owners_have_unowned(&after) {
                    return Err(unowned_agent_identity_error(&canonical));
                }
            }
            Some(user_id)
        }
        SessionUpsertMode::Preserve => {
            if owners.is_empty() {
                Some(user_id)
            } else {
                owners.iter().flatten().copied().min()
            }
        }
    };
    let stale_before =
        crate::timestamps::format(Utc::now() - chrono::Duration::seconds(AGENT_LIVE_SECS));
    let preserve_owner = i64::from(matches!(mode, SessionUpsertMode::Preserve));
    let result = sqlx::query(
        "INSERT INTO agent_sessions
            (agent_name, session_id, session_title, parent_session_id, parent_agent_name,
             host, pid, note, user_id, first_seen, last_seen)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10)
         ON CONFLICT(agent_name) DO UPDATE SET
            -- A registration that cannot name its session (pid is only set by
            -- /api/agents/register) must not inherit the previous holder's
            -- session id: that is exactly how a shared MCP process used to
            -- borrow another conversation's identity. Claims and heartbeats
            -- pass pid = NULL and keep whatever session is known.
            session_id         = CASE
                WHEN excluded.session_id IS NOT NULL THEN excluded.session_id
                WHEN excluded.pid IS NOT NULL THEN NULL
                ELSE agent_sessions.session_id
            END,
            -- Only a new non-empty title replaces the stored one. An omitted
            -- or empty title (heartbeat, rename, older client) never clears it.
            session_title      = COALESCE(excluded.session_title, agent_sessions.session_title),
            parent_session_id  = COALESCE(excluded.parent_session_id, agent_sessions.parent_session_id),
            parent_agent_name  = COALESCE(excluded.parent_agent_name, agent_sessions.parent_agent_name),
            host               = COALESCE(excluded.host, agent_sessions.host),
            pid                = COALESCE(excluded.pid, agent_sessions.pid),
            note               = COALESCE(excluded.note, agent_sessions.note),
            -- Administrative ensure never rewrites an existing owner (even a
            -- NULL legacy owner); claiming registration keeps the existing
            -- owner and fills NULL only after the adoption check above.
            user_id            = CASE
                WHEN ?12 = 1 THEN agent_sessions.user_id
                ELSE COALESCE(agent_sessions.user_id, excluded.user_id)
            END,
            last_seen          = excluded.last_seen
         WHERE ?2 IS NULL
            OR agent_sessions.session_id IS NULL
            OR agent_sessions.session_id IS ?2
            OR julianday(agent_sessions.last_seen) < julianday(?11)",
    )
    .bind(name)
    .bind(session_id)
    .bind(session_title)
    .bind(parent_session_id)
    .bind(parent_agent_name)
    .bind(host)
    .bind(pid)
    .bind(note)
    .bind(insert_user_id)
    .bind(ts)
    .bind(&stale_before)
    .bind(preserve_owner)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(result.rows_affected() > 0)
}

/// Which session currently holds a live name, if any. Used to explain a
/// refusal rather than leaving the caller with a bare 409.
async fn live_name_holder(db: &SqlitePool, name: &str) -> AppResult<Option<String>> {
    let row: Option<(Option<String>, String)> =
        sqlx::query_as("SELECT session_id, last_seen FROM agent_sessions WHERE agent_name = ?1")
            .bind(name)
            .fetch_optional(db)
            .await?;
    let Some((session_id, last_seen)) = row else {
        return Ok(None);
    };
    if (Utc::now() - parse_ts(&last_seen)).num_seconds() < AGENT_LIVE_SECS {
        Ok(session_id)
    } else {
        Ok(None)
    }
}

/// Names a session already registered under, best first. One session holds
/// exactly one name (BB-188), so a nameless registration must reuse the row it
/// already owns instead of assigning another curated name that would stay
/// registered and pollable. The ordering is deterministic even against a
/// pre-0029 database: a name holding claims wins, then the most recent row.
async fn session_registered_names(db: &SqlitePool, session_id: &str) -> AppResult<Vec<String>> {
    let names: Vec<String> = sqlx::query_scalar(
        "SELECT s.agent_name
           FROM agent_sessions s
          WHERE s.session_id = ?1
          ORDER BY EXISTS (SELECT 1 FROM agent_claims c
                            WHERE lower(c.agent_name) = lower(s.agent_name)) DESC,
                   julianday(s.last_seen) DESC,
                   s.agent_name ASC",
    )
    .bind(session_id)
    .fetch_all(db)
    .await?;
    Ok(names)
}

/// Refuse an explicit name that differs from the one this session already
/// holds. Rename is the only operation that moves an identity (BB-188).
fn agent_session_already_named(session_id: &str, existing: &str, requested: &str) -> AppError {
    AppError::AgentSessionNamed {
        message: format!(
            "session {session_id} is already registered as '{existing}'; an explicit different \
             name '{requested}' is refused. Use POST /api/agents/{existing}/rename to move the \
             identity"
        ),
        agent_name: requested.to_string(),
        existing_name: existing.to_string(),
        session_id: Some(session_id.to_string()),
    }
}

/// Build the 409 used by registration, claiming and chat when a live name is
/// already held by a different session. Registration gets curated
/// alternatives in the same response so the caller can rename before claiming.
async fn agent_name_taken(db: &SqlitePool, name: &str) -> AppError {
    let holder = live_name_holder(db, name).await.ok().flatten();
    let alternatives = match known_agent_names(db).await {
        Ok(known) => names::pick_names(&known, 3),
        Err(_) => Vec::new(),
    };
    let message = match holder.as_deref() {
        Some(session) => format!(
            "agent name '{name}' is live on session {session}; choose another name{}",
            alternatives_suffix(&alternatives)
        ),
        None => format!(
            "agent name '{name}' is live on another session; choose another name{}",
            alternatives_suffix(&alternatives)
        ),
    };
    AppError::AgentNameTaken {
        message,
        agent_name: name.to_string(),
        session_id: holder,
        alternatives,
    }
}

fn alternatives_suffix(alternatives: &[String]) -> String {
    if alternatives.is_empty() {
        String::new()
    } else {
        format!(" (alternatives: {})", alternatives.join(", "))
    }
}

fn canonical_agent_identity(name: &str) -> String {
    names::normalize(name).replace(' ', "-")
}

/// Every owning user for a canonical agent identity across sessions,
/// profiles, claims and bound agent tokens. `None` entries are identity rows
/// with no owner (legacy session rows), which callers treat as a collision so
/// a spoofed variant cannot inherit an unowned identity.
async fn canonical_agent_owners_conn(
    conn: &mut SqliteConnection,
    canonical: &str,
) -> AppResult<Vec<Option<i64>>> {
    Ok(sqlx::query_scalar(
        "SELECT user_id FROM (
            SELECT user_id FROM agent_sessions
             WHERE replace(lower(trim(agent_name)), ' ', '-') = ?1
            UNION
            SELECT user_id FROM agent_profiles
             WHERE replace(lower(trim(agent_name)), ' ', '-') = ?1
            UNION
            SELECT claimed_by AS user_id FROM agent_claims
             WHERE replace(lower(trim(agent_name)), ' ', '-') = ?1
            UNION
            SELECT user_id FROM api_tokens
             WHERE principal_kind = 'agent'
               AND principal_agent_name IS NOT NULL
               AND trim(principal_agent_name) <> ''
               AND replace(lower(trim(principal_agent_name)), ' ', '-') = ?1
         )",
    )
    .bind(canonical)
    .fetch_all(&mut *conn)
    .await?)
}

/// Canonical owners of a named agent identity, across every identity table.
pub(crate) async fn canonical_agent_owners(
    db: &SqlitePool,
    agent_name: &str,
) -> AppResult<Vec<Option<i64>>> {
    let mut conn = db.acquire().await?;
    let canonical = canonical_agent_identity(agent_name);
    canonical_agent_owners_conn(&mut conn, &canonical).await
}

/// Adopt unowned legacy session rows for one canonical identity when the
/// caller presents the existing session_id as possession proof. Updates only
/// NULL-owner rows whose stored session_id matches the presented proof.
async fn adopt_unowned_agent_identity_conn(
    conn: &mut SqliteConnection,
    user_id: i64,
    canonical: &str,
    session_id: Option<&str>,
) -> AppResult<bool> {
    let Some(proof) = session_id.map(str::trim).filter(|id| !id.is_empty()) else {
        return Ok(false);
    };
    let adopted = sqlx::query(
        "UPDATE agent_sessions
            SET user_id = ?2
          WHERE replace(lower(trim(agent_name)), ' ', '-') = ?1
            AND user_id IS NULL
            AND session_id = ?3",
    )
    .bind(canonical)
    .bind(user_id)
    .bind(proof)
    .execute(&mut *conn)
    .await?
    .rows_affected();
    Ok(adopted > 0)
}

fn canonical_owners_have_other(owners: &[Option<i64>], user_id: i64) -> bool {
    owners
        .iter()
        .any(|owner| matches!(owner, Some(id) if *id != user_id))
}

fn canonical_owners_have_unowned(owners: &[Option<i64>]) -> bool {
    owners.iter().any(Option::is_none)
}

fn unowned_agent_identity_error(canonical: &str) -> AppError {
    AppError::Conflict(format!(
        "agent identity '{canonical}' is unowned: legacy session rows have no owner; \
         present the existing session_id to adopt it, or have an operator remove and \
         re-register it"
    ))
}

async fn unavailable_agent_names_conn(
    conn: &mut SqliteConnection,
) -> AppResult<HashSet<String>> {
    let mut out = HashSet::new();
    let sessions: Vec<String> = sqlx::query_scalar("SELECT agent_name FROM agent_sessions")
        .fetch_all(&mut *conn)
        .await?;
    let profiles: Vec<String> = sqlx::query_scalar("SELECT agent_name FROM agent_profiles")
        .fetch_all(&mut *conn)
        .await?;
    let claims: Vec<String> =
        sqlx::query_scalar("SELECT DISTINCT agent_name FROM agent_claims")
            .fetch_all(&mut *conn)
            .await?;
    let bound_tokens: Vec<String> = sqlx::query_scalar(
        "SELECT principal_agent_name FROM api_tokens
          WHERE principal_kind = 'agent'
            AND principal_agent_name IS NOT NULL
            AND trim(principal_agent_name) <> ''",
    )
    .fetch_all(&mut *conn)
    .await?;
    for name in sessions
        .into_iter()
        .chain(profiles)
        .chain(claims)
        .chain(bound_tokens)
    {
        let canonical = canonical_agent_identity(&name);
        if !canonical.is_empty() {
            out.insert(canonical);
        }
    }
    Ok(out)
}

async fn unavailable_agent_names(db: &SqlitePool) -> AppResult<HashSet<String>> {
    let mut conn = db.acquire().await?;
    unavailable_agent_names_conn(&mut conn).await
}

async fn session_registered_names_conn(
    conn: &mut SqliteConnection,
    session_id: &str,
) -> AppResult<Vec<String>> {
    let names: Vec<String> = sqlx::query_scalar(
        "SELECT s.agent_name
           FROM agent_sessions s
          WHERE s.session_id = ?1
          ORDER BY EXISTS (SELECT 1 FROM agent_claims c
                            WHERE lower(c.agent_name) = lower(s.agent_name)) DESC,
                   julianday(s.last_seen) DESC,
                   s.agent_name ASC",
    )
    .bind(session_id)
    .fetch_all(&mut *conn)
    .await?;
    Ok(names)
}

async fn bootstrap_name_conflict(
    conn: &mut SqliteConnection,
    name: &str,
    unavailable: &HashSet<String>,
) -> AppError {
    let canonical = canonical_agent_identity(name);
    let holder: Option<(Option<String>, String)> = sqlx::query_as(
        "SELECT session_id, last_seen FROM agent_sessions
          WHERE replace(lower(trim(agent_name)), ' ', '-') = ?1",
    )
    .bind(&canonical)
    .fetch_optional(&mut *conn)
    .await
    .ok()
    .flatten();
    let holder_session = holder.and_then(|(session_id, last_seen)| {
        if (Utc::now() - parse_ts(&last_seen)).num_seconds() < AGENT_LIVE_SECS {
            session_id
        } else {
            None
        }
    });
    let alternatives = names::pick_names(unavailable, 3);
    let message = match holder_session.as_deref() {
        Some(session) => format!(
            "agent name '{name}' is already in use on session {session}; bootstrap registration requires a fresh unclaimed name{}",
            alternatives_suffix(&alternatives)
        ),
        None => format!(
            "agent name '{name}' is already in use or bound to an agent credential; bootstrap registration requires a fresh unclaimed name{}",
            alternatives_suffix(&alternatives)
        ),
    };
    AppError::AgentNameTaken {
        message,
        agent_name: name.to_string(),
        session_id: holder_session,
        alternatives,
    }
}

async fn record_registration_event(
    db: &SqlitePool,
    name: &str,
    user_id: i64,
    input: &AgentRegister,
) {
    let detail = match (
        input.session_id.as_deref(),
        input.host.as_deref(),
        input.pid,
    ) {
        (Some(session), Some(host), Some(pid)) => {
            Some(format!("session {session} on {host} (pid {pid})"))
        }
        (Some(session), Some(host), None) => Some(format!("session {session} on {host}")),
        (Some(session), None, _) => Some(format!("session {session}")),
        (None, Some(host), Some(pid)) => Some(format!("on {host} (pid {pid})")),
        (None, Some(host), None) => Some(format!("on {host}")),
        _ => None,
    };
    let mut event =
        crate::agent_events::AgentEventInsert::new(name, breadboard_core::AgentEventKind::Registered)
            .summary(match input.host.as_deref() {
                Some(host) => format!("Registered on {host}"),
                None => "Registered".to_string(),
            })
            .actor(Some(user_id));
    if let Some(detail) = detail {
        event = event.detail(detail);
    }
    crate::agent_events::record_best_effort(db, event).await;
}

/// Register and bind an unbound agent credential in one write transaction
/// (BB-296). Bootstrap only accepts a fresh, unclaimed name: the resolved
/// name may not already exist as a session/profile/claim identity or be bound
/// on any agent token, regardless of user or whether session_id was omitted.
/// The session row insert and conditional token bind commit together, so a
/// refusal leaves neither behind.
pub async fn register_bootstrap_agent(
    db: &SqlitePool,
    user_id: i64,
    token_id: i64,
    input: &AgentRegister,
    limits: &ClaimLimits,
) -> AppResult<AgentRegistration> {
    let explicit = input
        .agent_name
        .as_deref()
        .map(names::normalize)
        .filter(|name| !name.is_empty());
    if let Some(name) = explicit.as_deref() {
        validate_agent_name(name)?;
    }
    let session_id = input
        .session_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty());
    let session_title = input
        .session_title
        .as_deref()
        .map(str::trim)
        .filter(|title| !title.is_empty());
    let raw_parent_session = input
        .parent_session_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty());

    let mut tx = crate::db::begin_write(db).await?;

    let token_row: Option<(String, Option<String>)> = sqlx::query_as(
        "SELECT principal_kind, principal_agent_name FROM api_tokens
          WHERE id = ?1 AND user_id = ?2",
    )
    .bind(token_id)
    .bind(user_id)
    .fetch_optional(&mut *tx)
    .await?;
    match token_row {
        Some((kind, bound)) if kind.eq_ignore_ascii_case("agent") => {
            if !bound.as_deref().map(str::trim).unwrap_or("").is_empty() {
                return Err(AppError::forbidden_msg(
                    "this agent credential is already bound to an agent identity",
                ));
            }
        }
        _ => return Err(AppError::Unauthorized),
    }

    let existing_names = match session_id {
        Some(session) => session_registered_names_conn(&mut tx, session).await?,
        None => Vec::new(),
    };
    let unavailable = unavailable_agent_names_conn(&mut tx).await?;

    let (name, mut alternatives) = match explicit {
        Some(name) => {
            if let Some(session) = session_id {
                if !existing_names.is_empty() && !existing_names.contains(&name) {
                    return Err(agent_session_already_named(
                        session,
                        &existing_names[0],
                        &name,
                    ));
                }
            }
            (name, Vec::new())
        }
        None => match existing_names.into_iter().next() {
            Some(name) => (name, Vec::new()),
            None => {
                let picks = names::pick_names(&unavailable, 4);
                let mut picks = picks.into_iter();
                let name = picks.next().ok_or_else(|| {
                    AppError::Other(anyhow::anyhow!("no curated agent names are available"))
                })?;
                (name, picks.collect())
            }
        },
    };
    validate_agent_name(&name)?;
    let canonical = canonical_agent_identity(&name);
    if unavailable.contains(&canonical) {
        return Err(bootstrap_name_conflict(&mut tx, &name, &unavailable).await);
    }

    let parent_agent_name = match input
        .orchestrator
        .as_deref()
        .map(names::normalize)
        .filter(|candidate| !candidate.is_empty() && candidate != &name)
    {
        Some(orchestrator)
            if unavailable.contains(&canonical_agent_identity(&orchestrator)) =>
        {
            Some(orchestrator)
        }
        _ => None,
    };
    let parent_session_id = match raw_parent_session {
        Some(id) => Some(id.to_string()),
        None => match parent_agent_name.as_deref() {
            Some(orchestrator) => sqlx::query_scalar(
                "SELECT session_id FROM agent_sessions
                  WHERE agent_name = ?1 AND session_id IS NOT NULL",
            )
            .bind(orchestrator)
            .fetch_optional(&mut *tx)
            .await?
            .flatten(),
            None => None,
        },
    };

    let ts = now_rfc3339();
    let insert = sqlx::query(
        "INSERT INTO agent_sessions
            (agent_name, session_id, session_title, parent_session_id, parent_agent_name,
             host, pid, note, user_id, first_seen, last_seen)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10)",
    )
    .bind(&name)
    .bind(session_id)
    .bind(session_title)
    .bind(parent_session_id.as_deref())
    .bind(parent_agent_name.as_deref())
    .bind(input.host.as_deref())
    .bind(input.pid)
    .bind(input.note.as_deref())
    .bind(user_id)
    .bind(&ts)
    .execute(&mut *tx)
    .await;
    match insert {
        Ok(done) if done.rows_affected() == 1 => {}
        Ok(_) => {
            return Err(AppError::Conflict(
                "agent name is already in use; bootstrap registration requires a fresh unclaimed name"
                    .into(),
            ));
        }
        Err(sqlx::Error::Database(error)) if error.is_unique_violation() => {
            return Err(AppError::Conflict(
                "agent name is already in use; bootstrap registration requires a fresh unclaimed name"
                    .into(),
            ));
        }
        Err(error) => return Err(AppError::Db(error)),
    }

    let bound = sqlx::query(
        "UPDATE api_tokens
            SET principal_agent_name = ?1
          WHERE id = ?2
            AND user_id = ?3
            AND principal_kind = 'agent'
            AND (principal_agent_name IS NULL OR trim(principal_agent_name) = '')",
    )
    .bind(&name)
    .bind(token_id)
    .bind(user_id)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if bound != 1 {
        tx.rollback().await?;
        return Err(AppError::forbidden_msg(
            "this agent credential could not be bound to an identity",
        ));
    }
    tx.commit().await?;

    record_registration_event(db, &name, user_id, input).await;
    if alternatives.is_empty() {
        let unavailable = unavailable_agent_names(db).await?;
        alternatives = names::pick_names(&unavailable, 3);
    }
    let entry = roster_entry(db, &name, limits)
        .await?
        .ok_or(AppError::NotFound)?;
    Ok(AgentRegistration {
        agent_name: name,
        alternatives,
        live: entry.live,
        paused: entry.paused,
        session_id: entry.session_id,
        session_title: entry.session_title,
        parent_session_id: entry.parent_session_id,
        parent_agent_name: entry.parent_agent_name,
        orchestrator: entry.orchestrator,
        orchestrator_session_id: entry.orchestrator_session_id,
    })
}

/// Register or refresh one session. No `agent_name` assigns a unique curated
/// name; the response also carries a few alternatives.
pub async fn register_agent(
    db: &SqlitePool,
    user_id: i64,
    input: &AgentRegister,
    limits: &ClaimLimits,
) -> AppResult<AgentRegistration> {
    let explicit = input
        .agent_name
        .as_deref()
        .map(names::normalize)
        .filter(|name| !name.is_empty());
    let session_id = input
        .session_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty());

    // One session holds one name. A nameless registration from a session that
    // already registered (including the every-restart auto-registration) reuses
    // that name; an explicit different name must go through rename instead.
    let existing_names = match session_id {
        Some(session) => session_registered_names(db, session).await?,
        None => Vec::new(),
    };

    let (name, mut alternatives) = match explicit {
        Some(name) => {
            if let Some(session) = session_id {
                if !existing_names.is_empty() && !existing_names.contains(&name) {
                    return Err(agent_session_already_named(
                        session,
                        &existing_names[0],
                        &name,
                    ));
                }
            }
            (name, Vec::new())
        }
        None => match existing_names.into_iter().next() {
            Some(name) => (name, Vec::new()),
            None => {
                let known = known_agent_names(db).await?;
                let picks = names::pick_names(&known, 4);
                let mut picks = picks.into_iter();
                let name = picks.next().ok_or_else(|| {
                    AppError::Other(anyhow::anyhow!("no curated agent names are available"))
                })?;
                (name, picks.collect())
            }
        },
    };
    validate_agent_name(&name)?;
    // A title is display-only. Trim it and treat blank as absent so an empty
    // report can never overwrite the last meaningful title.
    let session_title = input
        .session_title
        .as_deref()
        .map(str::trim)
        .filter(|title| !title.is_empty());
    // A registration that inserts the row is the agent's first appearance;
    // refreshing an existing session is not an event worth logging.
    let first_registration: bool =
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM agent_sessions WHERE agent_name = ?1")
            .bind(&name)
            .fetch_one(db)
            .await?
            == 0;

    // Prefer the exact parent session id from the plugin. An explicit known
    // orchestrator name is stored as the name edge (it wins on display and can
    // point at a sessionless agent); we still keep its registered session id
    // when there is one so older readers see the same tree. An unknown name is
    // ignored rather than failing registration.
    let raw_parent_session = input
        .parent_session_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty());
    let parent_agent_name = {
        let known_parents = known_agent_names(db).await?;
        match input
            .orchestrator
            .as_deref()
            .map(names::normalize)
            .filter(|candidate| !candidate.is_empty() && candidate != &name)
        {
            Some(orchestrator) if known_parents.contains(&orchestrator) => Some(orchestrator),
            _ => None,
        }
    };
    let parent_session_id = match raw_parent_session {
        Some(id) => Some(id.to_string()),
        None => match parent_agent_name.as_deref() {
            Some(orchestrator) => sqlx::query_scalar(
                "SELECT session_id FROM agent_sessions
                  WHERE agent_name = ?1 AND session_id IS NOT NULL",
            )
            .bind(orchestrator)
            .fetch_optional(db)
            .await?
            .flatten(),
            None => None,
        },
    };

    let ts = now_rfc3339();
    let registered = upsert_agent_session(
        db,
        user_id,
        &name,
        session_id,
        session_title,
        parent_session_id.as_deref(),
        parent_agent_name.as_deref(),
        input.host.as_deref(),
        input.pid,
        input.note.as_deref(),
        &ts,
    )
    .await?;
    if !registered {
        return Err(agent_name_taken(db, &name).await);
    }

    if first_registration {
        record_registration_event(db, &name, user_id, input).await;
    }

    if alternatives.is_empty() {
        let known = known_agent_names(db).await?;
        alternatives = names::pick_names(&known, 3);
    }

    let entry = roster_entry(db, &name, limits)
        .await?
        .ok_or(AppError::NotFound)?;
    Ok(AgentRegistration {
        agent_name: name,
        alternatives,
        live: entry.live,
        paused: entry.paused,
        session_id: entry.session_id,
        session_title: entry.session_title,
        parent_session_id: entry.parent_session_id,
        parent_agent_name: entry.parent_agent_name,
        orchestrator: entry.orchestrator,
        orchestrator_session_id: entry.orchestrator_session_id,
    })
}

/// One `agent_launches` row mapped to the API record. Applied to every launch
/// mutation so the response is the stored row, not a reconstruction.
#[derive(Debug, Clone, FromRow)]
struct AgentLaunchRow {
    id: i64,
    agent_name: String,
    machine: String,
    area: String,
    model: String,
    persistent: i64,
    restart_policy: String,
    status: String,
    session_id: Option<String>,
    error: Option<String>,
    requested_by_login: Option<String>,
    created_at: String,
    updated_at: String,
}

impl From<AgentLaunchRow> for AgentLaunchRecord {
    fn from(row: AgentLaunchRow) -> Self {
        Self {
            launch_id: row.id,
            agent_name: row.agent_name,
            machine: row.machine,
            area: row.area,
            model: row.model,
            persistent: row.persistent != 0,
            restart_policy: row.restart_policy,
            status: row.status,
            session_id: row.session_id,
            error: row.error,
            requested_by_login: row.requested_by_login,
            created_at: parse_ts(&row.created_at),
            updated_at: parse_ts(&row.updated_at),
        }
    }
}

pub(crate) async fn agent_launch_by_id(db: &SqlitePool, id: i64) -> AppResult<AgentLaunchRecord> {
    let row: AgentLaunchRow = sqlx::query_as(
        "SELECT id, agent_name, machine, area, model, persistent, restart_policy, status,
                session_id, error, requested_by_login, created_at, updated_at
           FROM agent_launches WHERE id = ?1",
    )
    .bind(id)
    .fetch_one(db)
    .await?;
    Ok(row.into())
}

/// Insert a pending launch attempt and return its record.
#[allow(clippy::too_many_arguments)] // one column per explicit argument
pub async fn insert_agent_launch(
    db: &SqlitePool,
    user_id: i64,
    login: &str,
    agent_name: &str,
    machine: &str,
    area: &str,
    model: &str,
    opening_prompt: &str,
    persistent: bool,
    restart_policy: &str,
) -> AppResult<AgentLaunchRecord> {
    let ts = now_rfc3339();
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO agent_launches
            (agent_name, machine, area, model, opening_prompt, persistent, restart_policy,
             status, requested_by, requested_by_login, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'pending', ?8, ?9, ?10, ?10)
         RETURNING id",
    )
    .bind(agent_name)
    .bind(machine)
    .bind(area)
    .bind(model)
    .bind(opening_prompt)
    .bind(i64::from(persistent))
    .bind(restart_policy)
    .bind(user_id)
    .bind(login)
    .bind(&ts)
    .fetch_one(db)
    .await?;
    agent_launch_by_id(db, id).await
}

/// Mark a launch failed with its reason. The reason is what the agent card
/// shows, so callers keep it short, secret-free and actionable.
pub async fn fail_agent_launch(
    db: &SqlitePool,
    launch_id: i64,
    reason: &str,
) -> AppResult<AgentLaunchRecord> {
    sqlx::query(
        "UPDATE agent_launches SET status = 'failed', error = ?2, updated_at = ?3 WHERE id = ?1",
    )
    .bind(launch_id)
    .bind(reason)
    .bind(now_rfc3339())
    .execute(db)
    .await?;
    agent_launch_by_id(db, launch_id).await
}

/// The oldest launch attempt for a name that is still pending inside the
/// in-flight window, if any. A pending row older than the window is stale
/// bookkeeping from a crashed attempt and does not block a fresh launch. The
/// oldest wins so a concurrent duplicate sees the attempt that started first,
/// never itself (its own row is the newest pending row for the name).
pub async fn pending_agent_launch(
    db: &SqlitePool,
    agent_name: &str,
    within_secs: i64,
) -> AppResult<Option<AgentLaunchRecord>> {
    let since = crate::timestamps::format(Utc::now() - chrono::Duration::seconds(within_secs));
    let row: Option<AgentLaunchRow> = sqlx::query_as(
        "SELECT id, agent_name, machine, area, model, persistent, restart_policy, status,
                session_id, error, requested_by_login, created_at, updated_at
           FROM agent_launches
          WHERE agent_name = ?1 AND status = 'pending'
            AND julianday(created_at) > julianday(?2)
          ORDER BY id ASC LIMIT 1",
    )
    .bind(agent_name)
    .bind(&since)
    .fetch_optional(db)
    .await?;
    Ok(row.map(Into::into))
}

/// Whether the name currently holds a live session heartbeat. Launch refuses
/// a live name outright: starting a second session under it would break the
/// one-name-per-session identity the roster relies on.
pub async fn agent_name_is_live(db: &SqlitePool, agent_name: &str) -> AppResult<bool> {
    let last_seen: Option<String> = sqlx::query_scalar(
        "SELECT last_seen FROM agent_sessions WHERE agent_name = ?1",
    )
    .bind(agent_name)
    .fetch_optional(db)
    .await?
    .flatten();
    Ok(match last_seen {
        Some(at) => (Utc::now() - parse_ts(&at)).num_seconds() < AGENT_LIVE_SECS,
        None => false,
    })
}

/// Record a successful launch on the roster: upsert the session row with the
/// runner-reported session id and the chosen machine as host, so the session
/// exists before its first registration. A persistent launch also pins the
/// row, which is what keeps automatic prune from removing a persistent
/// agent. Returns false when the name moved under a different live session
/// between the pre-check and here; the caller then fails the launch.
pub async fn complete_agent_launch(
    db: &SqlitePool,
    user_id: i64,
    launch: &AgentLaunchRecord,
    session_id: &str,
    persistent: bool,
) -> AppResult<bool> {
    let ts = now_rfc3339();
    let note = format!("launched on {} · {}", launch.machine, launch.model);
    let applied = ensure_agent_session_admin(
        db,
        user_id,
        &launch.agent_name,
        Some(session_id),
        None,
        None,
        None,
        Some(&launch.machine),
        None,
        Some(&note),
        &ts,
    )
    .await?;
    if !applied {
        return Ok(false);
    }
    if persistent {
        sqlx::query(
            "UPDATE agent_sessions SET pinned = 1, pinned_by = ?2, pinned_at = ?3
              WHERE agent_name = ?1",
        )
        .bind(&launch.agent_name)
        .bind(user_id)
        .bind(&ts)
        .execute(db)
        .await?;
    }
    sqlx::query(
        "UPDATE agent_launches SET status = 'launched', session_id = ?2, error = NULL,
            updated_at = ?3 WHERE id = ?1",
    )
    .bind(launch.launch_id)
    .bind(session_id)
    .bind(&ts)
    .execute(db)
    .await?;
    Ok(true)
}

/// The newest launch row per agent name, for the roster merge. Ordered by id
/// descending so the caller keeps the first row seen per name.
#[derive(Debug, Clone, FromRow)]
struct LatestLaunchRow {
    agent_name: String,
    id: i64,
    machine: String,
    area: String,
    model: String,
    persistent: i64,
    restart_policy: String,
    status: String,
    error: Option<String>,
    requested_by: Option<i64>,
    requested_by_login: Option<String>,
    created_at: String,
}

async fn latest_agent_launches(
    db: &SqlitePool,
    agent: Option<&str>,
) -> AppResult<Vec<LatestLaunchRow>> {
    let rows = sqlx::query_as(
        "SELECT agent_name, id, machine, area, model, persistent, restart_policy, status,
                error, requested_by, requested_by_login, created_at
           FROM agent_launches
          WHERE lower(agent_name) = COALESCE(?1, lower(agent_name))
          ORDER BY id DESC",
    )
    .bind(agent)
    .fetch_all(db)
    .await?;
    Ok(rows)
}

/// Auto-register an unknown name. Every agent-scoped write goes through this:
/// the human wants new sessions listed, not refused. Pause does not block
/// heartbeats or chat here; it blocks new claims through
/// [`ensure_agent_can_claim`].
pub async fn ensure_agent_writable(
    db: &SqlitePool,
    user_id: i64,
    raw_name: &str,
    session_id: Option<&str>,
) -> AppResult<String> {
    let name = names::normalize(raw_name);
    validate_agent_name(&name)?;

    if let Some(session) = session_id {
        let existing = session_registered_names(db, session).await?;
        if !existing.is_empty() && !existing.contains(&name) {
            return Err(agent_session_already_named(session, &existing[0], &name));
        }
    }

    let registered = upsert_agent_session(
        db,
        user_id,
        &name,
        session_id,
        None,
        None,
        None,
        None,
        None,
        None,
        &now_rfc3339(),
    )
    .await
    .map_err(|error| match error {
        AppError::Conflict(message) => AppError::forbidden_msg(message),
        other => other,
    })?;
    if !registered {
        return Err(agent_name_taken(db, &name).await);
    }
    Ok(name)
}

/// Gate for taking new work. A paused agent keeps its existing claims but may
/// not claim anything new until it is resumed.
pub async fn ensure_agent_can_claim(
    db: &SqlitePool,
    user_id: i64,
    raw_name: &str,
    session_id: Option<&str>,
) -> AppResult<String> {
    let name = ensure_agent_writable(db, user_id, raw_name, session_id).await?;
    let paused: Option<i64> =
        sqlx::query_scalar("SELECT paused FROM agent_sessions WHERE agent_name = ?1")
            .bind(&name)
            .fetch_optional(db)
            .await?;
    if paused == Some(1) {
        return Err(AppError::forbidden_msg(format!(
            "agent '{name}' is paused; resume it before claiming new work"
        )));
    }
    Ok(name)
}

/// Remove a name completely: release every claim it holds, delete its session
/// row, profile, hidden flag and chat notification state, and record one
/// server-side audit row. Unknown names are a 404 and never create a row.
pub async fn remove_agent(
    db: &SqlitePool,
    user_id: i64,
    raw_name: &str,
) -> AppResult<AgentRemoval> {
    let name = names::normalize(raw_name);
    validate_agent_name(&name)?;

    let known = known_agent_names(db).await?;
    if !known.contains(&name) {
        return Err(AppError::NotFound);
    }

    let ts = now_rfc3339();
    let member = format!("agent:{name}");
    let removed_session: Option<String> =
        sqlx::query_scalar("SELECT session_id FROM agent_sessions WHERE agent_name = ?1")
            .bind(&name)
            .fetch_optional(db)
            .await?
            .flatten();
    let mut tx = crate::db::begin_write(db).await?;

    let claims_released = sqlx::query("DELETE FROM agent_claims WHERE lower(agent_name) = ?1")
        .bind(&name)
        .execute(&mut *tx)
        .await?
        .rows_affected() as i64;
    let profile_removed = sqlx::query("DELETE FROM agent_profiles WHERE lower(agent_name) = ?1")
        .bind(&name)
        .execute(&mut *tx)
        .await?
        .rows_affected()
        > 0;
    sqlx::query("DELETE FROM agent_hidden WHERE lower(agent_name) = ?1")
        .bind(&name)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM chat_pushes WHERE member = ?1")
        .bind(&member)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM chat_push_subs WHERE member = ?1")
        .bind(&member)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM chat_reads WHERE member = ?1")
        .bind(&member)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO agent_removals
            (agent_name, removed_by, removed_at, reason, claims_released, profile_removed)
         VALUES (?1, ?2, ?3, 'kill', ?4, ?5)",
    )
    .bind(&name)
    .bind(user_id)
    .bind(&ts)
    .bind(claims_released)
    .bind(i64::from(profile_removed))
    .execute(&mut *tx)
    .await?;
    // A removed agent is not a drop target any more, and a dangling name edge
    // must not attach children to a future agent that reuses the name. Detach
    // both raw links as part of the same removal.
    sqlx::query(
        "UPDATE agent_sessions SET parent_agent_name = NULL WHERE lower(parent_agent_name) = ?1",
    )
    .bind(&name)
    .execute(&mut *tx)
    .await?;
    if let Some(session) = removed_session.as_deref() {
        sqlx::query(
            "UPDATE agent_sessions SET parent_session_id = NULL WHERE parent_session_id = ?1",
        )
        .bind(session)
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query("DELETE FROM agent_sessions WHERE agent_name = ?1")
        .bind(&name)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;

    // One action, one row: a mass removal is not a release per claim.
    crate::agent_events::record_best_effort(
        db,
        crate::agent_events::AgentEventInsert::new(&name, breadboard_core::AgentEventKind::Removed)
            .summary(format!("Removed; {claims_released} claim(s) released"))
            .detail(if profile_removed {
                "profile removed".to_string()
            } else {
                "profile kept".to_string()
            })
            .actor(Some(user_id)),
    )
    .await;

    Ok(AgentRemoval {
        agent_name: name,
        removed: true,
        claims_released,
        profile_removed,
    })
}

/// Pause a known name. Claims, profile and session row stay; new claims are
/// refused and pending chat pushes are dropped so an injector cannot wake it.
pub async fn pause_agent(
    db: &SqlitePool,
    user_id: i64,
    raw_name: &str,
    limits: &ClaimLimits,
) -> AppResult<(AgentRosterEntry, bool)> {
    let name = names::normalize(raw_name);
    validate_agent_name(&name)?;
    let known = known_agent_names(db).await?;
    if !known.contains(&name) {
        return Err(AppError::NotFound);
    }

    let ts = now_rfc3339();
    // A claim-only or profile-only name still gets a session row so the pause
    // flag has somewhere to live; the administrative ensure preserves that
    // row's existing owner (including another user's) and does not claim it.
    ensure_agent_session_admin(
        db, user_id, &name, None, None, None, None, None, None, None, &ts,
    )
    .await?;
    let was_paused: Option<i64> =
        sqlx::query_scalar("SELECT paused FROM agent_sessions WHERE agent_name = ?1")
            .bind(&name)
            .fetch_optional(db)
            .await?;
    let changed = was_paused != Some(1);
    sqlx::query(
        "UPDATE agent_sessions
            SET paused = 1, paused_by = ?2, paused_at = ?3
          WHERE agent_name = ?1",
    )
    .bind(&name)
    .bind(user_id)
    .bind(&ts)
    .execute(db)
    .await?;
    sqlx::query("DELETE FROM chat_pushes WHERE member = ?1")
        .bind(format!("agent:{name}"))
        .execute(db)
        .await?;

    let entry = roster_entry(db, &name, limits)
        .await?
        .ok_or(AppError::NotFound)?;
    if changed {
        crate::agent_events::record_best_effort(
            db,
            crate::agent_events::AgentEventInsert::new(
                &name,
                breadboard_core::AgentEventKind::Paused,
            )
            .summary("Paused; claims kept, new claims refused")
            .actor(Some(user_id)),
        )
        .await;
    }
    Ok((entry, changed))
}

/// Resume a paused name. Idempotent; returns whether the call changed
/// anything. Unknown names are a 404.
pub async fn resume_agent(
    db: &SqlitePool,
    raw_name: &str,
    limits: &ClaimLimits,
) -> AppResult<(AgentRosterEntry, bool)> {
    let name = names::normalize(raw_name);
    validate_agent_name(&name)?;
    let known = known_agent_names(db).await?;
    if !known.contains(&name) {
        return Err(AppError::NotFound);
    }

    let was_paused: Option<i64> =
        sqlx::query_scalar("SELECT paused FROM agent_sessions WHERE agent_name = ?1")
            .bind(&name)
            .fetch_optional(db)
            .await?;
    let changed = was_paused == Some(1);
    if changed {
        sqlx::query(
            "UPDATE agent_sessions
                SET paused = 0, paused_by = NULL, paused_at = NULL
              WHERE agent_name = ?1",
        )
        .bind(&name)
        .execute(db)
        .await?;
        crate::agent_events::record_best_effort(
            db,
            crate::agent_events::AgentEventInsert::new(
                &name,
                breadboard_core::AgentEventKind::StateChange,
            )
            .summary("Resumed after a pause"),
        )
        .await;
    }
    let entry = roster_entry(db, &name, limits)
        .await?
        .ok_or(AppError::NotFound)?;
    Ok((entry, changed))
}

/// Pin a known name so automatic roster maintenance never removes the row.
/// Claims, chat, heartbeats and rename keep working; kill is still explicit.
/// A claim-only or profile-only name gets a session row so the pin has
/// somewhere to live, exactly like pause. Idempotent; returns whether the call
/// changed anything.
pub async fn pin_agent(
    db: &SqlitePool,
    user_id: i64,
    raw_name: &str,
    limits: &ClaimLimits,
) -> AppResult<(AgentRosterEntry, bool)> {
    let name = names::normalize(raw_name);
    validate_agent_name(&name)?;
    let known = known_agent_names(db).await?;
    if !known.contains(&name) {
        return Err(AppError::NotFound);
    }

    let ts = now_rfc3339();
    ensure_agent_session_admin(
        db, user_id, &name, None, None, None, None, None, None, None, &ts,
    )
    .await?;
    let was_pinned: Option<i64> =
        sqlx::query_scalar("SELECT pinned FROM agent_sessions WHERE agent_name = ?1")
            .bind(&name)
            .fetch_optional(db)
            .await?;
    let changed = was_pinned != Some(1);
    if changed {
        sqlx::query(
            "UPDATE agent_sessions
                SET pinned = 1, pinned_by = ?2, pinned_at = ?3
              WHERE agent_name = ?1",
        )
        .bind(&name)
        .bind(user_id)
        .bind(&ts)
        .execute(db)
        .await?;
        crate::agent_events::record_best_effort(
            db,
            crate::agent_events::AgentEventInsert::new(
                &name,
                breadboard_core::AgentEventKind::StateChange,
            )
            .summary("Pinned")
            .actor(Some(user_id)),
        )
        .await;
    }

    let entry = roster_entry(db, &name, limits)
        .await?
        .ok_or(AppError::NotFound)?;
    Ok((entry, changed))
}

/// Clear a pin so the row can age out through the next maintenance pass.
/// Idempotent; unknown names are a 404.
pub async fn unpin_agent(
    db: &SqlitePool,
    user_id: i64,
    raw_name: &str,
    limits: &ClaimLimits,
) -> AppResult<(AgentRosterEntry, bool)> {
    let name = names::normalize(raw_name);
    validate_agent_name(&name)?;
    let known = known_agent_names(db).await?;
    if !known.contains(&name) {
        return Err(AppError::NotFound);
    }

    let was_pinned: Option<i64> =
        sqlx::query_scalar("SELECT pinned FROM agent_sessions WHERE agent_name = ?1")
            .bind(&name)
            .fetch_optional(db)
            .await?;
    let changed = was_pinned == Some(1);
    if changed {
        sqlx::query(
            "UPDATE agent_sessions
                SET pinned = 0, pinned_by = NULL, pinned_at = NULL
              WHERE agent_name = ?1",
        )
        .bind(&name)
        .execute(db)
        .await?;
        crate::agent_events::record_best_effort(
            db,
            crate::agent_events::AgentEventInsert::new(
                &name,
                breadboard_core::AgentEventKind::StateChange,
            )
            .summary("Unpinned")
            .actor(Some(user_id)),
        )
        .await;
    }
    let entry = roster_entry(db, &name, limits)
        .await?
        .ok_or(AppError::NotFound)?;
    Ok((entry, changed))
}

/// Hide a known agent name from the default Agents view. Idempotent; claims
/// and chat identity are deliberately untouched.
pub async fn hide_agent(
    db: &SqlitePool,
    user_id: i64,
    raw_name: &str,
    limits: &ClaimLimits,
) -> AppResult<(AgentRosterEntry, bool)> {
    let name = names::normalize(raw_name);
    validate_agent_name(&name)?;
    let known = known_agent_names(db).await?;
    if !known.contains(&name) {
        return Err(AppError::NotFound);
    }
    let changed = sqlx::query(
        "INSERT INTO agent_hidden (agent_name, hidden_by, hidden_at)
         VALUES (?1, ?2, ?3)
         ON CONFLICT(agent_name) DO NOTHING",
    )
    .bind(&name)
    .bind(user_id)
    .bind(now_rfc3339())
    .execute(db)
    .await?
    .rows_affected()
        > 0;
    let entry = roster_entry(db, &name, limits)
        .await?
        .ok_or(AppError::NotFound)?;
    if changed {
        crate::agent_events::record_best_effort(
            db,
            crate::agent_events::AgentEventInsert::new(
                &name,
                breadboard_core::AgentEventKind::StateChange,
            )
            .summary("Hidden from the roster")
            .actor(Some(user_id)),
        )
        .await;
    }
    Ok((entry, changed))
}

/// Reveal a hidden name. Idempotent; returns whether a row was removed.
pub async fn unhide_agent(
    db: &SqlitePool,
    raw_name: &str,
    limits: &ClaimLimits,
) -> AppResult<(Option<AgentRosterEntry>, bool)> {
    let name = names::normalize(raw_name);
    validate_agent_name(&name)?;
    let changed = sqlx::query("DELETE FROM agent_hidden WHERE agent_name = ?1")
        .bind(&name)
        .execute(db)
        .await?
        .rows_affected()
        > 0;
    let entry = roster_entry(db, &name, limits).await?;
    if entry.is_none() && !changed {
        return Err(AppError::NotFound);
    }
    if changed {
        crate::agent_events::record_best_effort(
            db,
            crate::agent_events::AgentEventInsert::new(
                &name,
                breadboard_core::AgentEventKind::StateChange,
            )
            .summary("Shown on the roster again"),
        )
        .await;
    }
    Ok((entry, changed))
}

/// Rename an agent. Claims, profile and session row move in one transaction;
/// a name owned by another user is refused rather than duplicated.
pub async fn rename_agent(
    db: &SqlitePool,
    user_id: i64,
    raw_old: &str,
    raw_new: &str,
    caller_session_id: Option<&str>,
    limits: &ClaimLimits,
) -> AppResult<AgentRosterEntry> {
    let old = names::normalize(raw_old);
    let new = names::normalize(raw_new);
    validate_agent_name(&old)?;
    validate_agent_name(&new)?;
    if old == new {
        return roster_entry(db, &old, limits)
            .await?
            .ok_or(AppError::NotFound);
    }

    let known = known_agent_names(db).await?;
    if !known.contains(&old) {
        return Err(AppError::NotFound);
    }
    if known.contains(&new) {
        return Err(AppError::Conflict(format!(
            "agent name '{new}' is already in use"
        )));
    }

    let foreign_claims: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM agent_claims
          WHERE lower(agent_name) = ?1 AND claimed_by <> ?2",
    )
    .bind(&old)
    .bind(user_id)
    .fetch_one(db)
    .await?;
    if foreign_claims > 0 {
        return Err(AppError::forbidden_msg(format!(
            "agent '{old}' holds claims owned by another user; cannot rename it"
        )));
    }
    let foreign_profiles: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM agent_profiles WHERE agent_name = ?1 AND user_id <> ?2",
    )
    .bind(&old)
    .bind(user_id)
    .fetch_one(db)
    .await?;
    if foreign_profiles > 0 {
        return Err(AppError::forbidden_msg(format!(
            "agent '{old}' has a profile owned by another user; cannot rename it"
        )));
    }
    let session_row: Option<(Option<i64>, Option<String>)> = sqlx::query_as(
        "SELECT user_id, session_id FROM agent_sessions WHERE agent_name = ?1",
    )
    .bind(&old)
    .fetch_optional(db)
    .await?;
    if let Some((Some(owner), _)) = session_row {
        if owner != user_id {
            return Err(AppError::forbidden_msg(format!(
                "agent '{old}' is registered by another user; cannot rename it"
            )));
        }
    }
    // Session guard (BB-187): while a session holds the name, only that
    // session may rename it. Registration reclaims a stale name for a new
    // session, but the former holder renaming afterwards would move the new
    // holder's session row, profile and claims to the new name. An omitted
    // caller session fails closed for the same reason; sessionless names
    // (no holding session) keep the legacy same-user rename path.
    let holder_session = session_row.as_ref().and_then(|(_, session)| session.as_deref());
    if let Some(holder) = holder_session {
        let caller = caller_session_id
            .map(str::trim)
            .filter(|id| !id.is_empty());
        match caller {
            Some(caller) if caller == holder => {}
            Some(caller) => {
                return Err(AppError::Conflict(format!(
                    "agent '{old}' is held by session {holder}; session {caller} cannot \
                     rename it. Only the holding session can rename this name"
                )));
            }
            None => {
                return Err(AppError::Conflict(format!(
                    "agent '{old}' is held by session {holder}; rename requires the \
                     holding session_id"
                )));
            }
        }
    }

    let mut tx = crate::db::begin_write(db).await?;
    // Canonical uniqueness is rechecked under the rename write lock so a
    // concurrent cross-user registration cannot race between the check and
    // the updates (BB-307).
    let canonical_new = canonical_agent_identity(&new);
    let owners = canonical_agent_owners_conn(&mut tx, &canonical_new).await?;
    if canonical_owners_have_other(&owners, user_id) {
        return Err(AppError::Conflict(format!(
            "agent identity '{canonical_new}' is already owned by another user"
        )));
    }
    if canonical_owners_have_unowned(&owners) {
        return Err(unowned_agent_identity_error(&canonical_new));
    }
    sqlx::query("UPDATE agent_claims SET agent_name = ?2 WHERE lower(agent_name) = ?1")
        .bind(&old)
        .bind(&new)
        .execute(&mut *tx)
        .await
        .map_err(|e| match e {
            sqlx::Error::Database(dbe) if dbe.is_unique_violation() => {
                AppError::Conflict("another claim already uses that agent name".into())
            }
            other => AppError::Db(other),
        })?;
    sqlx::query("UPDATE agent_profiles SET agent_name = ?2 WHERE agent_name = ?1")
        .bind(&old)
        .bind(&new)
        .execute(&mut *tx)
        .await
        .map_err(|e| match e {
            sqlx::Error::Database(dbe) if dbe.is_unique_violation() => {
                AppError::Conflict("that agent name already has a profile".into())
            }
            other => AppError::Db(other),
        })?;
    sqlx::query("UPDATE agent_sessions SET agent_name = ?2 WHERE agent_name = ?1")
        .bind(&old)
        .bind(&new)
        .execute(&mut *tx)
        .await
        .map_err(|e| match e {
            sqlx::Error::Database(dbe) if dbe.is_unique_violation() => {
                AppError::Conflict("that agent name is already registered".into())
            }
            other => AppError::Db(other),
        })?;
    // Keep the issue link's display name current; session ids stay the identity.
    sqlx::query("UPDATE issue_sessions SET agent_name = ?2 WHERE lower(agent_name) = ?1")
        .bind(&old)
        .bind(&new)
        .execute(&mut *tx)
        .await?;
    // Name-based hierarchy edges follow the rename the same way claims and chat
    // membership do. Session-based edges need no rewrite: the session id is
    // unchanged by a rename.
    sqlx::query(
        "UPDATE agent_sessions SET parent_agent_name = ?2 WHERE lower(parent_agent_name) = ?1",
    )
    .bind(&old)
    .bind(&new)
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE agent_hidden SET agent_name = ?2 WHERE agent_name = ?1")
        .bind(&old)
        .bind(&new)
        .execute(&mut *tx)
        .await
        .map_err(|e| match e {
            sqlx::Error::Database(dbe) if dbe.is_unique_violation() => {
                AppError::Conflict("that agent name is already hidden".into())
            }
            other => AppError::Db(other),
        })?;
    // Chat membership is keyed by the agent name too. Move it in the same
    // transaction so a renamed agent keeps its DMs, read cursors and pushes.
    move_chat_identity_in_tx(&mut tx, &old, &new).await?;
    // Agent credentials minted for the old name follow the rename (BB-277),
    // in the same transaction as the claims and profile above. Without this
    // the bound identity on the token would name an agent that no longer
    // exists and every bound write by the renamed agent would fail. Only
    // tokens of the renaming user move: another user's credential minted for
    // a same-named identity is a different binding and stays untouched. The
    // display name follows the `agent:{name}` mint format.
    sqlx::query(
        "UPDATE api_tokens
            SET principal_agent_name = ?2,
                name = CASE
                    WHEN name = 'agent:' || principal_agent_name
                    THEN 'agent:' || ?2
                    ELSE name
                END
          WHERE user_id = ?3
            AND principal_kind = 'agent'
            AND replace(lower(principal_agent_name), ' ', '-') = ?1",
    )
    .bind(old.replace(' ', "-"))
    .bind(&new)
    .bind(user_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    roster_entry(db, &new, limits)
        .await?
        .ok_or(AppError::NotFound)
}

/// The mixed name/session hierarchy graph, keyed by lowercased agent name.
///
/// A row's `parent_agent_name`, when present, wins over `parent_session_id`,
/// exactly like roster display. A session id can appear on more than one row
/// (historical data), so session fallback keeps every candidate.
#[derive(Debug, Default)]
struct HierarchySnapshot {
    parent_name: HashMap<String, String>,
    parent_session: HashMap<String, String>,
    names_by_session: HashMap<String, Vec<String>>,
}

async fn hierarchy_snapshot(db: &SqlitePool) -> AppResult<HierarchySnapshot> {
    let rows: Vec<AgentHierarchyRow> = sqlx::query_as(
        "SELECT lower(agent_name), session_id, parent_agent_name, parent_session_id
           FROM agent_sessions",
    )
    .fetch_all(db)
    .await?;
    let mut snapshot = HierarchySnapshot::default();
    for (name, session, parent_name, parent_session) in rows {
        if let Some(session) = session {
            snapshot
                .names_by_session
                .entry(session)
                .or_default()
                .push(name.clone());
        }
        if let Some(parent) = parent_name.filter(|parent| !parent.trim().is_empty()) {
            snapshot
                .parent_name
                .insert(name.clone(), parent.to_lowercase());
        } else if let Some(parent) = parent_session.filter(|parent| !parent.trim().is_empty()) {
            snapshot.parent_session.insert(name, parent);
        }
    }
    Ok(snapshot)
}

/// The agent name currently registered on a session id, if any.
async fn agent_name_for_session(db: &SqlitePool, session_id: &str) -> AppResult<Option<String>> {
    Ok(sqlx::query_scalar(
        "SELECT agent_name FROM agent_sessions
          WHERE session_id = ?1
          ORDER BY last_seen DESC, agent_name ASC
          LIMIT 1",
    )
    .bind(session_id)
    .fetch_optional(db)
    .await?)
}

/// Walk up from the proposed parent through the mixed graph. If the walk
/// reaches the agent being moved, the link would close a loop and is refused.
async fn ensure_no_cycle(db: &SqlitePool, child_name: &str, target_name: &str) -> AppResult<()> {
    let snapshot = hierarchy_snapshot(db).await?;
    let mut seen = HashSet::new();
    let mut frontier = vec![target_name.to_string()];
    while let Some(current) = frontier.pop() {
        if current == child_name {
            return Err(AppError::Conflict(
                "that change would create an orchestrator cycle".into(),
            ));
        }
        if !seen.insert(current.clone()) {
            continue;
        }
        if let Some(parent) = snapshot.parent_name.get(&current) {
            frontier.push(parent.clone());
            continue;
        }
        if let Some(session) = snapshot.parent_session.get(&current) {
            if let Some(names) = snapshot.names_by_session.get(session) {
                frontier.extend(names.iter().cloned());
            }
        }
    }
    Ok(())
}

/// Resolve an endpoint target that may be either a registered agent name or a
/// registered session id. Names win, so a sessionless agent name is a valid
/// target; a raw session id falls back to the row registered on it.
async fn resolve_orchestrator_target(
    db: &SqlitePool,
    known: &HashSet<String>,
    raw: &str,
) -> AppResult<(String, Option<String>)> {
    let trimmed = raw.trim();
    let normalized = names::normalize(trimmed);
    if known.contains(&normalized) {
        let session: Option<Option<String>> =
            sqlx::query_scalar("SELECT session_id FROM agent_sessions WHERE agent_name = ?1")
                .bind(&normalized)
                .fetch_optional(db)
                .await?;
        return Ok((normalized, session.flatten()));
    }
    // Not a name: accept a session id whose row is registered.
    let name: Option<String> = sqlx::query_scalar(
        "SELECT lower(agent_name) FROM agent_sessions
          WHERE session_id = ?1
          ORDER BY last_seen DESC, agent_name ASC
          LIMIT 1",
    )
    .bind(trimmed)
    .fetch_optional(db)
    .await?;
    match name {
        Some(name) => Ok((name, Some(trimmed.to_string()))),
        None => Err(AppError::bad_request(format!(
            "orchestrator '{trimmed}' is not a registered agent"
        ))),
    }
}

/// Explicitly set or clear one agent's orchestrator. Unlike registration,
/// `None` clears the link: the register path uses COALESCE, so it can only
/// preserve or set a parent and has no way to remove one.
///
/// The subject and target do not need a session id. A non-empty target is
/// resolved name-first, then as a registered session id, and the resulting
/// mixed-graph link must not close a cycle. Hiding is untouched: this only
/// edits the parent edge, never the hidden flag.
pub async fn set_agent_orchestrator(
    db: &SqlitePool,
    user_id: i64,
    raw_name: &str,
    raw_orchestrator: Option<&str>,
    limits: &ClaimLimits,
) -> AppResult<(AgentRosterEntry, Option<String>)> {
    let name = names::normalize(raw_name);
    validate_agent_name(&name)?;
    let known = known_agent_names(db).await?;
    if !known.contains(&name) {
        return Err(AppError::NotFound);
    }

    // A sessionless name is a first-class subject; the edge lives on its
    // registry row even when session_id is NULL.
    let old_parent: Option<(Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT parent_agent_name, parent_session_id FROM agent_sessions WHERE agent_name = ?1",
    )
    .bind(&name)
    .fetch_optional(db)
    .await?;
    let (old_parent_name, old_parent_session) = old_parent.unwrap_or_default();
    let previous = match old_parent_name.as_deref() {
        Some(parent) => Some(parent.to_string()),
        None => match old_parent_session.as_deref() {
            Some(session) => agent_name_for_session(db, session).await?,
            None => None,
        },
    };

    let target = raw_orchestrator
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let (new_parent_name, new_parent_session, target_name) = match target {
        Some(target) => {
            let (target_name, target_session) =
                resolve_orchestrator_target(db, &known, target).await?;
            if target_name == name {
                return Err(AppError::Conflict(format!(
                    "'{name}' cannot be its own orchestrator"
                )));
            }
            // Removed agents are gone from the roster, so they fail the same
            // known-name/session check as a typo instead of linking to a ghost.
            ensure_no_cycle(db, &name, &target_name).await?;
            (Some(target_name.clone()), target_session, Some(target_name))
        }
        None => (None, None, None),
    };

    if old_parent_name != new_parent_name || old_parent_session != new_parent_session {
        let mut tx = crate::db::begin_write(db).await?;
        sqlx::query(
            "UPDATE agent_sessions
                SET parent_agent_name = ?2, parent_session_id = ?3
              WHERE agent_name = ?1",
        )
        .bind(&name)
        .bind(new_parent_name.as_deref())
        .bind(new_parent_session.as_deref())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;

        let old_label = previous.as_deref().unwrap_or("none");
        let new_label = target_name.as_deref().unwrap_or("none");
        let verb = if new_parent_name.is_some() {
            if previous.is_some() {
                "changed"
            } else {
                "set"
            }
        } else {
            "cleared"
        };
        crate::agent_events::record_best_effort(
            db,
            crate::agent_events::AgentEventInsert::new(
                &name,
                breadboard_core::AgentEventKind::StateChange,
            )
            .summary(format!(
                "Orchestrator {verb} from {old_label} to {new_label}"
            ))
            .actor(Some(user_id)),
        )
        .await;
    }

    roster_entry(db, &name, limits)
        .await?
        .ok_or(AppError::NotFound)
        .map(|entry| (entry, previous))
}

/// Default idle window used when a caller builds a roster entry without
/// passing the live config (mutation responses). The API roster uses the
/// configured window.
pub const AGENT_ABANDONED_AFTER_HOURS: u64 = 24;

/// Default short window for sessionless rows, mirroring
/// `agents.ephemeral_prune_after_hours`.
pub const AGENT_EPHEMERAL_AFTER_HOURS: u64 = 2;

/// Default fast window for finished subagent rows, mirroring
/// `agents.subagent_prune_after_hours`.
pub const AGENT_SUBAGENT_AFTER_HOURS: u64 = 2;

/// The union of sessions, profiles and claims, deduplicated by lowercased
/// agent name. This is what the Agents page renders.
pub async fn agent_roster(
    db: &SqlitePool,
    limits: &ClaimLimits,
) -> AppResult<Vec<AgentRosterEntry>> {
    agent_roster_with_window(
        db,
        limits,
        AGENT_ABANDONED_AFTER_HOURS,
        AGENT_EPHEMERAL_AFTER_HOURS,
        AGENT_SUBAGENT_AFTER_HOURS,
    )
    .await
}

/// Roster with the abandoned flag computed against the configured windows.
/// The same predicate as the maintenance pass: no claims, no chat membership
/// or DM, no open review request, not paused, and a stale heartbeat. Rows with
/// no OpenCode session use the short ephemeral window; a row with a parent
/// uses the short subagent window; other session-bound rows use the long one.
pub async fn agent_roster_with_window(
    db: &SqlitePool,
    limits: &ClaimLimits,
    prune_after_hours: u64,
    ephemeral_prune_after_hours: u64,
    subagent_prune_after_hours: u64,
) -> AppResult<Vec<AgentRosterEntry>> {
    agent_roster_filtered(
        db,
        limits,
        prune_after_hours,
        ephemeral_prune_after_hours,
        subagent_prune_after_hours,
        None,
    )
    .await
}

async fn agent_roster_filtered(
    db: &SqlitePool,
    limits: &ClaimLimits,
    prune_after_hours: u64,
    ephemeral_prune_after_hours: u64,
    subagent_prune_after_hours: u64,
    agent: Option<&str>,
) -> AppResult<Vec<AgentRosterEntry>> {
    let claims = list_claims_filtered(db, agent).await?;
    let usage = claim_usage(db).await?;
    let chat_member_filter: Option<String> =
        agent.map(|name| format!("agent:{}", name.to_lowercase()));
    let chat_members: std::collections::HashSet<String> = sqlx::query_scalar(
        "SELECT member FROM chat_room_members
          WHERE member LIKE 'agent:%'
            AND member = COALESCE(?1, member)",
    )
    .bind(chat_member_filter)
    .fetch_all(db)
    .await?
    .into_iter()
    .collect();
    let open_reviewers: std::collections::HashSet<String> = sqlx::query_scalar(
        "SELECT DISTINCT lower(reviewer) FROM review_requests
          WHERE state != 'approved'
            AND lower(reviewer) = COALESCE(?1, lower(reviewer))",
    )
    .bind(agent)
    .fetch_all(db)
    .await?
    .into_iter()
    .collect();
    let profiles: Vec<AgentProfileRow> = sqlx::query_as(
        "SELECT lower(p.agent_name) AS agent_name, p.message, p.user_id,
                u.login AS login
           FROM agent_profiles p
           JOIN users u ON u.id = p.user_id
          WHERE lower(p.agent_name) = COALESCE(?1, lower(p.agent_name))
          ORDER BY p.updated_at ASC",
    )
    .bind(agent)
    .fetch_all(db)
    .await?;
    let session_sql = format!(
        "{} WHERE lower(s.agent_name) = COALESCE(?1, lower(s.agent_name))",
        agent_session_join()
    );
    let sessions: Vec<AgentSessionRow> = sqlx::query_as(&session_sql)
        .bind(agent)
        .fetch_all(db)
        .await?;
    let hidden: Vec<AgentHiddenRow> = sqlx::query_as(
        "SELECT h.agent_name, h.hidden_by, u.login AS hidden_by_login, h.hidden_at
           FROM agent_hidden h
           LEFT JOIN users u ON u.id = h.hidden_by
          WHERE lower(h.agent_name) = COALESCE(?1, lower(h.agent_name))",
    )
    .bind(agent)
    .fetch_all(db)
    .await?;

    let mut map: HashMap<String, AgentRosterEntry> = HashMap::new();
    let mut claim_heartbeat: HashMap<String, DateTime<Utc>> = HashMap::new();
    let now = Utc::now();

    // Claims first: they give counts and, when there is no session row yet,
    // the only heartbeat/state the roster can show.
    for claim in &claims {
        let key = claim.agent_name.to_lowercase();
        let entry = map
            .entry(key.clone())
            .or_insert_with(|| empty_roster_entry(&key));
        entry.claim_count += 1;
        match claim.mode {
            breadboard_core::ClaimMode::Exclusive => entry.exclusive_count += 1,
            breadboard_core::ClaimMode::Intent => entry.intent_count += 1,
        }
        if entry.user_id.is_none() {
            entry.user_id = Some(claim.claimed_by);
            entry.login = Some(claim.claimed_by_login.clone());
        }
        if entry.message.is_none() {
            entry.message = claim.message.clone();
        }
        let previous = claim_heartbeat.get(&key).copied();
        if previous.map(|at| claim.last_heartbeat > at).unwrap_or(true) {
            claim_heartbeat.insert(key.clone(), claim.last_heartbeat);
            entry.state = Some(claim.state);
            entry.note = claim.note.clone();
            if entry
                .last_seen
                .map(|at| claim.last_heartbeat > at)
                .unwrap_or(true)
            {
                entry.last_seen = Some(claim.last_heartbeat);
            }
        }
    }

    // Profiles can exist with no claim at all (the brioche-bridge case).
    for profile in &profiles {
        let key = profile.agent_name.to_lowercase();
        let entry = map
            .entry(key.clone())
            .or_insert_with(|| empty_roster_entry(&key));
        entry.message = Some(profile.message.clone());
        if entry.user_id.is_none() {
            entry.user_id = Some(profile.user_id);
            entry.login = Some(profile.login.clone());
        }
        // A profile edit is not a session heartbeat, so it does not make the
        // row live; profile-only names stay stale until they register.
    }

    for session in &sessions {
        let key = session.agent_name.to_lowercase();
        let entry = map
            .entry(key.clone())
            .or_insert_with(|| empty_roster_entry(&key));
        entry.session_id = session.session_id.clone();
        entry.session_title = session.session_title.clone();
        entry.parent_session_id = session.parent_session_id.clone();
        entry.parent_agent_name = session.parent_agent_name.clone();
        entry.host = session.host.clone();
        entry.pid = session.pid;
        if session.note.is_some() {
            entry.note = session.note.clone();
        }
        entry.first_seen = Some(parse_ts(&session.first_seen));
        entry.last_seen = Some(parse_ts(&session.last_seen));
        entry.paused = session.paused != 0;
        entry.paused_by = session.paused_by;
        entry.paused_by_login = session.paused_by_login.clone();
        entry.paused_at = session.paused_at.as_deref().map(parse_ts);
        entry.pinned = session.pinned != 0;
        entry.pinned_by = session.pinned_by;
        entry.pinned_by_login = session.pinned_by_login.clone();
        entry.pinned_at = session.pinned_at.as_deref().map(parse_ts);
        if entry.user_id.is_none() {
            entry.user_id = session.user_id;
            entry.login = session.login.clone();
        }
    }

    // Active dispatches (BB-155) queue on the named agent's card. A known
    // agent always has a session, profile or claim row to attach to; the
    // entry creation here is only a safety net for a dispatch whose agent
    // rows were removed after dispatching.
    {
        #[derive(FromRow)]
        struct DispatchQueueRow {
            agent_name: String,
            id: i64,
            issue_key: String,
            issue_title: String,
            note: String,
            dispatched_by_login: Option<String>,
            dispatched_by_agent_name: Option<String>,
        }
        let queued: Vec<DispatchQueueRow> = sqlx::query_as(
            "SELECT d.agent_name, d.id, i.key AS issue_key, i.title AS issue_title, d.note,
                    d.dispatched_by_login, d.dispatched_by_agent_name
               FROM issue_dispatches d JOIN issues i ON i.id = d.issue_id
              WHERE d.status = 'active'
                AND lower(d.agent_name) = COALESCE(?1, lower(d.agent_name))
              ORDER BY d.id ASC",
        )
        .bind(agent)
        .fetch_all(db)
        .await?;
        for row in queued {
            let key = row.agent_name.to_lowercase();
            let entry = map.entry(key.clone()).or_insert_with(|| empty_roster_entry(&key));
            entry.dispatches.push(AgentDispatchQueueEntry {
                dispatch_id: row.id,
                issue_key: row.issue_key,
                issue_title: row.issue_title,
                note: row.note,
                dispatched_by_login: row.dispatched_by_login,
                dispatched_by_agent_name: row.dispatched_by_agent_name,
            });
        }
    }

    // Latest launch per name (BB-156): machine, area, model and persistence
    // travel with the roster entry, and a name whose only trace is a failed
    // launch still gets a card so the failure is visible where the operator
    // looks for the agent.
    {
        let launches = latest_agent_launches(db, agent).await?;
        let mut seen: HashSet<String> = HashSet::new();
        for launch in &launches {
            let key = launch.agent_name.to_lowercase();
            if !seen.insert(key.clone()) {
                continue;
            }
            let entry = map.entry(key).or_insert_with(|| {
                let mut fresh = empty_roster_entry(&launch.agent_name);
                fresh.first_seen = Some(parse_ts(&launch.created_at));
                fresh
            });
            entry.launch_id = Some(launch.id);
            entry.launch_machine = Some(launch.machine.clone());
            entry.launch_area = Some(launch.area.clone());
            entry.launch_model = Some(launch.model.clone());
            entry.persistent = launch.persistent != 0;
            entry.restart_policy = Some(launch.restart_policy.clone());
            entry.launch_status = Some(launch.status.clone());
            entry.launch_error = launch.error.clone();
            // The chosen machine wins over the registration-reported host:
            // acceptance is that the roster shows where the agent was
            // launched to.
            entry.host = Some(launch.machine.clone());
            if entry.user_id.is_none() {
                entry.user_id = launch.requested_by;
                entry.login = launch.requested_by_login.clone();
            }
        }
    }

    // Hiding is display-only, so it is applied last and never changes counts.
    for hide in &hidden {
        let key = hide.agent_name.to_lowercase();
        if let Some(entry) = map.get_mut(&key) {
            entry.hidden = true;
            entry.hidden_by = hide.hidden_by;
            entry.hidden_by_login = hide.hidden_by_login.clone();
            entry.hidden_at = Some(parse_ts(&hide.hidden_at));
        }
    }

    let mut roster: Vec<AgentRosterEntry> = map
        .into_values()
        .map(|mut entry| {
            let live = !entry.paused
                && entry
                    .last_seen
                    .map(|at| (now - at).num_seconds() < AGENT_LIVE_SECS)
                    .unwrap_or(false);
            entry.live = live;
            entry.status = if entry.paused {
                "paused".to_string()
            } else if live {
                "live".to_string()
            } else {
                "stale".to_string()
            };
            let has_chat = chat_members.contains(&format!("agent:{}", entry.agent_name));
            let has_review = open_reviewers.contains(&entry.agent_name);
            let has_parent =
                entry.parent_session_id.is_some() || entry.parent_agent_name.is_some();
            entry.abandoned = crate::agent_prune::is_abandoned(
                entry.claim_count,
                entry.paused,
                entry.pinned,
                has_chat,
                has_review,
                entry.session_id.is_none(),
                has_parent,
                entry.last_seen,
                prune_after_hours,
                ephemeral_prune_after_hours,
                subagent_prune_after_hours,
                now,
            );
            // A persistent agent is never abandoned section material, and a
            // failed latest launch must stay visible with no toggle hiding
            // the card that carries the failure.
            if entry.persistent || entry.launch_status.as_deref() == Some("failed") {
                entry.abandoned = false;
                entry.abandoned_reason = None;
            }
            if entry.abandoned {
                let idle_hours = entry
                    .last_seen
                    .map(|at| (now - at).num_hours().max(0))
                    .unwrap_or(0);
                let window_note = if has_parent && subagent_prune_after_hours > 0 {
                    format!(" (subagent {subagent_prune_after_hours}h window)")
                } else if entry.session_id.is_none() {
                    if ephemeral_prune_after_hours > 0 {
                        " (ephemeral sessionless)".to_string()
                    } else {
                        " (sessionless)".to_string()
                    }
                } else {
                    String::new()
                };
                entry.abandoned_reason = Some(format!(
                    "no claims, chat or reviews; idle {idle_hours}h{window_note}"
                ));
            }
            // Budget visibility: per-agent usage is `exclusive_count`, and the
            // orchestrator roll-up counts the whole tree this name belongs to.
            entry.exclusive_limit = limits.per_agent;
            entry.orchestrator_exclusive_count = usage.tree_count(&entry.agent_name);
            entry.orchestrator_exclusive_limit = limits.per_orchestrator;
            entry
        })
        .collect();
    // Resolve the displayed orchestrator after the union is built: the
    // explicit parent name wins, then the agent registered on the parent
    // session id. An unresolvable name or unregistered parent keeps only the
    // raw link, so the UI can show it instead of dropping the edge. This never
    // participates in sorting.
    if agent.is_some() {
        for entry in &mut roster {
            resolve_orchestrator_targeted(db, entry).await?;
        }
    } else {
        let by_session: HashMap<String, String> = roster
            .iter()
            .filter_map(|entry| {
                entry
                    .session_id
                    .as_ref()
                    .map(|session| (session.clone(), entry.agent_name.clone()))
            })
            .collect();
        let by_name: HashMap<String, Option<String>> = roster
            .iter()
            .map(|entry| (entry.agent_name.to_lowercase(), entry.session_id.clone()))
            .collect();
        for entry in &mut roster {
            if let Some(parent) = entry
                .parent_agent_name
                .as_deref()
                .map(str::trim)
                .filter(|parent| !parent.is_empty())
                .map(str::to_lowercase)
            {
                if let Some(session) = by_name.get(&parent) {
                    if parent != entry.agent_name {
                        entry.orchestrator = Some(parent);
                        entry.orchestrator_session_id = session.clone();
                        continue;
                    }
                }
            }
            if let Some(parent) = entry.parent_session_id.clone() {
                if let Some(orchestrator) = by_session.get(&parent) {
                    if orchestrator != &entry.agent_name {
                        entry.orchestrator = Some(orchestrator.clone());
                        entry.orchestrator_session_id = Some(parent);
                    }
                }
            }
        }
    }

    // Heartbeats flip live/stale constantly. Live names sort first because the
    // default view hides stale cards; within a group the order stays stable on
    // claim counts and name, with paused names last.
    roster.sort_by(|a, b| {
        let rank = |e: &AgentRosterEntry| {
            if e.paused {
                2
            } else if e.live {
                0
            } else {
                1
            }
        };
        rank(a)
            .cmp(&rank(b))
            .then_with(|| b.exclusive_count.cmp(&a.exclusive_count))
            .then_with(|| a.agent_name.cmp(&b.agent_name))
    });
    Ok(roster)
}

/// Session id (if any) for a roster-visible agent name, without building the
/// whole roster. `None` means the name is not on the roster; `Some(None)` means
/// it is present via a claim, profile, dispatch or launch with no session row.
async fn roster_name_session(db: &SqlitePool, name: &str) -> AppResult<Option<Option<String>>> {
    let session: Option<Option<String>> = sqlx::query_scalar(
        "SELECT session_id FROM agent_sessions
          WHERE lower(agent_name) = lower(?1)
          ORDER BY last_seen DESC, agent_name ASC
          LIMIT 1",
    )
    .bind(name)
    .fetch_optional(db)
    .await?;
    if let Some(session_id) = session {
        return Ok(Some(session_id));
    }
    let exists: Option<i64> = sqlx::query_scalar(
        "SELECT 1 FROM (
            SELECT 1 FROM agent_claims WHERE lower(agent_name) = lower(?1)
            UNION ALL
            SELECT 1 FROM agent_profiles WHERE lower(agent_name) = lower(?1)
            UNION ALL
            SELECT 1 FROM issue_dispatches
             WHERE status = 'active' AND lower(agent_name) = lower(?1)
            UNION ALL
            SELECT 1 FROM agent_launches WHERE lower(agent_name) = lower(?1)
         ) LIMIT 1",
    )
    .bind(name)
    .fetch_optional(db)
    .await?;
    Ok(exists.map(|_| None))
}

/// Resolve one roster entry's orchestrator with targeted lookups, matching
/// the full-roster resolution rules without loading other entries.
async fn resolve_orchestrator_targeted(
    db: &SqlitePool,
    entry: &mut AgentRosterEntry,
) -> AppResult<()> {
    if let Some(parent) = entry
        .parent_agent_name
        .as_deref()
        .map(str::trim)
        .filter(|parent| !parent.is_empty())
        .map(str::to_lowercase)
    {
        if parent != entry.agent_name {
            if let Some(session) = roster_name_session(db, &parent).await? {
                entry.orchestrator = Some(parent);
                entry.orchestrator_session_id = session;
                return Ok(());
            }
        }
    }
    if let Some(parent) = entry.parent_session_id.clone() {
        if let Some(orchestrator) = agent_name_for_session(db, &parent)
            .await?
            .map(|name| name.to_lowercase())
        {
            if orchestrator != entry.agent_name {
                entry.orchestrator = Some(orchestrator);
                entry.orchestrator_session_id = Some(parent);
            }
        }
    }
    Ok(())
}

pub async fn roster_entry(
    db: &SqlitePool,
    name: &str,
    limits: &ClaimLimits,
) -> AppResult<Option<AgentRosterEntry>> {
    let name = names::normalize(name);
    Ok(agent_roster_filtered(
        db,
        limits,
        AGENT_ABANDONED_AFTER_HOURS,
        AGENT_EPHEMERAL_AFTER_HOURS,
        AGENT_SUBAGENT_AFTER_HOURS,
        Some(&name),
    )
    .await?
    .into_iter()
    .next())
}

/// Append a claim lifecycle row to the issue's activity timeline. Heartbeats
/// that change nothing are not logged, so this stays readable.
///
/// Generic over the executor so a release inside a write transaction can log
/// in that same transaction instead of after the commit.
pub async fn log_claim_event<'e, E>(
    db: E,
    issue_id: i64,
    field: &str,
    old_value: Option<&str>,
    new_value: Option<&str>,
    actor_id: Option<i64>,
) -> AppResult<()>
where
    E: sqlx::Executor<'e, Database = sqlx::Sqlite>,
{
    sqlx::query(
        "INSERT INTO sync_log (issue_id, field, old_value, new_value, source, actor_id, at)
         VALUES (?1, ?2, ?3, ?4, 'breadboard', ?5, ?6)",
    )
    .bind(issue_id)
    .bind(field)
    .bind(old_value)
    .bind(new_value)
    .bind(actor_id)
    .bind(now_rfc3339())
    .execute(db)
    .await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// chat
// ---------------------------------------------------------------------------

use breadboard_core::{ChatAuthorKind, ChatMessage, ChatPushKind, ChatRoom, ChatRoomKind};

pub fn agent_member(name: &str) -> String {
    format!("agent:{}", name.trim().to_lowercase())
}

pub fn human_member(login: &str) -> String {
    format!("human:{}", login.trim().to_lowercase())
}

#[derive(FromRow)]
struct ChatRoomRow {
    id: i64,
    kind: String,
    name: Option<String>,
    description: Option<String>,
    project_id: Option<i64>,
}

#[derive(FromRow)]
struct ChatMessageRow {
    id: i64,
    room_id: i64,
    author_member: String,
    author_display: String,
    author_kind: String,
    body: String,
    created_at: String,
    message_kind: String,
}

impl From<ChatMessageRow> for ChatMessage {
    fn from(r: ChatMessageRow) -> Self {
        ChatMessage {
            id: r.id,
            room_id: r.room_id,
            author_member: r.author_member,
            author_display: r.author_display,
            author_kind: ChatAuthorKind::parse(&r.author_kind).unwrap_or(ChatAuthorKind::Human),
            message_kind: breadboard_core::ChatMessageKind::parse(&r.message_kind)
                .unwrap_or_default(),
            body: r.body,
            attachments: Vec::new(),
            created_at: parse_ts(&r.created_at),
        }
    }
}

#[derive(FromRow)]
struct ChatUploadRow {
    id: i64,
    filename: String,
    mime: String,
    size: i64,
}

#[derive(FromRow)]
struct ChatUploadJoinRow {
    message_id: i64,
    id: i64,
    filename: String,
    mime: String,
    size: i64,
}

impl From<ChatUploadRow> for breadboard_core::ChatUpload {
    fn from(r: ChatUploadRow) -> Self {
        breadboard_core::ChatUpload {
            id: r.id,
            filename: r.filename,
            mime: r.mime,
            size: r.size,
        }
    }
}

/// Attachments for a set of messages, in one query.
async fn attachments_for(
    db: &SqlitePool,
    message_ids: &[i64],
) -> AppResult<std::collections::HashMap<i64, Vec<breadboard_core::ChatUpload>>> {
    let mut out: std::collections::HashMap<i64, Vec<breadboard_core::ChatUpload>> =
        std::collections::HashMap::new();
    if message_ids.is_empty() {
        return Ok(out);
    }
    let mut qb = sqlx::QueryBuilder::<sqlx::Sqlite>::new(
        "SELECT message_id, id, filename, mime, size FROM chat_uploads WHERE message_id IN (",
    );
    let mut sep = qb.separated(", ");
    for id in message_ids {
        sep.push_bind(id);
    }
    qb.push(") ORDER BY id");
    let rows: Vec<ChatUploadJoinRow> = qb.build_query_as().fetch_all(db).await?;
    for row in rows {
        let message_id = row.message_id;
        out.entry(message_id).or_default().push(
            ChatUploadRow {
                id: row.id,
                filename: row.filename,
                mime: row.mime,
                size: row.size,
            }
            .into(),
        );
    }
    Ok(out)
}

async fn hydrate_messages(
    db: &SqlitePool,
    rows: Vec<ChatMessageRow>,
) -> AppResult<Vec<ChatMessage>> {
    let ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
    let mut attachments = attachments_for(db, &ids).await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            let mut message: ChatMessage = row.into();
            message.attachments = attachments.remove(&message.id).unwrap_or_default();
            message
        })
        .collect())
}

const CHAT_ROOM_COLS: &str = "id, kind, name, description, project_id";

async fn chat_members(db: &SqlitePool, room_id: i64) -> AppResult<Vec<String>> {
    Ok(sqlx::query_scalar(
        "SELECT member FROM chat_room_members WHERE room_id = ?1 ORDER BY member",
    )
    .bind(room_id)
    .fetch_all(db)
    .await?)
}

/// All people on every project served by a room, deduplicated and sorted.
pub async fn room_people(db: &SqlitePool, room_id: i64) -> AppResult<Vec<(i64, String)>> {
    Ok(sqlx::query_as(
        "SELECT DISTINCT u.id, u.login FROM users u
          JOIN (
                SELECT project_id FROM chat_room_projects WHERE room_id = ?1
                UNION
                SELECT project_id FROM chat_rooms WHERE id = ?1 AND project_id IS NOT NULL
          ) rp
          JOIN projects p ON p.id = rp.project_id
          WHERE p.owner_id = u.id
             OR EXISTS (SELECT 1 FROM project_shares s
                         WHERE s.project_id = p.id AND s.user_id = u.id)
          ORDER BY u.login",
    )
    .bind(room_id)
    .fetch_all(db)
    .await?)
}

async fn hydrate_room(
    db: &SqlitePool,
    row: ChatRoomRow,
    reader: Option<&str>,
) -> AppResult<ChatRoom> {
    let project_ids = room_project_ids(db, row.id).await?;
    let (members, description) = if project_ids.is_empty() {
        (chat_members(db, row.id).await?, row.description)
    } else {
        let names: Vec<String> = sqlx::query_scalar(
            "SELECT name FROM projects WHERE id IN (
                 SELECT project_id FROM chat_room_projects WHERE room_id = ?1
                 UNION SELECT project_id FROM chat_rooms WHERE id = ?1 AND project_id IS NOT NULL
             ) ORDER BY id",
        )
        .bind(row.id)
        .fetch_all(db)
        .await?;
        let description = if names.len() <= 1 {
            names
                .first()
                .map(|name| format!("Everyone on the {name} project"))
        } else {
            Some(format!("Everyone on {} merged projects", names.len()))
        };
        (
            room_people(db, row.id)
                .await?
                .into_iter()
                .map(|(_, login)| human_member(&login))
                .collect(),
            description,
        )
    };
    let unread = match reader {
        Some(member) => chat_unread(db, row.id, member).await?,
        None => 0,
    };
    let last: Option<ChatMessageRow> = sqlx::query_as(
        "SELECT id, room_id, author_member, author_display, author_kind, body, created_at, message_kind
           FROM chat_messages
          WHERE room_id = ?1 AND deleted_at IS NULL AND compacted_at IS NULL
          ORDER BY id DESC LIMIT 1",
    )
    .bind(row.id)
    .fetch_optional(db)
    .await?;
    let last_message = match last {
        Some(row) => hydrate_messages(db, vec![row]).await?.pop(),
        None => None,
    };
    Ok(ChatRoom {
        id: row.id,
        kind: ChatRoomKind::parse(&row.kind).unwrap_or(ChatRoomKind::Room),
        name: row.name,
        description,
        project_id: row.project_id,
        project_ids,
        members,
        unread,
        last_message,
    })
}

/// All shared rooms, plus DMs the viewer belongs to. `viewer = None` (a
/// human) sees everything, including every DM.
pub async fn chat_rooms(
    db: &SqlitePool,
    viewer: Option<&str>,
    reader: Option<&str>,
) -> AppResult<Vec<ChatRoom>> {
    let rows: Vec<ChatRoomRow> = sqlx::query_as(&format!(
        "SELECT {CHAT_ROOM_COLS} FROM chat_rooms ORDER BY kind, name, id"
    ))
    .fetch_all(db)
    .await?;
    let mut out = Vec::new();
    for row in rows {
        if let Some(viewer) = viewer {
            if row.kind == ChatRoomKind::Dm.as_str() {
                let is_member: i64 = sqlx::query_scalar(
                    "SELECT COUNT(*) FROM chat_room_members WHERE room_id = ?1 AND member = ?2",
                )
                .bind(row.id)
                .bind(viewer)
                .fetch_one(db)
                .await?;
                if is_member == 0 {
                    continue;
                }
            }
        }
        out.push(hydrate_room(db, row, reader).await?);
    }
    Ok(out)
}

pub async fn get_chat_room(db: &SqlitePool, id: i64) -> AppResult<ChatRoom> {
    let row: ChatRoomRow = sqlx::query_as(&format!(
        "SELECT {CHAT_ROOM_COLS} FROM chat_rooms WHERE id = ?1"
    ))
    .bind(id)
    .fetch_optional(db)
    .await?
    .ok_or(AppError::NotFound)?;
    hydrate_room(db, row, None).await
}

pub async fn chat_room_by_name(db: &SqlitePool, name: &str) -> AppResult<Option<ChatRoom>> {
    let row: Option<ChatRoomRow> = sqlx::query_as(&format!(
        "SELECT {CHAT_ROOM_COLS} FROM chat_rooms WHERE name = ?1 AND kind = 'room'"
    ))
    .bind(name)
    .fetch_optional(db)
    .await?;
    match row {
        Some(row) => Ok(Some(hydrate_room(db, row, None).await?)),
        None => Ok(None),
    }
}

pub async fn delete_chat_room(db: &SqlitePool, id: i64) -> AppResult<Option<Vec<String>>> {
    let mut tx = crate::db::begin_write(db).await?;
    let paths: Vec<String> = sqlx::query_scalar(
        "SELECT cu.path FROM chat_uploads cu
           JOIN chat_messages m ON m.id = cu.message_id
          WHERE m.room_id = ?1",
    )
    .bind(id)
    .fetch_all(&mut *tx)
    .await?;
    let changed = sqlx::query("DELETE FROM chat_rooms WHERE id = ?1")
        .bind(id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    if changed == 0 {
        return Ok(None);
    }
    tx.commit().await?;
    Ok(Some(paths))
}

pub async fn create_chat_room(
    db: &SqlitePool,
    name: &str,
    description: Option<&str>,
) -> AppResult<ChatRoom> {
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO chat_rooms (kind, name, description, created_at)
         VALUES ('room', ?1, ?2, ?3) RETURNING id",
    )
    .bind(name)
    .bind(description)
    .bind(now_rfc3339())
    .fetch_one(db)
    .await
    .map_err(|e| match e {
        sqlx::Error::Database(dbe) if dbe.is_unique_violation() => {
            AppError::Conflict(format!("room `{name}` already exists"))
        }
        other => AppError::Db(other),
    })?;
    get_chat_room(db, id).await
}

/// A project's owner and everyone it is shared with. Public visibility does not
/// count: it grants reading the board, not joining the conversation.
pub async fn project_people(db: &SqlitePool, project_id: i64) -> AppResult<Vec<(i64, String)>> {
    Ok(sqlx::query_as(
        "SELECT u.id, u.login FROM users u JOIN projects p ON p.id = ?1
          WHERE p.owner_id = u.id
             OR EXISTS (SELECT 1 FROM project_shares s
                         WHERE s.project_id = p.id AND s.user_id = u.id)
          ORDER BY u.login",
    )
    .bind(project_id)
    .fetch_all(db)
    .await?)
}

/// All projects a room serves: the merged set plus its primary project.
pub async fn room_project_ids(db: &SqlitePool, room_id: i64) -> AppResult<Vec<i64>> {
    Ok(sqlx::query_scalar(
        "SELECT project_id FROM chat_room_projects WHERE room_id = ?1
         UNION
         SELECT project_id FROM chat_rooms WHERE id = ?1 AND project_id IS NOT NULL
         ORDER BY 1",
    )
    .bind(room_id)
    .fetch_all(db)
    .await?)
}

/// Whether `user_id` is the owner or a share member of any project a room
/// serves. Rooms without a project are not checked here.
pub async fn room_allows_user(db: &SqlitePool, room_id: i64, user_id: i64) -> AppResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (
            SELECT 1 FROM (
                SELECT project_id FROM chat_room_projects WHERE room_id = ?1
                UNION SELECT project_id FROM chat_rooms WHERE id = ?1 AND project_id IS NOT NULL
            ) rp JOIN projects p ON p.id = rp.project_id
             WHERE p.owner_id = ?2
                OR EXISTS (SELECT 1 FROM project_shares s
                            WHERE s.project_id = p.id AND s.user_id = ?2))",
    )
    .bind(room_id)
    .bind(user_id)
    .fetch_one(db)
    .await?)
}

/// The project's channel, created on first use and named after its key.
pub async fn ensure_project_channel(db: &SqlitePool, project_id: i64) -> AppResult<ChatRoom> {
    let mut tx = crate::db::begin_write(db).await?;
    let existing: Option<i64> = sqlx::query_scalar(
        "SELECT room_id FROM chat_room_projects WHERE project_id = ?1",
    )
    .bind(project_id)
    .fetch_optional(&mut *tx)
    .await?;
    let id = match existing {
        Some(id) => {
            sqlx::query(
                "INSERT OR IGNORE INTO chat_room_projects (room_id, project_id) VALUES (?1, ?2)",
            )
            .bind(id)
            .bind(project_id)
            .execute(&mut *tx)
            .await?;
            id
        }
        None => {
            let key: String = sqlx::query_scalar("SELECT key FROM projects WHERE id = ?1")
                .bind(project_id)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or(AppError::NotFound)?;
            let mut name = key.to_lowercase();
            let taken: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM chat_rooms WHERE kind = 'room' AND name = ?1)",
            )
            .bind(&name)
            .fetch_one(&mut *tx)
            .await?;
            // Room names people choose never contain an underscore, so this
            // cannot clash with one.
            if taken {
                name = format!("{name}_project_{project_id}");
            }
            let id: i64 = sqlx::query_scalar(
                "INSERT INTO chat_rooms (kind, name, project_id, created_at)
                 VALUES ('room', ?1, ?2, ?3) RETURNING id",
            )
            .bind(&name)
            .bind(project_id)
            .bind(now_rfc3339())
            .fetch_one(&mut *tx)
            .await?;
            sqlx::query(
                "INSERT OR IGNORE INTO chat_room_projects (room_id, project_id) VALUES (?1, ?2)",
            )
            .bind(id)
            .bind(project_id)
            .execute(&mut *tx)
            .await?;
            id
        }
    };
    tx.commit().await?;
    get_chat_room(db, id).await
}

/// Merge one or more project channels into `target_room_id`. Messages,
/// read cursors, push subscriptions and pushes move to the target; the source
/// rooms are removed and their projects are served by the target from then on.
pub async fn merge_project_channels(
    db: &SqlitePool,
    target_room_id: i64,
    source_room_ids: &[i64],
    name: Option<&str>,
    description: Option<&str>,
) -> AppResult<ChatRoom> {
    if source_room_ids.is_empty() {
        return Err(AppError::BadRequest(
            "choose at least one channel to merge".into(),
        ));
    }
    let mut sources: Vec<i64> = source_room_ids.to_vec();
    sources.sort_unstable();
    sources.dedup();
    if sources.contains(&target_room_id) {
        return Err(AppError::BadRequest(
            "a channel cannot be merged into itself".into(),
        ));
    }

    let mut tx = crate::db::begin_write(db).await?;
    let target: Option<(String, Option<i64>, Option<String>)> =
        sqlx::query_as("SELECT kind, project_id, name FROM chat_rooms WHERE id = ?1")
            .bind(target_room_id)
            .fetch_optional(&mut *tx)
            .await?;
    let (target_kind, target_primary, target_name) = target.ok_or(AppError::NotFound)?;
    if target_kind != "room" {
        return Err(AppError::BadRequest(
            "direct messages cannot be merged".into(),
        ));
    }
    if target_name.as_deref() == Some("lobby") {
        return Err(AppError::BadRequest(
            "the lobby cannot be merged into".into(),
        ));
    }

    let mut project_ids: Vec<i64> =
        sqlx::query_scalar("SELECT project_id FROM chat_room_projects WHERE room_id = ?1")
            .bind(target_room_id)
            .fetch_all(&mut *tx)
            .await?;
    if let Some(primary) = target_primary {
        project_ids.push(primary);
    }

    for source_id in &sources {
        let source: Option<(String, Option<i64>)> =
            sqlx::query_as("SELECT kind, project_id FROM chat_rooms WHERE id = ?1")
                .bind(source_id)
                .fetch_optional(&mut *tx)
                .await?;
        let (source_kind, source_primary) = source.ok_or(AppError::NotFound)?;
        if source_kind != "room" {
            return Err(AppError::BadRequest(
                "only shared channels can be merged".into(),
            ));
        }
        let mut source_projects: Vec<i64> =
            sqlx::query_scalar("SELECT project_id FROM chat_room_projects WHERE room_id = ?1")
                .bind(source_id)
                .fetch_all(&mut *tx)
                .await?;
        if let Some(primary) = source_primary {
            source_projects.push(primary);
        }
        source_projects.sort_unstable();
        source_projects.dedup();
        if source_projects.is_empty() {
            return Err(AppError::BadRequest(
                "only project channels can be merged".into(),
            ));
        }
        move_room_data_tx(&mut tx, *source_id, target_room_id).await?;
        sqlx::query("DELETE FROM chat_rooms WHERE id = ?1")
            .bind(source_id)
            .execute(&mut *tx)
            .await?;
        project_ids.extend(source_projects);
    }

    project_ids.sort_unstable();
    project_ids.dedup();
    for project_id in &project_ids {
        sqlx::query(
            "INSERT OR IGNORE INTO chat_room_projects (room_id, project_id) VALUES (?1, ?2)",
        )
        .bind(target_room_id)
        .bind(project_id)
        .execute(&mut *tx)
        .await?;
    }
    if target_primary.is_none() {
        if let Some(first) = project_ids.first() {
            sqlx::query("UPDATE chat_rooms SET project_id = ?1 WHERE id = ?2")
                .bind(first)
                .bind(target_room_id)
                .execute(&mut *tx)
                .await?;
        }
    }
    if let Some(name) = name {
        sqlx::query("UPDATE chat_rooms SET name = ?1 WHERE id = ?2")
            .bind(name)
            .bind(target_room_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| match e {
                sqlx::Error::Database(dbe) if dbe.is_unique_violation() => {
                    AppError::Conflict(format!("room `{name}` already exists"))
                }
                other => AppError::Db(other),
            })?;
    }
    if let Some(description) = description {
        sqlx::query("UPDATE chat_rooms SET description = ?1 WHERE id = ?2")
            .bind(description)
            .bind(target_room_id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    get_chat_room(db, target_room_id).await
}

/// Agents taking part in a project's channel: they have posted in it, or hold
/// a claim in the project. Limited to agents of people on the project.
pub async fn project_channel_agents(
    db: &SqlitePool,
    room_id: i64,
) -> AppResult<Vec<String>> {
    let people: HashSet<i64> = room_people(db, room_id)
        .await?
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    let names: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT substr(author_member, 7) FROM chat_messages
          WHERE room_id = ?1 AND author_kind = 'agent' AND deleted_at IS NULL
         UNION
         SELECT DISTINCT lower(c.agent_name) FROM agent_claims c
           JOIN issues i ON i.id = c.issue_id WHERE i.project_id IN (
                SELECT project_id FROM chat_room_projects WHERE room_id = ?1
                UNION SELECT project_id FROM chat_rooms WHERE id = ?1 AND project_id IS NOT NULL)",
    )
    .bind(room_id)
    .fetch_all(db)
    .await?;
    let mut out = Vec::new();
    for name in names {
        if agent_owners(db, &name)
            .await?
            .iter()
            .any(|owner| people.contains(owner))
        {
            out.push(name);
        }
    }
    Ok(out)
}

pub async fn chat_unread(db: &SqlitePool, room_id: i64, member: &str) -> AppResult<i64> {
    Ok(sqlx::query_scalar(
        "SELECT COUNT(*) FROM chat_messages
          WHERE room_id = ?1
            AND id > COALESCE(
                (SELECT last_read_message_id FROM chat_reads WHERE room_id = ?1 AND member = ?2), 0)
            AND author_member != ?2
            AND deleted_at IS NULL AND compacted_at IS NULL",
    )
    .bind(room_id)
    .bind(member)
    .fetch_one(db)
    .await?)
}

pub async fn chat_mark_read(
    db: &SqlitePool,
    room_id: i64,
    member: &str,
    message_id: i64,
) -> AppResult<()> {
    if message_id <= 0 {
        return Ok(());
    }
    sqlx::query(
        "INSERT INTO chat_reads (room_id, member, last_read_message_id, updated_at)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(room_id, member) DO UPDATE SET
            last_read_message_id = MAX(chat_reads.last_read_message_id, excluded.last_read_message_id),
            updated_at = excluded.updated_at",
    )
    .bind(room_id)
    .bind(member)
    .bind(message_id)
    .bind(now_rfc3339())
    .execute(db)
    .await?;
    Ok(())
}

pub async fn set_chat_push_sub(
    db: &SqlitePool,
    user_id: i64,
    member: &str,
    room_id: i64,
    enabled: bool,
) -> AppResult<()> {
    if enabled {
        sqlx::query(
            "INSERT OR IGNORE INTO chat_push_subs (user_id, member, room_id, created_at)
             VALUES (?1, ?2, ?3, ?4)",
        )
        .bind(user_id)
        .bind(member)
        .bind(room_id)
        .bind(now_rfc3339())
        .execute(db)
        .await?;
    } else {
        sqlx::query(
            "DELETE FROM chat_push_subs WHERE user_id = ?1 AND member = ?2 AND room_id = ?3",
        )
        .bind(user_id)
        .bind(member)
        .bind(room_id)
        .execute(db)
        .await?;
    }
    Ok(())
}

pub async fn chat_push_subs(db: &SqlitePool, user_id: i64, member: &str) -> AppResult<Vec<i64>> {
    Ok(sqlx::query_scalar(
        "SELECT room_id FROM chat_push_subs WHERE user_id = ?1 AND member = ?2 ORDER BY room_id",
    )
    .bind(user_id)
    .bind(member)
    .fetch_all(db)
    .await?)
}

/// Owners of an agent name (it may exist via a profile, claims, or both).
async fn agent_owners(db: &SqlitePool, agent_name: &str) -> AppResult<Vec<i64>> {
    let name = agent_name.trim().to_lowercase();
    Ok(sqlx::query_scalar(
        "SELECT DISTINCT user_id FROM (
            SELECT user_id FROM agent_profiles WHERE agent_name = ?1
            UNION
            SELECT claimed_by AS user_id FROM agent_claims WHERE lower(agent_name) = ?1
            UNION
            SELECT user_id FROM agent_sessions WHERE agent_name = ?1 AND user_id IS NOT NULL
         ) ORDER BY user_id",
    )
    .bind(&name)
    .fetch_all(db)
    .await?)
}

fn push_priority(kind: ChatPushKind) -> i64 {
    match kind {
        ChatPushKind::Ping => 3,
        ChatPushKind::Dm => 2,
        ChatPushKind::Room => 1,
    }
}

fn add_recipient(
    out: &mut std::collections::HashMap<String, (i64, ChatPushKind)>,
    allowed: Option<&HashSet<i64>>,
    member: String,
    user_id: i64,
    kind: ChatPushKind,
) {
    if allowed.is_some_and(|users| !users.contains(&user_id)) {
        return;
    }
    match out.get(&member) {
        Some((_, existing)) if push_priority(*existing) >= push_priority(kind) => {}
        _ => {
            out.insert(member, (user_id, kind));
        }
    }
}

fn mentions(body: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current: Option<String> = None;
    for ch in body.chars() {
        if ch == '@' {
            current = Some(String::new());
        } else if let Some(buf) = current.as_mut() {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                buf.push(ch.to_ascii_lowercase());
            } else {
                let token = std::mem::take(buf);
                if !token.is_empty() {
                    out.push(token);
                }
                current = None;
            }
        }
    }
    if let Some(token) = current {
        if !token.is_empty() {
            out.push(token);
        }
    }
    out.dedup();
    out
}

/// Build the push inbox for a freshly posted message.
///
/// `everyone_active_minutes` scopes the `@everyone` fanout: an agent is pinged
/// only when its session heartbeat is inside that window or it is pinned.
/// `0` restores the old ping-every-known-agent behaviour. Humans are always
/// pinged, and ordinary room subscriptions are unaffected.
pub async fn create_chat_pushes(
    db: &SqlitePool,
    room: &ChatRoom,
    message: &ChatMessage,
    author_member: &str,
    everyone_active_minutes: u64,
) -> AppResult<()> {
    let mut want: std::collections::HashMap<String, (i64, ChatPushKind)> =
        std::collections::HashMap::new();

    // A push carries the message text, so it only goes to people who can open
    // the room: the project's people for a channel, the instance owner for any
    // other shared room. DMs are limited to their members below.
    let users: Option<HashSet<i64>> = match (room.kind, room.project_id) {
        (ChatRoomKind::Dm, _) => None,
        (ChatRoomKind::Room, Some(_)) => Some(
            room_people(db, room.id)
                .await?
                .into_iter()
                .map(|(id, _)| id)
                .collect(),
        ),
        (ChatRoomKind::Room, None) => Some(
            sqlx::query_scalar::<_, Option<i64>>("SELECT MIN(id) FROM users")
                .fetch_one(db)
                .await?
                .into_iter()
                .collect(),
        ),
    };
    let allowed = users.as_ref();

    if room.kind == ChatRoomKind::Dm {
        for member in &room.members {
            if member == author_member {
                continue;
            }
            if let Some(agent) = member.strip_prefix("agent:") {
                for owner in agent_owners(db, agent).await? {
                    add_recipient(&mut want, allowed, member.clone(), owner, ChatPushKind::Dm);
                }
            } else if let Some(login) = member.strip_prefix("human:") {
                if let Some(id) = find_user_by_login(db, login).await? {
                    add_recipient(&mut want, allowed, member.clone(), id, ChatPushKind::Dm);
                }
            }
        }
    } else {
        let subs: Vec<(i64, String)> =
            sqlx::query_as("SELECT user_id, member FROM chat_push_subs WHERE room_id = ?1")
                .bind(room.id)
                .fetch_all(db)
                .await?;
        for (user_id, member) in subs {
            if member != author_member {
                add_recipient(&mut want, allowed, member, user_id, ChatPushKind::Room);
            }
        }

        // @everyone is a room-wide ping. With the active window on, only
        // agents whose session heartbeat is inside it (or that are pinned)
        // are pinged: an idle agent still reads the message from history when
        // it wakes, so this is a delivery change, not data loss. Humans are
        // always pinged, and 0 restores the old every-known-agent fanout.
        if mentions(&message.body)
            .iter()
            .any(|token| token == "everyone")
        {
            let agents: Vec<(i64, String)> = if everyone_active_minutes == 0 {
                sqlx::query_as(
                    "SELECT DISTINCT user_id, lower(agent_name) FROM (
                        SELECT user_id, agent_name FROM agent_profiles
                        UNION
                        SELECT claimed_by AS user_id, lower(agent_name) AS agent_name FROM agent_claims
                        UNION
                        SELECT user_id, agent_name FROM agent_sessions WHERE user_id IS NOT NULL
                     )",
                )
                .fetch_all(db)
                .await?
            } else {
                let cutoff = crate::timestamps::format(
                    Utc::now() - chrono::Duration::minutes(everyone_active_minutes as i64),
                );
                sqlx::query_as(
                    "SELECT DISTINCT user_id, agent_name FROM (
                        SELECT user_id, lower(agent_name) AS agent_name FROM agent_profiles
                        UNION
                        SELECT claimed_by AS user_id, lower(agent_name) AS agent_name FROM agent_claims
                        UNION
                        SELECT user_id, lower(agent_name) AS agent_name FROM agent_sessions
                         WHERE user_id IS NOT NULL
                     ) known
                     WHERE EXISTS (
                        SELECT 1 FROM agent_sessions s
                         WHERE lower(s.agent_name) = known.agent_name
                           AND (s.pinned = 1 OR julianday(s.last_seen) >= julianday(?1))
                     )",
                )
                .bind(cutoff)
                .fetch_all(db)
                .await?
            };
            for (user_id, agent_name) in agents {
                let member = agent_member(&agent_name);
                if member != author_member {
                    add_recipient(&mut want, allowed, member, user_id, ChatPushKind::Ping);
                }
            }
            let humans: Vec<(i64, String)> = sqlx::query_as("SELECT id, login FROM users")
                .fetch_all(db)
                .await?;
            for (user_id, login) in humans {
                let member = human_member(&login);
                if member != author_member {
                    add_recipient(&mut want, allowed, member, user_id, ChatPushKind::Ping);
                }
            }
        }
    }

    // Direct mentions only fan out in shared rooms. In a DM every member is
    // already pushed with the message, and a mention must never leak DM
    // content to a non-member.
    if room.kind != ChatRoomKind::Dm {
        for token in mentions(&message.body) {
            let agents: Vec<(i64, String)> = sqlx::query_as(
                "SELECT DISTINCT user_id, lower(agent_name) FROM (
                    SELECT user_id, agent_name FROM agent_profiles
                     WHERE replace(lower(agent_name), ' ', '-') = ?1
                    UNION
                    SELECT claimed_by AS user_id, lower(agent_name) AS agent_name FROM agent_claims
                     WHERE replace(lower(agent_name), ' ', '-') = ?1
                    UNION
                    SELECT user_id, agent_name FROM agent_sessions
                     WHERE user_id IS NOT NULL AND replace(lower(agent_name), ' ', '-') = ?1
                 )",
            )
            .bind(&token)
            .fetch_all(db)
            .await?;
            for (user_id, agent_name) in agents {
                let member = agent_member(&agent_name);
                if member != author_member {
                    add_recipient(&mut want, allowed, member, user_id, ChatPushKind::Ping);
                }
            }
            if let Some(user_id) = find_user_by_login(db, &token).await? {
                let member = human_member(&token);
                if member != author_member {
                    add_recipient(&mut want, allowed, member, user_id, ChatPushKind::Ping);
                }
            }
        }
    }

    // Pause stops chat injection waking an agent: never enqueue a push for a
    // paused name, whether it came from a DM, a subscription, @everyone or a
    // direct mention.
    let paused: HashSet<String> =
        sqlx::query_scalar("SELECT agent_name FROM agent_sessions WHERE paused = 1")
            .fetch_all(db)
            .await?
            .into_iter()
            .collect();

    for (member, (user_id, kind)) in want {
        if let Some(agent) = member.strip_prefix("agent:") {
            if paused.contains(agent) {
                continue;
            }
        }
        sqlx::query(
            "INSERT OR IGNORE INTO chat_pushes
                (user_id, member, room_id, message_id, kind, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )
        .bind(user_id)
        .bind(&member)
        .bind(room.id)
        .bind(message.id)
        .bind(kind.as_str())
        .bind(now_rfc3339())
        .execute(db)
        .await?;
    }
    Ok(())
}

/// Pushes waiting for `member`, limited to rooms `user_id` can still open. A
/// push queued before a share was removed must not be readable afterwards.
pub async fn list_chat_pushes(
    db: &SqlitePool,
    user_id: i64,
    member: &str,
    after: i64,
    limit: i64,
) -> AppResult<Vec<breadboard_core::ChatPush>> {
    #[derive(FromRow)]
    struct PushRow {
        id: i64,
        kind: String,
        room_id: i64,
        room_name: Option<String>,
        message_id: i64,
    }
    let rows: Vec<PushRow> = sqlx::query_as(
        "SELECT p.id, p.kind, p.room_id, r.name AS room_name, p.message_id
           FROM chat_pushes p
           JOIN chat_rooms r ON r.id = p.room_id
           JOIN chat_messages m ON m.id = p.message_id
          WHERE p.member = ?1 AND p.id > ?2
            AND m.deleted_at IS NULL AND m.compacted_at IS NULL
            AND NOT EXISTS (
                SELECT 1 FROM agent_sessions s
                 WHERE s.paused = 1 AND p.member = 'agent:' || s.agent_name
            )
            AND (r.kind = 'dm'
              OR (r.project_id IS NULL AND ?4 = (SELECT MIN(id) FROM users))
              OR EXISTS (
                SELECT 1 FROM (
                    SELECT project_id FROM chat_room_projects WHERE room_id = r.id
                    UNION SELECT r.project_id
                ) rp JOIN projects pr ON pr.id = rp.project_id
                 WHERE pr.owner_id = ?4 OR EXISTS (
                    SELECT 1 FROM project_shares s
                     WHERE s.project_id = pr.id AND s.user_id = ?4)))
          ORDER BY p.id ASC LIMIT ?3",
    )
    .bind(member)
    .bind(after)
    .bind(limit)
    .bind(user_id)
    .fetch_all(db)
    .await?;
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<i64> = rows.iter().map(|r| r.message_id).collect();
    let mut qb = sqlx::QueryBuilder::<sqlx::Sqlite>::new(
        "SELECT id, room_id, author_member, author_display, author_kind, body, created_at, message_kind
           FROM chat_messages WHERE id IN (",
    );
    let mut sep = qb.separated(", ");
    for id in &ids {
        sep.push_bind(id);
    }
    qb.push(")");
    let message_rows: Vec<ChatMessageRow> = qb.build_query_as().fetch_all(db).await?;
    let messages = hydrate_messages(db, message_rows).await?;
    let by_id: std::collections::HashMap<i64, ChatMessage> =
        messages.into_iter().map(|m| (m.id, m)).collect();

    Ok(rows
        .into_iter()
        .filter_map(|row| {
            let message = by_id.get(&row.message_id)?.clone();
            Some(breadboard_core::ChatPush {
                id: row.id,
                kind: ChatPushKind::parse(&row.kind).unwrap_or(ChatPushKind::Room),
                room_id: row.room_id,
                room_name: row.room_name,
                message,
            })
        })
        .collect())
}

pub async fn ack_chat_pushes(db: &SqlitePool, member: &str, up_to: i64) -> AppResult<()> {
    sqlx::query("DELETE FROM chat_pushes WHERE member = ?1 AND id <= ?2")
        .bind(member)
        .bind(up_to)
        .execute(db)
        .await?;
    Ok(())
}

pub async fn chat_is_member(db: &SqlitePool, room_id: i64, member: &str) -> AppResult<bool> {
    let n: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM chat_room_members WHERE room_id = ?1 AND member = ?2",
    )
    .bind(room_id)
    .bind(member)
    .fetch_one(db)
    .await?;
    Ok(n > 0)
}

/// Count the chat identity rows a move would touch. DM rooms count once per
/// room even though the member row is part of `members`.
async fn chat_identity_counts_tx(
    tx: &mut sqlx::Transaction<'static, sqlx::Sqlite>,
    member: &str,
) -> AppResult<ChatIdentityCounts> {
    let members: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM chat_room_members WHERE member = ?1")
            .bind(member)
            .fetch_one(&mut **tx)
            .await?;
    let reads: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM chat_reads WHERE member = ?1")
        .bind(member)
        .fetch_one(&mut **tx)
        .await?;
    let pushes: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM chat_pushes WHERE member = ?1")
        .bind(member)
        .fetch_one(&mut **tx)
        .await?;
    let push_subs: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM chat_push_subs WHERE member = ?1")
            .bind(member)
            .fetch_one(&mut **tx)
            .await?;
    let dm_rooms: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)
           FROM chat_rooms r
           JOIN chat_room_members m ON m.room_id = r.id
          WHERE r.kind = 'dm' AND m.member = ?1",
    )
    .bind(member)
    .fetch_one(&mut **tx)
    .await?;
    Ok(ChatIdentityCounts {
        members,
        reads,
        pushes,
        push_subs,
        dm_rooms,
    })
}

/// Merge one DM room into another after a rename or repair would give both the
/// same `dm_key`. Messages keep their ids, authors and displays; membership,
/// read cursors, push subscriptions and pushes move to the destination room so
/// the history stays reachable and no duplicate DM remains.
async fn move_room_data_tx(
    tx: &mut sqlx::Transaction<'static, sqlx::Sqlite>,
    from_id: i64,
    into_id: i64,
) -> AppResult<()> {
    sqlx::query("UPDATE chat_messages SET room_id = ?2 WHERE room_id = ?1")
        .bind(from_id)
        .bind(into_id)
        .execute(&mut **tx)
        .await?;
    sqlx::query(
        "INSERT OR IGNORE INTO chat_room_members (room_id, member)
         SELECT ?2, member FROM chat_room_members WHERE room_id = ?1",
    )
    .bind(from_id)
    .bind(into_id)
    .execute(&mut **tx)
    .await?;
    sqlx::query("DELETE FROM chat_room_members WHERE room_id = ?1")
        .bind(from_id)
        .execute(&mut **tx)
        .await?;
    sqlx::query(
        "INSERT INTO chat_reads (room_id, member, last_read_message_id, updated_at)
         SELECT ?2, member, last_read_message_id, updated_at
           FROM chat_reads WHERE room_id = ?1
         ON CONFLICT(room_id, member) DO UPDATE SET
            last_read_message_id =
                MAX(chat_reads.last_read_message_id, excluded.last_read_message_id),
            updated_at = CASE
                WHEN excluded.updated_at > chat_reads.updated_at THEN excluded.updated_at
                ELSE chat_reads.updated_at
            END",
    )
    .bind(from_id)
    .bind(into_id)
    .execute(&mut **tx)
    .await?;
    sqlx::query("DELETE FROM chat_reads WHERE room_id = ?1")
        .bind(from_id)
        .execute(&mut **tx)
        .await?;
    sqlx::query(
        "INSERT OR IGNORE INTO chat_push_subs (user_id, member, room_id, created_at)
         SELECT user_id, member, ?2, created_at
           FROM chat_push_subs WHERE room_id = ?1",
    )
    .bind(from_id)
    .bind(into_id)
    .execute(&mut **tx)
    .await?;
    sqlx::query("DELETE FROM chat_push_subs WHERE room_id = ?1")
        .bind(from_id)
        .execute(&mut **tx)
        .await?;
    sqlx::query("UPDATE OR IGNORE chat_pushes SET room_id = ?2 WHERE room_id = ?1")
        .bind(from_id)
        .bind(into_id)
        .execute(&mut **tx)
        .await?;
    sqlx::query("DELETE FROM chat_pushes WHERE room_id = ?1")
        .bind(from_id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

async fn merge_dm_room_tx(
    tx: &mut sqlx::Transaction<'static, sqlx::Sqlite>,
    from_id: i64,
    into_id: i64,
) -> AppResult<()> {
    move_room_data_tx(tx, from_id, into_id).await?;
    sqlx::query("DELETE FROM chat_rooms WHERE id = ?1")
        .bind(from_id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Recompute the unique `dm_key` for every DM the old member belongs to. A
/// destination that already uses the new key is merged instead of duplicated.
async fn move_dm_keys_tx(
    tx: &mut sqlx::Transaction<'static, sqlx::Sqlite>,
    old_member: &str,
    new_member: &str,
) -> AppResult<()> {
    let room_ids: Vec<i64> = sqlx::query_scalar(
        "SELECT r.id
           FROM chat_rooms r
           JOIN chat_room_members m ON m.room_id = r.id
          WHERE r.kind = 'dm' AND m.member = ?1
          ORDER BY r.id",
    )
    .bind(old_member)
    .fetch_all(&mut **tx)
    .await?;

    for room_id in room_ids {
        let others: Vec<String> = sqlx::query_scalar(
            "SELECT member FROM chat_room_members
              WHERE room_id = ?1 AND member <> ?2 ORDER BY member",
        )
        .bind(room_id)
        .bind(old_member)
        .fetch_all(&mut **tx)
        .await?;
        // A DM has exactly one other member. Anything else is malformed data;
        // leave its key alone rather than inventing a pair.
        if others.len() != 1 {
            continue;
        }
        let other = &others[0];
        let (a, b) = if new_member <= other.as_str() {
            (new_member, other.as_str())
        } else {
            (other.as_str(), new_member)
        };
        let new_key = format!("{a}|{b}");
        let existing: Option<i64> =
            sqlx::query_scalar("SELECT id FROM chat_rooms WHERE dm_key = ?1 AND id <> ?2")
                .bind(&new_key)
                .bind(room_id)
                .fetch_optional(&mut **tx)
                .await?;
        match existing {
            Some(destination) => merge_dm_room_tx(tx, room_id, destination).await?,
            None => {
                sqlx::query("UPDATE chat_rooms SET dm_key = ?2 WHERE id = ?1")
                    .bind(room_id)
                    .bind(&new_key)
                    .execute(&mut **tx)
                    .await?;
            }
        }
    }
    Ok(())
}

/// Move every chat identity row from one agent name to another inside an
/// existing write transaction. Used by rename and by the repair action so the
/// two paths cannot drift apart.
async fn move_chat_identity_in_tx(
    tx: &mut sqlx::Transaction<'static, sqlx::Sqlite>,
    old_name: &str,
    new_name: &str,
) -> AppResult<ChatIdentityCounts> {
    let old_member = agent_member(old_name);
    let new_member = agent_member(new_name);
    let counts = chat_identity_counts_tx(tx, &old_member).await?;

    move_dm_keys_tx(tx, &old_member, &new_member).await?;

    sqlx::query("UPDATE OR IGNORE chat_room_members SET member = ?2 WHERE member = ?1")
        .bind(&old_member)
        .bind(&new_member)
        .execute(&mut **tx)
        .await?;
    sqlx::query("DELETE FROM chat_room_members WHERE member = ?1")
        .bind(&old_member)
        .execute(&mut **tx)
        .await?;

    sqlx::query(
        "INSERT INTO chat_reads (room_id, member, last_read_message_id, updated_at)
         SELECT room_id, ?2, last_read_message_id, updated_at
           FROM chat_reads WHERE member = ?1
         ON CONFLICT(room_id, member) DO UPDATE SET
            last_read_message_id =
                MAX(chat_reads.last_read_message_id, excluded.last_read_message_id),
            updated_at = CASE
                WHEN excluded.updated_at > chat_reads.updated_at THEN excluded.updated_at
                ELSE chat_reads.updated_at
            END",
    )
    .bind(&old_member)
    .bind(&new_member)
    .execute(&mut **tx)
    .await?;
    sqlx::query("DELETE FROM chat_reads WHERE member = ?1")
        .bind(&old_member)
        .execute(&mut **tx)
        .await?;

    sqlx::query("UPDATE OR IGNORE chat_pushes SET member = ?2 WHERE member = ?1")
        .bind(&old_member)
        .bind(&new_member)
        .execute(&mut **tx)
        .await?;
    sqlx::query("DELETE FROM chat_pushes WHERE member = ?1")
        .bind(&old_member)
        .execute(&mut **tx)
        .await?;

    sqlx::query("UPDATE OR IGNORE chat_push_subs SET member = ?2 WHERE member = ?1")
        .bind(&old_member)
        .bind(&new_member)
        .execute(&mut **tx)
        .await?;
    sqlx::query("DELETE FROM chat_push_subs WHERE member = ?1")
        .bind(&old_member)
        .execute(&mut **tx)
        .await?;

    Ok(counts)
}

/// Repair chat identity for an agent that was renamed before rename migrated
/// the chat tables. Refused while the old name has a live session; a stale
/// session row does not block because the work is already attributed
/// elsewhere. `dry_run` returns the same counts without writing.
pub async fn repair_chat_identity(
    db: &SqlitePool,
    old_raw: &str,
    new_raw: &str,
    dry_run: bool,
) -> AppResult<ChatIdentityRepair> {
    let old_name = names::normalize(old_raw);
    let new_name = names::normalize(new_raw);
    validate_agent_name(&old_name)?;
    validate_agent_name(&new_name)?;
    if old_name == new_name {
        return Err(AppError::bad_request(
            "old_name and new_name must be different",
        ));
    }

    let mut tx = crate::db::begin_write(db).await?;
    let last_seen: Option<String> =
        sqlx::query_scalar("SELECT last_seen FROM agent_sessions WHERE agent_name = ?1")
            .bind(&old_name)
            .fetch_optional(&mut *tx)
            .await?;
    if let Some(last_seen) = last_seen {
        if (Utc::now() - parse_ts(&last_seen)).num_seconds() < AGENT_LIVE_SECS {
            return Err(AppError::Conflict(format!(
                "agent '{old_name}' still has a live session; chat identity can only be \
                 repaired once it is stale"
            )));
        }
    }

    let counts = if dry_run {
        chat_identity_counts_tx(&mut tx, &agent_member(&old_name)).await?
    } else {
        move_chat_identity_in_tx(&mut tx, &old_name, &new_name).await?
    };
    if dry_run {
        tx.rollback().await?;
    } else {
        tx.commit().await?;
    }

    Ok(ChatIdentityRepair {
        old_name,
        new_name,
        dry_run,
        counts,
    })
}

/// Return the DM room for two members, creating it the first time.
pub async fn find_or_create_dm(db: &SqlitePool, a: &str, b: &str) -> AppResult<ChatRoom> {
    let (a, b) = if a <= b { (a, b) } else { (b, a) };
    let key = format!("{a}|{b}");
    if let Some(id) = sqlx::query_scalar::<_, i64>("SELECT id FROM chat_rooms WHERE dm_key = ?1")
        .bind(&key)
        .fetch_optional(db)
        .await?
    {
        return get_chat_room(db, id).await;
    }

    let mut tx = crate::db::begin_write(db).await?;
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO chat_rooms (kind, dm_key, created_at) VALUES ('dm', ?1, ?2) RETURNING id",
    )
    .bind(&key)
    .bind(now_rfc3339())
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| match e {
        sqlx::Error::Database(dbe) if dbe.is_unique_violation() => {
            AppError::Conflict("dm already exists".into())
        }
        other => AppError::Db(other),
    })?;
    for member in [a, b] {
        sqlx::query("INSERT INTO chat_room_members (room_id, member) VALUES (?1, ?2)")
            .bind(id)
            .bind(member)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    get_chat_room(db, id).await
}

pub async fn chat_messages(
    db: &SqlitePool,
    room_id: i64,
    after_id: i64,
    limit: i64,
) -> AppResult<Vec<ChatMessage>> {
    let rows: Vec<ChatMessageRow> = sqlx::query_as(
        "SELECT id, room_id, author_member, author_display, author_kind, body, created_at, message_kind
           FROM chat_messages
          WHERE room_id = ?1 AND id > ?2
            AND deleted_at IS NULL AND compacted_at IS NULL
          ORDER BY id ASC
          LIMIT ?3",
    )
    .bind(room_id)
    .bind(after_id)
    .bind(limit)
    .fetch_all(db)
    .await?;
    hydrate_messages(db, rows).await
}

/// Check project channel access again under the write lock. Every change to a
/// channel's messages calls this first, so a share removed after the caller's
/// own check cannot let one more change through. Other rooms are not affected.
async fn require_channel_access_tx(
    tx: &mut sqlx::Transaction<'static, sqlx::Sqlite>,
    room_id: i64,
    user_id: i64,
) -> AppResult<()> {
    let allowed: bool = sqlx::query_scalar(
        "SELECT NOT EXISTS (
            SELECT 1 FROM chat_rooms r
             WHERE r.id = ?1 AND r.project_id IS NOT NULL
               AND NOT EXISTS (
                 SELECT 1 FROM (
                    SELECT project_id FROM chat_room_projects WHERE room_id = r.id
                    UNION SELECT r.project_id
                 ) rp JOIN projects p ON p.id = rp.project_id
                  WHERE p.owner_id = ?2
                     OR EXISTS (SELECT 1 FROM project_shares s
                                 WHERE s.project_id = p.id AND s.user_id = ?2)))",
    )
    .bind(room_id)
    .bind(user_id)
    .fetch_one(&mut **tx)
    .await?;
    if allowed {
        Ok(())
    } else {
        Err(AppError::Forbidden)
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn post_chat_message(
    db: &SqlitePool,
    room_id: i64,
    author_member: &str,
    author_display: &str,
    author_kind: ChatAuthorKind,
    body: &str,
    uploads: &[i64],
    uploader_user_id: i64,
) -> AppResult<ChatMessage> {
    let mut tx = crate::db::begin_write(db).await?;
    require_channel_access_tx(&mut tx, room_id, uploader_user_id).await?;
    let row: ChatMessageRow = sqlx::query_as(
        "INSERT INTO chat_messages
            (room_id, author_member, author_display, author_kind, body, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         RETURNING id, room_id, author_member, author_display, author_kind, body, created_at, message_kind",
    )
    .bind(room_id)
    .bind(author_member)
    .bind(author_display)
    .bind(author_kind.as_str())
    .bind(body)
    .bind(now_rfc3339())
    .fetch_one(&mut *tx)
    .await?;

    let mut seen = std::collections::HashSet::new();
    for upload in uploads {
        if !seen.insert(*upload) {
            continue;
        }
        let attached = sqlx::query(
            "UPDATE chat_uploads SET message_id = ?2
              WHERE id = ?1 AND uploader_user_id = ?3 AND message_id IS NULL",
        )
        .bind(upload)
        .bind(row.id)
        .bind(uploader_user_id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if attached == 0 {
            return Err(AppError::bad_request(
                "upload not found, already used, or not yours",
            ));
        }
    }
    tx.commit().await?;

    let mut message: ChatMessage = row.into();
    message.attachments = attachments_for(db, &[message.id])
        .await?
        .remove(&message.id)
        .unwrap_or_default();
    if author_kind == ChatAuthorKind::Agent {
        if let Some(agent_name) = author_member.strip_prefix("agent:") {
            let summary = if body.trim().is_empty() {
                "Sent an attachment".to_string()
            } else {
                let mut text: String = body.trim().chars().take(80).collect();
                if body.trim().chars().count() > 80 {
                    text.push_str("...");
                }
                text
            };
            crate::agent_events::record_best_effort(
                db,
                crate::agent_events::AgentEventInsert::new(
                    agent_name,
                    breadboard_core::AgentEventKind::ChatSent,
                )
                .chat(room_id, Some(message.id))
                .summary(summary)
                .actor(Some(uploader_user_id)),
            )
            .await;
        }
    }
    Ok(message)
}

/// One visible message by id, for authorization before delete.
pub async fn get_chat_message(
    db: &SqlitePool,
    id: i64,
) -> AppResult<Option<breadboard_core::ChatMessage>> {
    let row: Option<ChatMessageRow> = sqlx::query_as(
        "SELECT id, room_id, author_member, author_display, author_kind, body, created_at, message_kind
           FROM chat_messages
          WHERE id = ?1 AND deleted_at IS NULL",
    )
    .bind(id)
    .fetch_optional(db)
    .await?;
    match row {
        Some(row) => Ok(hydrate_messages(db, vec![row]).await?.pop()),
        None => Ok(None),
    }
}

/// Soft-delete one message, drop any pushes that referenced it and delete
/// its attachment rows (returning their stored paths for file cleanup).
pub async fn delete_chat_message(
    db: &SqlitePool,
    id: i64,
    deleted_by: &str,
    user_id: i64,
) -> AppResult<Option<Vec<String>>> {
    let mut tx = crate::db::begin_write(db).await?;
    let room_id: Option<i64> =
        sqlx::query_scalar("SELECT room_id FROM chat_messages WHERE id = ?1")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
    let Some(room_id) = room_id else {
        return Ok(None);
    };
    require_channel_access_tx(&mut tx, room_id, user_id).await?;
    let changed = sqlx::query(
        "UPDATE chat_messages SET deleted_at = ?1, deleted_by = ?2
          WHERE id = ?3 AND deleted_at IS NULL",
    )
    .bind(now_rfc3339())
    .bind(deleted_by)
    .bind(id)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if changed == 0 {
        return Ok(None);
    }
    let paths: Vec<String> =
        sqlx::query_scalar("SELECT path FROM chat_uploads WHERE message_id = ?1")
            .bind(id)
            .fetch_all(&mut *tx)
            .await?;
    sqlx::query("DELETE FROM chat_uploads WHERE message_id = ?1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM chat_pushes WHERE message_id = ?1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Some(paths))
}

/// Insert a summary message and hide only the visible messages that were
/// actually included in its transcript.
pub async fn compact_chat_room(
    db: &SqlitePool,
    room_id: i64,
    summary: &str,
    included_ids: &[i64],
    user_id: i64,
) -> AppResult<breadboard_core::ChatMessage> {
    let mut tx = crate::db::begin_write(db).await?;
    // Summarizing can take minutes, so access may well have changed by now.
    require_channel_access_tx(&mut tx, room_id, user_id).await?;
    let now = now_rfc3339();
    let row: ChatMessageRow = sqlx::query_as(
        "INSERT INTO chat_messages
            (room_id, author_member, author_display, author_kind, body, created_at, message_kind)
         VALUES (?1, 'system', 'system', 'human', ?2, ?3, 'summary')
         RETURNING id, room_id, author_member, author_display, author_kind, body, created_at, message_kind",
    )
    .bind(room_id)
    .bind(summary)
    .bind(&now)
    .fetch_one(&mut *tx)
    .await?;

    if !included_ids.is_empty() {
        let mut qb = sqlx::QueryBuilder::<sqlx::Sqlite>::new(
            "UPDATE chat_messages SET compacted_at = ",
        );
        qb.push_bind(&now);
        qb.push(" WHERE room_id = ").push_bind(room_id);
        qb.push(" AND id < ").push_bind(row.id);
        qb.push(" AND deleted_at IS NULL AND compacted_at IS NULL AND id IN (");
        let mut sep = qb.separated(", ");
        for id in included_ids {
            sep.push_bind(*id);
        }
        qb.push(")");
        qb.build().execute(&mut *tx).await?;
    }

    sqlx::query(
        "DELETE FROM chat_pushes
          WHERE message_id IN (
            SELECT id FROM chat_messages WHERE room_id = ?1 AND compacted_at = ?2
          )",
    )
    .bind(room_id)
    .bind(&now)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;
    let mut message: breadboard_core::ChatMessage = row.into();
    message.attachments = Vec::new();
    Ok(message)
}

pub struct StoredUpload {
    pub upload: breadboard_core::ChatUpload,
    pub path: String,
    pub uploader_user_id: Option<i64>,
    pub message_id: Option<i64>,
}

pub async fn insert_chat_upload(
    db: &SqlitePool,
    uploader_user_id: i64,
    filename: &str,
    mime: &str,
    size: i64,
    path: &str,
) -> AppResult<breadboard_core::ChatUpload> {
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO chat_uploads (uploader_user_id, filename, mime, size, path, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6) RETURNING id",
    )
    .bind(uploader_user_id)
    .bind(filename)
    .bind(mime)
    .bind(size)
    .bind(path)
    .bind(now_rfc3339())
    .fetch_one(db)
    .await?;
    Ok(breadboard_core::ChatUpload {
        id,
        filename: filename.to_string(),
        mime: mime.to_string(),
        size,
    })
}

pub async fn get_chat_upload(db: &SqlitePool, id: i64) -> AppResult<StoredUpload> {
    #[derive(sqlx::FromRow)]
    struct Row {
        id: i64,
        filename: String,
        mime: String,
        size: i64,
        path: String,
        uploader_user_id: Option<i64>,
        message_id: Option<i64>,
    }
    let row: Option<Row> = sqlx::query_as(
        "SELECT id, filename, mime, size, path, uploader_user_id, message_id
           FROM chat_uploads WHERE id = ?1",
    )
    .bind(id)
    .fetch_optional(db)
    .await?;
    let Row {
        id,
        filename,
        mime,
        size,
        path,
        uploader_user_id,
        message_id,
    } = row.ok_or(AppError::NotFound)?;
    Ok(StoredUpload {
        upload: breadboard_core::ChatUpload {
            id,
            filename,
            mime,
            size,
        },
        path,
        uploader_user_id,
        message_id,
    })
}

/// True when this user has ever claimed or named that agent.
/// Agent names owned by a user across profiles, claims and sessions. The
/// values are lowercased, matching the roster and event timelines.
pub async fn owned_agent_names(
    db: &SqlitePool,
    user_id: i64,
) -> AppResult<std::collections::HashSet<String>> {
    let rows: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT lower(agent_name) FROM (
            SELECT agent_name FROM agent_profiles WHERE user_id = ?1
            UNION
            SELECT agent_name FROM agent_claims WHERE claimed_by = ?1
            UNION
            SELECT agent_name FROM agent_sessions WHERE user_id = ?1
         )",
    )
    .bind(user_id)
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().collect())
}

/// Whether this user's agent holds a claim on the issue right now.
pub async fn user_claims_issue(
    db: &SqlitePool,
    user_id: i64,
    issue_id: i64,
    agent: &str,
) -> AppResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM agent_claims
          WHERE issue_id = ?1 AND claimed_by = ?2 AND lower(agent_name) = lower(?3))",
    )
    .bind(issue_id)
    .bind(user_id)
    .bind(agent.trim())
    .fetch_one(db)
    .await?)
}

pub async fn user_has_agent(db: &SqlitePool, user_id: i64, name: &str) -> AppResult<bool> {
    let name = name.trim().to_lowercase();
    let n: i64 = sqlx::query_scalar(
        "SELECT
           (SELECT COUNT(*) FROM agent_profiles WHERE user_id = ?1 AND agent_name = ?2) +
           (SELECT COUNT(*) FROM agent_claims WHERE claimed_by = ?1 AND lower(agent_name) = ?2) +
           (SELECT COUNT(*) FROM agent_sessions WHERE user_id = ?1 AND agent_name = ?2)",
    )
    .bind(user_id)
    .bind(&name)
    .fetch_one(db)
    .await?;
    Ok(n > 0)
}

/// Startup sanity check: there is deliberately no catch-all default project.
///
/// Seeding `ROAD` made it the silent destination for every title-only issue,
/// including work that belonged to a repo or to a project of its own. The
/// first issue on a fresh database now requires creating the right project
/// (`POST /api/projects`), which keeps repo trackers and native projects
/// honest.
pub async fn ensure_seed(db: &SqlitePool) -> anyhow::Result<()> {
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM projects")
        .fetch_one(db)
        .await
        .context("counting projects")?;
    if count == 0 {
        tracing::info!("no projects yet: create one with POST /api/projects before filing issues");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::parse_ts;
    use std::io::Write;
    use std::sync::{Arc, Mutex};

    struct Capture(Arc<Mutex<Vec<u8>>>);

    impl Write for Capture {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn parse_ts_warns_on_corrupt_timestamp() {
        let buf = Arc::new(Mutex::new(Vec::new()));
        let writer_buf = buf.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || Capture(writer_buf.clone()))
            .with_ansi(false)
            .with_max_level(tracing::Level::WARN)
            .finish();
        let before = chrono::Utc::now();
        let parsed = tracing::subscriber::with_default(subscriber, || parse_ts("not-a-timestamp"));
        let after = chrono::Utc::now();
        assert!(parsed >= before && parsed <= after);
        let logs = String::from_utf8(buf.lock().unwrap().clone()).unwrap();
        assert!(
            logs.contains("invalid RFC3339 timestamp"),
            "expected a warning, got: {logs}"
        );
        assert!(
            logs.contains("not-a-timestamp"),
            "warning should name the bad value, got: {logs}"
        );
    }
}

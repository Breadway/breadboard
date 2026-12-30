//! Invite links (BB-390).
//!
//! The project owner makes a link that adds one person. The secret travels in
//! the URL fragment (`/invite#<token>`), which browsers do not send, so it stays
//! out of access logs. The page posts it in a request body instead.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use chrono::{Duration, Utc};
use serde::{Deserialize, Serialize};
use sqlx::FromRow;

use breadboard_core::BoardEvent;

use crate::auth::{random_token, sha256_hex, AuthContext};
use crate::error::{AppError, AppResult};
use crate::{access, store, timestamps, AppState};

const VALID_DAYS: i64 = 7;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/projects/{id}/invites", get(list).post(create))
        .route("/projects/{id}/invites/{invite_id}", delete(revoke))
        .route("/invites/preview", post(preview))
        .route("/invites/accept", post(accept))
}

#[derive(Debug, Serialize, FromRow)]
pub struct InviteView {
    id: i64,
    role: String,
    created_at: String,
    expires_at: String,
}

#[derive(Serialize)]
pub struct NewInviteView {
    #[serde(flatten)]
    invite: InviteView,
    /// Shown once. Only its hash is stored.
    url: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewInvite {
    role: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InviteToken {
    token: String,
}

#[derive(Serialize)]
pub struct InvitePreview {
    project_name: String,
    invited_by: String,
    role: String,
}

#[derive(Serialize)]
pub struct Joined {
    project_id: i64,
    project_name: String,
}

async fn create(
    State(app): State<AppState>,
    auth: AuthContext,
    Path(id): Path<i64>,
    Json(body): Json<NewInvite>,
) -> AppResult<(StatusCode, Json<NewInviteView>)> {
    auth.require_human()?;
    access::require_owner_project(&app.db, auth.user.id, id).await?;
    if !matches!(body.role.as_str(), "editor" | "viewer") {
        return Err(AppError::bad_request("role must be `editor` or `viewer`"));
    }
    let token = random_token();
    let now = Utc::now();
    let invite: InviteView = sqlx::query_as(
        "INSERT INTO project_invites (project_id, role, token_hash, created_by, created_at, expires_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         RETURNING id, role, created_at, expires_at",
    )
    .bind(id)
    .bind(&body.role)
    .bind(sha256_hex(&token))
    .bind(auth.user.id)
    .bind(timestamps::format(now))
    .bind(timestamps::format(now + Duration::days(VALID_DAYS)))
    .fetch_one(&app.db)
    .await?;
    let base = app.config.public_url.trim_end_matches('/');
    Ok((
        StatusCode::CREATED,
        Json(NewInviteView {
            invite,
            url: format!("{base}/invite#{token}"),
        }),
    ))
}

/// Links that can still be used. The secret cannot be shown again.
async fn list(
    State(app): State<AppState>,
    auth: AuthContext,
    Path(id): Path<i64>,
) -> AppResult<Json<Vec<InviteView>>> {
    access::require_owner_project(&app.db, auth.user.id, id).await?;
    Ok(Json(
        sqlx::query_as(
            "SELECT id, role, created_at, expires_at FROM project_invites
              WHERE project_id = ?1 AND created_by = ?2
                AND used_at IS NULL AND revoked_at IS NULL
                AND julianday(expires_at) > julianday(?3)
              ORDER BY id DESC",
        )
        .bind(id)
        .bind(auth.user.id)
        .bind(timestamps::now())
        .fetch_all(&app.db)
        .await?,
    ))
}

async fn revoke(
    State(app): State<AppState>,
    auth: AuthContext,
    Path((id, invite_id)): Path<(i64, i64)>,
) -> AppResult<StatusCode> {
    auth.require_human()?;
    access::require_owner_project(&app.db, auth.user.id, id).await?;
    let changed = sqlx::query(
        "UPDATE project_invites SET revoked_at = ?3
          WHERE id = ?1 AND project_id = ?2 AND used_at IS NULL AND revoked_at IS NULL",
    )
    .bind(invite_id)
    .bind(id)
    .bind(timestamps::now())
    .execute(&app.db)
    .await?
    .rows_affected();
    if changed == 0 {
        // Someone may have joined a moment ago, so do not report success.
        return Err(AppError::Conflict(
            "this link was already used or cancelled".into(),
        ));
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(FromRow)]
struct InviteRow {
    id: i64,
    project_id: i64,
    project_name: String,
    owner_id: Option<i64>,
    role: String,
    created_by: i64,
    invited_by: String,
    expires_at: String,
    revoked_at: Option<String>,
    used_at: Option<String>,
    used_by: Option<i64>,
}

impl InviteRow {
    /// Why this link cannot be used, in words for the person holding it.
    fn problem(&self) -> Option<&'static str> {
        if self.used_at.is_some() {
            return Some("This invite has already been used. Ask for a new link.");
        }
        // A project that changed hands is no longer the inviter's to share.
        if self.revoked_at.is_some() || self.owner_id != Some(self.created_by) {
            return Some("This invite was cancelled. Ask for a new link.");
        }
        let live = chrono::DateTime::parse_from_rfc3339(&self.expires_at)
            .map(|at| at > Utc::now())
            .unwrap_or(false);
        (!live).then_some("This invite has expired. Ask for a new link.")
    }
}

async fn find<'e>(
    db: impl sqlx::Executor<'e, Database = sqlx::Sqlite>,
    token: &str,
) -> AppResult<InviteRow> {
    sqlx::query_as(
        "SELECT i.id, i.project_id, p.name AS project_name, p.owner_id, i.role, i.created_by,
                u.login AS invited_by, i.expires_at, i.revoked_at, i.used_at, i.used_by
           FROM project_invites i
           JOIN projects p ON p.id = i.project_id
           JOIN users u ON u.id = i.created_by
          WHERE i.token_hash = ?1",
    )
    .bind(sha256_hex(token.trim()))
    .fetch_optional(db)
    .await?
    .ok_or_else(|| {
        AppError::Gone("This invite link isn't valid. Check that you copied all of it.".into())
    })
}

/// Who is inviting, and to what. Needs no sign-in: holding the link is enough.
async fn preview(
    State(app): State<AppState>,
    Json(body): Json<InviteToken>,
) -> AppResult<Json<InvitePreview>> {
    let invite = find(&app.db, &body.token).await?;
    if let Some(problem) = invite.problem() {
        return Err(AppError::Gone(problem.into()));
    }
    Ok(Json(InvitePreview {
        project_name: invite.project_name,
        invited_by: invite.invited_by,
        role: invite.role,
    }))
}

/// Join the project. The check and the share are one write, so a link adds one
/// person even when two people open it at the same moment.
async fn accept(
    State(app): State<AppState>,
    auth: AuthContext,
    Json(body): Json<InviteToken>,
) -> AppResult<Json<Joined>> {
    auth.require_human()?;
    let user = auth.user.id;
    let mut tx = crate::db::begin_write(&app.db).await?;
    let invite = find(&mut *tx, &body.token).await?;
    let current: Option<String> = sqlx::query_scalar(
        "SELECT role FROM project_shares WHERE project_id = ?1 AND user_id = ?2",
    )
    .bind(invite.project_id)
    .bind(user)
    .fetch_optional(&mut *tx)
    .await?;
    let joined = Joined {
        project_id: invite.project_id,
        project_name: invite.project_name.clone(),
    };
    // Opening your own used link again takes you to the project.
    if invite.used_by == Some(user) && current.is_some() {
        return Ok(Json(joined));
    }
    if let Some(problem) = invite.problem() {
        return Err(AppError::Gone(problem.into()));
    }
    // Nothing to add: keep the link for the person it was meant for. A link
    // never lowers the role someone already has.
    let covered = current.as_deref() == Some("editor") || current.as_deref() == Some(&*invite.role);
    if invite.owner_id == Some(user) || covered {
        return Ok(Json(joined));
    }
    let now = timestamps::now();
    sqlx::query(
        "INSERT INTO project_shares (project_id, user_id, role, created_at)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(project_id, user_id) DO UPDATE SET role = excluded.role",
    )
    .bind(invite.project_id)
    .bind(user)
    .bind(&invite.role)
    .bind(&now)
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE project_invites SET used_at = ?2, used_by = ?3 WHERE id = ?1")
        .bind(invite.id)
        .bind(&now)
        .bind(user)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    // They are in either way: the channel is also created when first opened.
    if let Err(error) = store::ensure_project_channel(&app.db, invite.project_id).await {
        tracing::warn!(%error, project = invite.project_id, "creating the project channel failed");
    }
    // The owner reloads as well, so the new person shows up by name.
    app.bus.publish_to(
        BoardEvent::AccessChanged {
            project_id: invite.project_id,
        },
        vec![user, invite.created_by],
    );
    Ok(Json(joined))
}

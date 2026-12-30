//! Private notes: text about an issue that stays on breadboard, such as what
//! people wrote in bug reports. Issues are copied to public repositories, so
//! this is never a part of the issue, its activity or an event.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;
use breadboard_core::Issue;
use serde::{Deserialize, Serialize};

use crate::auth::AuthUser;
use crate::error::{AppError, AppResult};
use crate::{access, store, AppState};

const MAX_BYTES: usize = 64 * 1024;

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct PrivateNote {
    pub body: String,
    pub updated_at: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PutPrivateNote {
    pub body: String,
}

/// Only for the owner and editors of the project. To be able to read the
/// issue is not enough, and neither is a public project without an owner.
async fn issue_for(app: &AppState, user: &AuthUser, key: &str) -> AppResult<Issue> {
    let issue = store::get_issue_by_key(&app.db, key).await?;
    match access::role_for(&app.db, user.0.id, issue.project_id).await? {
        Some(role) if role.can_edit() => Ok(issue),
        _ => Err(AppError::Forbidden),
    }
}

pub async fn get(
    State(app): State<AppState>,
    user: AuthUser,
    Path(key): Path<String>,
) -> AppResult<Json<PrivateNote>> {
    let issue = issue_for(&app, &user, &key).await?;
    let note =
        sqlx::query_as("SELECT body, updated_at FROM issue_private_notes WHERE issue_id = ?1")
            .bind(issue.id)
            .fetch_optional(&app.db)
            .await?;
    note.map(Json).ok_or(AppError::NotFound)
}

pub async fn put(
    State(app): State<AppState>,
    user: AuthUser,
    Path(key): Path<String>,
    Json(note): Json<PutPrivateNote>,
) -> AppResult<StatusCode> {
    let issue = issue_for(&app, &user, &key).await?;
    if note.body.trim().is_empty() || note.body.len() > MAX_BYTES {
        return Err(AppError::bad_request("body must hold 1 to 65536 bytes"));
    }
    sqlx::query(
        "INSERT INTO issue_private_notes (issue_id, body, updated_at) VALUES (?1, ?2, ?3)
         ON CONFLICT (issue_id) DO UPDATE SET body = ?2, updated_at = ?3",
    )
    .bind(issue.id)
    .bind(&note.body)
    .bind(crate::timestamps::now())
    .execute(&app.db)
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn delete(
    State(app): State<AppState>,
    user: AuthUser,
    Path(key): Path<String>,
) -> AppResult<StatusCode> {
    let issue = issue_for(&app, &user, &key).await?;
    sqlx::query("DELETE FROM issue_private_notes WHERE issue_id = ?1")
        .bind(issue.id)
        .execute(&app.db)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

//! Who may receive each live event (BB-388).
//!
//! Access is read from the database for every delivery, so a share that is
//! added or removed applies to streams that are already open. Events with no
//! project, room, agent or user to check stay with the instance owner.

use axum::http::HeaderMap;
use breadboard_core::{BoardEvent, User};
use sqlx::SqlitePool;

use crate::bus::Published;
use crate::error::{AppError, AppResult};
use crate::{access, api, auth, store, AppState};

/// Whether the holder of these credentials may receive this event now. The
/// credentials are checked again each time, so signing out or revoking a token
/// ends an open stream at the next event. Any error must end the stream: the
/// client reconnects and reloads instead of silently missing a change.
pub async fn may_deliver(
    app: &AppState,
    headers: &HeaderMap,
    published: &Published,
) -> AppResult<bool> {
    let user = auth::authenticate(app, headers).await?;
    match &published.audience {
        Some(users) => Ok(users.contains(&user.id)),
        None => can_see(app, &user, &published.event).await,
    }
}

async fn can_see(app: &AppState, user: &User, event: &BoardEvent) -> AppResult<bool> {
    let db = &app.db;
    match event {
        BoardEvent::CardCreated { id, .. }
        | BoardEvent::CardUpdated { id, .. }
        | BoardEvent::CardMoved { id, .. }
        | BoardEvent::CardAssigned { id, .. }
        | BoardEvent::SyncDrift { issue_id: id, .. }
        | BoardEvent::ReviewUpdated { issue_id: id, .. } => {
            access::can_read_issue(db, user.id, *id).await
        }
        // The row is gone, so the project comes from the key.
        BoardEvent::CardDeleted { key, .. } => {
            let Some((project, _)) = key.rsplit_once('-') else {
                return Ok(false);
            };
            match store::get_project_by_key(db, project).await {
                Ok(project) => access::can_read_project(db, user.id, project.id).await,
                Err(AppError::NotFound) => Ok(false),
                Err(error) => Err(error),
            }
        }
        BoardEvent::Notified { user_id } => Ok(*user_id == user.id),
        BoardEvent::AgentReleased { id, .. } => Ok(auth::is_instance_owner(app, user.id).await?
            || access::can_read_issue(db, user.id, *id).await?),
        BoardEvent::AgentUpdated { claim, .. } => {
            Ok(claim.claimed_by == user.id || auth::is_instance_owner(app, user.id).await?)
        }
        BoardEvent::AgentClaimed { id, agent, .. } => {
            Ok(auth::is_instance_owner(app, user.id).await?
                || store::user_claims_issue(db, user.id, *id, agent).await?)
        }
        BoardEvent::AgentRemoved { agent, .. }
        | BoardEvent::AgentPaused { agent, .. }
        | BoardEvent::AgentResumed { agent, .. }
        | BoardEvent::AgentHidden { agent, .. }
        | BoardEvent::AgentUnhidden { agent, .. }
        | BoardEvent::AgentOrchestrator { agent, .. } => {
            Ok(auth::is_instance_owner(app, user.id).await?
                || store::user_has_agent(db, user.id, agent).await?)
        }
        BoardEvent::ChatMessage { room_id: id, .. } | BoardEvent::ChatRoomDeleted { id } => {
            match store::get_chat_room(db, *id).await {
                Ok(room) => match api::require_chat_room_access(app, user, &room).await {
                    Ok(()) => Ok(true),
                    Err(AppError::Forbidden) => Ok(false),
                    Err(error) => Err(error),
                },
                Err(AppError::NotFound) => Ok(false),
                Err(error) => Err(error),
            }
        }
        BoardEvent::CycleStarted { id, .. } | BoardEvent::CycleEnded { id, .. } => {
            let owner = auth::is_instance_owner(app, user.id).await?;
            Ok(store::list_cycles_for(db, user.id, owner)
                .await?
                .iter()
                .any(|cycle| cycle.id == *id))
        }
        BoardEvent::ApprovalUpdated { .. } => auth::is_instance_owner(app, user.id).await,
        // Always published with an explicit audience.
        BoardEvent::AccessChanged { .. } => Ok(false),
    }
}

/// Everyone who can see this event right now. Work it out before deleting a
/// room or agent, because the rows that decide access go with it.
pub async fn audience(app: &AppState, event: &BoardEvent) -> AppResult<Vec<i64>> {
    let ids: Vec<i64> = sqlx::query_scalar("SELECT id FROM users")
        .fetch_all(&app.db)
        .await?;
    let mut out = Vec::new();
    for id in ids {
        let user = store::get_user(&app.db, id).await?;
        if can_see(app, &user, event).await? {
            out.push(id);
        }
    }
    Ok(out)
}

/// Users who can read a project: its owner, its members, or everyone when it
/// is public. Mirrors `access::can_read_project`.
pub async fn project_readers(db: &SqlitePool, project_id: i64) -> AppResult<Vec<i64>> {
    Ok(sqlx::query_scalar(
        "SELECT u.id FROM users u JOIN projects p ON p.id = ?1 \
         WHERE p.visibility = 'public' OR p.owner_id = u.id \
            OR EXISTS (SELECT 1 FROM project_shares s \
                        WHERE s.project_id = p.id AND s.user_id = u.id)",
    )
    .bind(project_id)
    .fetch_all(db)
    .await?)
}

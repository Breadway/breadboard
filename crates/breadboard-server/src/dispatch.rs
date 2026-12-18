//! Dispatch work to a named agent (BB-155).
//!
//! Claiming used to be a first-come race. A dispatch makes assignment
//! deterministic: while a dispatch is active, only the named agent can take
//! the exclusive claim (enforced inside the claim transaction in
//! `store::insert_claim`), the work queues on that agent's card, and a chat
//! DM through the normal push machinery wakes its session with the issue
//! already identified. Unassigning returns the issue to the claim pool.
//!
//! Who may dispatch, and what identity the server actually proves:
//!   * A human speaking through a session cookie dispatches as themselves.
//!     Presenting an agent name from that surface is refused, the same rule
//!     as approval decisions.
//!   * An agent credential (BB-258) dispatches only as the identity its
//!     token was minted for, carried on the authenticated context since
//!     BB-277. A mismatched (or missing) presented name fails closed. This
//!     bound check now applies across the agent writes in `api.rs` as well;
//!     dispatch keeps its own resolution because it also derives the
//!     dispatcher identity for the record.
//!   * A human bearer token (CLI/MCP under a user credential) dispatching
//!     for an orchestrator presents `from_agent_name`, recorded as
//!     attribution under the human credential rules (BB-277): the account
//!     holder may present an owned name, and ownership gates still apply.
//!
//! Every dispatcher must already pass the issue-edit gate a claim requires.
//! Dispatch respects pause and budgets at assign time (see
//! `store::create_issue_dispatch`) and never falls back to first-come
//! claiming: an unavailable target is a refused dispatch, not a silent
//! return to the pool.

use axum::{
    extract::{Path, State},
    Json,
};
use breadboard_core::{ChatAuthorKind, IssueType};

use crate::{
    access,
    auth::{self, AuthContext, AuthUser, PrincipalKind},
    dto::{IssueDispatchClearRequest, IssueDispatchRecord, IssueDispatchRequest},
    error::{AppError, AppResult},
    names, notify,
    store::{self, DispatchActor},
    AppState,
};

const MAX_NOTE_CHARS: usize = 2000;

/// Resolve who is dispatching from the credential plus the presented
/// `from_agent_name`, per the module trust rules.
async fn resolve_dispatcher(
    app: &AppState,
    auth: &AuthContext,
    presented_from: Option<&str>,
) -> AppResult<DispatchActor> {
    let presented = presented_from
        .map(names::normalize)
        .filter(|n| !n.is_empty());
    let agent_name = match auth.principal {
        PrincipalKind::Agent => {
            let proven = auth::principal_agent_name(app, auth)
                .await
                .map(|n| names::normalize(&n))
                .filter(|n| !n.is_empty())
                .ok_or_else(|| {
                    AppError::forbidden_msg(
                        "this agent credential carries no agent identity; dispatching as an agent requires a named agent credential",
                    )
                })?;
            if let Some(p) = &presented {
                if p != &proven {
                    return Err(AppError::forbidden_msg(
                        "from_agent_name does not match this credential's agent identity",
                    ));
                }
            }
            Some(proven)
        }
        PrincipalKind::Human => {
            if auth.token_id.is_none() {
                // Session cookie: a proven human. Presenting an agent
                // identity from the human surface is refused outright.
                if presented.is_some() {
                    return Err(AppError::forbidden_msg(
                        "dispatch from the signed-in human surface cannot present an agent identity; omit from_agent_name",
                    ));
                }
                None
            } else {
                // Human bearer token (CLI/MCP under a user credential): a
                // presented name is the orchestrator's attribution.
                presented
            }
        }
    };
    Ok(DispatchActor {
        user_id: auth.user.id,
        login: auth.user.login.clone(),
        agent_name,
    })
}

/// Who the dispatch notification comes from, in chat identity terms.
fn author_of(actor: &DispatchActor) -> (String, String, ChatAuthorKind) {
    match &actor.agent_name {
        Some(name) => (format!("agent:{name}"), name.clone(), ChatAuthorKind::Agent),
        None => (
            format!("human:{}", actor.login),
            actor.login.clone(),
            ChatAuthorKind::Human,
        ),
    }
}

fn bound(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

/// Wake the dispatched agent with a DM naming the issue. Best effort: the
/// dispatch row and the card queue are the durable record, so a chat failure
/// is logged and never rolls the assignment back.
pub(crate) async fn notify_dispatch(
    app: &AppState,
    actor: &DispatchActor,
    record: &IssueDispatchRecord,
) {
    let who = actor.agent_name.as_deref().unwrap_or(&actor.login);
    let mut body = format!(
        "Dispatch: {} \"{}\" is assigned to you by {who}. Only your agent name can claim it while this dispatch stands; unassigning returns it to the claim pool.",
        record.issue_key,
        bound(&record_issue_title(app, record).await, 120),
    );
    if !record.note.trim().is_empty() {
        body.push_str(&format!(" Note: {}", bound(record.note.trim(), 500)));
    }
    let (author, display, kind) = author_of(actor);
    let peer = format!("agent:{}", record.agent_name);
    if author == peer {
        return;
    }
    let sent = async {
        let room = store::find_or_create_dm(&app.db, &author, &peer).await?;
        let message = store::post_chat_message(
            &app.db,
            room.id,
            &author,
            &display,
            kind,
            &body,
            &[],
            actor.user_id,
        )
        .await?;
        store::create_chat_pushes(
            &app.db,
            &room,
            &message,
            &author,
            app.config.chat.everyone_active_minutes,
        )
        .await?;
        Ok::<_, AppError>((room.id, message.id))
    }
    .await;
    match sent {
        Ok((room_id, message_id)) => {
            let event = breadboard_core::BoardEvent::ChatMessage {
                room_id,
                id: message_id,
            };
            app.bus.publish(event.clone());
            notify::emit_bread(app, &event);
        }
        Err(e) => {
            tracing::warn!(
                dispatch_id = record.dispatch_id,
                agent = %record.agent_name,
                error = %e,
                "dispatch notification DM failed; the dispatch row and card queue still stand"
            );
        }
    }
}

/// The issue title for the DM text, looked up fresh so the notification
/// carries the current title even for a replaced dispatch.
async fn record_issue_title(app: &AppState, record: &IssueDispatchRecord) -> String {
    store::get_issue_by_key(&app.db, &record.issue_key)
        .await
        .map(|i| i.title)
        .unwrap_or_default()
}

/// `POST /api/issues/{key}/dispatch`: assign the issue to a named agent.
pub async fn dispatch_handler(
    State(app): State<AppState>,
    auth: AuthContext,
    Path(key): Path<String>,
    Json(body): Json<IssueDispatchRequest>,
) -> AppResult<Json<IssueDispatchRecord>> {
    let issue = access::require_issue_edit(&app.db, auth.user.id, &key).await?;
    if issue.issue_type == IssueType::Pr {
        return Err(AppError::bad_request("cannot dispatch a PR card"));
    }
    if body.note.trim().chars().count() > MAX_NOTE_CHARS {
        return Err(AppError::bad_request("note must be 2000 chars or fewer"));
    }
    let actor = resolve_dispatcher(&app, &auth, body.from_agent_name.as_deref()).await?;
    let target = names::normalize(&body.agent_name);
    if actor.agent_name.as_deref() == Some(target.as_str()) {
        return Err(AppError::bad_request(
            "cannot dispatch work to yourself; claim it directly",
        ));
    }
    let record = store::create_issue_dispatch(
        &app.db,
        &issue,
        &body.agent_name,
        &actor,
        &body.note,
        &app.config.claim_limits(),
    )
    .await?;
    notify_dispatch(&app, &actor, &record).await;
    Ok(Json(record))
}

/// `GET /api/issues/{key}/dispatch`: the newest dispatch row for the drawer.
pub async fn get_dispatch_handler(
    State(app): State<AppState>,
    user: AuthUser,
    Path(key): Path<String>,
) -> AppResult<Json<serde_json::Value>> {
    let issue = access::require_issue_read(&app.db, user.0.id, &key).await?;
    let record = store::dispatch_for_issue(&app.db, issue.id).await?;
    Ok(Json(serde_json::json!({ "dispatch": record })))
}

/// `POST /api/issues/{key}/dispatch/clear`: unassign, returning the issue to
/// the claim pool. A human with issue-edit rights may always clear; an agent
/// may clear only its own dispatch or one dispatched to it.
pub async fn clear_dispatch_handler(
    State(app): State<AppState>,
    auth: AuthContext,
    Path(key): Path<String>,
    Json(body): Json<IssueDispatchClearRequest>,
) -> AppResult<Json<IssueDispatchRecord>> {
    let issue = access::require_issue_edit(&app.db, auth.user.id, &key).await?;
    let current = store::dispatch_for_issue(&app.db, issue.id)
        .await?
        .ok_or(AppError::NotFound)?;
    if current.status != "active" {
        return Err(AppError::NotFound);
    }
    let actor = resolve_dispatcher(&app, &auth, body.from_agent_name.as_deref()).await?;
    if let Some(name) = &actor.agent_name {
        let is_dispatcher = current
            .dispatched_by_agent_name
            .as_deref()
            .map(names::normalize)
            == Some(name.clone());
        let is_target = names::normalize(&current.agent_name) == *name;
        if !is_dispatcher && !is_target {
            return Err(AppError::forbidden_msg(
                "only the dispatching agent, the dispatched agent, or a human with issue-edit rights can unassign this dispatch",
            ));
        }
    }
    let cleared = store::clear_issue_dispatch(&app.db, issue.id, "unassigned")
        .await?
        .ok_or(AppError::NotFound)?;
    Ok(Json(cleared))
}

/// `GET /api/agents/{name}/dispatches`: the active queue for one agent.
/// Owner-scoped like the roster: the instance owner sees any queue, other
/// users only queues for agents they own.
pub async fn list_agent_dispatches_handler(
    State(app): State<AppState>,
    user: AuthUser,
    Path(name): Path<String>,
) -> AppResult<Json<Vec<IssueDispatchRecord>>> {
    if !auth::is_instance_owner(&app, user.0.id).await?
        && !store::user_has_agent(&app.db, user.0.id, &name).await?
    {
        return Err(AppError::Forbidden);
    }
    Ok(Json(store::dispatches_for_agent(&app.db, &name).await?))
}

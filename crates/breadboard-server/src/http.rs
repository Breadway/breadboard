//! HTTP surface: health, SSE, auth, and the `/api` REST routes.

use std::convert::Infallible;
use std::time::Duration;

use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::IntoResponse;
use axum::routing::{get, patch, post, put};
use axum::{Json, Router};
use futures::stream::Stream;
use serde_json::json;
use tokio_stream::wrappers::BroadcastStream;
use tokio_stream::StreamExt;
use tower::ServiceExt;
use tower_http::services::{ServeDir, ServeFile};
use tower_http::trace::TraceLayer;

use crate::bus::Published;
use crate::{api, approvals, artifacts, auth, device, live, reviews, usage, webhook, AppState};

pub fn router(state: AppState) -> Router {
    let api_routes = Router::new()
        .route("/me", get(auth::me))
        .route("/auth/agent-tokens", post(auth::mint_agent_token))
        .route("/connections", get(auth::connections))
        .route(
            "/projects",
            get(api::list_projects).post(api::create_project),
        )
        .route(
            "/projects/{id}",
            get(api::get_project).patch(api::update_project),
        )
        .route(
            "/projects/{id}/shares",
            get(api::list_shares).post(api::add_share),
        )
        .route(
            "/projects/{id}/shares/{user_id}",
            axum::routing::patch(api::update_share).delete(api::remove_share),
        )
        .route("/projects/{id}/channel", post(api::open_project_channel))
        // Project remotes + primary flip tooling (BB-366 §1/§9/§10).
        .route(
            "/projects/{id}/remotes",
            get(api::list_project_remotes).post(api::add_project_remote),
        )
        .route(
            "/projects/{id}/remotes/{remote_id}",
            patch(api::update_project_remote).delete(api::remove_project_remote),
        )
        .route("/projects/{id}/flip-preview", post(api::flip_preview))
        .route("/projects/{id}/flip", post(api::flip_project))
        .route("/projects/{id}/rollback", post(api::rollback_project))
        .route("/sync/health", get(api::sync_health))
        .route("/users", get(api::search_users))
        .route("/github/repos", get(api::list_github_repos))
        .route("/github/connect", post(api::connect_github))
        .route("/epics", get(api::list_epics).post(api::create_epic))
        .route(
            "/epics/{id}",
            get(api::get_epic)
                .patch(api::update_epic)
                .delete(api::delete_epic),
        )
        .route("/cycles", get(api::list_cycles).post(api::create_cycle))
        .route("/cycles/{id}", axum::routing::patch(api::update_cycle))
        .route("/cycles/{id}/start", post(api::start_cycle))
        .route("/cycles/{id}/end", post(api::end_cycle))
        .route("/issues", get(api::list_issues).post(api::create_issue))
        .route(
            "/issues/{key}",
            patch(api::patch_issue)
                .get(api::get_issue)
                .delete(api::delete_issue),
        )
        .route("/issues/{key}/project", put(api::move_issue_project))
        .route("/issues/{key}/comments", post(api::add_comment))
        .route("/issues/{key}/activity", get(api::issue_activity))
        .route("/issues/{key}/pr-ci", get(api::get_issue_pr_ci))
        .route("/issues/{key}/sessions", get(api::get_issue_sessions))
        .route(
            "/issues/{key}/dispatch",
            post(crate::dispatch::dispatch_handler).get(crate::dispatch::get_dispatch_handler),
        )
        .route(
            "/issues/{key}/dispatch/clear",
            post(crate::dispatch::clear_dispatch_handler),
        )
        .route(
            "/agents/{name}/dispatches",
            get(crate::dispatch::list_agent_dispatches_handler),
        )
        .route("/issues/{key}/handoffs", get(api::get_issue_handoffs))
        .route(
            "/issues/{key}/private",
            get(crate::private_notes::get)
                .put(crate::private_notes::put)
                .delete(crate::private_notes::delete),
        )
        .route(
            "/sessions/{session_id}/issues",
            get(api::get_session_issues),
        )
        .route(
            "/issues/{key}/reviews",
            get(reviews::list_issue_reviews).post(reviews::create_review_request),
        )
        .route("/reviews", get(reviews::list_reviews))
        .route(
            "/reviews/{id}",
            patch(reviews::update_review_request).delete(reviews::withdraw_review_request),
        )
        // --- approvals (BB-252/BB-253) -----------------------------------
        .route("/approvals", get(approvals::list).post(approvals::create))
        .route("/approvals/counts", get(approvals::counts_handler))
        .route("/approvals/{id}", get(approvals::get))
        .route("/approvals/{id}/events", get(approvals::audit))
        .route("/approvals/{id}/revisions", post(approvals::revise))
        .route("/approvals/{id}/comments", post(approvals::comment))
        .route("/approvals/{id}/decision", post(approvals::decide_handler))
        .route("/approvals/{id}/withdraw", post(approvals::withdraw_handler))
        .route("/maintenance/windows", get(approvals::list_windows_handler))
        .route("/maintenance/windows/{id}", patch(approvals::update_window_handler))
        .route(
            "/maintenance/freezes",
            get(approvals::list_freezes_handler).post(approvals::create_freeze_handler),
        )
        // --- issue artifacts (BB-160) ------------------------------------
        .route(
            "/issues/{key}/artifacts",
            get(artifacts::list).post(artifacts::upload).layer(
                axum::extract::DefaultBodyLimit::max(artifacts::MAX_BODY_BYTES),
            ),
        )
        .route(
            "/issues/{key}/artifacts/base64",
            post(artifacts::upload_base64).layer(axum::extract::DefaultBodyLimit::max(
                artifacts::MAX_BASE64_BODY_BYTES,
            )),
        )
        .route("/artifacts/{id}", get(artifacts::download))
        // -----------------------------------------------------------------
        .route("/repos", get(api::list_repos).post(api::add_repo))
        .route(
            "/repos/{owner}/{name}",
            axum::routing::delete(api::remove_repo),
        )
        .route("/agents", get(api::list_agents))
        .route("/agents/register", post(api::register_agent))
        .route("/agents/launch", post(crate::launch::launch_handler))
        .route(
            "/agents/launch-machines",
            get(crate::launch::machines_handler),
        )
        .route("/agents/launch-names", get(crate::launch::names_handler))
        .route("/agents/roster", get(api::agent_roster))
        .route("/agents/message", put(api::set_agent_message))
        .route("/agents/{name}/kill", post(api::kill_agent))
        .route("/agents/{name}/pause", post(api::pause_agent))
        .route("/agents/{name}/resume", post(api::resume_agent))
        .route("/agents/{name}/pin", post(api::pin_agent))
        .route("/agents/{name}/unpin", post(api::unpin_agent))
        .route("/agents/{name}/hide", post(api::hide_agent))
        .route("/agents/{name}/unhide", post(api::unhide_agent))
        .route("/agents/{name}/rename", post(api::rename_agent))
        .route(
            "/agents/{name}/orchestrator",
            post(api::set_agent_orchestrator),
        )
        // Usage stats: imported from OpenCode's session store, grouped per
        // agent or per issue claim. Additive block; unrelated routes above.
        .route("/usage/agents", get(usage::list_agent_usage))
        .route("/usage/agents/{name}", get(usage::get_agent_usage))
        .route("/usage/issues/{key}", get(usage::get_issue_usage))
        .route(
            "/usage/settings",
            get(usage::get_settings).put(usage::put_settings),
        )
        .route("/usage/import", post(usage::import_now))
        // Automation triggers (BB-164): settings are operator-only; acquire
        // and finish are the scheduler-facing accounting surface.
        .route("/automation/settings", get(crate::automation::settings_handler))
        .route(
            "/automation/settings/{key}",
            put(crate::automation::update_setting_handler),
        )
        .route("/automation/runs", get(crate::automation::runs_handler))
        .route(
            "/automation/runs/{id}/finish",
            post(crate::automation::finish_handler),
        )
        .route(
            "/automation/{key}/acquire",
            post(crate::automation::acquire_handler),
        )
        .merge(crate::commits::routes())
        .merge(crate::agent_events::routes())
        .merge(crate::invites::routes())
        .route(
            "/chat/rooms",
            get(api::list_chat_rooms).post(api::create_chat_room),
        )
        .route(
            "/chat/rooms/{id}",
            axum::routing::delete(api::delete_chat_room),
        )
        .route("/chat/rooms/{id}/merge", post(api::merge_chat_rooms))
        .route("/chat/mentions", get(api::list_chat_mentions))
        .route("/chat/rooms/{id}/messages", get(api::chat_messages))
        .route("/chat/messages", post(api::post_chat_message))
        .route(
            "/chat/messages/{id}",
            axum::routing::delete(api::delete_chat_message),
        )
        .route("/chat/rooms/{id}/compact", post(api::compact_chat_room))
        .route(
            "/chat/uploads",
            post(api::upload_chat_file)
                .layer(axum::extract::DefaultBodyLimit::max(16 * 1024 * 1024)),
        )
        .route(
            "/chat/uploads/base64",
            post(api::upload_chat_file_base64)
                .layer(axum::extract::DefaultBodyLimit::max(16 * 1024 * 1024)),
        )
        .route("/chat/uploads/{id}", get(api::get_chat_upload))
        .route("/chat/dm", post(api::open_dm))
        .route("/chat/identity/repair", post(api::repair_chat_identity))
        .route("/chat/pushes", get(api::list_chat_pushes))
        .route("/chat/pushes/ack", post(api::ack_chat_pushes))
        .route(
            "/chat/push-subs",
            get(api::get_chat_push_subs).put(api::set_chat_push_sub),
        )
        .route("/agents/status", get(api::agent_status))
        .route(
            "/issues/{key}/claim",
            post(api::claim_issue)
                .put(api::heartbeat_claim)
                .delete(api::release_claim),
        )
        .route(
            "/claims/{id}",
            axum::routing::delete(api::release_claim_by_id),
        )
        .route("/sync/reconcile", post(api::reconcile_now))
        .route("/import", post(api::import_markdown))
        .route("/notifications", get(api::list_notifications))
        .route(
            "/notifications/read-all",
            post(api::mark_all_notifications_read),
        )
        .route(
            "/notifications/{id}/read",
            post(api::mark_notification_read),
        )
        .route(
            "/notifications/prefs",
            get(api::get_notification_prefs).put(api::set_notification_prefs),
        );

    let auth_routes = Router::new()
        .route("/login", get(auth::login))
        .route("/callback", get(auth::callback))
        .route("/github/login", get(auth::github_login))
        .route("/github/callback", get(auth::github_callback))
        .route("/github/install", get(auth::github_install))
        .route(
            "/github/install/callback",
            get(auth::github_install_callback),
        )
        .route("/github/disconnect", post(auth::github_disconnect))
        .route("/logout", post(auth::logout))
        .route("/dev-login", post(auth::dev_login))
        .route("/device", get(device::page).post(device::start))
        .route("/device/token", post(device::poll))
        .route("/device/approve", post(device::approve));

    let mut router = Router::new()
        .route("/healthz", get(healthz))
        .route("/events", get(events))
        .route("/webhooks/forgejo", post(webhook::handle_forgejo))
        .route("/webhooks/github", post(webhook::handle_github))
        .nest("/api", api_routes)
        .nest("/auth", auth_routes);

    // Serve the built SPA at `/` when a web_dir is configured (production).
    // SPA routing: unknown paths fall back to index.html with 200, so client
    // side deep links such as /settings work on a hard refresh. The fallback
    // is scoped to non API paths (BB-261): an unknown /api or /auth path must
    // stay a 404 instead of receiving the index page, which would mask
    // client bugs as successful HTML responses.
    if let Some(dir) = &state.config.web_dir {
        if dir.is_dir() {
            let index = dir.join("index.html");
            let spa = ServeDir::new(dir.clone()).fallback(ServeFile::new(index));
            let spa_fallback =
                tower::service_fn(move |req: axum::http::Request<axum::body::Body>| {
                    let spa = spa.clone();
                    async move {
                        let path = req.uri().path();
                        let api_or_auth = path == "/api"
                            || path.starts_with("/api/")
                            || path == "/auth"
                            || path.starts_with("/auth/");
                        if api_or_auth {
                            Ok::<_, Infallible>(
                                axum::http::StatusCode::NOT_FOUND.into_response(),
                            )
                        } else {
                            match spa.oneshot(req).await {
                                Ok(response) => Ok(response.map(axum::body::Body::new)),
                                Err(err) => match err {},
                            }
                        }
                    }
                });
            router = router.fallback_service(spa_fallback);
            tracing::info!(dir = %dir.display(), "serving web SPA");
        } else {
            tracing::warn!(dir = %dir.display(), "web_dir does not exist: not serving SPA");
        }
    }

    router = router.route_layer(axum::middleware::from_fn_with_state(
        state.clone(),
        auth::owner_surface_guard,
    ));

    router
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

async fn healthz(State(state): State<AppState>) -> impl IntoResponse {
    let db_ok = sqlx::query_scalar::<_, i64>("SELECT 1")
        .fetch_one(&state.db)
        .await
        .is_ok();
    let code = if db_ok {
        axum::http::StatusCode::OK
    } else {
        axum::http::StatusCode::SERVICE_UNAVAILABLE
    };
    (
        code,
        Json(json!({
            "status": if db_ok { "ok" } else { "degraded" },
            "version": env!("CARGO_PKG_VERSION"),
            "db": db_ok,
            // Public so the SPA can decide whether to offer the dev-login
            // form (local demos); it 403s unless BREADBOARD_DEV_LOGIN=1.
            "dev_login": crate::auth::dev_login_enabled(),
            "github_login": state.github.is_configured(),
            "forgejo_login": !state.config.forgejo.oauth_client_id.is_empty(),
        })),
    )
}

/// Server-sent events: each [`breadboard_core::BoardEvent`] the caller may see,
/// as it is published. See [`crate::live`] for the access rules.
async fn events(
    State(state): State<AppState>,
    _user: auth::AuthUser,
    headers: HeaderMap,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let mut shutdown = state.shutdown.subscribe();
    let shutdown = async move {
        if !*shutdown.borrow() {
            let _ = shutdown.changed().await;
        }
    };
    let visible = published(state.bus.subscribe())
        .then(move |item| {
            let state = state.clone();
            let headers = headers.clone();
            async move {
                match live::may_deliver(&state, &headers, &item).await {
                    Ok(true) => Ok(Some(
                        Event::default().json_data(&item.event).unwrap_or_default(),
                    )),
                    Ok(false) => Ok(None),
                    Err(error) => {
                        tracing::debug!(%error, "ending event stream");
                        Err(())
                    }
                }
            }
        })
        .take_while(Result::is_ok)
        .filter_map(|item| item.ok().flatten())
        .map(Ok);
    let stream = futures::StreamExt::take_until(visible, shutdown);

    Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
}

/// Bus items until the receiver lags. A lagged receiver has missed board
/// changes, so the response ends: EventSource reconnects and the client can
/// fetch a fresh snapshot.
fn published(
    receiver: tokio::sync::broadcast::Receiver<Published>,
) -> impl Stream<Item = Published> {
    BroadcastStream::new(receiver)
        .take_while(Result::is_ok)
        .filter_map(Result::ok)
}

#[cfg(test)]
mod tests {
    use super::published;
    use crate::bus::Bus;
    use breadboard_core::BoardEvent;
    use futures::StreamExt;

    #[tokio::test]
    async fn broadcast_lag_ends_event_stream_for_resync() {
        let bus = Bus::new();
        let receiver = bus.subscribe();
        for id in 0..300 {
            bus.publish(BoardEvent::CardCreated {
                id,
                key: format!("BREAD-{id}"),
            });
        }

        let mut stream = Box::pin(published(receiver));
        assert!(stream.next().await.is_none());
    }
}

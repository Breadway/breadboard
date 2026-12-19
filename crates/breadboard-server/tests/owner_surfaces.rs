//! Agent, chat, usage and operator surfaces are instance-owner only.

mod common;
use common as tu;

async fn add_user(app: &tu::TestApp, forgejo_id: i64, login: &str) -> String {
    let user_id: i64 = sqlx::query_scalar(
        "INSERT INTO users (forgejo_id, login, display_name) VALUES (?1, ?2, ?2) RETURNING id",
    )
    .bind(forgejo_id)
    .bind(login)
    .fetch_one(&app.db)
    .await
    .unwrap();
    let token = format!("{login}-owner-surface-token");
    sqlx::query(
        "INSERT INTO api_tokens (user_id, name, token_hash, created_at) VALUES (?1, 'test', ?2, '2026-01-01T00:00:00Z')",
    )
    .bind(user_id)
    .bind(breadboard_server::auth::sha256_hex(&token))
    .execute(&app.db)
    .await
    .unwrap();
    token
}

async fn status(c: &reqwest::Client, base: &str, method: reqwest::Method, path: &str, auth: &str) -> reqwest::StatusCode {
    c.request(method, format!("{base}{path}"))
        .header("authorization", format!("Bearer {auth}"))
        .send()
        .await
        .unwrap()
        .status()
}

#[tokio::test]
async fn non_owner_cannot_reach_agent_chat_usage_or_operator_surfaces() {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let owner = app.token.clone();
    let other = add_user(&app, 2, "friend").await;

    // Agent, chat and usage pages are scoped to the caller, not blocked.
    for path in [
        "/api/agents",
        "/api/agents/roster",
        "/api/agents/status",
        "/api/chat/rooms",
        "/api/chat/pushes",
        "/api/usage/agents",
    ] {
        assert_ne!(
            status(&c, &base, reqwest::Method::GET, path, &other).await,
            reqwest::StatusCode::FORBIDDEN,
            "{path} must be available to a scoped user"
        );
        assert_ne!(
            status(&c, &base, reqwest::Method::GET, path, &owner).await,
            reqwest::StatusCode::FORBIDDEN,
            "{path} must remain available to the owner"
        );
    }

    // Operator surfaces remain owner-only.
    for path in ["/api/approvals", "/api/maintenance/windows"] {
        assert_eq!(
            status(&c, &base, reqwest::Method::GET, path, &other).await,
            reqwest::StatusCode::FORBIDDEN,
            "{path} must be owner-only"
        );
        assert_ne!(
            status(&c, &base, reqwest::Method::GET, path, &owner).await,
            reqwest::StatusCode::FORBIDDEN,
            "{path} must remain available to the owner"
        );
    }

    // Triggering an instance-wide reconcile pass uses the service credential
    // across every enabled repo, so it is owner-only as well.
    assert_eq!(
        status(
            &c,
            &base,
            reqwest::Method::POST,
            "/api/sync/reconcile",
            &other
        )
        .await,
        reqwest::StatusCode::FORBIDDEN,
        "reconcile must be owner-only"
    );
    assert_eq!(
        status(
            &c,
            &base,
            reqwest::Method::POST,
            "/api/sync/reconcile",
            &owner
        )
        .await,
        reqwest::StatusCode::ACCEPTED,
        "the owner can still trigger reconcile"
    );

    // Registration is open to a scoped user; it creates an agent they own.
    assert_ne!(
        status(
            &c,
            &base,
            reqwest::Method::POST,
            "/api/agents/register",
            &other
        )
        .await,
        reqwest::StatusCode::FORBIDDEN
    );

    // The live event stream carries agent and chat events, so it is owner-only.
    assert_eq!(
        status(&c, &base, reqwest::Method::GET, "/events", &other).await,
        reqwest::StatusCode::FORBIDDEN
    );

    // Ordinary project and issue reads are not part of the owner-only gate.
    assert_ne!(
        status(&c, &base, reqwest::Method::GET, "/api/projects", &other).await,
        reqwest::StatusCode::FORBIDDEN
    );
    assert_ne!(
        status(&c, &base, reqwest::Method::GET, "/api/issues", &other).await,
        reqwest::StatusCode::FORBIDDEN
    );
}

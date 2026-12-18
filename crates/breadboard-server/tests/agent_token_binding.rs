//! Agent token identity binding (BB-277).
//!
//! An agent credential proves exactly one agent identity: the name stored on
//! its token row at mint time. Presenting a different name on an agent write
//! is refused, omitting the name where the write asserts an identity is
//! refused, and a resolved identity (from a claim row, a session lookup or a
//! commit identity resolution) is held to the same bound name. Human
//! credentials keep presenting names as attribution under the existing
//! ownership gates.

mod common;

use breadboard_server::auth::sha256_hex;
use chrono::Utc;
use common as tu;
use serde_json::{json, Value};

async fn ensure_project(c: &reqwest::Client, base: &str, auth: &str) {
    let resp = c
        .post(format!("{base}/api/projects"))
        .header("authorization", auth)
        .json(&json!({ "key": "BIND", "name": "Binding work" }))
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success(), "project setup failed");
}

async fn create_issue(c: &reqwest::Client, base: &str, auth: &str, title: &str) -> String {
    let value: Value = c
        .post(format!("{base}/api/issues"))
        .header("authorization", auth)
        .json(&json!({ "title": title, "project": "BIND" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    value["key"].as_str().unwrap().to_string()
}

async fn register(c: &reqwest::Client, base: &str, auth: &str, name: &str, session: &str) {
    let resp = c
        .post(format!("{base}/api/agents/register"))
        .header("authorization", auth)
        .json(&json!({ "agent_name": name, "session_id": session, "host": "hermes" }))
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success(), "register {name} failed");
}

/// Install an agent-principal token for one user. `agent` is the bound
/// identity, or None for a token minted without one.
async fn install_agent_token_for(
    app: &tu::TestApp,
    login: &str,
    token: &str,
    agent: Option<&str>,
) -> String {
    let id: i64 = sqlx::query_scalar("SELECT id FROM users WHERE login = ?1")
        .bind(login)
        .fetch_one(&app.db)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO api_tokens (user_id, name, token_hash, created_at, principal_kind, principal_agent_name)
         VALUES (?1, 'agent-binding-test', ?2, ?3, 'agent', ?4)",
    )
    .bind(id)
    .bind(sha256_hex(token))
    .bind(Utc::now().to_rfc3339())
    .bind(agent)
    .execute(&app.db)
    .await
    .unwrap();
    format!("Bearer {token}")
}

async fn install_agent_token(app: &tu::TestApp, token: &str, agent: Option<&str>) -> String {
    install_agent_token_for(app, "tester", token, agent).await
}

async fn bound_name(app: &tu::TestApp, token: &str) -> Option<String> {
    sqlx::query_scalar("SELECT principal_agent_name FROM api_tokens WHERE token_hash = ?1")
        .bind(sha256_hex(token))
        .fetch_one(&app.db)
        .await
        .unwrap()
}

async fn claim(
    c: &reqwest::Client,
    base: &str,
    auth: &str,
    key: &str,
    agent: &str,
    session: &str,
) -> (u16, Value) {
    let res = c
        .post(format!("{base}/api/issues/{key}/claim"))
        .header("authorization", auth)
        .json(&json!({ "agent_name": agent, "session_id": session }))
        .send()
        .await
        .unwrap();
    (
        res.status().as_u16(),
        res.json().await.unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn agent_token_writes_are_bound_to_the_minted_identity() {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let human = format!("Bearer {}", app.token);
    ensure_project(&c, &base, &human).await;
    register(&c, &base, &human, "bound-agent", "ses_bound").await;
    register(&c, &base, &human, "other-agent", "ses_other").await;
    let key_one = create_issue(&c, &base, &human, "bound work").await;
    let key_two = create_issue(&c, &base, &human, "other work").await;
    let agent = install_agent_token(&app, "bound-token-value", Some("bound-agent")).await;

    // Claiming under the bound name works; under any other name it is refused
    // before a claim row exists.
    let (status, bound_claim) =
        claim(&c, &base, &agent, &key_one, "bound-agent", "ses_bound").await;
    assert_eq!(status, 201, "bound claim: {bound_claim}");
    let bound_claim_id = bound_claim["id"].as_i64().unwrap();
    let (status, refused) = claim(&c, &base, &agent, &key_two, "other-agent", "ses_other").await;
    assert_eq!(status, 403, "mismatched claim refused: {refused}");

    // The human credential keeps the pre-existing attribution behaviour: it
    // can still claim as the other name under the same user account.
    let (status, other_claim) =
        claim(&c, &base, &human, &key_two, "other-agent", "ses_other").await;
    assert_eq!(status, 201, "human attribution claim: {other_claim}");
    let other_claim_id = other_claim["id"].as_i64().unwrap();

    // Heartbeats: a mismatched body name and a mismatched selector are both
    // refused, while the bound heartbeat passes.
    let res = c
        .put(format!(
            "{base}/api/issues/{key_one}/claim?agent=bound-agent"
        ))
        .header("authorization", &agent)
        .json(&json!({ "agent_name": "bound-agent", "session_id": "ses_bound" }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 200, "bound heartbeat");
    let res = c
        .put(format!(
            "{base}/api/issues/{key_one}/claim?agent=bound-agent"
        ))
        .header("authorization", &agent)
        .json(&json!({ "agent_name": "other-agent", "session_id": "ses_bound" }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        res.status().as_u16(),
        403,
        "heartbeat rename target refused"
    );
    let res = c
        .put(format!(
            "{base}/api/issues/{key_one}/claim?agent=other-agent"
        ))
        .header("authorization", &agent)
        .json(&json!({ "agent_name": "bound-agent", "session_id": "ses_bound" }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 403, "heartbeat selector refused");

    // Releasing another agent's claim by id is refused on the resolved name,
    // even though both claims belong to the same user account.
    let res = c
        .delete(format!("{base}/api/claims/{other_claim_id}?note=handoff"))
        .header("authorization", &agent)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 403, "foreign claim release refused");
    let still: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM agent_claims WHERE id = ?1")
        .bind(other_claim_id)
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert_eq!(still, 1, "foreign claim untouched");

    // Releasing the bound claim without a selector resolves to the bound
    // name and passes.
    let res = c
        .delete(format!("{base}/api/issues/{key_one}/claim?note=done"))
        .header("authorization", &agent)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 204, "bound release");
    let _ = bound_claim_id;

    // Agent message writes follow the same rule.
    let res = c
        .put(format!("{base}/api/agents/message"))
        .header("authorization", &agent)
        .json(&json!({ "agent_name": "other-agent", "message": "not mine" }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 403, "foreign agent message refused");
    let res = c
        .put(format!("{base}/api/agents/message"))
        .header("authorization", &agent)
        .json(&json!({ "agent_name": "bound-agent", "message": "mine" }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 200, "bound agent message");

    // Chat sends assert the speaking identity: bound passes, another name
    // fails, and omitting the name fails instead of posting as the human.
    let res = c
        .post(format!("{base}/api/chat/messages"))
        .header("authorization", &agent)
        .json(&json!({ "body": "bound speaking", "agent_name": "bound-agent", "session_id": "ses_bound" }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 201, "bound chat send");
    let res = c
        .post(format!("{base}/api/chat/messages"))
        .header("authorization", &agent)
        .json(&json!({ "body": "foreign speaking", "agent_name": "other-agent", "session_id": "ses_other" }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 403, "foreign chat send refused");
    let res = c
        .post(format!("{base}/api/chat/messages"))
        .header("authorization", &agent)
        .json(&json!({ "body": "human speaking" }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        res.status().as_u16(),
        403,
        "agent token cannot speak as human"
    );

    // Approval asks open under the presenting identity only.
    let ask = |name: &str, session: &str| {
        json!({
            "agent_name": name,
            "session_id": session,
            "title": "binding question",
            "summary": "summary",
            "body_md": "body",
        })
    };
    let res = c
        .post(format!("{base}/api/approvals"))
        .header("authorization", &agent)
        .json(&ask("other-agent", "ses_other"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 403, "foreign approval ask refused");
    let res = c
        .post(format!("{base}/api/approvals"))
        .header("authorization", &agent)
        .json(&ask("bound-agent", "ses_bound"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 201, "bound approval ask");

    // Commit attribution is held to the resolved identity.
    let res = c
        .post(format!("{base}/api/commits"))
        .header("authorization", &agent)
        .json(&json!({
            "repo": "Breadway/breadboard",
            "sha": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "issue": key_two,
            "agent_name": "other-agent",
            "session_id": "ses_other",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        res.status().as_u16(),
        403,
        "foreign commit attribution refused"
    );
}

#[tokio::test]
async fn unnamed_agent_token_fails_closed_on_claims() {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let human = format!("Bearer {}", app.token);
    ensure_project(&c, &base, &human).await;
    register(&c, &base, &human, "bound-agent", "ses_bound").await;
    let key = create_issue(&c, &base, &human, "unnamed work").await;
    let agent = install_agent_token(&app, "unnamed-token-value", None).await;

    let (status, refused) = claim(&c, &base, &agent, &key, "bound-agent", "ses_bound").await;
    assert_eq!(status, 403, "unnamed credential claim refused: {refused}");
}

/// BB-296: an unbound agent credential has no self-service path to an
/// identity if registration refuses every presented name. name_agent
/// registers with the chosen name, so that first registration must succeed
/// and bind the token to the name; the follow-up agent message it sends then
/// passes the bound rule.
#[tokio::test]
async fn unbound_agent_token_name_agent_bootstrap_binds_and_succeeds() {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let human = format!("Bearer {}", app.token);
    ensure_project(&c, &base, &human).await;
    let key = create_issue(&c, &base, &human, "bootstrap work").await;
    let agent = install_agent_token(&app, "bootstrap-token-value", None).await;

    let res = c
        .post(format!("{base}/api/agents/register"))
        .header("authorization", &agent)
        .json(&json!({
            "agent_name": "fresh-agent",
            "session_id": "ses_fresh",
            "host": "hermes",
        }))
        .send()
        .await
        .unwrap();
    let status = res.status().as_u16();
    let body: Value = res.json().await.unwrap();
    assert_eq!(status, 200, "unbound name_agent registration: {body}");
    assert_eq!(body["agent_name"], "fresh-agent");

    let bound: Option<String> = sqlx::query_scalar(
        "SELECT principal_agent_name FROM api_tokens WHERE token_hash = ?1",
    )
    .bind(sha256_hex("bootstrap-token-value"))
    .fetch_one(&app.db)
    .await
    .unwrap();
    assert_eq!(bound.as_deref(), Some("fresh-agent"));

    let res = c
        .put(format!("{base}/api/agents/message"))
        .header("authorization", &agent)
        .json(&json!({ "agent_name": "fresh-agent", "message": "named at last" }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 200, "agent message after bootstrap");

    let (status, claimed) = claim(&c, &base, &agent, &key, "fresh-agent", "ses_fresh").await;
    assert_eq!(status, 201, "claim after bootstrap: {claimed}");
}

/// BB-296 boundary: before it registers a name the unbound credential still
/// fails closed on ordinary agent writes, and none of those writes creates a
/// binding behind its back.
#[tokio::test]
async fn unbound_agent_token_ordinary_writes_still_fail_closed() {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let human = format!("Bearer {}", app.token);
    ensure_project(&c, &base, &human).await;
    register(&c, &base, &human, "bound-agent", "ses_bound").await;
    let key = create_issue(&c, &base, &human, "still closed").await;
    let agent = install_agent_token(&app, "closed-token-value", None).await;

    let (status, refused) = claim(&c, &base, &agent, &key, "bound-agent", "ses_bound").await;
    assert_eq!(status, 403, "ordinary claim refused: {refused}");
    assert!(
        refused["error"]
            .as_str()
            .unwrap_or_default()
            .contains("carries no agent identity"),
        "{refused}"
    );

    let res = c
        .put(format!("{base}/api/agents/message"))
        .header("authorization", &agent)
        .json(&json!({ "agent_name": "bound-agent", "message": "not yet" }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 403, "ordinary message write refused");

    let still: Option<String> = sqlx::query_scalar(
        "SELECT principal_agent_name FROM api_tokens WHERE token_hash = ?1",
    )
    .bind(sha256_hex("closed-token-value"))
    .fetch_one(&app.db)
    .await
    .unwrap();
    assert_eq!(still, None, "ordinary writes leave the token unbound");
}

/// BB-296: the bootstrap path must not weaken bound credentials. A bound
/// token presenting another name, or omitting its name, still fails on
/// registration and keeps its original binding.
#[tokio::test]
async fn bound_agent_token_mismatched_name_still_rejected() {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let human = format!("Bearer {}", app.token);
    register(&c, &base, &human, "bound-agent", "ses_bound").await;
    register(&c, &base, &human, "other-agent", "ses_other").await;
    let agent = install_agent_token(&app, "bound-register-token", Some("bound-agent")).await;

    let res = c
        .post(format!("{base}/api/agents/register"))
        .header("authorization", &agent)
        .json(&json!({ "agent_name": "other-agent", "session_id": "ses_other" }))
        .send()
        .await
        .unwrap();
    let status = res.status().as_u16();
    let body: Value = res.json().await.unwrap();
    assert_eq!(status, 403, "mismatched registration refused: {body}");
    assert!(
        body["error"]
            .as_str()
            .unwrap_or_default()
            .contains("does not match"),
        "{body}"
    );

    let res = c
        .post(format!("{base}/api/agents/register"))
        .header("authorization", &agent)
        .json(&json!({ "session_id": "ses_bound" }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        res.status().as_u16(),
        403,
        "bound registration omitting the name refused"
    );

    let bound: Option<String> = sqlx::query_scalar(
        "SELECT principal_agent_name FROM api_tokens WHERE token_hash = ?1",
    )
    .bind(sha256_hex("bound-register-token"))
    .fetch_one(&app.db)
    .await
    .unwrap();
    assert_eq!(bound.as_deref(), Some("bound-agent"));
}

/// BB-296 takeover guard: bootstrap cannot bind to an existing live identity
/// owned by the same user, with or without a session_id. The refusal must
/// leave the victim row untouched and the caller token unbound.
#[tokio::test]
async fn unbound_bootstrap_cannot_take_over_existing_live_identity() {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let human = format!("Bearer {}", app.token);
    register(&c, &base, &human, "victim-agent", "ses_victim").await;
    let before: (Option<String>, i64, String) = sqlx::query_as(
        "SELECT session_id, user_id, last_seen FROM agent_sessions WHERE agent_name = 'victim-agent'",
    )
    .fetch_one(&app.db)
    .await
    .unwrap();
    let agent = install_agent_token(&app, "takeover-token-value", None).await;

    // Exact exploit shape: no session_id, existing live name.
    let res = c
        .post(format!("{base}/api/agents/register"))
        .header("authorization", &agent)
        .json(&json!({ "agent_name": "victim-agent" }))
        .send()
        .await
        .unwrap();
    let status = res.status().as_u16();
    let body: Value = res.json().await.unwrap();
    assert_eq!(status, 409, "omitted session_id takeover refused: {body}");
    assert_eq!(bound_name(&app, "takeover-token-value").await, None);
    let after: (Option<String>, i64, String) = sqlx::query_as(
        "SELECT session_id, user_id, last_seen FROM agent_sessions WHERE agent_name = 'victim-agent'",
    )
    .fetch_one(&app.db)
    .await
    .unwrap();
    assert_eq!(after, before, "victim row must not refresh or change");

    // Even with a fresh caller session_id, the existing live name is refused
    // and no attacker session row is inserted.
    let res = c
        .post(format!("{base}/api/agents/register"))
        .header("authorization", &agent)
        .json(&json!({ "agent_name": "victim-agent", "session_id": "ses_attacker" }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 409, "explicit session takeover refused");
    let attacker_rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM agent_sessions WHERE session_id = 'ses_attacker'",
    )
    .fetch_one(&app.db)
    .await
    .unwrap();
    assert_eq!(attacker_rows, 0, "no attacker session row");
    assert_eq!(bound_name(&app, "takeover-token-value").await, None);

    let res = c
        .put(format!("{base}/api/agents/message"))
        .header("authorization", &agent)
        .json(&json!({ "agent_name": "victim-agent", "message": "hijacked" }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 403, "takeover token stays unable to write");
}

/// BB-296 takeover guard across accounts: another user's unbound token
/// cannot bootstrap onto an existing live identity either.
#[tokio::test]
async fn unbound_bootstrap_cannot_take_over_cross_user_identity() {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let human = format!("Bearer {}", app.token);
    register(&c, &base, &human, "victim-agent", "ses_victim").await;
    let attacker_id: i64 = sqlx::query_scalar(
        "INSERT INTO users (forgejo_id, login, display_name) VALUES (2, 'attacker', 'Attacker') RETURNING id",
    )
    .fetch_one(&app.db)
    .await
    .unwrap();
    let attacker = install_agent_token_for(&app, "attacker", "cross-user-token", None).await;

    let res = c
        .post(format!("{base}/api/agents/register"))
        .header("authorization", &attacker)
        .json(&json!({ "agent_name": "victim-agent" }))
        .send()
        .await
        .unwrap();
    let status = res.status().as_u16();
    let body: Value = res.json().await.unwrap();
    assert_eq!(status, 409, "cross-user takeover refused: {body}");
    assert_eq!(bound_name(&app, "cross-user-token").await, None);

    let owner: i64 =
        sqlx::query_scalar("SELECT user_id FROM agent_sessions WHERE agent_name = 'victim-agent'")
            .fetch_one(&app.db)
            .await
            .unwrap();
    assert_ne!(owner, attacker_id, "victim ownership unchanged");

    let res = c
        .put(format!("{base}/api/agents/message"))
        .header("authorization", &attacker)
        .json(&json!({ "agent_name": "victim-agent", "message": "cross-user" }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 403, "cross-user token cannot write");
}

/// BB-296 takeover guard for a name bound on another agent token even when
/// no session, profile or claim row exists yet.
#[tokio::test]
async fn unbound_bootstrap_cannot_bind_name_held_by_another_token() {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let held_token =
        install_agent_token(&app, "held-by-token-value", Some("held-by-token")).await;
    let unbound = install_agent_token(&app, "other-unbound-token", None).await;

    let res = c
        .post(format!("{base}/api/agents/register"))
        .header("authorization", &unbound)
        .json(&json!({ "agent_name": "held-by-token", "session_id": "ses_thief" }))
        .send()
        .await
        .unwrap();
    let status = res.status().as_u16();
    let body: Value = res.json().await.unwrap();
    assert_eq!(status, 409, "token-bound name refused: {body}");
    assert_eq!(bound_name(&app, "other-unbound-token").await, None);
    assert_eq!(
        bound_name(&app, "held-by-token-value").await.as_deref(),
        Some("held-by-token"),
        "existing token binding unchanged"
    );
    let session_rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM agent_sessions WHERE lower(agent_name) = 'held-by-token'",
    )
    .fetch_one(&app.db)
    .await
    .unwrap();
    assert_eq!(session_rows, 0, "refused bootstrap leaves no session row");

    // The existing bound token still owns the binding and can write under it.
    let res = c
        .put(format!("{base}/api/agents/message"))
        .header("authorization", &held_token)
        .json(&json!({ "agent_name": "held-by-token", "message": "still mine" }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 200, "existing bound token still works");
}

/// BB-296: nameless bootstrap must skip a curated name that is only bound on
/// another agent token (no identity row) and still choose a fresh name. A
/// conflict for an explicit unavailable name must also exclude that bound
/// curated name from its alternatives.
#[tokio::test]
async fn unbound_nameless_bootstrap_skips_token_bound_curated_name() {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let user_id: i64 = sqlx::query_scalar("SELECT id FROM users WHERE login = 'tester'")
        .fetch_one(&app.db)
        .await
        .unwrap();
    let now = Utc::now().to_rfc3339();
    for name in breadboard_server::names::CURATED
        .iter()
        .filter(|name| **name != "crumb-marshal")
    {
        sqlx::query(
            "INSERT INTO agent_profiles (user_id, agent_name, message, updated_at)
             VALUES (?1, ?2, 'taken', ?3)",
        )
        .bind(user_id)
        .bind(*name)
        .bind(&now)
        .execute(&app.db)
        .await
        .unwrap();
    }
    let _holder = install_agent_token(&app, "bound-curated-token", Some("crumb-marshal")).await;
    let unbound = install_agent_token(&app, "nameless-curated-token", None).await;

    // Explicit unavailable name: refused, and alternatives exclude the
    // token-bound curated name.
    let res = c
        .post(format!("{base}/api/agents/register"))
        .header("authorization", &unbound)
        .json(&json!({ "agent_name": "crumb-marshal" }))
        .send()
        .await
        .unwrap();
    let status = res.status().as_u16();
    let body: Value = res.json().await.unwrap();
    assert_eq!(status, 409, "token-bound curated name refused: {body}");
    let alternatives: Vec<String> = body["alternatives"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect();
    assert!(
        !alternatives.iter().any(|name| name == "crumb-marshal"),
        "conflict alternatives must exclude token-bound curated name: {alternatives:?}"
    );
    assert_eq!(bound_name(&app, "nameless-curated-token").await, None);

    // Nameless registration must pick a fresh fallback name, not fail on the
    // token-bound curated candidate.
    let res = c
        .post(format!("{base}/api/agents/register"))
        .header("authorization", &unbound)
        .json(&json!({ "session_id": "ses_curated" }))
        .send()
        .await
        .unwrap();
    let status = res.status().as_u16();
    let body: Value = res.json().await.unwrap();
    assert_eq!(status, 200, "nameless bootstrap skips bound curated names: {body}");
    let assigned = body["agent_name"].as_str().unwrap().to_string();
    assert_ne!(assigned, "crumb-marshal", "{body}");
    assert!(
        !breadboard_server::names::CURATED.contains(&assigned.as_str()),
        "assigned name must be fresh when every curated name is unavailable: {assigned}"
    );
    let alternatives: Vec<String> = body["alternatives"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect();
    assert!(
        !alternatives.iter().any(|name| name == "crumb-marshal"),
        "response alternatives exclude token-bound curated name: {alternatives:?}"
    );
    assert!(
        !alternatives.iter().any(|name| name == &assigned),
        "response alternatives exclude assigned name: {alternatives:?}"
    );
    assert_eq!(
        bound_name(&app, "nameless-curated-token").await.as_deref(),
        Some(assigned.as_str())
    );
    assert_eq!(
        bound_name(&app, "bound-curated-token").await.as_deref(),
        Some("crumb-marshal"),
        "holder token binding unchanged"
    );
    let holder_rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM agent_sessions WHERE agent_name = 'crumb-marshal'",
    )
    .fetch_one(&app.db)
    .await
    .unwrap();
    assert_eq!(holder_rows, 0, "bound-only name gained no identity row");
}

/// BB-296 atomicity under contention: two unbound tokens racing the same
/// fresh name produce exactly one binding and one 409, with no side effects
/// from the loser. Both omit session_id to also exercise the old collision
/// bypass shape.
#[tokio::test]
async fn concurrent_unbound_bootstrap_one_fresh_name_binds_once() {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let token_a = install_agent_token(&app, "race-token-a-value", None).await;
    let token_b = install_agent_token(&app, "race-token-b-value", None).await;

    let request = |auth: String| {
        let c = reqwest::Client::new();
        let base = base.clone();
        async move {
            let res = c
                .post(format!("{base}/api/agents/register"))
                .header("authorization", auth)
                .json(&json!({ "agent_name": "race-fresh" }))
                .send()
                .await
                .unwrap();
            let status = res.status().as_u16();
            let text = res.text().await.unwrap();
            (status, text)
        }
    };
    let (first, second) = tokio::join!(request(token_a.clone()), request(token_b.clone()));
    let mut statuses = [first.0, second.0];
    statuses.sort();
    assert_eq!(
        statuses,
        [200, 409],
        "exactly one bootstrap wins: first={}, second={}",
        first.1,
        second.1
    );

    let bound_a = bound_name(&app, "race-token-a-value").await;
    let bound_b = bound_name(&app, "race-token-b-value").await;
    let (winner_token, loser_token) = match (bound_a.as_deref(), bound_b.as_deref()) {
        (Some("race-fresh"), None) => (token_a, token_b),
        (None, Some("race-fresh")) => (token_b, token_a),
        other => panic!("expected exactly one race-fresh binding, got {other:?}"),
    };
    let rows: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM agent_sessions WHERE agent_name = 'race-fresh'")
            .fetch_one(&app.db)
            .await
            .unwrap();
    assert_eq!(rows, 1, "one session row for the winner only");

    let res = c
        .put(format!("{base}/api/agents/message"))
        .header("authorization", &winner_token)
        .json(&json!({ "agent_name": "race-fresh", "message": "won" }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 200, "winner can write");
    let res = c
        .put(format!("{base}/api/agents/message"))
        .header("authorization", &loser_token)
        .json(&json!({ "agent_name": "race-fresh", "message": "lost" }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 403, "loser stays unbound and cannot write");
}

/// BB-296: suggest_agent_names in the MCP registers before returning names,
/// and that registration is nameless when the process has no configured
/// name. Under an unbound credential it must succeed instead of failing with
/// binding_missing_proven, bind the server-assigned name, and keep the bound
/// rename path open so the caller can still pick a suggested alternative.
#[tokio::test]
async fn unbound_agent_token_nameless_registration_for_suggestions_binds() {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let agent = install_agent_token(&app, "suggest-token-value", None).await;

    let res = c
        .post(format!("{base}/api/agents/register"))
        .header("authorization", &agent)
        .json(&json!({ "session_id": "ses_suggest", "host": "hermes" }))
        .send()
        .await
        .unwrap();
    let status = res.status().as_u16();
    let body: Value = res.json().await.unwrap();
    assert_eq!(status, 200, "unbound nameless registration: {body}");
    let assigned = body["agent_name"].as_str().unwrap().to_string();
    let alternatives: Vec<String> = body["alternatives"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect();
    assert!(!assigned.is_empty(), "{body}");
    assert!(!alternatives.is_empty(), "suggestions need alternatives: {body}");

    let bound: Option<String> = sqlx::query_scalar(
        "SELECT principal_agent_name FROM api_tokens WHERE token_hash = ?1",
    )
    .bind(sha256_hex("suggest-token-value"))
    .fetch_one(&app.db)
    .await
    .unwrap();
    assert_eq!(bound.as_deref(), Some(assigned.as_str()));

    let chosen = &alternatives[0];
    let res = c
        .post(format!("{base}/api/agents/{assigned}/rename"))
        .header("authorization", &agent)
        .json(&json!({ "new_name": chosen, "session_id": "ses_suggest" }))
        .send()
        .await
        .unwrap();
    let status = res.status().as_u16();
    let body: Value = res.json().await.unwrap();
    assert_eq!(status, 200, "rename to suggested name: {body}");
    assert_eq!(body["agent_name"], chosen.as_str());

    let bound: Option<String> = sqlx::query_scalar(
        "SELECT principal_agent_name FROM api_tokens WHERE token_hash = ?1",
    )
    .bind(sha256_hex("suggest-token-value"))
    .fetch_one(&app.db)
    .await
    .unwrap();
    assert_eq!(bound.as_deref(), Some(chosen.as_str()));
}

#[tokio::test]
async fn token_binding_follows_a_rename_by_the_holding_session() {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let human = format!("Bearer {}", app.token);
    ensure_project(&c, &base, &human).await;
    register(&c, &base, &human, "bound-agent", "ses_bound").await;
    let agent = install_agent_token(&app, "rename-token-value", Some("bound-agent")).await;

    let res = c
        .post(format!("{base}/api/agents/bound-agent/rename"))
        .header("authorization", &agent)
        .json(&json!({ "new_name": "renamed-agent", "session_id": "ses_bound" }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 200, "rename by holding session");

    let bound: String = sqlx::query_scalar(
        "SELECT principal_agent_name FROM api_tokens WHERE principal_kind = 'agent'",
    )
    .fetch_one(&app.db)
    .await
    .unwrap();
    assert_eq!(bound, "renamed-agent", "token binding followed the rename");

    register(&c, &base, &human, "renamed-agent", "ses_bound").await;
    let key = create_issue(&c, &base, &human, "renamed work").await;
    let (status, _) = claim(&c, &base, &agent, &key, "renamed-agent", "ses_bound").await;
    assert_eq!(status, 201, "claim under renamed identity");
    let key_two = create_issue(&c, &base, &human, "old name work").await;
    let (status, _) = claim(&c, &base, &agent, &key_two, "bound-agent", "ses_bound").await;
    assert_eq!(status, 403, "old identity no longer passes");
}

/// Artifact uploads record a presented uploader identity (BB-277 rework):
/// both the multipart route and the base64 route the MCP attach tools use
/// must refuse a bound credential presenting a foreign name, refuse a bound
/// credential omitting the name, and refuse any presented name from a
/// credential with no bound identity, persisting no artifact row on refusal.
/// Human attribution uploads keep working unchanged.
#[tokio::test]
async fn artifact_uploads_are_bound_to_the_minted_identity() {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let human = format!("Bearer {}", app.token);
    ensure_project(&c, &base, &human).await;
    register(&c, &base, &human, "bound-agent", "ses_bound").await;
    register(&c, &base, &human, "other-agent", "ses_other").await;
    let key = create_issue(&c, &base, &human, "artifact evidence").await;
    let agent = install_agent_token(&app, "artifact-token-value", Some("bound-agent")).await;
    let unnamed = install_agent_token(&app, "artifact-unnamed-value", None).await;

    let artifact_count = |app: &tu::TestApp, key: String| {
        let db = app.db.clone();
        async move {
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM issue_artifacts ia
                   JOIN issues i ON i.id = ia.issue_id WHERE i.key = ?1",
            )
            .bind(key)
            .fetch_one(&db)
            .await
            .unwrap()
        }
    };
    assert_eq!(artifact_count(&app, key.clone()).await, 0);

    // Base64 route: foreign presenter refused, nothing persisted.
    let res = c
        .post(format!("{base}/api/issues/{key}/artifacts/base64"))
        .header("authorization", &agent)
        .json(&json!({
            "filename": "note.txt",
            "mime": "text/plain",
            "kind": "other",
            "data_base64": "aGVsbG8gYXJ0aWZhY3Q=",
            "agent_name": "other-agent",
            "session_id": "ses_other",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 403, "foreign base64 uploader refused");
    assert_eq!(artifact_count(&app, key.clone()).await, 0, "no row persisted");

    // Base64 route: bound presenter uploads under its own name.
    let res = c
        .post(format!("{base}/api/issues/{key}/artifacts/base64"))
        .header("authorization", &agent)
        .json(&json!({
            "filename": "note.txt",
            "mime": "text/plain",
            "kind": "other",
            "data_base64": "aGVsbG8gYXJ0aWZhY3Q=",
            "agent_name": "bound-agent",
            "session_id": "ses_bound",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 201, "bound base64 upload");
    let created: Value = res.json().await.unwrap();
    assert_eq!(created["uploader_agent"], "bound-agent");
    assert_eq!(artifact_count(&app, key.clone()).await, 1);

    // Base64 route: bound credential omitting the name fails closed here,
    // because the upload itself is the identity assertion.
    let res = c
        .post(format!("{base}/api/issues/{key}/artifacts/base64"))
        .header("authorization", &agent)
        .json(&json!({
            "filename": "note.txt",
            "mime": "text/plain",
            "kind": "other",
            "data_base64": "aGVsbG8gYXJ0aWZhY3Q=",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 403, "bound credential omitting agent_name refused");
    assert_eq!(artifact_count(&app, key.clone()).await, 1, "no row persisted");

    // Base64 route: a credential with no bound identity may not present
    // any agent name.
    let res = c
        .post(format!("{base}/api/issues/{key}/artifacts/base64"))
        .header("authorization", &unnamed)
        .json(&json!({
            "filename": "note.txt",
            "mime": "text/plain",
            "kind": "other",
            "data_base64": "aGVsbG8gYXJ0aWZhY3Q=",
            "agent_name": "bound-agent",
            "session_id": "ses_bound",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 403, "unnamed credential presenting a name refused");
    assert_eq!(artifact_count(&app, key.clone()).await, 1, "no row persisted");

    // Base64 route: human attribution is preserved unchanged.
    let res = c
        .post(format!("{base}/api/issues/{key}/artifacts/base64"))
        .header("authorization", &human)
        .json(&json!({
            "filename": "note.txt",
            "mime": "text/plain",
            "kind": "other",
            "data_base64": "aGVsbG8gYXJ0aWZhY3Q=",
            "agent_name": "other-agent",
            "session_id": "ses_other",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 201, "human attribution upload");
    let created: Value = res.json().await.unwrap();
    assert_eq!(created["uploader_agent"], "other-agent");
    assert_eq!(artifact_count(&app, key.clone()).await, 2);

    // Multipart route: same enforcement through the shared resolution.
    let multipart = |boundary: &str, agent_name: &str, session_id: &str| {
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"kind\"\r\n\r\ndiff\r\n\
             --{boundary}\r\nContent-Disposition: form-data; name=\"agent_name\"\r\n\r\n{agent_name}\r\n\
             --{boundary}\r\nContent-Disposition: form-data; name=\"session_id\"\r\n\r\n{session_id}\r\n\
             --{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"change.patch\"\r\nContent-Type: text/x-diff\r\n\r\n--- a\n+++ b\n\
             \r\n--{boundary}--\r\n"
        )
    };
    let res = c
        .post(format!("{base}/api/issues/{key}/artifacts"))
        .header("authorization", &agent)
        .header("content-type", "multipart/form-data; boundary=----bb277a")
        .body(multipart("----bb277a", "other-agent", "ses_other"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 403, "foreign multipart uploader refused");
    assert_eq!(artifact_count(&app, key.clone()).await, 2, "no row persisted");

    let res = c
        .post(format!("{base}/api/issues/{key}/artifacts"))
        .header("authorization", &agent)
        .header("content-type", "multipart/form-data; boundary=----bb277b")
        .body(multipart("----bb277b", "bound-agent", "ses_bound"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 201, "bound multipart upload");
    let created: Value = res.json().await.unwrap();
    assert_eq!(created["uploader_agent"], "bound-agent");
    assert_eq!(artifact_count(&app, key.clone()).await, 3);
}

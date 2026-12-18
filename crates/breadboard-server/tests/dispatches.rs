//! Dispatches (BB-155): deterministic assignment to a named agent.
//!
//! While a dispatch stands, only the named agent can take the exclusive
//! claim; unassigning returns the issue to the pool. Paused, unknown and
//! budget-full targets are refused at dispatch time rather than falling
//! back to first-come claiming.

mod common;

use breadboard_server::auth::sha256_hex;
use chrono::Utc;
use common as tu;
use serde_json::{json, Value};

async fn ensure_project(c: &reqwest::Client, base: &str, auth: &str) {
    let resp = c
        .post(format!("{base}/api/projects"))
        .header("authorization", auth)
        .json(&json!({ "key": "DISP", "name": "Dispatch work" }))
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success(), "project setup failed");
}

async fn create_issue(c: &reqwest::Client, base: &str, auth: &str, title: &str) -> Value {
    c.post(format!("{base}/api/issues"))
        .header("authorization", auth)
        .json(&json!({ "title": title, "project": "DISP" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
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

async fn claim(
    c: &reqwest::Client,
    base: &str,
    auth: &str,
    key: &str,
    agent: &str,
    session: &str,
    mode: Option<&str>,
) -> (u16, Value) {
    let mut body = json!({ "agent_name": agent, "session_id": session });
    if let Some(mode) = mode {
        body["mode"] = json!(mode);
    }
    let res = c
        .post(format!("{base}/api/issues/{key}/claim"))
        .header("authorization", auth)
        .json(&body)
        .send()
        .await
        .unwrap();
    let status = res.status().as_u16();
    // The claim endpoint answers 201 Created; normalize so assertions read
    // as success versus refusal.
    let status = if status == 201 { 200 } else { status };
    (status, res.json().await.unwrap_or(Value::Null))
}

async fn dispatch(
    c: &reqwest::Client,
    base: &str,
    auth: &str,
    key: &str,
    target: &str,
    from: Option<&str>,
    note: &str,
) -> (u16, Value) {
    let mut body = json!({ "agent_name": target, "note": note });
    if let Some(from) = from {
        body["from_agent_name"] = json!(from);
    }
    let res = c
        .post(format!("{base}/api/issues/{key}/dispatch"))
        .header("authorization", auth)
        .json(&body)
        .send()
        .await
        .unwrap();
    let status = res.status().as_u16();
    (status, res.json().await.unwrap_or(Value::Null))
}

async fn clear_dispatch(
    c: &reqwest::Client,
    base: &str,
    auth: &str,
    key: &str,
    from: Option<&str>,
) -> (u16, Value) {
    let mut body = json!({});
    if let Some(from) = from {
        body["from_agent_name"] = json!(from);
    }
    let res = c
        .post(format!("{base}/api/issues/{key}/dispatch/clear"))
        .header("authorization", auth)
        .json(&body)
        .send()
        .await
        .unwrap();
    let status = res.status().as_u16();
    (status, res.json().await.unwrap_or(Value::Null))
}

async fn get_dispatch(c: &reqwest::Client, base: &str, auth: &str, key: &str) -> Value {
    c.get(format!("{base}/api/issues/{key}/dispatch"))
        .header("authorization", auth)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}

/// Install an agent-principal token bound to one agent identity (BB-258).
async fn install_agent_token(app: &tu::TestApp, token: &str, agent: &str) -> String {
    let id: i64 = sqlx::query_scalar("SELECT id FROM users WHERE login = 'tester'")
        .fetch_one(&app.db)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO api_tokens (user_id, name, token_hash, created_at, principal_kind, principal_agent_name)
         VALUES (?1, 'agent-test', ?2, ?3, 'agent', ?4)",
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

#[tokio::test]
async fn dispatch_gates_claiming_and_completes_on_target_claim() {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let auth = format!("Bearer {}", app.token);
    ensure_project(&c, &base, &auth).await;
    register(&c, &base, &auth, "crumb-target", "ses_target").await;
    register(&c, &base, &auth, "crumb-rival", "ses_rival").await;
    let issue = create_issue(&c, &base, &auth, "dispatched work").await;
    let key = issue["key"].as_str().unwrap().to_string();

    let (status, record) =
        dispatch(&c, &base, &auth, &key, "crumb-target", None, "start here").await;
    assert_eq!(status, 200, "dispatch record: {record}");
    assert_eq!(record["status"], "active");
    assert_eq!(record["agent_name"], "crumb-target");
    assert_eq!(record["dispatched_by_login"], "tester");
    assert!(record.get("dispatched_by_agent_name").is_none());

    // The target was woken through the normal DM push machinery, with the
    // issue identified in the message.
    let pushes: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM chat_pushes WHERE member = 'agent:crumb-target'")
            .fetch_one(&app.db)
            .await
            .unwrap();
    assert_eq!(pushes, 1, "one push queued for the dispatched agent");
    let body: String = sqlx::query_scalar(
        "SELECT body FROM chat_messages WHERE body LIKE ?1 ORDER BY id DESC LIMIT 1",
    )
    .bind(format!("%{key}%"))
    .fetch_one(&app.db)
    .await
    .unwrap();
    assert!(
        body.contains("assigned to you"),
        "DM identifies the work: {body}"
    );

    // The queue shows on the target's roster card.
    let roster: Value = c
        .get(format!("{base}/api/agents/roster"))
        .header("authorization", &auth)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let entry = roster
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["agent_name"] == "crumb-target")
        .expect("target roster entry");
    assert_eq!(entry["dispatches"].as_array().unwrap().len(), 1);
    assert_eq!(entry["dispatches"][0]["issue_key"], key);
    assert_eq!(entry["dispatches"][0]["note"], "start here");

    // A rival exclusive claim is refused by name while the dispatch stands.
    let (status, refused) = claim(&c, &base, &auth, &key, "crumb-rival", "ses_rival", None).await;
    assert_eq!(status, 409, "rival claim refused: {refused}");
    assert!(
        refused["error"]
            .as_str()
            .unwrap()
            .contains("dispatched to 'crumb-target'"),
        "refusal names the dispatched agent: {refused}"
    );

    // The target claims normally, and the dispatch completes.
    let (status, _) = claim(&c, &base, &auth, &key, "crumb-target", "ses_target", None).await;
    assert_eq!(status, 200);
    let after = get_dispatch(&c, &base, &auth, &key).await;
    assert_eq!(after["dispatch"]["status"], "claimed");

    let queue: Value = c
        .get(format!("{base}/api/agents/crumb-target/dispatches"))
        .header("authorization", &auth)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        queue.as_array().unwrap().len(),
        0,
        "claimed work leaves the queue"
    );
}

#[tokio::test]
async fn unassign_restores_pool_claiming() {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let auth = format!("Bearer {}", app.token);
    ensure_project(&c, &base, &auth).await;
    register(&c, &base, &auth, "crumb-target", "ses_target").await;
    register(&c, &base, &auth, "crumb-rival", "ses_rival").await;
    let issue = create_issue(&c, &base, &auth, "pool work").await;
    let key = issue["key"].as_str().unwrap().to_string();

    let (status, _) = dispatch(&c, &base, &auth, &key, "crumb-target", None, "").await;
    assert_eq!(status, 200);

    let (status, cleared) = clear_dispatch(&c, &base, &auth, &key, None).await;
    assert_eq!(status, 200, "cleared record: {cleared}");
    assert_eq!(cleared["status"], "cleared");
    assert_eq!(cleared["cleared_reason"], "unassigned");

    // Back in the pool: the rival's first-come claim now wins.
    let (status, _) = claim(&c, &base, &auth, &key, "crumb-rival", "ses_rival", None).await;
    assert_eq!(status, 200);

    // Clearing again finds nothing active.
    let (status, _) = clear_dispatch(&c, &base, &auth, &key, None).await;
    assert_eq!(status, 404);
}

#[tokio::test]
async fn paused_unknown_and_full_targets_are_refused() {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let auth = format!("Bearer {}", app.token);
    ensure_project(&c, &base, &auth).await;
    let issue = create_issue(&c, &base, &auth, "gated work").await;
    let key = issue["key"].as_str().unwrap().to_string();

    // Unknown name: fail closed, no row.
    let (status, refused) = dispatch(&c, &base, &auth, &key, "crumb-ghost", None, "").await;
    assert_eq!(status, 409);
    assert!(
        refused["error"]
            .as_str()
            .unwrap()
            .contains("not a known roster name"),
        "error: {refused}"
    );
    assert_eq!(
        get_dispatch(&c, &base, &auth, &key).await["dispatch"],
        Value::Null
    );

    // Paused agent: refused until resumed.
    register(&c, &base, &auth, "crumb-paused", "ses_paused").await;
    let resp = c
        .post(format!("{base}/api/agents/crumb-paused/pause"))
        .header("authorization", &auth)
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success(), "pause failed");
    let (status, refused) = dispatch(&c, &base, &auth, &key, "crumb-paused", None, "").await;
    assert_eq!(status, 409);
    assert!(
        refused["error"].as_str().unwrap().contains("paused"),
        "error: {refused}"
    );

    // Budget-full agent: a live claim at the per-agent cap refuses new work.
    let app2 = tu::spawn_with_claim_limits(1, 100).await;
    let base2 = format!("http://{}", app2.addr);
    let auth2 = format!("Bearer {}", app2.token);
    ensure_project(&c, &base2, &auth2).await;
    register(&c, &base2, &auth2, "crumb-full", "ses_full").await;
    let first = create_issue(&c, &base2, &auth2, "first").await;
    let second = create_issue(&c, &base2, &auth2, "second").await;
    let (status, _) = claim(
        &c,
        &base2,
        &auth2,
        first["key"].as_str().unwrap(),
        "crumb-full",
        "ses_full",
        None,
    )
    .await;
    assert_eq!(status, 200);
    let (status, refused) = dispatch(
        &c,
        &base2,
        &auth2,
        second["key"].as_str().unwrap(),
        "crumb-full",
        None,
        "",
    )
    .await;
    assert_eq!(status, 409, "full agent refused: {refused}");
    assert!(
        refused["error"]
            .as_str()
            .unwrap()
            .contains("limit 1 per agent"),
        "budget reason: {refused}"
    );
}

#[tokio::test]
async fn already_claimed_issue_cannot_be_dispatched() {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let auth = format!("Bearer {}", app.token);
    ensure_project(&c, &base, &auth).await;
    register(&c, &base, &auth, "crumb-target", "ses_target").await;
    register(&c, &base, &auth, "crumb-rival", "ses_rival").await;
    let issue = create_issue(&c, &base, &auth, "claimed work").await;
    let key = issue["key"].as_str().unwrap().to_string();

    let (status, _) = claim(&c, &base, &auth, &key, "crumb-rival", "ses_rival", None).await;
    assert_eq!(status, 200);

    let (status, refused) = dispatch(&c, &base, &auth, &key, "crumb-target", None, "").await;
    assert_eq!(status, 409);
    assert!(
        refused["error"]
            .as_str()
            .unwrap()
            .contains("already claimed by 'crumb-rival'"),
        "error: {refused}"
    );
}

#[tokio::test]
async fn agent_credential_dispatch_identity_is_bound_to_the_token() {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let auth = format!("Bearer {}", app.token);
    ensure_project(&c, &base, &auth).await;
    register(&c, &base, &auth, "crumb-boss", "ses_boss").await;
    register(&c, &base, &auth, "crumb-target", "ses_target").await;
    register(&c, &base, &auth, "crumb-rival", "ses_rival").await;
    let boss_auth = install_agent_token(&app, "boss-token-bb155", "crumb-boss").await;
    let rival_auth = install_agent_token(&app, "rival-token-bb155", "crumb-rival").await;
    let target_auth = install_agent_token(&app, "target-token-bb155", "crumb-target").await;

    let issue = create_issue(&c, &base, &auth, "orchestrated work").await;
    let key = issue["key"].as_str().unwrap().to_string();

    // A presented name that is not the token's proven identity is refused.
    let (status, refused) = dispatch(
        &c,
        &base,
        &boss_auth,
        &key,
        "crumb-target",
        Some("crumb-rival"),
        "",
    )
    .await;
    assert_eq!(status, 403, "mismatched identity refused: {refused}");
    assert!(
        refused["error"]
            .as_str()
            .unwrap()
            .contains("does not match"),
        "error: {refused}"
    );

    // The proven identity dispatches and is recorded as the dispatcher.
    let (status, record) = dispatch(
        &c,
        &base,
        &boss_auth,
        &key,
        "crumb-target",
        Some("crumb-boss"),
        "go",
    )
    .await;
    assert_eq!(status, 200, "record: {record}");
    assert_eq!(record["dispatched_by_agent_name"], "crumb-boss");

    // Self-dispatch is refused: claim it directly instead.
    let (status, refused) = dispatch(
        &c,
        &base,
        &boss_auth,
        &key,
        "crumb-boss",
        Some("crumb-boss"),
        "",
    )
    .await;
    assert_eq!(status, 400, "self dispatch refused: {refused}");

    // A third agent cannot clear someone else's dispatch.
    let (status, _) = clear_dispatch(&c, &base, &rival_auth, &key, Some("crumb-rival")).await;
    assert_eq!(status, 403);

    // The dispatched agent itself can clear (decline the work).
    let (status, cleared) =
        clear_dispatch(&c, &base, &target_auth, &key, Some("crumb-target")).await;
    assert_eq!(status, 200, "target cleared: {cleared}");
    assert_eq!(cleared["status"], "cleared");
}

#[tokio::test]
async fn replacing_a_dispatch_moves_the_assignment() {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let auth = format!("Bearer {}", app.token);
    ensure_project(&c, &base, &auth).await;
    register(&c, &base, &auth, "crumb-a", "ses_a").await;
    register(&c, &base, &auth, "crumb-b", "ses_b").await;
    let issue = create_issue(&c, &base, &auth, "reassigned work").await;
    let key = issue["key"].as_str().unwrap().to_string();
    let issue_id = issue["id"].as_i64().unwrap();

    let (status, _) = dispatch(&c, &base, &auth, &key, "crumb-a", None, "").await;
    assert_eq!(status, 200);
    let (status, record) = dispatch(&c, &base, &auth, &key, "crumb-b", None, "").await;
    assert_eq!(status, 200);
    assert_eq!(record["agent_name"], "crumb-b");

    let replaced: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM issue_dispatches
          WHERE issue_id = ?1 AND status = 'cleared' AND cleared_reason LIKE 'replaced%'",
    )
    .bind(issue_id)
    .fetch_one(&app.db)
    .await
    .unwrap();
    assert_eq!(replaced, 1, "the old assignment is kept as cleared history");

    let (status, _) = claim(&c, &base, &auth, &key, "crumb-a", "ses_a", None).await;
    assert_eq!(status, 409, "previous assignee can no longer claim");
    let (status, _) = claim(&c, &base, &auth, &key, "crumb-b", "ses_b", None).await;
    assert_eq!(status, 200);
}

#[tokio::test]
async fn intent_claims_are_not_gated_by_dispatch() {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let auth = format!("Bearer {}", app.token);
    ensure_project(&c, &base, &auth).await;
    register(&c, &base, &auth, "crumb-target", "ses_target").await;
    register(&c, &base, &auth, "crumb-rival", "ses_rival").await;
    let issue = create_issue(&c, &base, &auth, "intent-visible work").await;
    let key = issue["key"].as_str().unwrap().to_string();

    let (status, _) = dispatch(&c, &base, &auth, &key, "crumb-target", None, "").await;
    assert_eq!(status, 200);

    // An intent only signals interest (planning visibility); it neither
    // claims the work nor blocks the dispatched agent.
    let (status, _) = claim(
        &c,
        &base,
        &auth,
        &key,
        "crumb-rival",
        "ses_rival",
        Some("intent"),
    )
    .await;
    assert_eq!(status, 200, "rival intent stays a soft signal");
    let (status, _) = claim(&c, &base, &auth, &key, "crumb-target", "ses_target", None).await;
    assert_eq!(status, 200, "dispatched agent still claims");
}

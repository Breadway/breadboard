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

/// Install an agent-principal token. `agent` is the bound identity, or None
/// for a token minted without one.
async fn install_agent_token(app: &tu::TestApp, token: &str, agent: Option<&str>) -> String {
    let id: i64 = sqlx::query_scalar("SELECT id FROM users WHERE login = 'tester'")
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

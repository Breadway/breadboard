//! Review requests: notify the reviewer, show on both sides, gate `done`, and
//! escalate a request that sits untouched.

mod common;
use breadboard_server::auth::sha256_hex;
use chrono::Utc;
use common as tu;
use serde_json::{json, Value};

async fn project_and_issue(base: &str, auth: &str) -> String {
    let c = reqwest::Client::new();
    c.post(format!("{base}/api/projects"))
        .header("authorization", auth)
        .json(&json!({ "key": "BREAD", "name": "bread" }))
        .send()
        .await
        .unwrap();
    let created: Value = c
        .post(format!("{base}/api/issues"))
        .header("authorization", auth)
        .json(&json!({ "title": "review me", "project": "BREAD" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    created["key"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn review_request_notifies_and_gates_done_until_approved() {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let auth = format!("Bearer {}", app.token);
    let key = project_and_issue(&base, &auth).await;

    // A second human, with their own bearer token.
    let reviewer_id: i64 = sqlx::query_scalar(
        "INSERT INTO users (forgejo_id, login, display_name) VALUES (2, 'reviewer', 'Reviewer') RETURNING id",
    )
    .fetch_one(&app.db)
    .await
    .unwrap();
    let reviewer_token = "reviewer-token-abcdef".to_string();
    sqlx::query(
        "INSERT INTO api_tokens (user_id, name, token_hash, created_at) VALUES (?1, 'test', ?2, ?3)",
    )
    .bind(reviewer_id)
    .bind(sha256_hex(&reviewer_token))
    .bind(Utc::now().to_rfc3339())
    .execute(&app.db)
    .await
    .unwrap();
    let reviewer_auth = format!("Bearer {reviewer_token}");

    // File the request. The reviewer is notified through the normal bell.
    let created: Value = c
        .post(format!("{base}/api/issues/{key}/reviews"))
        .header("authorization", &auth)
        .json(&json!({
            "reviewer": "reviewer",
            "pr_url": "https://git.breadway.dev/Breadway/breadboard/pulls/99",
            "note": "please look at the gate"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(created["state"], "requested");
    assert_eq!(created["reviewer_kind"], "human");
    assert_eq!(created["reviewer_id"], json!(reviewer_id));
    let review_id = created["id"].as_i64().unwrap();

    // The requester cannot approve their own request and clear the gate.
    let self_approve = c
        .patch(format!("{base}/api/reviews/{review_id}"))
        .header("authorization", &auth)
        .json(&json!({ "state": "approved" }))
        .send()
        .await
        .unwrap();
    assert_eq!(self_approve.status(), 403);

    let notified: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM notifications WHERE user_id = ?1 AND kind = 'review'",
    )
    .bind(reviewer_id)
    .fetch_one(&app.db)
    .await
    .unwrap();
    assert_eq!(notified, 1, "reviewer should have a review notification");

    // Shows on the issue and in the reviewer's queue.
    let for_issue: Vec<Value> = c
        .get(format!("{base}/api/issues/{key}/reviews"))
        .header("authorization", &auth)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(for_issue.len(), 1);
    assert_eq!(for_issue[0]["issue_key"], key);

    let queue: Vec<Value> = c
        .get(format!(
            "{base}/api/reviews?reviewer=reviewer&outstanding=true"
        ))
        .header("authorization", &reviewer_auth)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(queue.len(), 1);
    assert_eq!(queue[0]["id"], json!(review_id));

    // An outstanding request blocks done, exactly like CI.
    let blocked = c
        .patch(format!("{base}/api/issues/{key}"))
        .header("authorization", &auth)
        .json(&json!({ "status": "done" }))
        .send()
        .await
        .unwrap();
    assert_eq!(blocked.status(), 409);
    let still: Value = c
        .get(format!("{base}/api/issues/{key}"))
        .header("authorization", &auth)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(still["status"], "backlog");

    // Accepting is recorded but does not resolve the request.
    let accepted: Value = c
        .patch(format!("{base}/api/reviews/{review_id}"))
        .header("authorization", &reviewer_auth)
        .json(&json!({ "state": "accepted" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(accepted["state"], "accepted");
    assert!(accepted["responded_at"].is_string());
    let blocked = c
        .patch(format!("{base}/api/issues/{key}"))
        .header("authorization", &auth)
        .json(&json!({ "status": "done" }))
        .send()
        .await
        .unwrap();
    assert_eq!(blocked.status(), 409);

    // Changes requested is an outcome, not an approval.
    let changes: Value = c
        .patch(format!("{base}/api/reviews/{review_id}"))
        .header("authorization", &reviewer_auth)
        .json(&json!({ "state": "changes_requested", "note": "the gate needs a test" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(changes["state"], "changes_requested");
    let requester_notified: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM notifications WHERE user_id = (SELECT id FROM users WHERE login = 'tester') AND kind = 'review'",
    )
    .fetch_one(&app.db)
    .await
    .unwrap();
    assert!(
        requester_notified >= 1,
        "the requester should hear about the outcome"
    );

    // Approval resolves it, and only then does done succeed.
    let approved: Value = c
        .patch(format!("{base}/api/reviews/{review_id}"))
        .header("authorization", &reviewer_auth)
        .json(&json!({ "state": "approved" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(approved["state"], "approved");
    let done = c
        .patch(format!("{base}/api/issues/{key}"))
        .header("authorization", &auth)
        .json(&json!({ "status": "done" }))
        .send()
        .await
        .unwrap();
    assert_eq!(done.status(), 200);

    // An approved request is history: a fresh round can be filed, but a
    // duplicate active request is a conflict.
    c.post(format!("{base}/api/issues/{key}/reviews"))
        .header("authorization", &auth)
        .json(&json!({ "reviewer": "reviewer", "pr_number": 100 }))
        .send()
        .await
        .unwrap();
    let dup = c
        .post(format!("{base}/api/issues/{key}/reviews"))
        .header("authorization", &auth)
        .json(&json!({ "reviewer": "reviewer", "pr_number": 101 }))
        .send()
        .await
        .unwrap();
    assert_eq!(dup.status(), 409);
}

async fn add_user_with_token(app: &tu::TestApp, forgejo_id: i64, login: &str, token: &str) -> i64 {
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO users (forgejo_id, login, display_name) VALUES (?1, ?2, ?2) RETURNING id",
    )
    .bind(forgejo_id)
    .bind(login)
    .fetch_one(&app.db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO api_tokens (user_id, name, token_hash, created_at, principal_kind)
         VALUES (?1, 'test', ?2, ?3, 'human')",
    )
    .bind(id)
    .bind(sha256_hex(token))
    .bind(Utc::now().to_rfc3339())
    .execute(&app.db)
    .await
    .unwrap();
    id
}

#[tokio::test]
async fn agent_reviewers_use_the_same_records_and_chat_push_path() {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let auth = format!("Bearer {}", app.token);
    let key = project_and_issue(&base, &auth).await;

    // The requester is a separate editor. Agents are owner-only, so the
    // instance owner registers the agent and authorizes its outcome.
    let requester_id = add_user_with_token(&app, 3, "requester", "requester-token-abcdef").await;
    let requester_auth = "Bearer requester-token-abcdef";
    let _bystander_id = add_user_with_token(&app, 4, "bystander", "bystander-token-abcdef").await;
    let bystander_auth = "Bearer bystander-token-abcdef";
    let project_id: i64 = sqlx::query_scalar("SELECT id FROM projects WHERE key = 'BREAD'")
        .fetch_one(&app.db)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO project_shares (project_id, user_id, role, created_at) VALUES (?1, ?2, 'editor', '2026-01-01T00:00:00Z')",
    )
    .bind(project_id)
    .bind(requester_id)
    .execute(&app.db)
    .await
    .unwrap();

    let registered: Value = c
        .post(format!("{base}/api/agents/register"))
        .header("authorization", &auth)
        .json(&json!({ "agent_name": "Zesty Rye" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(registered["agent_name"], "zesty rye");

    // Kind omitted on purpose: a registered space-named agent must be
    // inferred as an agent, canonicalized, and pushed to its chat inbox.
    let created: Value = c
        .post(format!("{base}/api/issues/{key}/reviews"))
        .header("authorization", requester_auth)
        .json(&json!({
            "reviewer": "Zesty Rye",
            "pr_number": 42,
            "pr_repo": "Breadway/breadboard"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(created["reviewer_kind"], "agent");
    assert_eq!(created["reviewer"], "zesty rye");
    assert_eq!(created["reviewer_id"], json!(1));

    // The agent is woken through the existing chat push inbox.
    let pushes: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM chat_pushes WHERE member = 'agent:zesty rye'")
            .fetch_one(&app.db)
            .await
            .unwrap();
    assert_eq!(pushes, 1, "agent reviewer should get a DM push");

    // Both spellings of the name find the queue.
    for reviewer in ["Zesty%20Rye", "zesty-rye"] {
        let queue: Vec<Value> = c
            .get(format!(
                "{base}/api/reviews?reviewer={reviewer}&outstanding=true"
            ))
            .header("authorization", &auth)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(queue.len(), 1, "queue for {reviewer}");
    }

    let id = created["id"].as_i64().unwrap();

    // The requester cannot approve their own request.
    let self_approve = c
        .patch(format!("{base}/api/reviews/{id}"))
        .header("authorization", requester_auth)
        .json(&json!({ "state": "approved" }))
        .send()
        .await
        .unwrap();
    assert_eq!(self_approve.status(), 403);

    // A different agent name does not authorize the outcome.
    let wrong = c
        .patch(format!("{base}/api/reviews/{id}"))
        .header("authorization", bystander_auth)
        .json(&json!({ "state": "approved", "agent_name": "Snazzy Bagel" }))
        .send()
        .await
        .unwrap();
    assert_eq!(wrong.status(), 403);

    // A human who does not own the agent cannot record its outcome merely by
    // presenting that agent's reviewer name.
    for presented in ["Zesty Rye", "zesty-rye"] {
        let forged = c
            .patch(format!("{base}/api/reviews/{id}"))
            .header("authorization", bystander_auth)
            .json(&json!({ "state": "approved", "agent_name": presented }))
            .send()
            .await
            .unwrap();
        assert_eq!(forged.status(), 403, "forged name {presented}");
    }
    let after_forged: Vec<Value> = c
        .get(format!("{base}/api/issues/{key}/reviews"))
        .header("authorization", &auth)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(after_forged[0]["state"], "requested");

    // The named agent, written hyphenated, can approve.
    let ok: Value = c
        .patch(format!("{base}/api/reviews/{id}"))
        .header("authorization", &auth)
        .json(&json!({ "state": "approved", "agent_name": "zesty-rye" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ok["state"], "approved");

    // With the agent's request approved, done is allowed again.
    let done = c
        .patch(format!("{base}/api/issues/{key}"))
        .header("authorization", &auth)
        .json(&json!({ "status": "done" }))
        .send()
        .await
        .unwrap();
    assert_eq!(done.status(), 200);
}

#[tokio::test]
async fn bystander_variant_registration_cannot_spoof_agent_review() {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let auth = format!("Bearer {}", app.token);
    let key = project_and_issue(&base, &auth).await;

    let requester_id = add_user_with_token(&app, 9, "requester", "requester-token-variant").await;
    let requester_auth = "Bearer requester-token-variant";
    let bystander_id = add_user_with_token(&app, 10, "bystander", "bystander-token-variant").await;
    let bystander_auth = "Bearer bystander-token-variant";
    let project_id: i64 = sqlx::query_scalar("SELECT id FROM projects WHERE key = 'BREAD'")
        .fetch_one(&app.db)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO project_shares (project_id, user_id, role, created_at) VALUES (?1, ?2, 'editor', '2026-01-01T00:00:00Z')",
    )
    .bind(project_id)
    .bind(requester_id)
    .execute(&app.db)
    .await
    .unwrap();

    let registered: Value = c
        .post(format!("{base}/api/agents/register"))
        .header("authorization", &auth)
        .json(&json!({ "agent_name": "Zesty Rye", "session_id": "ses_owner" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(registered["agent_name"], "zesty rye");

    let created: Value = c
        .post(format!("{base}/api/issues/{key}/reviews"))
        .header("authorization", requester_auth)
        .json(&json!({
            "reviewer": "Zesty Rye",
            "pr_number": 43,
            "pr_repo": "Breadway/breadboard"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(created["reviewer_kind"], "agent");
    let id = created["id"].as_i64().unwrap();

    // A bystander cannot register the alternate space/hyphen spelling of an
    // agent identity owned by another user.
    let variant = c
        .post(format!("{base}/api/agents/register"))
        .header("authorization", bystander_auth)
        .json(&json!({ "agent_name": "zesty-rye", "session_id": "ses_bystander" }))
        .send()
        .await
        .unwrap();
    assert_eq!(variant.status(), 409);
    let leaked: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM agent_sessions WHERE lower(agent_name) = 'zesty-rye' AND user_id = ?1",
    )
    .bind(bystander_id)
    .fetch_one(&app.db)
    .await
    .unwrap();
    assert_eq!(
        leaked, 0,
        "refused variant registration must not leave a row"
    );

    for presented in ["Zesty Rye", "zesty-rye"] {
        let forged = c
            .patch(format!("{base}/api/reviews/{id}"))
            .header("authorization", bystander_auth)
            .json(&json!({ "state": "approved", "agent_name": presented }))
            .send()
            .await
            .unwrap();
        assert_eq!(forged.status(), 403, "forged name {presented}");
    }

    // Defense in depth: even a legacy duplicate identity record owned by the
    // bystander cannot authorize the outcome while the owner also holds the
    // canonical identity.
    sqlx::query(
        "INSERT INTO agent_profiles (user_id, agent_name, message, updated_at)
         VALUES (?1, 'zesty-rye', 'legacy duplicate', ?2)",
    )
    .bind(bystander_id)
    .bind(Utc::now().to_rfc3339())
    .execute(&app.db)
    .await
    .unwrap();
    let legacy = c
        .patch(format!("{base}/api/reviews/{id}"))
        .header("authorization", bystander_auth)
        .json(&json!({ "state": "approved", "agent_name": "zesty-rye" }))
        .send()
        .await
        .unwrap();
    assert_eq!(legacy.status(), 403);
    sqlx::query("DELETE FROM agent_profiles WHERE user_id = ?1 AND agent_name = 'zesty-rye'")
        .bind(bystander_id)
        .execute(&app.db)
        .await
        .unwrap();

    let still: Value = c
        .get(format!("{base}/api/issues/{key}/reviews"))
        .header("authorization", &auth)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(still[0]["state"], "requested");

    // The legitimate owner can refresh its registration and register its own
    // variant spelling (same user, same canonical identity).
    for (name, session) in [("Zesty Rye", "ses_owner"), ("zesty-rye", "ses_owner_alt")] {
        let updated = c
            .post(format!("{base}/api/agents/register"))
            .header("authorization", &auth)
            .json(&json!({ "agent_name": name, "session_id": session }))
            .send()
            .await
            .unwrap();
        assert_eq!(updated.status(), 200, "owner update {name}");
    }

    let ok: Value = c
        .patch(format!("{base}/api/reviews/{id}"))
        .header("authorization", &auth)
        .json(&json!({ "state": "approved", "agent_name": "zesty-rye" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ok["state"], "approved");
}

#[tokio::test]
async fn rename_and_registration_race_yields_one_canonical_owner() {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let auth = format!("Bearer {}", app.token);
    let rival_id = add_user_with_token(&app, 11, "rival", "rival-race-token").await;
    let rival_auth = "Bearer rival-race-token";

    let owner_reg = c
        .post(format!("{base}/api/agents/register"))
        .header("authorization", &auth)
        .json(&json!({ "agent_name": "race-source", "session_id": "ses_race_owner" }))
        .send()
        .await
        .unwrap();
    assert_eq!(owner_reg.status(), 200);
    let rival_reg = c
        .post(format!("{base}/api/agents/register"))
        .header("authorization", rival_auth)
        .json(&json!({ "agent_name": "rival-source", "session_id": "ses_race_rival" }))
        .send()
        .await
        .unwrap();
    assert_eq!(rival_reg.status(), 200);

    // A rename onto another user's canonical spelling is refused.
    let blocked_rename = c
        .post(format!("{base}/api/agents/rival-source/rename"))
        .header("authorization", rival_auth)
        .json(&json!({ "new_name": "race source", "session_id": "ses_race_rival" }))
        .send()
        .await
        .unwrap();
    assert_eq!(blocked_rename.status(), 409);

    let rename = c
        .post(format!("{base}/api/agents/race-source/rename"))
        .header("authorization", &auth)
        .json(&json!({ "new_name": "race target", "session_id": "ses_race_owner" }))
        .send();
    let register = c
        .post(format!("{base}/api/agents/register"))
        .header("authorization", rival_auth)
        .json(&json!({ "agent_name": "race-target", "session_id": "ses_race_rival" }))
        .send();
    let (rename_res, register_res) = tokio::join!(rename, register);
    let rename_status = rename_res.unwrap().status().as_u16();
    let register_status = register_res.unwrap().status().as_u16();
    let mut statuses = [rename_status, register_status];
    statuses.sort_unstable();
    assert_eq!(
        statuses,
        [200, 409],
        "exactly one side wins the canonical name"
    );
    let winner_id = if rename_status == 200 { 1 } else { rival_id };

    let owners: Vec<Option<i64>> = sqlx::query_scalar(
        "SELECT user_id FROM (
            SELECT user_id FROM agent_sessions
             WHERE replace(lower(trim(agent_name)), ' ', '-') = 'race-target'
            UNION
            SELECT user_id FROM agent_profiles
             WHERE replace(lower(trim(agent_name)), ' ', '-') = 'race-target'
            UNION
            SELECT claimed_by AS user_id FROM agent_claims
             WHERE replace(lower(trim(agent_name)), ' ', '-') = 'race-target'
            UNION
            SELECT user_id FROM api_tokens
             WHERE principal_kind = 'agent'
               AND principal_agent_name IS NOT NULL
               AND replace(lower(trim(principal_agent_name)), ' ', '-') = 'race-target'
         )",
    )
    .fetch_all(&app.db)
    .await
    .unwrap();
    assert!(!owners.is_empty(), "winner must hold the canonical identity");
    assert!(
        owners.iter().all(|owner| *owner == Some(winner_id)),
        "no duplicate canonical owner rows: {owners:?}"
    );
}

#[tokio::test]
async fn unowned_legacy_identity_requires_session_proof_and_adopts() {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let auth = format!("Bearer {}", app.token);
    let key = project_and_issue(&base, &auth).await;
    let adopter_id = add_user_with_token(&app, 12, "adopter", "adopter-legacy-token").await;
    let adopter_auth = "Bearer adopter-legacy-token";
    let ts = Utc::now().to_rfc3339();
    sqlx::query(
        "INSERT INTO agent_sessions (agent_name, session_id, user_id, first_seen, last_seen)
         VALUES ('legacy-agent', 'ses_legacy', NULL, ?1, ?1)",
    )
    .bind(&ts)
    .execute(&app.db)
    .await
    .unwrap();

    for body in [
        json!({ "agent_name": "legacy-agent" }),
        json!({ "agent_name": "legacy-agent", "session_id": "ses_wrong" }),
    ] {
        let refused = c
            .post(format!("{base}/api/agents/register"))
            .header("authorization", adopter_auth)
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(refused.status(), 409);
        let error: Value = refused.json().await.unwrap();
        let error = error["error"].as_str().unwrap();
        assert!(error.contains("unowned"), "{error}");
        assert!(error.contains("session_id"), "{error}");
    }

    let adopted = c
        .post(format!("{base}/api/agents/register"))
        .header("authorization", adopter_auth)
        .json(&json!({ "agent_name": "legacy-agent", "session_id": "ses_legacy" }))
        .send()
        .await
        .unwrap();
    assert_eq!(adopted.status(), 200);
    let owner: Option<i64> =
        sqlx::query_scalar("SELECT user_id FROM agent_sessions WHERE agent_name = 'legacy-agent'")
            .fetch_one(&app.db)
            .await
            .unwrap();
    assert_eq!(owner, Some(adopter_id), "matching session proof adopts the row");

    // After adoption the owner's normal flows work and another user's variant
    // is refused on the ensure path with 403.
    let adopted_message = c
        .put(format!("{base}/api/agents/message"))
        .header("authorization", adopter_auth)
        .json(&json!({ "agent_name": "legacy-agent", "message": "adopted" }))
        .send()
        .await
        .unwrap();
    assert_eq!(adopted_message.status(), 200);
    let adopted_chat = c
        .post(format!("{base}/api/chat/messages"))
        .header("authorization", adopter_auth)
        .json(&json!({ "agent_name": "legacy-agent", "session_id": "ses_legacy", "body": "adopted" }))
        .send()
        .await
        .unwrap();
    // Non-owner chat in a shared room is refused by room access, not identity.
    assert_eq!(adopted_chat.status(), 403);
    let forged_chat = c
        .post(format!("{base}/api/chat/messages"))
        .header("authorization", &auth)
        .json(&json!({ "agent_name": "legacy agent", "body": "spoof" }))
        .send()
        .await
        .unwrap();
    assert_eq!(forged_chat.status(), 403);
    let forged_error: Value = forged_chat.json().await.unwrap();
    assert!(
        forged_error["error"]
            .as_str()
            .unwrap()
            .contains("already owned by another user"),
        "{forged_error}"
    );

    // Unowned legacy rows on the chat and claim ensure paths require the same
    // session proof and return the distinct unowned message without it.
    for (name, session) in [
        ("legacy-chat", "ses_legacy_chat"),
        ("legacy-claim", "ses_legacy_claim"),
    ] {
        sqlx::query(
            "INSERT INTO agent_sessions (agent_name, session_id, user_id, first_seen, last_seen)
             VALUES (?1, ?2, NULL, ?3, ?3)",
        )
        .bind(name)
        .bind(session)
        .bind(&ts)
        .execute(&app.db)
        .await
        .unwrap();
    }
    for body in [
        json!({ "agent_name": "legacy-chat", "body": "hi" }),
        json!({ "agent_name": "legacy-chat", "session_id": "ses_wrong", "body": "hi" }),
    ] {
        let refused = c
            .post(format!("{base}/api/chat/messages"))
            .header("authorization", &auth)
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(refused.status(), 403);
        let error: Value = refused.json().await.unwrap();
        let error = error["error"].as_str().unwrap();
        assert!(error.contains("unowned"), "{error}");
        assert!(error.contains("session_id"), "{error}");
    }
    let chat_ok = c
        .post(format!("{base}/api/chat/messages"))
        .header("authorization", &auth)
        .json(&json!({ "agent_name": "legacy-chat", "session_id": "ses_legacy_chat", "body": "hi" }))
        .send()
        .await
        .unwrap();
    assert_eq!(chat_ok.status(), 201);

    let claim_refused = c
        .post(format!("{base}/api/issues/{key}/claim"))
        .header("authorization", &auth)
        .json(&json!({ "agent_name": "legacy-claim" }))
        .send()
        .await
        .unwrap();
    assert_eq!(claim_refused.status(), 403);
    let claim_error: Value = claim_refused.json().await.unwrap();
    assert!(
        claim_error["error"].as_str().unwrap().contains("unowned"),
        "{claim_error}"
    );
    let claim_ok = c
        .post(format!("{base}/api/issues/{key}/claim"))
        .header("authorization", &auth)
        .json(&json!({ "agent_name": "legacy-claim", "session_id": "ses_legacy_claim" }))
        .send()
        .await
        .unwrap();
    assert_eq!(claim_ok.status(), 201);
    for name in ["legacy-chat", "legacy-claim"] {
        let owner: Option<i64> =
            sqlx::query_scalar("SELECT user_id FROM agent_sessions WHERE agent_name = ?1")
                .bind(name)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(owner, Some(1), "{name} adopted by the authenticated user");
    }
}

#[tokio::test]
async fn issue_and_outstanding_filters_compose() {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let auth = format!("Bearer {}", app.token);
    let key = project_and_issue(&base, &auth).await;

    add_user_with_token(&app, 5, "first", "first-token-abcdef").await;
    add_user_with_token(&app, 6, "second", "second-token-abcdef").await;

    let first: Value = c
        .post(format!("{base}/api/issues/{key}/reviews"))
        .header("authorization", &auth)
        .json(&json!({ "reviewer": "first", "pr_number": 1 }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let second: Value = c
        .post(format!("{base}/api/issues/{key}/reviews"))
        .header("authorization", &auth)
        .json(&json!({ "reviewer": "second", "pr_number": 2 }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    // Approve the first, leaving the second open.
    c.patch(format!("{base}/api/reviews/{}", first["id"]))
        .header("authorization", "Bearer first-token-abcdef")
        .json(&json!({ "state": "approved" }))
        .send()
        .await
        .unwrap();

    let all: Vec<Value> = c
        .get(format!("{base}/api/reviews?issue={key}"))
        .header("authorization", &auth)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(all.len(), 2);

    let open: Vec<Value> = c
        .get(format!("{base}/api/reviews?issue={key}&outstanding=true"))
        .header("authorization", &auth)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(open.len(), 1);
    assert_eq!(open[0]["id"], second["id"]);
}

#[tokio::test]
async fn requester_can_withdraw_but_nobody_else_can() {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let auth = format!("Bearer {}", app.token);
    let key = project_and_issue(&base, &auth).await;

    add_user_with_token(&app, 7, "reviewer", "reviewer-token-abcdef").await;
    let reviewer_auth = "Bearer reviewer-token-abcdef";

    let created: Value = c
        .post(format!("{base}/api/issues/{key}/reviews"))
        .header("authorization", &auth)
        .json(&json!({ "reviewer": "reviewer", "pr_number": 9 }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let id = created["id"].as_i64().unwrap();

    let blocked = c
        .patch(format!("{base}/api/issues/{key}"))
        .header("authorization", &auth)
        .json(&json!({ "status": "done" }))
        .send()
        .await
        .unwrap();
    assert_eq!(blocked.status(), 409);

    let not_requester = c
        .delete(format!("{base}/api/reviews/{id}"))
        .header("authorization", reviewer_auth)
        .send()
        .await
        .unwrap();
    assert_eq!(not_requester.status(), 403);

    let withdrawn = c
        .delete(format!("{base}/api/reviews/{id}"))
        .header("authorization", &auth)
        .send()
        .await
        .unwrap();
    assert_eq!(withdrawn.status(), 204);

    let remaining: Vec<Value> = c
        .get(format!("{base}/api/issues/{key}/reviews"))
        .header("authorization", &auth)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(remaining.is_empty());

    let done = c
        .patch(format!("{base}/api/issues/{key}"))
        .header("authorization", &auth)
        .json(&json!({ "status": "done" }))
        .send()
        .await
        .unwrap();
    assert_eq!(done.status(), 200);
}

#[tokio::test]
async fn untouched_requests_escalate_once() {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let auth = format!("Bearer {}", app.token);
    let key = project_and_issue(&base, &auth).await;
    let watcher_id = add_user_with_token(&app, 8, "watcher", "watcher-token-abcdef").await;
    let requester_id: i64 = sqlx::query_scalar("SELECT id FROM users WHERE login = 'tester'")
        .fetch_one(&app.db)
        .await
        .unwrap();

    let created: Value = c
        .post(format!("{base}/api/issues/{key}/reviews"))
        .header("authorization", &auth)
        .json(&json!({ "reviewer": "watcher", "pr_number": 7 }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let id = created["id"].as_i64().unwrap();

    // Age the request past the one-hour threshold.
    sqlx::query("UPDATE review_requests SET requested_at = ?2, updated_at = ?2 WHERE id = ?1")
        .bind(id)
        .bind((Utc::now() - chrono::Duration::hours(2)).to_rfc3339())
        .execute(&app.db)
        .await
        .unwrap();

    let escalated = breadboard_server::reviews::escalate_once(&app.state)
        .await
        .unwrap();
    assert_eq!(escalated, 1);
    let row: (String, Option<String>) =
        sqlx::query_as("SELECT state, escalated_at FROM review_requests WHERE id = ?1")
            .bind(id)
            .fetch_one(&app.db)
            .await
            .unwrap();
    assert_eq!(row.0, "requested");
    assert!(row.1.is_some());

    // Both sides hear about it: the reviewer and the requester.
    for user_id in [watcher_id, requester_id] {
        let (count, escalated): (i64, i64) = sqlx::query_as(
            "SELECT COUNT(*),
                    COALESCE(SUM(CASE WHEN body LIKE '%waiting over%' THEN 1 ELSE 0 END), 0)
               FROM notifications
              WHERE user_id = ?1 AND kind = 'review'",
        )
        .bind(user_id)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert!(count >= 1, "user {user_id} should be notified");
        assert!(escalated >= 1, "user {user_id} should get the escalation");
    }

    // Escalation is a one-shot per untouched window.
    let again = breadboard_server::reviews::escalate_once(&app.state)
        .await
        .unwrap();
    assert_eq!(again, 0);
}

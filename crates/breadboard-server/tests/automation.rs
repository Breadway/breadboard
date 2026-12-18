//! Configurable automation (BB-164): every trigger ships disabled, enabling
//! one fires within its cap and cooldown, and a reached cap stops it
//! visibly in the run log instead of retrying.

mod common;

use breadboard_server::agent_prune;
use breadboard_server::auth::sha256_hex;
use breadboard_server::automation::{self, MergeGate};
use breadboard_server::store;
use chrono::{Duration, Utc};
use common as tu;
use serde_json::{json, Value};

async fn ensure_project(c: &reqwest::Client, base: &str, auth: &str) {
    let resp = c
        .post(format!("{base}/api/projects"))
        .header("authorization", auth)
        .json(&json!({ "key": "AUTO", "name": "Automation work" }))
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success(), "project setup failed");
}

async fn create_issue(c: &reqwest::Client, base: &str, auth: &str, title: &str) -> Value {
    c.post(format!("{base}/api/issues"))
        .header("authorization", auth)
        .json(&json!({ "title": title, "project": "AUTO" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}

fn base(app: &tu::TestApp) -> String {
    format!("http://{}", app.addr)
}

fn auth(app: &tu::TestApp) -> String {
    format!("Bearer {}", app.token)
}

async fn settings(c: &reqwest::Client, app: &tu::TestApp) -> Value {
    c.get(format!("{}/api/automation/settings", base(app)))
        .header("authorization", auth(app))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}

fn setting<'a>(all: &'a Value, key: &str) -> &'a Value {
    all.as_array()
        .unwrap()
        .iter()
        .find(|s| s["key"] == key)
        .unwrap_or_else(|| panic!("setting {key} present in {all}"))
}

async fn put_setting(
    c: &reqwest::Client,
    app: &tu::TestApp,
    key: &str,
    body: Value,
) -> (u16, Value) {
    let res = c
        .put(format!("{}/api/automation/settings/{key}", base(app)))
        .header("authorization", auth(app))
        .json(&body)
        .send()
        .await
        .unwrap();
    let status = res.status().as_u16();
    (status, res.json().await.unwrap_or(Value::Null))
}

async fn acquire(c: &reqwest::Client, app: &tu::TestApp, key: &str) -> (u16, Value) {
    let res = c
        .post(format!("{}/api/automation/{key}/acquire", base(app)))
        .header("authorization", auth(app))
        .json(&json!({ "detail": "test" }))
        .send()
        .await
        .unwrap();
    let status = res.status().as_u16();
    (status, res.json().await.unwrap_or(Value::Null))
}

async fn finish(c: &reqwest::Client, app: &tu::TestApp, run_id: i64) -> u16 {
    c.post(format!("{}/api/automation/runs/{run_id}/finish", base(app)))
        .header("authorization", auth(app))
        .json(&json!({ "success": true, "detail": "done" }))
        .send()
        .await
        .unwrap()
        .status()
        .as_u16()
}

async fn runs(c: &reqwest::Client, app: &tu::TestApp) -> Value {
    c.get(format!("{}/api/automation/runs?limit=50", base(app)))
        .header("authorization", auth(app))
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
async fn defaults_are_off_and_acquire_writes_nothing() {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    let all = settings(&c, &app).await;
    let keys: Vec<&str> = all
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["key"].as_str().unwrap())
        .collect();
    for expected in [
        "ci_failure",
        "pr_merged_verify",
        "stale_claim",
        "nightly_sweep",
        "dispatch_rate",
        "launch_rate",
    ] {
        assert!(
            keys.contains(&expected),
            "trigger {expected} listed: {keys:?}"
        );
    }
    for s in all.as_array().unwrap() {
        assert_eq!(s["enabled"], false, "every trigger ships disabled: {s}");
        assert_eq!(s["runs_today"], 0);
    }

    // With defaults, an acquire answers disabled and records nothing: no
    // automation fires and no quota accounting burns on its own.
    let (status, body) = acquire(&c, &app, "nightly_sweep").await;
    assert_eq!(status, 200, "body: {body}");
    assert_eq!(body["decision"], "disabled");
    assert!(body.get("run_id").is_none());
    let runs = runs(&c, &app).await;
    assert_eq!(
        runs.as_array().unwrap().len(),
        0,
        "disabled trigger wrote no rows"
    );
}

#[tokio::test]
async fn cap_and_cooldown_stop_visibly() {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();

    // Cap: max 1 run per day. First acquire+finish runs; the next is refused
    // and the refusal is recorded where the operator can see it.
    let (status, body) = put_setting(
        &c,
        &app,
        "nightly_sweep",
        json!({ "enabled": true, "owner": "crumb-sweeper", "cooldown_mins": 0, "max_runs_per_day": 1 }),
    )
    .await;
    assert_eq!(status, 200, "put: {body}");
    assert_eq!(body["enabled"], true);
    let (_, first) = acquire(&c, &app, "nightly_sweep").await;
    assert_eq!(first["decision"], "allowed");
    assert_eq!(
        finish(&c, &app, first["run_id"].as_i64().unwrap()).await,
        200
    );
    let (_, second) = acquire(&c, &app, "nightly_sweep").await;
    assert_eq!(second["decision"], "cap_reached", "second: {second}");

    let runs = runs(&c, &app).await;
    let statuses: Vec<&str> = runs
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["status"].as_str().unwrap())
        .collect();
    assert!(
        statuses.contains(&"skipped_cap"),
        "cap refusal is visible in the run log (no silent retry): {statuses:?}"
    );
    let all = settings(&c, &app).await;
    assert_eq!(setting(&all, "nightly_sweep")["runs_today"], 1);

    // Cooldown: a second acquire inside the window is refused by cooldown
    // even with unlimited daily runs.
    let (status, _) = put_setting(
        &c,
        &app,
        "ci_failure",
        json!({ "enabled": true, "owner": "", "cooldown_mins": 60, "max_runs_per_day": 0 }),
    )
    .await;
    assert_eq!(status, 200);
    let (_, first) = acquire(&c, &app, "ci_failure").await;
    assert_eq!(first["decision"], "allowed");
    assert_eq!(
        finish(&c, &app, first["run_id"].as_i64().unwrap()).await,
        200
    );
    let (_, second) = acquire(&c, &app, "ci_failure").await;
    assert_eq!(second["decision"], "cooldown", "second: {second}");
}

#[tokio::test]
async fn settings_are_operator_only_and_validated() {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    let agent_auth = install_agent_token(&app, "agent-auto-token", "crumb-sweeper").await;

    let res = c
        .get(format!("{}/api/automation/settings", base(&app)))
        .header("authorization", &agent_auth)
        .send()
        .await
        .unwrap();
    assert_eq!(
        res.status(),
        403,
        "agent credential cannot read quota switches"
    );

    let res = c
        .put(format!(
            "{}/api/automation/settings/nightly_sweep",
            base(&app)
        ))
        .header("authorization", &agent_auth)
        .json(&json!({ "enabled": true, "owner": "", "cooldown_mins": 0, "max_runs_per_day": 1 }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 403, "agent credential cannot flip a trigger");

    let (status, _) = put_setting(
        &c,
        &app,
        "no_such_trigger",
        json!({ "enabled": true, "owner": "", "cooldown_mins": 0, "max_runs_per_day": 0 }),
    )
    .await;
    assert_eq!(status, 404);

    let (status, body) = put_setting(
        &c,
        &app,
        "nightly_sweep",
        json!({ "enabled": true, "owner": "", "cooldown_mins": -5, "max_runs_per_day": 0 }),
    )
    .await;
    assert_eq!(status, 400, "negative cooldown refused: {body}");
}

/// Two PR cards linked to one target: PR-A done (the merged one), PR-B open.
async fn merge_fixture(app: &tu::TestApp) -> (String, i64, i64) {
    let c = reqwest::Client::new();
    ensure_project(&c, &base(app), &auth(app)).await;
    let target = create_issue(&c, &base(app), &auth(app), "target").await;
    let pr_a = create_issue(&c, &base(app), &auth(app), "pr a").await;
    let pr_b = create_issue(&c, &base(app), &auth(app), "pr b").await;
    for (pr, status) in [(&pr_a, "done"), (&pr_b, "todo")] {
        sqlx::query("UPDATE issues SET \"type\" = 'pr', status = ?2 WHERE id = ?1")
            .bind(pr["id"].as_i64().unwrap())
            .bind(status)
            .execute(&app.db)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO issue_links (issue_id, target_id, kind) VALUES (?1, ?2, 'closes')",
        )
        .bind(pr["id"].as_i64().unwrap())
        .bind(target["id"].as_i64().unwrap())
        .execute(&app.db)
        .await
        .unwrap();
    }
    (
        target["key"].as_str().unwrap().to_string(),
        pr_a["id"].as_i64().unwrap(),
        pr_b["id"].as_i64().unwrap(),
    )
}

#[tokio::test]
async fn merge_gate_holds_for_open_prs_then_completes() {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    let (target_key, pr_a, pr_b) = merge_fixture(&app).await;
    let target = store::get_issue_by_key(&app.db, &target_key).await.unwrap();

    // Disabled (default): legacy behaviour, and nothing is recorded.
    assert_eq!(
        automation::merge_gate(&app.state, &target, pr_a).await,
        MergeGate::Legacy
    );
    assert_eq!(runs(&c, &app).await.as_array().unwrap().len(), 0);

    // Enabled: PR-B still open, so the merge does not complete the target.
    let (status, _) = put_setting(
        &c,
        &app,
        "pr_merged_verify",
        json!({ "enabled": true, "owner": "", "cooldown_mins": 0, "max_runs_per_day": 0 }),
    )
    .await;
    assert_eq!(status, 200);
    let gate = automation::merge_gate(&app.state, &target, pr_a).await;
    assert!(
        matches!(gate, MergeGate::Hold(_)),
        "other open linked PR holds verification: {gate:?}"
    );

    // PR-B lands too: verification now completes.
    sqlx::query("UPDATE issues SET status = 'done' WHERE id = ?1")
        .bind(pr_b)
        .execute(&app.db)
        .await
        .unwrap();
    assert_eq!(
        automation::merge_gate(&app.state, &target, pr_a).await,
        MergeGate::Complete
    );
}

#[tokio::test]
async fn merge_gate_cap_holds_in_review() {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    let (target_key, pr_a, _pr_b) = merge_fixture(&app).await;
    let target = store::get_issue_by_key(&app.db, &target_key).await.unwrap();

    let (status, _) = put_setting(
        &c,
        &app,
        "pr_merged_verify",
        json!({ "enabled": true, "owner": "", "cooldown_mins": 0, "max_runs_per_day": 1 }),
    )
    .await;
    assert_eq!(status, 200);
    // Burn the single daily slot through the public acquire surface.
    let (_, acquired) = acquire(&c, &app, "pr_merged_verify").await;
    assert_eq!(acquired["decision"], "allowed");
    assert_eq!(
        finish(&c, &app, acquired["run_id"].as_i64().unwrap()).await,
        200
    );

    let gate = automation::merge_gate(&app.state, &target, pr_a).await;
    assert!(
        matches!(gate, MergeGate::Hold(ref why) if why.contains("cap")),
        "cap holds instead of inferring done: {gate:?}"
    );
}

#[tokio::test]
async fn reap_gate_skip_at_cap_then_legacy_when_disabled() {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    ensure_project(&c, &base(&app), &auth(&app)).await;
    let issue = create_issue(&c, &base(&app), &auth(&app), "stale claimed").await;
    let key = issue["key"].as_str().unwrap().to_string();
    let issue_id = issue["id"].as_i64().unwrap();

    // A claim whose heartbeat and session both went cold 100h ago (reap
    // threshold is the 72h config default).
    c.post(format!("{}/api/agents/register", base(&app)))
        .header("authorization", auth(&app))
        .json(&json!({ "agent_name": "crumb-dead", "session_id": "ses_dead", "host": "hermes" }))
        .send()
        .await
        .unwrap();
    let claim = c
        .post(format!("{}/api/issues/{key}/claim", base(&app)))
        .header("authorization", auth(&app))
        .json(&json!({ "agent_name": "crumb-dead", "session_id": "ses_dead", "state": "implementing" }))
        .send()
        .await
        .unwrap();
    assert!(claim.status().is_success(), "claim failed");
    let cold = (Utc::now() - Duration::hours(100)).to_rfc3339();
    sqlx::query("UPDATE agent_claims SET last_heartbeat = ?1 WHERE issue_id = ?2")
        .bind(&cold)
        .bind(issue_id)
        .execute(&app.db)
        .await
        .unwrap();
    sqlx::query("UPDATE agent_sessions SET last_seen = ?1 WHERE agent_name = 'crumb-dead'")
        .bind(&cold)
        .execute(&app.db)
        .await
        .unwrap();

    let claim_count = |db: &sqlx::SqlitePool| {
        let db = db.clone();
        async move {
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM agent_claims WHERE issue_id = ?1")
                .bind(issue_id)
                .fetch_one(&db)
                .await
        }
    };
    assert_eq!(claim_count(&app.db).await.unwrap(), 1);

    // Enable the gate with a 1/day cap and burn the slot: the maintenance
    // pass must skip reaping this cycle (and say so in the run log).
    let (status, _) = put_setting(
        &c,
        &app,
        "stale_claim",
        json!({ "enabled": true, "owner": "", "cooldown_mins": 0, "max_runs_per_day": 1 }),
    )
    .await;
    assert_eq!(status, 200);
    let (_, acquired) = acquire(&c, &app, "stale_claim").await;
    assert_eq!(acquired["decision"], "allowed");
    assert_eq!(
        finish(&c, &app, acquired["run_id"].as_i64().unwrap()).await,
        200
    );
    agent_prune::run_maintenance(&app.state, "test").await;
    assert_eq!(
        claim_count(&app.db).await.unwrap(),
        1,
        "cap reached: reap pass skipped, claim survives this cycle"
    );

    // Disabled again: legacy reaping resumes and releases the stale claim.
    let (status, _) = put_setting(
        &c,
        &app,
        "stale_claim",
        json!({ "enabled": false, "owner": "", "cooldown_mins": 0, "max_runs_per_day": 1 }),
    )
    .await;
    assert_eq!(status, 200);
    agent_prune::run_maintenance(&app.state, "test").await;
    assert_eq!(
        claim_count(&app.db).await.unwrap(),
        0,
        "legacy reaping released the stale claim"
    );
}

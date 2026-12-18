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

async fn register_agent(c: &reqwest::Client, app: &tu::TestApp, name: &str, session: &str) {
    let resp = c
        .post(format!("{}/api/agents/register", base(app)))
        .header("authorization", auth(app))
        .json(&json!({ "agent_name": name, "session_id": session, "host": "hermes" }))
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success(), "register {name} failed");
}

async fn dispatch_issue(
    c: &reqwest::Client,
    app: &tu::TestApp,
    key: &str,
    target: &str,
) -> (u16, Value) {
    let res = c
        .post(format!("{}/api/issues/{key}/dispatch", base(app)))
        .header("authorization", auth(app))
        .json(&json!({ "agent_name": target, "note": "wiring test" }))
        .send()
        .await
        .unwrap();
    let status = res.status().as_u16();
    (status, res.json().await.unwrap_or(Value::Null))
}

async fn run_statuses(app: &tu::TestApp, trigger: &str) -> Vec<String> {
    sqlx::query_scalar("SELECT status FROM automation_runs WHERE trigger_key = ?1 ORDER BY id ASC")
        .bind(trigger)
        .fetch_all(&app.db)
        .await
        .unwrap()
}

#[tokio::test]
async fn dispatch_rate_gate_refuses_at_cap_and_cooldown_defaults_write_nothing() {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    ensure_project(&c, &base(&app), &auth(&app)).await;
    register_agent(&c, &app, "crumb-target", "ses_target").await;

    // Defaults off: dispatching behaves exactly as before this trigger
    // existed, and the gate writes no run rows at all.
    let first = create_issue(&c, &base(&app), &auth(&app), "first").await;
    let (status, _) =
        dispatch_issue(&c, &app, first["key"].as_str().unwrap(), "crumb-target").await;
    assert_eq!(status, 200);
    assert_eq!(
        run_statuses(&app, "dispatch_rate").await.len(),
        0,
        "defaults off: no run rows written"
    );

    // Cap of 1 per day: the next dispatch runs, the one after is refused
    // closed with the refusal recorded and no dispatch row created.
    let (status, _) = put_setting(
        &c,
        &app,
        "dispatch_rate",
        json!({ "enabled": true, "owner": "", "cooldown_mins": 0, "max_runs_per_day": 1 }),
    )
    .await;
    assert_eq!(status, 200);
    let second = create_issue(&c, &base(&app), &auth(&app), "second").await;
    let (status, _) =
        dispatch_issue(&c, &app, second["key"].as_str().unwrap(), "crumb-target").await;
    assert_eq!(status, 200, "first gated dispatch allowed");

    let third = create_issue(&c, &base(&app), &auth(&app), "third").await;
    let (status, refused) =
        dispatch_issue(&c, &app, third["key"].as_str().unwrap(), "crumb-target").await;
    assert_eq!(status, 409, "cap refusal: {refused}");
    assert!(
        refused["error"].as_str().unwrap().contains("rate limit"),
        "refusal names the gate: {refused}"
    );
    let third_dispatch = c
        .get(format!(
            "{}/api/issues/{}/dispatch",
            base(&app),
            third["key"].as_str().unwrap()
        ))
        .header("authorization", auth(&app))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(
        third_dispatch["dispatch"],
        Value::Null,
        "no dispatch row was created for the refused attempt"
    );
    let statuses = run_statuses(&app, "dispatch_rate").await;
    assert!(
        statuses.iter().any(|s| s == "skipped_cap"),
        "cap refusal recorded visibly: {statuses:?}"
    );
    assert!(
        statuses.iter().any(|s| s == "ran"),
        "allowed dispatch recorded: {statuses:?}"
    );

    // Cooldown: with the cap lifted, the cooldown from the last run still
    // refuses the next dispatch closed.
    let (status, _) = put_setting(
        &c,
        &app,
        "dispatch_rate",
        json!({ "enabled": true, "owner": "", "cooldown_mins": 60, "max_runs_per_day": 0 }),
    )
    .await;
    assert_eq!(status, 200);
    let fourth = create_issue(&c, &base(&app), &auth(&app), "fourth").await;
    let (status, refused) =
        dispatch_issue(&c, &app, fourth["key"].as_str().unwrap(), "crumb-target").await;
    assert_eq!(status, 409, "cooldown refusal: {refused}");
    assert!(
        refused["error"].as_str().unwrap().contains("cooldown"),
        "refusal names the cooldown: {refused}"
    );
    let statuses = run_statuses(&app, "dispatch_rate").await;
    assert!(
        statuses.iter().any(|s| s == "skipped_cooldown"),
        "cooldown refusal recorded: {statuses:?}"
    );
}

#[tokio::test]
async fn launch_rate_gate_refuses_at_cap_and_cooldown_defaults_write_nothing() {
    // A configured machine whose runner port is closed: every allowed
    // attempt fails at the runner call (502) exactly as before the gate,
    // while still consuming its run slot.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let closed = listener.local_addr().unwrap();
    drop(listener);
    std::env::set_var("BREADBOARD_TEST_LAUNCH_SECRET_AUTO", "launch-secret-auto");
    let url = format!("http://{closed}");
    let app = tu::spawn_with_config(move |cfg| {
        cfg.launch.machines = vec![breadboard_server::config::LaunchMachineConfig {
            name: "hermes-test".to_string(),
            url,
            secret_env: "BREADBOARD_TEST_LAUNCH_SECRET_AUTO".to_string(),
        }];
    })
    .await;
    let c = reqwest::Client::new();

    let launch = |name: &'static str| {
        let c = c.clone();
        let app_base = base(&app);
        let app_auth = auth(&app);
        async move {
            let res = c
                .post(format!("{app_base}/api/agents/launch"))
                .header("authorization", &app_auth)
                .json(&json!({
                    "agent_name": name,
                    "machine": "hermes-test",
                    "area": "wiring test",
                    "model": "test-model-1",
                }))
                .send()
                .await
                .unwrap();
            let status = res.status().as_u16();
            (status, res.json().await.unwrap_or(Value::Null))
        }
    };

    // Defaults off: the attempt reaches the runner call and fails there
    // exactly as before the gate, with no launch_rate rows written.
    let (status, body) = launch("crumb-one").await;
    assert_eq!(status, 502, "unreachable runner as today: {body}");
    assert_eq!(
        run_statuses(&app, "launch_rate").await.len(),
        0,
        "defaults off: no run rows written"
    );

    // Cap of 1: one attempt allowed (and recorded failed at the runner),
    // the next is refused before any runner call, surfaced on its launch
    // record and in the run log.
    let (status, _) = put_setting(
        &c,
        &app,
        "launch_rate",
        json!({ "enabled": true, "owner": "", "cooldown_mins": 0, "max_runs_per_day": 1 }),
    )
    .await;
    assert_eq!(status, 200);
    let (status, _) = launch("crumb-two").await;
    assert_eq!(status, 502, "first gated attempt still reaches the runner");

    let (status, refused) = launch("crumb-three").await;
    assert_eq!(status, 409, "cap refusal: {refused}");
    assert_eq!(refused["launch"]["status"], "failed");
    assert!(
        refused["launch"]["error"]
            .as_str()
            .unwrap()
            .contains("rate limit"),
        "refusal surfaced on the launch record: {refused}"
    );
    let statuses = run_statuses(&app, "launch_rate").await;
    assert!(
        statuses.contains(&"skipped_cap".to_string()),
        "cap refusal recorded: {statuses:?}"
    );
    assert!(
        statuses.contains(&"failed".to_string()),
        "the allowed attempt was finished as failed at the runner: {statuses:?}"
    );

    // Cooldown: with the cap lifted, the cooldown from the last attempt
    // refuses the next launch closed.
    let (status, _) = put_setting(
        &c,
        &app,
        "launch_rate",
        json!({ "enabled": true, "owner": "", "cooldown_mins": 60, "max_runs_per_day": 0 }),
    )
    .await;
    assert_eq!(status, 200);
    let (status, refused) = launch("crumb-four").await;
    assert_eq!(status, 409, "cooldown refusal: {refused}");
    assert!(
        refused["launch"]["error"]
            .as_str()
            .unwrap()
            .contains("cooldown"),
        "refusal names the cooldown: {refused}"
    );
    let statuses = run_statuses(&app, "launch_rate").await;
    assert!(
        statuses.contains(&"skipped_cooldown".to_string()),
        "cooldown refusal recorded: {statuses:?}"
    );
}

#[tokio::test]
async fn store_error_after_acquire_finishes_the_launch_slot() {
    // Regression (BB-285): a store error returned after the launch_rate slot
    // was acquired stranded the slot in `started`, silently consuming cap
    // forever. Renaming the column `agent_name_is_live` reads makes that
    // exact step fail after acquire and after the launch row insert, with
    // no other part of the attempt touched.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let closed = listener.local_addr().unwrap();
    drop(listener);
    std::env::set_var("BREADBOARD_TEST_LAUNCH_SECRET_AUTO", "launch-secret-auto");
    let url = format!("http://{closed}");
    let app = tu::spawn_with_config(move |cfg| {
        cfg.launch.machines = vec![breadboard_server::config::LaunchMachineConfig {
            name: "hermes-test".to_string(),
            url,
            secret_env: "BREADBOARD_TEST_LAUNCH_SECRET_AUTO".to_string(),
        }];
    })
    .await;
    let c = reqwest::Client::new();
    let (status, _) = put_setting(
        &c,
        &app,
        "launch_rate",
        json!({ "enabled": true, "owner": "", "cooldown_mins": 0, "max_runs_per_day": 0 }),
    )
    .await;
    assert_eq!(status, 200);

    sqlx::query("ALTER TABLE agent_sessions RENAME COLUMN last_seen TO last_seen_gone")
        .execute(&app.db)
        .await
        .unwrap();

    let res = c
        .post(format!("{}/api/agents/launch", base(&app)))
        .header("authorization", auth(&app))
        .json(&json!({
            "agent_name": "crumb-stranded",
            "machine": "hermes-test",
            "area": "wiring test",
            "model": "test-model-1",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 500, "store error surfaces as a failure");

    let statuses = run_statuses(&app, "launch_rate").await;
    assert_eq!(
        statuses,
        vec!["failed".to_string()],
        "the acquired slot reached a terminal state instead of stranding in started"
    );
}

#[tokio::test]
async fn stale_started_slots_are_reaped_on_acquire_and_terminal_rows_stay_terminal() {
    // Backstop for a slot stranded by a process death (BB-285): the next
    // acquire for the same trigger reaps started rows older than a day to
    // failed. Finishing is terminal-only, so a late finish cannot rewrite
    // the reaped row or a row that already ran.
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    let (status, _) = put_setting(
        &c,
        &app,
        "launch_rate",
        json!({ "enabled": true, "owner": "", "cooldown_mins": 0, "max_runs_per_day": 0 }),
    )
    .await;
    assert_eq!(status, 200);

    let stale_ts = (Utc::now() - Duration::days(2)).to_rfc3339();
    let stale_id: i64 = sqlx::query_scalar(
        "INSERT INTO automation_runs (trigger_key, status, detail, issue_id, created_at, updated_at)
         VALUES ('launch_rate', 'started', 'launch stranded by a crash', NULL, ?1, ?1) RETURNING id",
    )
    .bind(&stale_ts)
    .fetch_one(&app.db)
    .await
    .unwrap();

    let (status, acquired) = acquire(&c, &app, "launch_rate").await;
    assert_eq!(status, 200, "acquire after reaping: {acquired}");
    let fresh_id = acquired["run_id"].as_i64().unwrap();

    let (stale_status, stale_detail): (String, String) =
        sqlx::query_as("SELECT status, detail FROM automation_runs WHERE id = ?1")
            .bind(stale_id)
            .fetch_one(&app.db)
            .await
            .unwrap();
    assert_eq!(stale_status, "failed", "stale started slot reaped to failed");
    assert!(
        stale_detail.contains("reaped"),
        "reaped detail says so: {stale_detail}"
    );

    assert_eq!(
        finish(&c, &app, stale_id).await,
        404,
        "a late finish cannot rewrite a terminal row"
    );
    assert_eq!(finish(&c, &app, fresh_id).await, 200, "first finish closes the fresh slot");
    assert_eq!(
        finish(&c, &app, fresh_id).await,
        404,
        "a second finish is refused instead of rewriting ran"
    );
    let fresh_status: String =
        sqlx::query_scalar("SELECT status FROM automation_runs WHERE id = ?1")
            .bind(fresh_id)
            .fetch_one(&app.db)
            .await
            .unwrap();
    assert_eq!(fresh_status, "ran");
}

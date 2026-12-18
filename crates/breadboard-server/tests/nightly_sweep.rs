//! Nightly sweep scheduling (BB-283): an in-server timer tick that files
//! one deduped sweep card per owner area per day and dispatches it to the
//! owning agent, always through the automation acquire gate. Disabled by
//! default: a tick writes no runs and creates nothing.

mod common;

use breadboard_server::automation::{self, SweepOutcome};
use common as tu;
use serde_json::{json, Value};

async fn make_project(c: &reqwest::Client, base: &str, auth: &str, key: &str) {
    let resp = c
        .post(format!("{base}/api/projects"))
        .header("authorization", auth)
        .json(&json!({ "key": key, "name": key.to_lowercase() }))
        .send()
        .await
        .unwrap();
    assert!(
        resp.status().is_success(),
        "project {key} failed: {}",
        resp.status()
    );
}

async fn register_sweeper(c: &reqwest::Client, base: &str, auth: &str) {
    let resp = c
        .post(format!("{base}/api/agents/register"))
        .header("authorization", auth)
        .json(&json!({
            "agent_name": "crumb-sweeper",
            "session_id": "ses_sweeper",
            "host": "hermes",
        }))
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success(), "register sweeper failed");
}

async fn seed_launch(app: &tu::TestApp, area: &str) {
    let now = chrono::Utc::now().to_rfc3339();
    sqlx::query(
        "INSERT INTO agent_launches (agent_name, machine, area, model, status, created_at, updated_at)
         VALUES ('crumb-sweeper', 'hermes', ?1, 'test-model', 'launched', ?2, ?2)",
    )
    .bind(area)
    .bind(&now)
    .execute(&app.db)
    .await
    .unwrap();
}

async fn enable_sweep(c: &reqwest::Client, base: &str, auth: &str, owner: &str, max_runs: i64) {
    let res = c
        .put(format!("{base}/api/automation/settings/nightly_sweep"))
        .header("authorization", auth)
        .json(&json!({
            "enabled": true,
            "owner": owner,
            "cooldown_mins": 0,
            "max_runs_per_day": max_runs,
        }))
        .send()
        .await
        .unwrap();
    assert!(res.status().is_success(), "enable failed: {}", res.status());
}

async fn sweep_issues(app: &tu::TestApp) -> Vec<(String, String)> {
    sqlx::query_as(
        "SELECT key, title FROM issues WHERE title LIKE 'Nightly sweep:%' ORDER BY id ASC",
    )
    .fetch_all(&app.db)
    .await
    .unwrap()
}

async fn sweep_runs(app: &tu::TestApp) -> Vec<(String, String)> {
    sqlx::query_as(
        "SELECT status, detail FROM automation_runs WHERE trigger_key = 'nightly_sweep' ORDER BY id ASC",
    )
    .fetch_all(&app.db)
    .await
    .unwrap()
}

fn base(app: &tu::TestApp) -> String {
    format!("http://{}", app.addr)
}

fn auth(app: &tu::TestApp) -> String {
    format!("Bearer {}", app.token)
}

#[tokio::test]
async fn disabled_tick_writes_nothing() {
    let app = tu::spawn_with_config(|cfg| {
        cfg.automation.sweep_project = Some("AUTO".to_string());
    })
    .await;
    let c = reqwest::Client::new();
    make_project(&c, &base(&app), &auth(&app), "AUTO").await;
    register_sweeper(&c, &base(&app), &auth(&app)).await;
    seed_launch(&app, "breadboard web").await;

    let outcome = automation::run_sweep_tick(&app.state).await.unwrap();
    assert_eq!(outcome, SweepOutcome::Disabled);
    assert_eq!(
        sweep_runs(&app).await.len(),
        0,
        "disabled tick wrote no runs"
    );
    assert_eq!(
        sweep_issues(&app).await.len(),
        0,
        "disabled tick created nothing"
    );
}

#[tokio::test]
async fn enabled_tick_schedules_per_area_within_cap() {
    let app = tu::spawn_with_config(|cfg| {
        cfg.automation.sweep_project = Some("AUTO".to_string());
    })
    .await;
    let c = reqwest::Client::new();
    make_project(&c, &base(&app), &auth(&app), "AUTO").await;
    register_sweeper(&c, &base(&app), &auth(&app)).await;
    seed_launch(&app, "breadboard web").await;
    seed_launch(&app, "breadboard server").await;
    enable_sweep(&c, &base(&app), &auth(&app), "crumb-sweeper", 1).await;

    let outcome = automation::run_sweep_tick(&app.state).await.unwrap();
    assert_eq!(
        outcome,
        SweepOutcome::Completed {
            areas: 2,
            created: 1
        },
        "cap of 1 schedules exactly one of the two areas"
    );

    let issues = sweep_issues(&app).await;
    assert_eq!(issues.len(), 1);
    assert!(
        issues[0].1.contains("breadboard server"),
        "first area alphabetically wins the single slot: {}",
        issues[0].1
    );

    // The sweep card is dispatched to the owning agent (BB-155 path).
    let dispatch: Value = c
        .get(format!(
            "{}/api/issues/{}/dispatch",
            base(&app),
            issues[0].0
        ))
        .header("authorization", auth(&app))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(dispatch["dispatch"]["status"], "active");
    assert_eq!(dispatch["dispatch"]["agent_name"], "crumb-sweeper");

    let runs = sweep_runs(&app).await;
    assert_eq!(
        runs.iter().filter(|(s, _)| s == "ran").count(),
        1,
        "runs: {runs:?}"
    );
    assert_eq!(
        runs.iter().filter(|(s, _)| s == "skipped_cap").count(),
        1,
        "second area stopped at the cap, visibly: {runs:?}"
    );
}

#[tokio::test]
async fn second_tick_same_day_dedupes_without_burning_a_slot() {
    let app = tu::spawn_with_config(|cfg| {
        cfg.automation.sweep_project = Some("AUTO".to_string());
    })
    .await;
    let c = reqwest::Client::new();
    make_project(&c, &base(&app), &auth(&app), "AUTO").await;
    register_sweeper(&c, &base(&app), &auth(&app)).await;
    seed_launch(&app, "breadboard web").await;
    enable_sweep(&c, &base(&app), &auth(&app), "crumb-sweeper", 10).await;

    let first = automation::run_sweep_tick(&app.state).await.unwrap();
    assert_eq!(
        first,
        SweepOutcome::Completed {
            areas: 1,
            created: 1
        }
    );
    let second = automation::run_sweep_tick(&app.state).await.unwrap();
    assert_eq!(
        second,
        SweepOutcome::Completed {
            areas: 1,
            created: 0
        }
    );

    assert_eq!(
        sweep_issues(&app).await.len(),
        1,
        "one card per area per day"
    );
    let runs = sweep_runs(&app).await;
    assert_eq!(
        runs.iter().filter(|(s, _)| s == "ran").count(),
        1,
        "the deduped tick burned no slot: {runs:?}"
    );
}

#[tokio::test]
async fn enabled_without_owner_schedules_nothing() {
    let app = tu::spawn_with_config(|cfg| {
        cfg.automation.sweep_project = Some("AUTO".to_string());
    })
    .await;
    let c = reqwest::Client::new();
    make_project(&c, &base(&app), &auth(&app), "AUTO").await;
    seed_launch(&app, "breadboard web").await;
    enable_sweep(&c, &base(&app), &auth(&app), "", 10).await;

    let outcome = automation::run_sweep_tick(&app.state).await.unwrap();
    assert_eq!(outcome, SweepOutcome::NoOwner);
    assert_eq!(
        sweep_runs(&app).await.len(),
        0,
        "ownerless tick acquires nothing"
    );
    assert_eq!(sweep_issues(&app).await.len(), 0);
}

#[tokio::test]
async fn ambiguous_project_records_a_failed_run_and_creates_nothing() {
    // No sweep_project configured and two unarchived projects: the tick
    // fails closed with one recorded failed run instead of guessing.
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    make_project(&c, &base(&app), &auth(&app), "AUTO").await;
    make_project(&c, &base(&app), &auth(&app), "OTHER").await;
    register_sweeper(&c, &base(&app), &auth(&app)).await;
    seed_launch(&app, "breadboard web").await;
    enable_sweep(&c, &base(&app), &auth(&app), "crumb-sweeper", 10).await;

    let outcome = automation::run_sweep_tick(&app.state).await.unwrap();
    assert_eq!(outcome, SweepOutcome::NoProject);
    assert_eq!(sweep_issues(&app).await.len(), 0);
    let runs = sweep_runs(&app).await;
    assert_eq!(runs.len(), 1, "runs: {runs:?}");
    assert_eq!(runs[0].0, "failed");
    assert!(
        runs[0].1.contains("no sweep project"),
        "failure detail names the fix: {}",
        runs[0].1
    );
}

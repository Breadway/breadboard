//! CI failure ingestion (BB-282): authenticated Forgejo/GitHub webhook
//! events create a deduplicated card and dispatch it to the owning agent
//! through the BB-155 path, all behind the ci_failure automation gate
//! (disabled by default: nothing fires and nothing is written).

mod common;

use breadboard_server::store;
use common as tu;
use serde_json::{json, Value};

const REPO: &str = "Breadway/breadboard";

async fn setup() -> (tu::TestApp, reqwest::Client, String, String, i64) {
    let app = tu::spawn().await;
    let owner_id: i64 = sqlx::query_scalar("SELECT id FROM users WHERE login = 'tester'")
        .fetch_one(&app.db)
        .await
        .unwrap();
    let project = store::upsert_project_for_repo(
        &app.db,
        "CI",
        "ci repo",
        REPO,
        breadboard_core::GitProvider::Forgejo,
        Some(owner_id),
    )
    .await
    .unwrap();
    let base = format!("http://{}", app.addr);
    let auth = format!("Bearer {}", app.token);
    (app, reqwest::Client::new(), base, auth, project.id)
}

fn workflow_run_fixture(sha: &str) -> Value {
    json!({
        "action": "completed",
        "workflow_run": {
            "id": 77,
            "name": "check",
            "conclusion": "failure",
            "head_branch": "main",
            "head_sha": sha,
            "html_url": "https://git.breadway.dev/Breadway/breadboard/actions/runs/77",
            "pull_requests": [{ "number": 12 }],
        },
        "repository": { "full_name": REPO },
    })
}

async fn send_event(
    c: &reqwest::Client,
    base: &str,
    event: &str,
    payload: &Value,
    valid_signature: bool,
) -> u16 {
    let body = serde_json::to_vec(payload).unwrap();
    let signature = if valid_signature {
        tu::sign(&body)
    } else {
        "deadbeef".to_string()
    };
    c.post(format!("{base}/webhooks/forgejo"))
        .header("x-forgejo-event", event)
        .header("x-forgejo-signature", signature)
        .body(body)
        .send()
        .await
        .unwrap()
        .status()
        .as_u16()
}

async fn enable_ci_trigger(c: &reqwest::Client, base: &str, auth: &str, owner: &str, max: i64) {
    let res = c
        .put(format!("{base}/api/automation/settings/ci_failure"))
        .header("authorization", auth)
        .json(&json!({
            "enabled": true,
            "owner": owner,
            "cooldown_mins": 0,
            "max_runs_per_day": max,
        }))
        .send()
        .await
        .unwrap();
    assert!(res.status().is_success(), "enable failed: {}", res.status());
}

async fn register_agent(c: &reqwest::Client, base: &str, auth: &str, name: &str, session: &str) {
    let resp = c
        .post(format!("{base}/api/agents/register"))
        .header("authorization", auth)
        .json(&json!({ "agent_name": name, "session_id": session, "host": "hermes" }))
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success(), "register {name} failed");
}

async fn issue_titles(app: &tu::TestApp, project_id: i64) -> Vec<String> {
    sqlx::query_scalar("SELECT title FROM issues WHERE project_id = ?1 ORDER BY id ASC")
        .bind(project_id)
        .fetch_all(&app.db)
        .await
        .unwrap()
}

async fn run_rows(app: &tu::TestApp, trigger: &str) -> Vec<(String, String)> {
    sqlx::query_as(
        "SELECT status, detail FROM automation_runs WHERE trigger_key = ?1 ORDER BY id ASC",
    )
    .bind(trigger)
    .fetch_all(&app.db)
    .await
    .unwrap()
}

#[tokio::test]
async fn disabled_by_default_no_card_no_runs() {
    let (app, c, base, _auth, project_id) = setup().await;
    let status = send_event(
        &c,
        &base,
        "workflow_run",
        &workflow_run_fixture("aaaa1111"),
        true,
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(
        issue_titles(&app, project_id).await.len(),
        0,
        "disabled trigger creates no card"
    );
    assert_eq!(
        run_rows(&app, "ci_failure").await.len(),
        0,
        "disabled trigger writes no run rows"
    );
}

#[tokio::test]
async fn enabled_creates_card_dispatches_and_dedupes_redelivery() {
    let (app, c, base, auth, project_id) = setup().await;
    register_agent(&c, &base, &auth, "crumb-ci", "ses_ci").await;
    enable_ci_trigger(&c, &base, &auth, "crumb-ci", 0).await;

    let status = send_event(
        &c,
        &base,
        "workflow_run",
        &workflow_run_fixture("aaaa1111"),
        true,
    )
    .await;
    assert_eq!(status, 200);
    let titles = issue_titles(&app, project_id).await;
    assert_eq!(titles.len(), 1, "one card created: {titles:?}");
    assert!(
        titles[0].starts_with("CI failed: check (Breadway/breadboard@aaaa111)"),
        "deterministic title: {}",
        titles[0]
    );

    let key: String = sqlx::query_scalar("SELECT key FROM issues WHERE project_id = ?1")
        .bind(project_id)
        .fetch_one(&app.db)
        .await
        .unwrap();
    let dispatch: Value = c
        .get(format!("{base}/api/issues/{key}/dispatch"))
        .header("authorization", &auth)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(dispatch["dispatch"]["status"], "active");
    assert_eq!(dispatch["dispatch"]["agent_name"], "crumb-ci");

    // Redelivery of the same failure reuses the card and burns no new slot.
    let status = send_event(
        &c,
        &base,
        "workflow_run",
        &workflow_run_fixture("aaaa1111"),
        true,
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(
        issue_titles(&app, project_id).await.len(),
        1,
        "redelivery creates no duplicate card"
    );
    let runs = run_rows(&app, "ci_failure").await;
    assert_eq!(
        runs.iter().filter(|(s, _)| s == "ran").count(),
        1,
        "only the first delivery consumed a run slot: {runs:?}"
    );
}

#[tokio::test]
async fn cap_refusal_records_and_creates_no_second_card() {
    let (app, c, base, auth, project_id) = setup().await;
    register_agent(&c, &base, &auth, "crumb-ci", "ses_ci").await;
    enable_ci_trigger(&c, &base, &auth, "crumb-ci", 1).await;

    assert_eq!(
        send_event(
            &c,
            &base,
            "workflow_run",
            &workflow_run_fixture("aaaa1111"),
            true
        )
        .await,
        200
    );
    assert_eq!(issue_titles(&app, project_id).await.len(), 1);

    // A different failure at the cap: webhook still answers 200, but no
    // second card is created and the refusal is recorded.
    assert_eq!(
        send_event(
            &c,
            &base,
            "workflow_run",
            &workflow_run_fixture("bbbb2222"),
            true
        )
        .await,
        200
    );
    let titles = issue_titles(&app, project_id).await;
    assert_eq!(titles.len(), 1, "cap created no second card: {titles:?}");
    let runs = run_rows(&app, "ci_failure").await;
    assert!(
        runs.iter().any(|(s, _)| s == "skipped_cap"),
        "cap refusal recorded visibly: {runs:?}"
    );
}

#[tokio::test]
async fn malformed_bad_signature_and_success_events_fail_closed() {
    let (app, c, base, auth, project_id) = setup().await;
    register_agent(&c, &base, &auth, "crumb-ci", "ses_ci").await;
    enable_ci_trigger(&c, &base, &auth, "crumb-ci", 0).await;

    // Bad signature: rejected at the endpoint gate before any decoding.
    assert_eq!(
        send_event(
            &c,
            &base,
            "workflow_run",
            &workflow_run_fixture("aaaa1111"),
            false
        )
        .await,
        401
    );
    // Malformed JSON with a valid signature: 200 (no host retry), no card.
    assert_eq!(
        send_event(&c, &base, "workflow_run", &json!({ "nope": true }), true).await,
        200
    );
    // A successful run is not a failure event.
    let mut ok_fixture = workflow_run_fixture("cccc3333");
    ok_fixture["workflow_run"]["conclusion"] = json!("success");
    assert_eq!(
        send_event(&c, &base, "workflow_run", &ok_fixture, true).await,
        200
    );

    assert_eq!(
        issue_titles(&app, project_id).await.len(),
        0,
        "nothing malformed, forged or successful created a card"
    );
    assert_eq!(
        run_rows(&app, "ci_failure").await.len(),
        0,
        "refused-at-the-gate events write no runs"
    );
}

#[tokio::test]
async fn owner_blank_creates_card_without_dispatch() {
    let (app, c, base, auth, project_id) = setup().await;
    enable_ci_trigger(&c, &base, &auth, "", 0).await;

    assert_eq!(
        send_event(
            &c,
            &base,
            "workflow_run",
            &workflow_run_fixture("dddd4444"),
            true
        )
        .await,
        200
    );
    assert_eq!(
        issue_titles(&app, project_id).await.len(),
        1,
        "card still created"
    );
    let key: String = sqlx::query_scalar("SELECT key FROM issues WHERE project_id = ?1")
        .bind(project_id)
        .fetch_one(&app.db)
        .await
        .unwrap();
    let dispatch: Value = c
        .get(format!("{base}/api/issues/{key}/dispatch"))
        .header("authorization", &auth)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        dispatch["dispatch"],
        Value::Null,
        "no dispatch without an owner"
    );
    let runs = run_rows(&app, "ci_failure").await;
    assert!(
        runs.iter()
            .any(|(s, d)| s == "ran" && d.contains("no owning agent")),
        "run detail says why nothing was dispatched: {runs:?}"
    );
}

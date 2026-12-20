//! Forgejo writeback timing: create and patch answer from the local row and
//! push to the remote in the background, with a durable retry for failures.

mod common;

use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc,
};
use std::time::Duration;

use axum::{extract::State, http::StatusCode, Router};
use breadboard_server::{store, sync};
use serde_json::{json, Value};

#[derive(Clone)]
struct FakeForgejo {
    deny: Arc<AtomicBool>,
    attempts: Arc<AtomicUsize>,
    creates: Arc<AtomicUsize>,
    comments: Arc<AtomicUsize>,
    patches: Arc<AtomicUsize>,
    issues: Arc<std::sync::Mutex<Vec<Value>>>,
    /// Held at zero by the create test so the writeback cannot finish before
    /// the assertion; released once the API response has been checked.
    gate: Arc<tokio::sync::Semaphore>,
}

async fn create_issue(
    State(fake): State<FakeForgejo>,
    axum::Json(payload): axum::Json<Value>,
) -> (StatusCode, axum::Json<Value>) {
    // The gate stands in for a slow remote: a synchronous writeback would
    // block the API response here.
    let _permit = fake.gate.acquire().await.unwrap();
    fake.attempts.fetch_add(1, Ordering::SeqCst);
    if fake.deny.load(Ordering::SeqCst) {
        return (
            StatusCode::FORBIDDEN,
            axum::Json(json!({ "message": "denied" })),
        );
    }
    let n = fake.creates.fetch_add(1, Ordering::SeqCst) + 1;
    let issue = json!({
        "number": 100 + n,
        "title": payload.get("title").cloned().unwrap_or(json!("Task")),
        "body": payload.get("body").cloned().unwrap_or(json!("")),
        "state": "open",
        "labels": [], "assignees": [], "created_at": "2026-01-01T00:00:00Z",
        "updated_at": "2026-01-01T00:00:00Z"
    });
    fake.issues.lock().unwrap().push(issue.clone());
    (StatusCode::CREATED, axum::Json(issue))
}

async fn list_issues(State(fake): State<FakeForgejo>) -> axum::Json<Vec<Value>> {
    axum::Json(fake.issues.lock().unwrap().clone())
}

async fn create_comment(State(fake): State<FakeForgejo>) -> axum::Json<Value> {
    fake.comments.fetch_add(1, Ordering::SeqCst);
    axum::Json(json!({
        "id": 1,
        "body": "commented",
        "created_at": "2026-01-01T00:00:00Z",
        "updated_at": "2026-01-01T00:00:00Z"
    }))
}

async fn patch_issue(State(fake): State<FakeForgejo>) -> axum::Json<Value> {
    fake.patches.fetch_add(1, Ordering::SeqCst);
    axum::Json(json!({}))
}

async fn harness() -> (common::TestApp, FakeForgejo) {
    let fake = FakeForgejo {
        deny: Arc::new(AtomicBool::new(false)),
        attempts: Arc::new(AtomicUsize::new(0)),
        creates: Arc::new(AtomicUsize::new(0)),
        comments: Arc::new(AtomicUsize::new(0)),
        patches: Arc::new(AtomicUsize::new(0)),
        issues: Arc::new(std::sync::Mutex::new(Vec::new())),
        gate: Arc::new(tokio::sync::Semaphore::new(0)),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = Router::new()
        .route(
            "/api/v1/repos/Breadway/test/issues",
            axum::routing::get(list_issues).post(create_issue),
        )
        .route(
            "/api/v1/repos/Breadway/test/issues/{number}",
            axum::routing::patch(patch_issue),
        )
        .route(
            "/api/v1/repos/Breadway/test/issues/{number}/comments",
            axum::routing::post(create_comment),
        )
        .with_state(fake.clone());
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let app =
        common::spawn_with_forgejo(Some((format!("http://{addr}"), "fake-token".into()))).await;
    store::upsert_project_for_repo(
        &app.db,
        "TST",
        "test",
        "Breadway/test",
        breadboard_core::GitProvider::Forgejo,
        Some(1),
    )
    .await
    .unwrap();
    store::upsert_repo(
        &app.db,
        breadboard_core::GitProvider::Forgejo,
        "Breadway/test",
        true,
    )
    .await
    .unwrap();
    (app, fake)
}

async fn wait_linked(app: &common::TestApp, key: &str) -> bool {
    for _ in 0..100 {
        if store::get_issue_by_key(&app.db, key)
            .await
            .unwrap()
            .forgejo_ref
            .is_some()
        {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

#[tokio::test]
async fn create_answers_before_the_forgejo_writeback_runs() {
    let (app, fake) = harness().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let auth = format!("Bearer {}", app.token);

    let response = c
        .post(format!("{base}/api/issues"))
        .header("authorization", &auth)
        .json(&json!({ "title": "slow remote", "project": "TST" }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 201);
    assert_eq!(
        response
            .headers()
            .get("x-breadboard-writeback")
            .and_then(|v| v.to_str().ok()),
        Some("pending")
    );
    let body: Value = response.json().await.unwrap();
    let key = body["key"].as_str().unwrap().to_string();
    assert!(
        body["forgejo_ref"].is_null(),
        "the caller sees the local card, with the link still pending"
    );
    assert_eq!(
        fake.creates.load(Ordering::SeqCst),
        0,
        "the response did not wait for the remote"
    );

    // Let the blocked remote call through; the background task links the card.
    fake.gate.add_permits(1);
    assert!(
        wait_linked(&app, &key).await,
        "background writeback links the card"
    );
    assert_eq!(fake.creates.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn failed_writeback_is_retried_on_the_reconcile_pass() {
    let (app, fake) = harness().await;
    fake.deny.store(true, Ordering::SeqCst);
    // This test does not check ordering, so let the fake through freely.
    fake.gate.add_permits(100);
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let auth = format!("Bearer {}", app.token);

    let created: Value = c
        .post(format!("{base}/api/issues"))
        .header("authorization", &auth)
        .json(&json!({ "title": "remote down", "project": "TST" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let key = created["key"].as_str().unwrap().to_string();
    assert!(created["forgejo_ref"].is_null());

    // The background attempt fails; the card stays unlinked.
    for _ in 0..40 {
        if fake.attempts.load(Ordering::SeqCst) > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(store::get_issue_by_key(&app.db, &key)
        .await
        .unwrap()
        .forgejo_ref
        .is_none());

    // The remote recovers; the reconcile sweep is the durable retry. Retry a
    // few times because a sweep that arrives while the failed background
    // attempt is still in flight is skipped by design.
    fake.deny.store(false, Ordering::SeqCst);
    let mut linked = false;
    for _ in 0..20 {
        sync::retry_pending_writebacks(&app.state).await;
        linked = store::get_issue_by_key(&app.db, &key)
            .await
            .unwrap()
            .forgejo_ref
            .is_some();
        if linked {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(linked, "retry links the card");
    assert_eq!(fake.creates.load(Ordering::SeqCst), 1);

    // A second pass is a no-op: the card is linked.
    sync::retry_pending_writebacks(&app.state).await;
    assert_eq!(fake.creates.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn import_marker_never_leaks_into_the_local_body() {
    use breadboard_core::{GitProvider, SyncSource};
    use breadboard_server::forgejo::RemoteIssue;

    let (app, fake) = harness().await;
    fake.gate.add_permits(100);
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let auth = format!("Bearer {}", app.token);

    let created: Value = c
        .post(format!("{base}/api/issues"))
        .header("authorization", &auth)
        .json(&json!({ "title": "marker round trip", "body": "local text", "project": "TST" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let key = created["key"].as_str().unwrap().to_string();
    assert!(wait_linked(&app, &key).await);

    let remote = fake.issues.lock().unwrap()[0].clone();
    let number = remote["number"].as_i64().unwrap();
    let marker = format!("<!-- breadboard-import:{key} -->");
    assert!(remote["body"].as_str().unwrap().contains(&marker));

    let remote_issue = |body: String, seconds: i64| RemoteIssue {
        number,
        title: "marker round trip".into(),
        body,
        state: "open".into(),
        labels: vec![],
        assignees: None,
        milestone: None,
        user: None,
        pull_request: None,
        head_sha: None,
        html_url: None,
        created_at: "2026-01-01T00:00:00Z".into(),
        updated_at: (chrono::Utc::now() + chrono::Duration::seconds(seconds)).to_rfc3339(),
    };

    // Echo of our own creation carries the marker: normalized body is
    // unchanged, so no body update and no leak.
    sync::apply_issue(
        &app.state,
        GitProvider::Forgejo,
        "Breadway/test",
        &remote_issue(format!("local text\n\n{marker}"), 60),
        SyncSource::ForgejoWebhook,
    )
    .await
    .unwrap();
    let after_echo = store::get_issue_by_key(&app.db, &key).await.unwrap();
    assert_eq!(after_echo.body, "local text");

    // A later Forgejo edit keeps the marker in the remote body; the local
    // body gets only the human text.
    sync::apply_issue(
        &app.state,
        GitProvider::Forgejo,
        "Breadway/test",
        &remote_issue(format!("edited on the remote\n\n{marker}"), 120),
        SyncSource::ForgejoWebhook,
    )
    .await
    .unwrap();
    let edited = store::get_issue_by_key(&app.db, &key).await.unwrap();
    assert_eq!(edited.body, "edited on the remote");
    assert!(!edited.body.contains("breadboard-import"));
}

#[tokio::test]
async fn same_project_move_does_not_close_remote_issue() {
    let (app, fake) = harness().await;
    fake.gate.add_permits(10);
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let auth = format!("Bearer {}", app.token);

    let created: Value = c
        .post(format!("{base}/api/issues"))
        .header("authorization", &auth)
        .json(&json!({ "title": "stay put", "project": "TST" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let key = created["key"].as_str().unwrap().to_string();
    assert!(wait_linked(&app, &key).await, "issue linked to remote");
    let before: Value = c
        .get(format!("{base}/api/issues/{key}"))
        .header("authorization", &auth)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(before["forgejo_ref"].is_object());

    let moved = c
        .put(format!("{base}/api/issues/{key}/project"))
        .header("authorization", &auth)
        .json(&json!({ "project": "TST" }))
        .send()
        .await
        .unwrap();
    assert_eq!(moved.status(), 200);
    let after: Value = moved.json().await.unwrap();
    assert_eq!(after["key"], before["key"]);
    assert_eq!(after["forgejo_ref"], before["forgejo_ref"]);
    assert_eq!(
        fake.comments.load(Ordering::SeqCst),
        0,
        "a same-project move must not comment on the remote issue"
    );
    assert_eq!(
        fake.patches.load(Ordering::SeqCst),
        0,
        "a same-project move must not close the remote issue"
    );
}

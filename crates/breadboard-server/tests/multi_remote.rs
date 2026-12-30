//! BB-366 acceptance on top of main's GitHub App sync: multi-remote
//! projects (primary + mirror), mirror dedupe, GitHub-native board status,
//! card CI visibility, flip preview/flip/rollback, comments exactly-once,
//! mixed fleet, and approval asks on GitHub-backed cards.

mod common;

use std::sync::{Arc, Mutex};

use axum::{extract::State, http::StatusCode, Router};
use breadboard_core::{GitProvider, LinkKind, RemoteRole, Status, SyncSource};
use breadboard_server::forgejo::{RemoteComment, RemoteIssue, RemoteUser};
use breadboard_server::{store, sync};
use chrono::Utc;
use serde_json::{json, Value};

const GH_REPO: &str = "acme/rocket";
const GH_SECRET: &str = "gh-test-secret";
const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

// Test-only RSA key (same fixture style as tests/sync.rs).
const TEST_KEY: &str = r#"-----BEGIN PRIVATE KEY-----
MIIEvwIBADANBgkqhkiG9w0BAQEFAASCBKkwggSlAgEAAoIBAQCxMHz5A3gzphvN
npdaEjrcmGnSi+GuNia/ImPP9J46mzTeOUsB4xDyitTVAYEPb5GbNaTOgGgMslAl
qs/ezlRYmRNfNNtOYhHeb932YDbqNDwErCzKDODBAb/cmgvSKMS6Jz1qterY6wrN
nDDdxHtelbJBAH3stLBQO2ypbtxP/uqU89MzWKPQlJDLFg/j9Im3mB1Aggd2FsfX
OdZ4TDQtvvVmeHXvOyOI6SUmvQhEJwlROb5sh40a9ARKas7N32GLVsrK3LU9gVhF
i78M+MWez3AP4CRAkPllr85szXuYOAvQBto9MV3nLsAnnES/a9wKzm/4AGwpjGOa
Tby7zfiLAgMBAAECggEAVVxzMHGr9FHnXhEzgAh9Q+3HOU/7Sra6xuTV6gbCPaCt
AQvf50pRTU91xiJB30JUBs56laNFvSwgMW1PVFrZRo+ERh8MMgBL9Hm3GGz0t7Kv
YV7i+vnmQwVJPYkW/cl3MOkbjO+T8qmVHEXNQuFXv9LlO6x1fdX0hMqECEIor/5k
ZOV9VPcZfLi67OuKWgaqKvN5vC5pp+RIvA77HWNYq4QRVMPQMlIGu7DzQBlkVNut
0DVEyQ3EknGtnhov81C4G6dnLdSRaaJkEpVncN/KtGDhu7P1VsSXe0LRryAxQ3im
Oj7SoziWUj3E0BlpBTUaUYJ83GPThDB/fPPxvVCENQKBgQDoCWxG5yY80pDaQ0+7
nUWoA5p5RSIJpY3DiaXeBcZv4D/TUJrQciVThXhP1w8iNbC9whCU3fO7UN3WSsMu
S7+FjKDhlJvJnlVI1338NOXFHsSFzsHzckEaeWX3eYxz3NrRqxzHYe6iK8wMr5de
1Scr1bBfvHW1e6ewHnU076qyXQKBgQDDfQMxrOOhXptwVNOMMMhMtz22BIMIa/8f
IXV5Q+yf3Gl3A2oFpviS0XOTB4Sj2JDkoxxTsHD/TcJ8Lk21lfr4nk1z7FP5FYCj
+5B+1U6x3UFVSZ87+B+E0xPFDjs9492ufcoNAH4FYqOk62UKpAuRq67VoXQuazXd
LVqP4y34BwKBgQCMoWlmb6HVKylvn2wroV4ePlDZPvUqM5R/9mT48zcZhygnwqqR
uxy0Siho+0bIzRGZcIzsLLkTxictQZKZ9H7XSiwXjCH/SF8YDsLkoIrBtawWDQGv
soeSrBEItDpT3n8gpDyE+u3OjAzXg3SSnU1oW9LRsz8EBzXSoCMZOkiSYQKBgQCi
Ru1W2EEh3MpFxnTR5FDxtg8pQLeRTy06J2lAIA2War61yATD6mZgYjSBsfT+mjE1
St2h707t8BvpP/rMKVNr/OUovN68X4gpGBRL5UBtT9EDPplLi96GQT4hD35IExcb
2VnXzzfNuqNDrRB0c9cStqTsvBkYy3CsSRDrbtfjEwKBgQDlHIm17FXEVo+PpU8o
CQlUTCb65MOQFIg8DX7gfo4asfke2dav8pyR+nrzrkxv/kEviUiNmAgSdLAagg+Z
I3vr/dXU6JaiT6fxvEqQNx88UE2AQ8+DH649i+glLl86EabbxNXZYObExHgRKqDT
Zv0CpuG1TDY7olmTiKznUjLVCQ==
-----END PRIVATE KEY-----
"#;

#[allow(clippy::too_many_arguments)]
fn remote_issue(
    number: i64,
    title: &str,
    body: &str,
    state: &str,
    is_pr: bool,
    merged: bool,
    head_sha: Option<&str>,
    updated: &str,
) -> RemoteIssue {
    RemoteIssue {
        number,
        title: title.into(),
        body: body.into(),
        state: state.into(),
        labels: vec![],
        assignees: None,
        milestone: None,
        user: Some(RemoteUser {
            id: 77,
            login: "octocat".into(),
            full_name: "Octo Cat".into(),
            avatar_url: None,
        }),
        pull_request: is_pr.then_some(breadboard_server::forgejo::RemotePullRequestStub { merged }),
        head_sha: head_sha.map(str::to_string),
        html_url: None,
        created_at: "2026-12-01T00:00:00Z".into(),
        updated_at: updated.into(),
    }
}

fn remote_comment(id: i64, body: &str) -> RemoteComment {
    RemoteComment {
        id,
        body: body.into(),
        user: Some(RemoteUser {
            id: 77,
            login: "octocat".into(),
            full_name: "Octo Cat".into(),
            avatar_url: None,
        }),
        created_at: "2026-12-01T00:00:00Z".into(),
        updated_at: "2026-12-01T00:00:00Z".into(),
    }
}

/// Fake GitHub App API: token mint, empty issue lists, comment recording.
#[derive(Clone, Default)]
struct FakeGithub {
    comments: Arc<Mutex<Vec<Value>>>,
    issues: Arc<Mutex<Vec<Value>>>,
    /// Status for a direct lookup of one issue. Missing numbers are 404. Kept
    /// apart from `issues` so a test can make the list lag behind.
    lookups: Arc<Mutex<std::collections::HashMap<i64, u16>>>,
    /// Issues transferred to `other/garden`: old number to new number.
    moved: Arc<Mutex<std::collections::HashMap<i64, i64>>>,
    /// The repository's name now, when it was renamed.
    renamed: Arc<Mutex<Option<String>>>,
    issues_off: Arc<Mutex<bool>>,
}

impl FakeGithub {
    fn current_name(&self, owner: &str, repo: &str) -> String {
        let renamed = self.renamed.lock().unwrap().clone();
        renamed.unwrap_or_else(|| format!("{owner}/{repo}"))
    }
}

async fn get_repo(
    State(fake): State<FakeGithub>,
    axum::extract::Path((o, r)): axum::extract::Path<(String, String)>,
) -> axum::Json<Value> {
    axum::Json(json!({
        "full_name": fake.current_name(&o, &r),
        "has_issues": !*fake.issues_off.lock().unwrap(),
    }))
}

async fn get_issue(
    State(fake): State<FakeGithub>,
    axum::extract::Path((o, r, n)): axum::extract::Path<(String, String, i64)>,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    if *fake.issues_off.lock().unwrap() {
        let body = json!({ "message": "Issues are disabled for this repo" });
        return (StatusCode::GONE, axum::Json(body)).into_response();
    }
    if o == "other" {
        let body = json!({ "number": n, "repository_url": "https://api.github.com/repos/other/garden" });
        return axum::Json(body).into_response();
    }
    if let Some(to) = fake.moved.lock().unwrap().get(&n) {
        let to = format!("/repos/other/garden/issues/{to}");
        return (StatusCode::MOVED_PERMANENTLY, [("location", to)]).into_response();
    }
    let status = fake.lookups.lock().unwrap().get(&n).copied().unwrap_or(404);
    let name = fake.current_name(&o, &r);
    let body = json!({
        "number": n,
        "message": "This issue was deleted",
        "repository_url": format!("https://api.github.com/repos/{name}"),
    });
    (StatusCode::from_u16(status).unwrap(), axum::Json(body)).into_response()
}

async fn access_token() -> axum::Json<Value> {
    axum::Json(json!({ "token": "install-token", "expires_in": 3600 }))
}

async fn list_issues(State(fake): State<FakeGithub>) -> axum::Json<Value> {
    axum::Json(json!(fake.issues.lock().unwrap().clone()))
}

async fn list_labels() -> axum::Json<Value> {
    axum::Json(json!([]))
}

async fn create_label(axum::Json(p): axum::Json<Value>) -> (StatusCode, axum::Json<Value>) {
    (StatusCode::CREATED, axum::Json(json!({ "id": 1, "name": p["name"] })))
}

async fn put_labels() -> axum::Json<Value> {
    axum::Json(json!([]))
}

async fn get_pull(
    axum::extract::Path((_o, _r, n)): axum::extract::Path<(String, String, i64)>,
) -> axum::Json<Value> {
    axum::Json(json!({
        "number": n, "merged": false, "head": { "sha": SHA },
    }))
}

async fn list_reviews() -> axum::Json<Value> {
    axum::Json(json!([{ "state": "APPROVED" }]))
}

async fn list_check_runs() -> axum::Json<Value> {
    axum::Json(json!({ "total_count": 0, "check_runs": [] }))
}

async fn create_comment(
    State(fake): State<FakeGithub>,
    axum::Json(p): axum::Json<Value>,
) -> (StatusCode, axum::Json<Value>) {
    fake.comments.lock().unwrap().push(p.clone());
    (
        StatusCode::CREATED,
        axum::Json(json!({
            "id": 9001,
            "body": p["body"],
            "user": { "id": 999, "login": "breadbot" },
            "html_url": "https://github.com/acme/rocket/issues/10#issuecomment-9001",
            "created_at": "2026-12-01T00:00:00Z",
            "updated_at": "2026-12-01T00:00:00Z",
        })),
    )
}

async fn harness() -> (common::TestApp, FakeGithub) {
    let fake = FakeGithub::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = Router::new()
        .route(
            "/app/installations/99/access_tokens",
            axum::routing::post(access_token),
        )
        .route("/repos/{owner}/{repo}/issues", axum::routing::get(list_issues))
        .route("/repos/{owner}/{repo}", axum::routing::get(get_repo))
        .route("/repos/{owner}/{repo}/issues/{number}", axum::routing::get(get_issue))
        .route(
            "/repos/{owner}/{repo}/issues/{number}/comments",
            axum::routing::post(create_comment),
        )
        .route(
            "/repos/{owner}/{repo}/issues/{number}/labels",
            axum::routing::put(put_labels),
        )
        .route(
            "/repos/{owner}/{repo}/labels",
            axum::routing::get(list_labels).post(create_label),
        )
        .route("/repos/{owner}/{repo}/pulls/{number}", axum::routing::get(get_pull))
        .route(
            "/repos/{owner}/{repo}/pulls/{number}/reviews",
            axum::routing::get(list_reviews),
        )
        .route(
            "/repos/{owner}/{repo}/commits/{sha}/check-runs",
            axum::routing::get(list_check_runs),
        )
        .with_state(fake.clone());
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let api_url = format!("http://{addr}");
    let app = common::spawn_configured(move |config| {
        config.github.app_id = "123".into();
        config.github.client_id = "cid".into();
        config.github.client_secret = "csec".into();
        config.github.private_key = TEST_KEY.into();
        config.github.private_key_path = None;
        config.github.webhook_secret = GH_SECRET.into();
        config.github.api_url = api_url;
        config.github.web_url = "https://github.com".into();
    })
    .await;
    (app, fake)
}

/// GitHub-primary pilot project with the same-named Forgejo mirror remote.
async fn pilot_project(app: &common::TestApp) -> breadboard_core::Project {
    let project = store::upsert_project_for_repo(
        &app.db,
        "PILOT",
        "pilot",
        GH_REPO,
        GitProvider::Github,
        Some(1),
    )
    .await
    .unwrap();
    store::upsert_github_installation(&app.db, 99, 42, "acme", "Organization", Some(1))
        .await
        .unwrap();
    store::upsert_repo(&app.db, GitProvider::Github, GH_REPO, true)
        .await
        .unwrap();
    store::upsert_remote(&app.db, project.id, GitProvider::Forgejo, GH_REPO, RemoteRole::Mirror, None)
        .await
        .unwrap();
    store::get_project(&app.db, project.id).await.unwrap()
}

async fn project_issue_count(app: &common::TestApp, project_id: i64) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM issues WHERE project_id = ?1")
        .bind(project_id)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

#[tokio::test]
async fn github_pr_closes_key_and_merge_keeps_status() {
    let (app, _fake) = harness().await;
    let project = pilot_project(&app).await;

    let target_issue = remote_issue(10, "Fix the thing", "", "open", false, false, None, "2026-12-01T00:00:00Z");
    sync::apply_issue(&app.state, GitProvider::Github, GH_REPO, &target_issue, SyncSource::GithubWebhook)
        .await
        .unwrap();
    let target = store::find_issue_by_forgejo(&app.db, GitProvider::Github, GH_REPO, 10)
        .await
        .unwrap()
        .expect("target imported");
    assert_eq!(target.provider, GitProvider::Github);
    assert_eq!(target.status, Status::Backlog);

    let pr_issue = remote_issue(11, "Pilot PR", "Closes PILOT-1", "open", true, false, Some(SHA), "2026-12-01T00:00:00Z");
    sync::apply_issue(&app.state, GitProvider::Github, GH_REPO, &pr_issue, SyncSource::GithubWebhook)
        .await
        .unwrap();
    let pr = store::find_issue_by_forgejo(&app.db, GitProvider::Github, GH_REPO, 11)
        .await
        .unwrap()
        .expect("pr imported");
    assert!(
        pr.links.iter().any(|l| l.kind == LinkKind::Closes && l.target_id == target.id),
        "pr closes link: {:?}",
        pr.links
    );
    let target2 = store::get_issue_by_key(&app.db, &target.key).await.unwrap();
    assert!(target2.links.iter().any(|l| l.kind == LinkKind::ClosedBy && l.target_id == pr.id));
    assert_eq!(project_issue_count(&app, project.id).await, 2);

    // Merge: recorded in activity + CI snapshot; statuses unchanged (§3/§4).
    let merged = remote_issue(11, "Pilot PR", "Closes PILOT-1", "closed", true, true, Some(SHA), "2026-12-02T00:00:00Z");
    sync::apply_issue(&app.state, GitProvider::Github, GH_REPO, &merged, SyncSource::GithubWebhook)
        .await
        .unwrap();

    let target3 = store::get_issue_by_key(&app.db, &target.key).await.unwrap();
    assert_eq!(target3.status, Status::Backlog, "merge alone must not move the target card");
    let pr3 = store::find_issue_by_forgejo(&app.db, GitProvider::Github, GH_REPO, 11)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(pr3.status, Status::Backlog, "merge alone must not move the PR card either");
    assert_eq!(pr3.pr_state.as_deref(), Some("merged"));
    assert_eq!(pr3.head_sha.as_deref(), Some(SHA));

    let activity = store::issue_activity(&app.db, pr.id, 500, 0).await.unwrap();
    assert!(
        activity.iter().any(|e| e.field == "pr_state"
            && e.new_value.as_deref() == Some("merged")
            && e.source == "github_webhook"),
        "merge recorded in activity with provenance: {:?}",
        activity.iter().map(|e| (e.field.clone(), e.source.clone())).collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn github_webhook_checks_review_and_delivery_dedupe() {
    let (app, _fake) = harness().await;
    let _project = pilot_project(&app).await;
    let base = format!("http://{}", app.addr);
    let client = reqwest::Client::new();

    sync::apply_issue(
        &app.state,
        GitProvider::Github,
        GH_REPO,
        &remote_issue(10, "Fix the thing", "", "open", false, false, None, "2026-12-01T00:00:00Z"),
        SyncSource::GithubWebhook,
    )
    .await
    .unwrap();

    let send = |body: String, event: &'static str, delivery: &'static str| {
        let client = client.clone();
        let base = base.clone();
        async move {
            client
                .post(format!("{base}/webhooks/github"))
                .header("x-github-event", event)
                .header("x-hub-signature-256", format!("sha256={}", common::sign_with(GH_SECRET, body.as_bytes())))
                .header("x-github-delivery", delivery)
                .body(body)
                .send()
                .await
                .unwrap()
        }
    };

    let pr_body = json!({
        "action": "opened",
        "pull_request": {
            "number": 11, "title": "Pilot PR", "body": "Closes #10", "state": "open", "merged": false,
            "labels": [], "assignees": [], "head": { "sha": SHA },
            "html_url": "https://github.com/acme/rocket/pull/11",
            "created_at": "2026-12-01T00:00:00Z", "updated_at": "2026-12-01T00:00:00Z"
        },
        "repository": { "full_name": GH_REPO }
    })
    .to_string();
    let resp = send(pr_body.clone(), "pull_request", "d-1").await;
    assert!(resp.status().is_success(), "pr webhook: {}", resp.status());
    let resp = send(pr_body.clone(), "pull_request", "d-1").await;
    assert!(resp.status().is_success());
    let pilot = store::get_project_by_remote(&app.db, GitProvider::Github, GH_REPO).await.unwrap();
    assert_eq!(project_issue_count(&app, pilot.id).await, 2, "redelivery must not duplicate");

    // Bad signature refused.
    let resp = client
        .post(format!("{base}/webhooks/github"))
        .header("x-github-event", "pull_request")
        .header("x-hub-signature-256", "sha256=deadbeef")
        .header("x-github-delivery", "d-bad")
        .body(pr_body.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 401);

    let review_body = json!({
        "action": "submitted",
        "review": { "state": "APPROVED", "user": { "id": 5, "login": "reviewer" } },
        "pull_request": {
            "number": 11, "title": "Pilot PR", "body": "Closes #10", "state": "open", "merged": false,
            "labels": [], "assignees": [], "head": { "sha": SHA },
            "created_at": "2026-12-01T00:00:00Z", "updated_at": "2026-12-01T01:00:00Z"
        },
        "repository": { "full_name": GH_REPO }
    })
    .to_string();
    let resp = send(review_body, "pull_request_review", "d-2").await;
    assert!(resp.status().is_success(), "review webhook: {}", resp.status());

    let check_body = json!({
        "action": "completed",
        "check_run": {
            "id": 1, "name": "check", "status": "completed", "conclusion": "success",
            "html_url": "https://github.com/acme/rocket/actions/runs/1",
            "check_suite": { "head_sha": SHA }
        },
        "repository": { "full_name": GH_REPO }
    })
    .to_string();
    let resp = send(check_body, "check_run", "d-3").await;
    assert!(resp.status().is_success(), "check webhook: {}", resp.status());

    let pr = store::find_issue_by_forgejo(&app.db, GitProvider::Github, GH_REPO, 11)
        .await
        .unwrap()
        .expect("pr card");
    let ci = store::get_pr_ci_state(&app.db, pr.id).await.unwrap().expect("ci state");
    assert_eq!(ci.review_decision.as_deref(), Some("approved"));
    assert_eq!(ci.head_sha.as_deref(), Some(SHA));
    assert_eq!(ci.checks.len(), 1);
    assert_eq!(ci.checks[0].name, "check");
    assert_eq!(ci.checks[0].conclusion.as_deref(), Some("success"));
    assert!(ci.checks[0].url.as_deref().unwrap().contains("actions/runs/1"));
}

#[tokio::test]
async fn comments_exactly_once_both_directions() {
    let (app, fake) = harness().await;
    let _project = pilot_project(&app).await;
    sync::apply_issue(
        &app.state,
        GitProvider::Github,
        GH_REPO,
        &remote_issue(10, "Fix the thing", "", "open", false, false, None, "2026-12-01T00:00:00Z"),
        SyncSource::GithubWebhook,
    )
    .await
    .unwrap();
    let card = store::find_issue_by_forgejo(&app.db, GitProvider::Github, GH_REPO, 10)
        .await
        .unwrap()
        .unwrap();

    let gh_comment = remote_comment(555, "hello from github");
    sync::apply_comment(&app.state, GitProvider::Github, GH_REPO, 10, &gh_comment).await.unwrap();
    sync::apply_comment(&app.state, GitProvider::Github, GH_REPO, 10, &gh_comment).await.unwrap();
    let comments = store::list_comments(&app.db, card.id).await.unwrap();
    assert_eq!(comments.len(), 1, "redelivered comment must not duplicate");
    assert_eq!(comments[0].source_provider, Some(GitProvider::Github));

    // Breadboard comment posts to the GitHub primary once, id recorded.
    let base = format!("http://{}", app.addr);
    let resp = reqwest::Client::new()
        .post(format!("{base}/api/issues/{}/comments", card.key))
        .header("authorization", format!("Bearer {}", app.token))
        .json(&json!({ "body": "hello from breadboard" }))
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success(), "comment post: {}", resp.status());

    for _ in 0..50 {
        if !fake.comments.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(fake.comments.lock().unwrap().len(), 1, "exactly one primary writeback");

    // Its webhook echo dedupes against the recorded id, author preserved.
    let echo = remote_comment(9001, "hello from breadboard");
    sync::apply_comment(&app.state, GitProvider::Github, GH_REPO, 10, &echo).await.unwrap();
    let comments = store::list_comments(&app.db, card.id).await.unwrap();
    assert_eq!(comments.len(), 2, "echo must not duplicate: {comments:?}");
    let local = comments.iter().find(|c| c.body == "hello from breadboard").unwrap();
    assert_eq!(local.external_id, Some(9001));
    assert_eq!(local.author_id, Some(1), "author stays the breadboard user");
}

#[tokio::test]
async fn mirror_events_create_zero_duplicates() {
    let (app, _fake) = harness().await;
    let project = pilot_project(&app).await;

    sync::apply_issue(
        &app.state,
        GitProvider::Github,
        GH_REPO,
        &remote_issue(20, "Shared issue", "", "open", false, false, None, "2026-12-01T00:00:00Z"),
        SyncSource::GithubWebhook,
    )
    .await
    .unwrap();
    assert_eq!(project_issue_count(&app, project.id).await, 1);

    // Forgejo mirror sighting, same title: secondary ref merges, no dup.
    sync::apply_issue(
        &app.state,
        GitProvider::Forgejo,
        GH_REPO,
        &remote_issue(20, "Shared issue", "", "open", false, false, None, "2026-12-01T00:00:00Z"),
        SyncSource::ForgejoWebhook,
    )
    .await
    .unwrap();
    assert_eq!(project_issue_count(&app, project.id).await, 1, "mirror sighting created a duplicate");
    let card = store::find_issue_by_forgejo(&app.db, GitProvider::Github, GH_REPO, 20)
        .await
        .unwrap()
        .unwrap();
    assert!(card.secondary_ref.is_some(), "mirror ref attached: {card:?}");
    assert_eq!(card.secondary_ref.as_ref().unwrap().provider, GitProvider::Forgejo);

    // Mirror sighting with an edited title: found by secondary ref, title
    // must not win over the primary.
    sync::apply_issue(
        &app.state,
        GitProvider::Forgejo,
        GH_REPO,
        &remote_issue(20, "Shared issue (mirror edit)", "", "open", false, false, None, "2026-12-02T00:00:00Z"),
        SyncSource::ForgejoWebhook,
    )
    .await
    .unwrap();
    let card = store::find_issue_by_forgejo(&app.db, GitProvider::Github, GH_REPO, 20)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(card.title, "Shared issue", "mirror title must not win over primary");

    // Mirror-only sighting: no phantom card.
    sync::apply_issue(
        &app.state,
        GitProvider::Forgejo,
        GH_REPO,
        &remote_issue(21, "Mirror only phantom", "", "open", false, false, None, "2026-12-01T00:00:00Z"),
        SyncSource::ForgejoWebhook,
    )
    .await
    .unwrap();
    assert_eq!(project_issue_count(&app, project.id).await, 1, "mirror-only sighting created a phantom");
}

#[tokio::test]
async fn flip_preview_flip_and_rollback() {
    let (app, fake) = harness().await;
    // Start Forgejo-primary with a GitHub mirror attached.
    let project = store::upsert_project_for_repo(
        &app.db,
        "FLIP",
        "flip",
        GH_REPO,
        GitProvider::Forgejo,
        Some(1),
    )
    .await
    .unwrap();
    store::upsert_github_installation(&app.db, 99, 42, "acme", "Organization", Some(1))
        .await
        .unwrap();
    store::upsert_repo(&app.db, GitProvider::Forgejo, GH_REPO, true)
        .await
        .unwrap();
    store::upsert_remote(&app.db, project.id, GitProvider::Github, GH_REPO, RemoteRole::Mirror, None)
        .await
        .unwrap();

    sync::apply_issue(
        &app.state,
        GitProvider::Forgejo,
        GH_REPO,
        &remote_issue(30, "Flippable", "", "open", false, false, None, "2026-12-01T00:00:00Z"),
        SyncSource::ForgejoWebhook,
    )
    .await
    .unwrap();
    let card = store::find_issue_by_forgejo(&app.db, GitProvider::Forgejo, GH_REPO, 30)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(card.key, "FLIP-1");

    let base = format!("http://{}", app.addr);
    let client = reqwest::Client::new();
    let auth = format!("Bearer {}", app.token);

    let resp = client
        .post(format!("{base}/api/projects/{}/flip-preview", project.id))
        .header("authorization", &auth)
        .json(&json!({ "to_provider": "github" }))
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success(), "preview: {}", resp.status());
    let preview: Value = resp.json().await.unwrap();
    assert_eq!(preview["ready"], true);
    assert_eq!(preview["from_provider"], "forgejo");
    assert_eq!(preview["entries"][0]["state"], "current_only");

    // GitHub mirror sighting merges by title cross-provider dedupe.
    sync::apply_issue(
        &app.state,
        GitProvider::Github,
        GH_REPO,
        &remote_issue(31, "Flippable", "", "open", false, false, None, "2026-12-01T00:00:00Z"),
        SyncSource::GithubWebhook,
    )
    .await
    .unwrap();
    assert_eq!(project_issue_count(&app, project.id).await, 1, "cross-provider sighting duplicated");

    // Seed the fake's GitHub list so the flip-spawned reconcile sees the
    // issue on the remote (an empty snapshot would read as vanished).
    fake.issues.lock().unwrap().push(json!({
        "number": 31, "title": "Flippable", "body": "", "state": "open",
        "labels": [], "assignees": [], "user": { "id": 77, "login": "octocat" },
        "created_at": "2026-12-01T00:00:00Z", "updated_at": "2026-12-01T00:00:00Z"
    }));

    let resp = client
        .post(format!("{base}/api/projects/{}/flip", project.id))
        .header("authorization", &auth)
        .json(&json!({ "to_provider": "github" }))
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success(), "flip: {}", resp.status());
    let flipped = store::get_project(&app.db, project.id).await.unwrap();
    assert_eq!(flipped.provider, GitProvider::Github);
    let card2 = store::get_issue_by_key(&app.db, "FLIP-1").await.unwrap();
    assert_eq!(card2.key, "FLIP-1", "card key must stay stable across the flip");
    assert_eq!(card2.provider, GitProvider::Github);
    assert_eq!(card2.forgejo_ref.as_ref().unwrap().number, 31);
    assert_eq!(card2.secondary_ref.as_ref().unwrap().number, 30);
    assert_eq!(card2.secondary_ref.as_ref().unwrap().provider, GitProvider::Forgejo);
    let activity = store::issue_activity(&app.db, card.id, 500, 0).await.unwrap();
    assert!(
        activity.iter().any(|e| e.field == "canonical_provider" && e.new_value.as_deref() == Some("github")),
        "flip audit row: {:?}",
        activity.iter().map(|e| e.field.clone()).collect::<Vec<_>>()
    );

    let resp = client
        .post(format!("{base}/api/projects/{}/rollback", project.id))
        .header("authorization", &auth)
        .json(&json!({ "to_provider": "forgejo" }))
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success(), "rollback: {}", resp.status());
    let back = store::get_project(&app.db, project.id).await.unwrap();
    assert_eq!(back.provider, GitProvider::Forgejo);
    let card3 = store::get_issue_by_key(&app.db, "FLIP-1").await.unwrap();
    assert_eq!(card3.provider, GitProvider::Forgejo);
    assert_eq!(card3.forgejo_ref.as_ref().unwrap().number, 30);
    assert_eq!(card3.secondary_ref.as_ref().unwrap().number, 31);
}

#[tokio::test]
async fn mixed_fleet_and_approval_ask_on_github_card() {
    let (app, _fake) = harness().await;
    let pilot = pilot_project(&app).await;
    let plain = store::upsert_project_for_repo(
        &app.db,
        "PLAIN",
        "plain",
        "acme/plain",
        GitProvider::Forgejo,
        Some(1),
    )
    .await
    .unwrap();
    store::upsert_repo(&app.db, GitProvider::Forgejo, "acme/plain", true)
        .await
        .unwrap();

    sync::apply_issue(
        &app.state,
        GitProvider::Github,
        GH_REPO,
        &remote_issue(40, "Pilot card", "", "open", false, false, None, "2026-12-01T00:00:00Z"),
        SyncSource::GithubWebhook,
    )
    .await
    .unwrap();
    sync::apply_issue(
        &app.state,
        GitProvider::Forgejo,
        "acme/plain",
        &remote_issue(7, "Plain card", "", "open", false, false, None, "2026-12-01T00:00:00Z"),
        SyncSource::ForgejoWebhook,
    )
    .await
    .unwrap();

    assert_eq!(project_issue_count(&app, pilot.id).await, 1);
    assert_eq!(project_issue_count(&app, plain.id).await, 1);
    let pilot_card = store::find_issue_by_forgejo(&app.db, GitProvider::Github, GH_REPO, 40)
        .await
        .unwrap()
        .unwrap();

    // Approval ask (review request) works identically on a GitHub card.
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
    .bind(breadboard_server::auth::sha256_hex(&reviewer_token))
    .bind(Utc::now().to_rfc3339())
    .execute(&app.db)
    .await
    .unwrap();
    let base = format!("http://{}", app.addr);
    let client = reqwest::Client::new();
    let auth = format!("Bearer {}", app.token);
    let resp = client
        .post(format!("{base}/api/issues/{}/reviews", pilot_card.key))
        .header("authorization", &auth)
        .json(&json!({ "reviewer": "reviewer", "pr_url": "https://github.com/acme/rocket/pull/40" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 201, "review request on github card: {}", resp.status());
    let created: Value = resp.json().await.unwrap();
    let review_id = created["id"].as_i64().unwrap();
    let resp = client
        .patch(format!("{base}/api/reviews/{review_id}"))
        .header("authorization", format!("Bearer {reviewer_token}"))
        .json(&json!({ "state": "approved" }))
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success(), "approve: {}", resp.status());
}

#[tokio::test]
async fn flip_swap_survives_canonical_number_collision() {
    let (app, fake) = harness().await;
    // Forgejo-primary project, GitHub mirror. Card A: canonical forgejo#6,
    // secondary github#7. Card B: canonical forgejo#7. A one-phase swap
    // would move A onto (repo, 7) while B still holds it — the two-phase
    // swap must land cleanly (BB-366 review HIGH).
    let project = store::upsert_project_for_repo(
        &app.db,
        "COLL",
        "coll",
        GH_REPO,
        GitProvider::Forgejo,
        Some(1),
    )
    .await
    .unwrap();
    store::upsert_github_installation(&app.db, 99, 42, "acme", "Organization", Some(1))
        .await
        .unwrap();
    store::upsert_repo(&app.db, GitProvider::Forgejo, GH_REPO, true)
        .await
        .unwrap();
    store::upsert_remote(&app.db, project.id, GitProvider::Github, GH_REPO, RemoteRole::Mirror, None)
        .await
        .unwrap();
    fake.issues.lock().unwrap().push(json!({
        "number": 7, "title": "Alpha", "body": "", "state": "open",
        "labels": [], "assignees": [], "user": { "id": 77, "login": "octocat" },
        "created_at": "2026-12-01T00:00:00Z", "updated_at": "2026-12-01T00:00:00Z"
    }));

    sync::apply_issue(
        &app.state,
        GitProvider::Forgejo,
        GH_REPO,
        &remote_issue(6, "Alpha", "", "open", false, false, None, "2026-12-01T00:00:00Z"),
        SyncSource::ForgejoWebhook,
    )
    .await
    .unwrap();
    sync::apply_issue(
        &app.state,
        GitProvider::Github,
        GH_REPO,
        &remote_issue(7, "Alpha", "", "open", false, false, None, "2026-12-01T00:00:00Z"),
        SyncSource::GithubWebhook,
    )
    .await
    .unwrap();
    sync::apply_issue(
        &app.state,
        GitProvider::Forgejo,
        GH_REPO,
        &remote_issue(7, "Beta", "", "open", false, false, None, "2026-12-01T00:00:00Z"),
        SyncSource::ForgejoWebhook,
    )
    .await
    .unwrap();
    assert_eq!(project_issue_count(&app, project.id).await, 2);

    let base = format!("http://{}", app.addr);
    let resp = reqwest::Client::new()
        .post(format!("{base}/api/projects/{}/flip", project.id))
        .header("authorization", format!("Bearer {}", app.token))
        .json(&json!({ "to_provider": "github" }))
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success(), "flip across collision: {}", resp.status());

    let a = store::find_issue_by_forgejo(&app.db, GitProvider::Github, GH_REPO, 7)
        .await
        .unwrap()
        .expect("card A canonical on github#7 after swap");
    assert_eq!(a.title, "Alpha");
    assert_eq!(a.secondary_ref.as_ref().unwrap().number, 6);
    assert_eq!(a.secondary_ref.as_ref().unwrap().provider, GitProvider::Forgejo);
    // B had no GitHub ref at flip time: it stays Forgejo-canonical
    // (current_only) until a GitHub sighting promotes it lazily. The
    // provider-scoped unique lets (forgejo,R,7) and (github,R,7) coexist.
    let b = store::find_issue_by_forgejo(&app.db, GitProvider::Forgejo, GH_REPO, 7)
        .await
        .unwrap()
        .expect("card B still canonical forgejo#7 after swap");
    assert_eq!(b.title, "Beta");
    assert_eq!(b.provider, GitProvider::Forgejo);
    assert!(b.secondary_ref.is_none());
}

#[tokio::test]
async fn post_flip_primary_sighting_promotes_and_writeback_follows() {
    let (app, fake) = harness().await;
    // The flip starts a reconcile in the background. Its list does not have
    // issue 99 yet, but the issue exists.
    fake.lookups.lock().unwrap().insert(99, 200);
    // Forgejo-only card flips with NO GitHub counterpart (current_only);
    // the first post-flip GitHub sighting must promote it so comment
    // writeback lands on GitHub, not the demoted Forgejo mirror.
    let project = store::upsert_project_for_repo(
        &app.db,
        "PROMO",
        "promo",
        GH_REPO,
        GitProvider::Forgejo,
        Some(1),
    )
    .await
    .unwrap();
    store::upsert_github_installation(&app.db, 99, 42, "acme", "Organization", Some(1))
        .await
        .unwrap();
    store::upsert_repo(&app.db, GitProvider::Forgejo, GH_REPO, true)
        .await
        .unwrap();
    store::upsert_remote(&app.db, project.id, GitProvider::Github, GH_REPO, RemoteRole::Mirror, None)
        .await
        .unwrap();

    sync::apply_issue(
        &app.state,
        GitProvider::Forgejo,
        GH_REPO,
        &remote_issue(30, "OnlyForge", "", "open", false, false, None, "2026-12-01T00:00:00Z"),
        SyncSource::ForgejoWebhook,
    )
    .await
    .unwrap();

    let base = format!("http://{}", app.addr);
    let resp = reqwest::Client::new()
        .post(format!("{base}/api/projects/{}/flip", project.id))
        .header("authorization", format!("Bearer {}", app.token))
        .json(&json!({ "to_provider": "github" }))
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success(), "flip: {}", resp.status());

    // First GitHub sighting after the flip (new number on the new host).
    sync::apply_issue(
        &app.state,
        GitProvider::Github,
        GH_REPO,
        &remote_issue(99, "OnlyForge", "", "open", false, false, None, "2026-12-02T00:00:00Z"),
        SyncSource::GithubWebhook,
    )
    .await
    .unwrap();
    let card = store::get_issue_by_key(&app.db, "PROMO-1").await.unwrap();
    assert_eq!(card.provider, GitProvider::Github, "sighting promotes canonical provider");
    assert_eq!(card.forgejo_ref.as_ref().unwrap().number, 99);
    assert_eq!(card.secondary_ref.as_ref().unwrap().number, 30);
    assert_eq!(project_issue_count(&app, project.id).await, 1);

    // Breadboard comment now writes to GitHub (the new primary).
    let resp = reqwest::Client::new()
        .post(format!("{base}/api/issues/{}/comments", card.key))
        .header("authorization", format!("Bearer {}", app.token))
        .json(&json!({ "body": "post-flip comment" }))
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success(), "comment post: {}", resp.status());
    for _ in 0..50 {
        if !fake.comments.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(fake.comments.lock().unwrap().len(), 1, "comment written to new primary (GitHub)");
}

#[tokio::test]
async fn ambiguous_title_dedupe_refuses_to_merge() {
    let (app, _fake) = harness().await;
    let project = pilot_project(&app).await;
    // Two distinct Forgejo-primary cards share a title and empty body;
    // a GitHub mirror sighting with that title must NOT merge into either
    // (BB-366 review HIGH) — ambiguity refuses.
    for n in [1i64, 2] {
        store::import_issue(
            &app.db,
            &project,
            GitProvider::Forgejo,
            GH_REPO,
            n,
            "Dup",
            "",
            Status::Backlog,
            false,
            &[],
            None,
            None,
            "2026-12-01T00:00:00Z",
            "2026-12-01T00:00:00Z",
            SyncSource::ForgejoWebhook,
        )
        .await
        .unwrap();
    }
    sync::apply_issue(
        &app.state,
        GitProvider::Github,
        GH_REPO,
        &remote_issue(3, "Dup", "", "open", false, false, None, "2026-12-01T00:00:00Z"),
        SyncSource::GithubWebhook,
    )
    .await
    .unwrap();
    // Ambiguous title: no merge into either Dup card. The sighting is a
    // primary-host issue unknown locally, so it imports as its own card.
    assert_eq!(project_issue_count(&app, project.id).await, 3, "ambiguous sighting merged into a Dup card");
    let with_secondary: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM issues WHERE alt_repo IS NOT NULL")
            .fetch_one(&app.db)
            .await
            .unwrap();
    assert_eq!(with_secondary, 0, "ambiguous title must not attach a secondary ref");
}

/// Populated-DB regression for the 0047 issues rebuild (BB-366 review
/// round 2): migrating a 0046 database that already has issues + child
/// rows must preserve every child row and leave FKs valid. Fresh-DB
/// suites cannot see the rename-swap cascade this guards.
#[tokio::test]
async fn migration_0047_preserves_populated_children() {
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    use std::str::FromStr;

    let tmp = tempfile::tempdir().unwrap();
    let src_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../migrations");
    let staged = tmp.path().join("m0046");
    std::fs::create_dir(&staged).unwrap();
    for entry in std::fs::read_dir(&src_dir).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name().to_string_lossy().to_string();
        let version: i64 = name.split('_').next().and_then(|v| v.parse().ok()).unwrap_or(0);
        if version <= 46 && name.ends_with(".sql") {
            std::fs::copy(entry.path(), staged.join(&name)).unwrap();
        }
    }
    let db_path = tmp.path().join("populated.db");
    let url = format!("sqlite://{}?mode=rwc", db_path.display());
    let pool = SqlitePoolOptions::new()
        .connect_with(
            SqliteConnectOptions::from_str(&url)
                .unwrap()
                .foreign_keys(true)
                .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal),
        )
        .await
        .unwrap();

    sqlx::migrate::Migrator::new(staged).await.unwrap().run(&pool).await.unwrap();
    sqlx::query("INSERT INTO users (forgejo_id, login, display_name) VALUES (1, 't', 'T')")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO projects (key, name, forgejo_repo, provider, owner_id) \
         VALUES ('TST', 't', 'acme/r', 'forgejo', 1)",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO issues (key, project_id, title, forgejo_repo, forgejo_number, provider, created_at, updated_at) \
         VALUES ('TST-1', 1, 'x', 'acme/r', 7, 'forgejo', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO comments (issue_id, body, created_at, updated_at) \
         VALUES (1, 'hi', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO issue_labels VALUES (1, 'bug')")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO sync_log (issue_id, field, source, at) VALUES (1, 'created', 'breadboard', '2026-01-01T00:00:00Z')",
    )
    .execute(&pool)
    .await
    .unwrap();

    // Migrate the populated DB through 0047 via the real sqlx path.
    sqlx::migrate!("../../migrations").run(&pool).await.unwrap();

    let counts: (i64, i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM issues), (SELECT COUNT(*) FROM comments), \
                (SELECT COUNT(*) FROM issue_labels), (SELECT COUNT(*) FROM sync_log)",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(counts, (1, 1, 1, 1), "0047 must preserve every child row on a populated DB");
    let fk_violations = sqlx::query("PRAGMA foreign_key_check")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert!(fk_violations.is_empty(), "foreign_key_check must be clean after 0047");
    // Provider-scoped uniqueness: same slug+number coexists across hosts.
    sqlx::query(
        "INSERT INTO issues (key, project_id, title, forgejo_repo, forgejo_number, provider, created_at, updated_at) \
         VALUES ('TST-2', 1, 'y', 'acme/r', 7, 'github', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("DELETE FROM issues WHERE key = 'TST-1'")
        .execute(&pool)
        .await
        .unwrap();
    let comments_left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM comments")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(comments_left, 0, "cascade still works after 0047");
}

#[tokio::test]
async fn detach_with_two_same_provider_mirrors_leaves_exactly_one_primary() {
    let (app, _fake) = harness().await;
    // GitHub primary + TWO Forgejo mirrors (different repos, same host).
    // Detaching the primary must promote exactly one mirror (earliest
    // attached), never both (BB-366 round-3 finding 1).
    let project = store::upsert_project_for_repo(
        &app.db,
        "DET",
        "det",
        GH_REPO,
        GitProvider::Github,
        Some(1),
    )
    .await
    .unwrap();
    store::upsert_remote(&app.db, project.id, GitProvider::Forgejo, "acme/bee", RemoteRole::Mirror, None)
        .await
        .unwrap();
    store::upsert_remote(&app.db, project.id, GitProvider::Forgejo, "acme/cee", RemoteRole::Mirror, None)
        .await
        .unwrap();

    store::update_project(
        &app.db,
        project.id,
        &breadboard_core::dto::ProjectPatch {
            forgejo_repo: Some(None),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    let after = store::get_project(&app.db, project.id).await.unwrap();
    let primaries: Vec<_> = after.remotes.iter().filter(|r| r.role == RemoteRole::Primary).collect();
    assert_eq!(primaries.len(), 1, "exactly one primary must remain: {:?}", after.remotes);
    assert_eq!(primaries[0].repo, "acme/bee", "earliest attached mirror wins");
    assert_eq!(after.provider, GitProvider::Forgejo);
    assert_eq!(after.forgejo_repo.as_deref(), Some("acme/bee"));
}

#[tokio::test]
async fn legacy_repo_conflict_leaves_columns_and_remotes_unchanged() {
    let (app, _fake) = harness().await;
    // Project A owns the GitHub remote for acme/rocket (as mirror).
    let a = store::upsert_project_for_repo(
        &app.db,
        "AAA",
        "a",
        "acme/other",
        GitProvider::Forgejo,
        Some(1),
    )
    .await
    .unwrap();
    store::upsert_remote(&app.db, a.id, GitProvider::Github, GH_REPO, RemoteRole::Mirror, None)
        .await
        .unwrap();

    // Project B (native) tries to claim github:acme/rocket via the legacy
    // upsert path — must fail BEFORE writing B's legacy columns.
    let b = store::create_project(
        &app.db,
        &breadboard_core::dto::NewProject {
            key: "BBB".into(),
            name: "b".into(),
            forgejo_repo: None,
            provider: Default::default(),
            visibility: None,
        },
        Some(1),
    )
    .await
    .unwrap();
    let err = store::upsert_project_for_repo(
        &app.db,
        "BBB",
        "b",
        GH_REPO,
        GitProvider::Github,
        Some(1),
    )
    .await;
    assert!(err.is_err(), "cross-project remote claim must be refused");
    let b_after = store::get_project(&app.db, b.id).await.unwrap();
    assert_eq!(b_after.forgejo_repo, None, "legacy columns must be unchanged on conflict");
    assert_eq!(b_after.provider, GitProvider::Forgejo);
    assert!(b_after.remotes.is_empty());
}

#[tokio::test]
async fn legacy_upsert_preserves_base_branch() {
    let (app, _fake) = harness().await;
    let project = pilot_project(&app).await;
    store::upsert_remote(
        &app.db,
        project.id,
        GitProvider::Github,
        GH_REPO,
        RemoteRole::Primary,
        Some("develop"),
    )
    .await
    .unwrap();
    // Legacy path re-upserts with base_branch=None; existing value wins.
    store::upsert_project_for_repo(
        &app.db,
        "PILOT",
        "pilot",
        GH_REPO,
        GitProvider::Github,
        Some(1),
    )
    .await
    .unwrap();
    let remote = store::get_remote(&app.db, GitProvider::Github, GH_REPO)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(remote.base_branch.as_deref(), Some("develop"));
}

#[tokio::test]
async fn create_project_remote_conflict_leaves_no_orphan() {
    let (app, _fake) = harness().await;
    // A owns the GitHub remote for acme/rocket as a mirror.
    let a = store::upsert_project_for_repo(
        &app.db,
        "AAA",
        "a",
        "acme/other",
        GitProvider::Forgejo,
        Some(1),
    )
    .await
    .unwrap();
    store::upsert_remote(&app.db, a.id, GitProvider::Github, GH_REPO, RemoteRole::Mirror, None)
        .await
        .unwrap();

    // Creating CCC claiming the same GitHub repo must fail BEFORE insert:
    // no orphan project row with legacy columns but zero remotes.
    let err = store::create_project(
        &app.db,
        &breadboard_core::dto::NewProject {
            key: "CCC".into(),
            name: "c".into(),
            forgejo_repo: Some(GH_REPO.into()),
            provider: GitProvider::Github,
            visibility: None,
        },
        Some(1),
    )
    .await;
    assert!(err.is_err(), "cross-project remote claim must be refused: {err:?}");
    assert!(
        store::get_project_by_key(&app.db, "CCC").await.is_err(),
        "no orphan CCC project row may remain"
    );
}

#[tokio::test]
async fn detach_promotes_first_enabled_mirror_not_disabled() {
    let (app, _fake) = harness().await;
    // GitHub primary + Forgejo mirrors: acme/bee DISABLED (attached first),
    // acme/cee enabled. Detach must promote acme/cee, never the disabled
    // row, and must not error into a zero-primary state.
    let project = store::upsert_project_for_repo(
        &app.db,
        "DET2",
        "det2",
        GH_REPO,
        GitProvider::Github,
        Some(1),
    )
    .await
    .unwrap();
    let bee = store::upsert_remote(&app.db, project.id, GitProvider::Forgejo, "acme/bee", RemoteRole::Mirror, None)
        .await
        .unwrap();
    store::upsert_remote(&app.db, project.id, GitProvider::Forgejo, "acme/cee", RemoteRole::Mirror, None)
        .await
        .unwrap();
    store::update_remote(&app.db, project.id, bee.id, None, None, Some(false))
        .await
        .unwrap();

    store::update_project(
        &app.db,
        project.id,
        &breadboard_core::dto::ProjectPatch {
            forgejo_repo: Some(None),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    let after = store::get_project(&app.db, project.id).await.unwrap();
    let primaries: Vec<_> = after.remotes.iter().filter(|r| r.role == RemoteRole::Primary).collect();
    assert_eq!(primaries.len(), 1, "exactly one primary after detach: {:?}", after.remotes);
    assert_eq!(primaries[0].repo, "acme/cee", "first ENABLED mirror promoted, disabled skipped");
    assert_eq!(after.forgejo_repo.as_deref(), Some("acme/cee"));

    // All mirrors disabled: detach still succeeds with zero primaries
    // (native project), instead of erroring mid-mutation.
    let p2 = store::upsert_project_for_repo(
        &app.db,
        "DET3",
        "det3",
        "acme/det3",
        GitProvider::Forgejo,
        Some(1),
    )
    .await
    .unwrap();
    let m = store::upsert_remote(&app.db, p2.id, GitProvider::Github, "acme/det3gh", RemoteRole::Mirror, None)
        .await
        .unwrap();
    store::update_remote(&app.db, p2.id, m.id, None, None, Some(false))
        .await
        .unwrap();
    store::update_project(
        &app.db,
        p2.id,
        &breadboard_core::dto::ProjectPatch {
            forgejo_repo: Some(None),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let after2 = store::get_project(&app.db, p2.id).await.unwrap();
    assert!(after2.remotes.iter().all(|r| r.role != RemoteRole::Primary));
    assert_eq!(after2.forgejo_repo, None);
}

#[tokio::test]
async fn flip_preview_candidate_matches_flip_target() {
    let (app, _fake) = harness().await;
    // Two GitHub mirrors: acme/zzz attached FIRST (lowest id), acme/aaa
    // second (repo-ordered first). Preview must name acme/zzz — the exact
    // remote flip promotes (BB-366 round-5 LOW).
    let project = store::upsert_project_for_repo(
        &app.db,
        "PREV",
        "prev",
        "acme/prev",
        GitProvider::Forgejo,
        Some(1),
    )
    .await
    .unwrap();
    store::upsert_github_installation(&app.db, 99, 42, "acme", "Organization", Some(1))
        .await
        .unwrap();
    store::upsert_remote(&app.db, project.id, GitProvider::Github, "acme/zzz", RemoteRole::Mirror, None)
        .await
        .unwrap();
    store::upsert_remote(&app.db, project.id, GitProvider::Github, "acme/aaa", RemoteRole::Mirror, None)
        .await
        .unwrap();

    let base = format!("http://{}", app.addr);
    let client = reqwest::Client::new();
    let auth = format!("Bearer {}", app.token);
    let resp = client
        .post(format!("{base}/api/projects/{}/flip-preview", project.id))
        .header("authorization", &auth)
        .json(&json!({ "to_provider": "github" }))
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success(), "preview: {}", resp.status());
    let preview: Value = resp.json().await.unwrap();
    assert_eq!(preview["ready"], true);
    assert_eq!(preview["target_repo"], "acme/zzz", "preview candidate must be earliest-attached enabled");

    let resp = client
        .post(format!("{base}/api/projects/{}/flip", project.id))
        .header("authorization", &auth)
        .json(&json!({ "to_provider": "github" }))
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success(), "flip: {}", resp.status());
    let flipped = store::get_project(&app.db, project.id).await.unwrap();
    assert_eq!(flipped.forgejo_repo.as_deref(), Some("acme/zzz"), "flip promoted preview candidate");
    assert_eq!(flipped.primary_remote().unwrap().repo, "acme/zzz");

    // Disabled-only candidate: preview not ready, flip refuses.
    let p2 = store::upsert_project_for_repo(
        &app.db,
        "PREV2",
        "prev2",
        "acme/prev2",
        GitProvider::Forgejo,
        Some(1),
    )
    .await
    .unwrap();
    let dis = store::upsert_remote(&app.db, p2.id, GitProvider::Github, "acme/dis", RemoteRole::Mirror, None)
        .await
        .unwrap();
    store::update_remote(&app.db, p2.id, dis.id, None, None, Some(false))
        .await
        .unwrap();
    let resp = client
        .post(format!("{base}/api/projects/{}/flip-preview", p2.id))
        .header("authorization", &auth)
        .json(&json!({ "to_provider": "github" }))
        .send()
        .await
        .unwrap();
    let preview2: Value = resp.json().await.unwrap();
    assert_eq!(preview2["ready"], false, "disabled-only candidate is not flippable");
    assert!(preview2["target_repo"].is_null());
}

/// Cards 1 to `n` in a GitHub-primary project whose remote list is empty.
async fn cards_missing_from_the_list(n: i64) -> (common::TestApp, FakeGithub, i64) {
    let (app, fake) = harness().await;
    let project = pilot_project(&app).await;
    for number in 1..=n {
        let title = format!("card {number}");
        let issue = remote_issue(number, &title, "", "open", false, false, None, "2026-12-01T00:00:00Z");
        sync::apply_issue(&app.state, GitProvider::Github, GH_REPO, &issue, SyncSource::GithubWebhook)
            .await
            .unwrap();
    }
    (app, fake, project.id)
}

/// Remote numbers still on the board after one pass, and the health error.
async fn reconcile(app: &common::TestApp, project: i64) -> (Vec<i64>, Option<String>) {
    sync::reconcile_once(&app.state).await.unwrap();
    let left = sqlx::query_scalar("SELECT forgejo_number FROM issues WHERE project_id = ?1 ORDER BY id")
        .bind(project)
        .fetch_all(&app.db)
        .await
        .unwrap();
    let error = sqlx::query_scalar(
        "SELECT last_error FROM repo_sync_state WHERE provider = 'github' AND forgejo_repo = ?1",
    )
    .bind(GH_REPO)
    .fetch_one(&app.db)
    .await
    .unwrap();
    (left, error)
}

/// BB-421: a list that lags behind must not delete a card. Only a direct
/// lookup that says the issue is gone does.
#[tokio::test]
async fn reconcile_only_removes_a_card_when_the_issue_is_really_gone() {
    // 1 exists, 2 is unclear, 3 answers 404 and 4 answers 410.
    let (app, fake, project) = cards_missing_from_the_list(4).await;
    fake.lookups
        .lock()
        .unwrap()
        .extend([(1, 200), (2, 500), (4, 410)]);
    let (left, error) = reconcile(&app, project).await;
    assert_eq!(left, [1, 2]);
    assert!(error.is_some(), "an unclear lookup is retried");

    // The next pass settles the unclear one. The first keeps its key.
    fake.lookups.lock().unwrap().remove(&2);
    let (left, error) = reconcile(&app, project).await;
    assert_eq!(left, [1]);
    assert!(error.is_none());
    let card = store::get_issue_by_key(&app.db, "PILOT-1").await.unwrap();
    assert_eq!(card.title, "card 1");
}

/// Turning issues off empties the list and makes every lookup a 410.
#[tokio::test]
async fn turning_issues_off_keeps_every_card() {
    let (app, fake, project) = cards_missing_from_the_list(2).await;
    *fake.issues_off.lock().unwrap() = true;
    let (left, error) = reconcile(&app, project).await;
    assert_eq!(left, [1, 2]);
    assert!(error.is_some());

    // The lookup itself also refuses that 410, in case issues are turned off
    // between the two requests.
    let client = app.state.git_for(GitProvider::Github, GH_REPO).await.unwrap();
    assert!(client.issue_is_gone("acme", "rocket", 1, GH_REPO).await.is_err());
}

/// A transferred issue leaves, even if it kept its number. A renamed
/// repository also answers under another name, but its issues stay.
#[tokio::test]
async fn transferred_issues_leave_and_renamed_repositories_do_not() {
    let (app, fake, project) = cards_missing_from_the_list(3).await;
    fake.moved.lock().unwrap().extend([(1, 1), (2, 9)]);
    fake.lookups.lock().unwrap().insert(3, 200);
    *fake.renamed.lock().unwrap() = Some("acme/rocket-two".into());
    let (left, error) = reconcile(&app, project).await;
    assert_eq!(left, [3]);
    assert!(error.is_none());
}

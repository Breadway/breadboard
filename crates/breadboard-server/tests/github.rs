//! GitHub App webhook: signature verification and issue/comment import.

mod common;
use breadboard_core::GitProvider;
use common as tu;
use serde_json::{json, Value};

const GH_SECRET: &str = "gh-test-secret";

async fn setup() -> tu::TestApp {
    let app = tu::spawn_configured(|config| {
        config.github.webhook_secret = GH_SECRET.into();
    })
    .await;
    breadboard_server::store::upsert_project_for_repo(
        &app.db,
        "GH",
        "rocket",
        "acme/rocket",
        GitProvider::Github,
        Some(1),
    )
    .await
    .unwrap();
    breadboard_server::store::upsert_repo(&app.db, GitProvider::Github, "acme/rocket", true)
        .await
        .unwrap();
    app
}

fn github_headers(event: &'static str, signature: String) -> Vec<(&'static str, String)> {
    vec![
        ("x-github-event", event.to_string()),
        ("x-hub-signature-256", format!("sha256={signature}")),
        ("content-type", "application/json".to_string()),
    ]
}

#[tokio::test]
async fn github_webhook_imports_issues_and_comments() {
    let app = setup().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);

    let body = json!({
        "action": "opened",
        "issue": {
            "number": 1,
            "title": "from github",
            "body": "hello from the other host",
            "state": "open",
            "labels": [{ "id": 1, "name": "bug" }],
            "assignees": [{ "id": 77, "login": "octocat" }],
            "user": { "id": 77, "login": "octocat" },
            "created_at": "2026-12-01T00:00:00Z",
            "updated_at": "2026-12-01T00:00:00Z"
        },
        "repository": { "full_name": "acme/rocket" }
    })
    .to_string();

    let mut req = c.post(format!("{base}/webhooks/github"));
    for (k, v) in github_headers("issues", tu::sign_with(GH_SECRET, body.as_bytes())) {
        req = req.header(k, v);
    }
    let resp = req.body(body.clone()).send().await.unwrap();
    assert_eq!(resp.status(), 200);

    let issue: Value = c
        .get(format!("{base}/api/issues/GH-1"))
        .header("authorization", format!("Bearer {}", app.token))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(issue["title"], "from github");
    assert_eq!(issue["provider"], "github");
    assert_eq!(issue["forgejo_ref"]["provider"], "github");
    assert_eq!(issue["labels"], json!(["bug"]));
    assert!(issue["assignee_id"].as_i64().is_some());

    // A comment on the same issue lands in one piece.
    let comment = json!({
        "action": "created",
        "issue": {
            "number": 1,
            "title": "from github",
            "body": "hello from the other host",
            "state": "open",
            "created_at": "2026-12-01T00:00:00Z",
            "updated_at": "2026-12-01T00:00:00Z"
        },
        "comment": {
            "id": 9001,
            "body": "first comment",
            "user": { "id": 77, "login": "octocat" },
            "created_at": "2026-12-01T00:01:00Z",
            "updated_at": "2026-12-01T00:01:00Z"
        },
        "repository": { "full_name": "acme/rocket" }
    })
    .to_string();
    let mut req = c.post(format!("{base}/webhooks/github"));
    for (k, v) in github_headers(
        "issue_comment",
        tu::sign_with(GH_SECRET, comment.as_bytes()),
    ) {
        req = req.header(k, v);
    }
    assert_eq!(req.body(comment).send().await.unwrap().status(), 200);

    let detail: Value = c
        .get(format!("{base}/api/issues/GH-1"))
        .header("authorization", format!("Bearer {}", app.token))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(detail["comments"].as_array().unwrap().len(), 1);
    assert_eq!(detail["comments"][0]["body"], "first comment");

    // A bad signature is rejected before any work happens.
    let mut req = c.post(format!("{base}/webhooks/github"));
    for (k, v) in github_headers("issues", "deadbeef".to_string()) {
        req = req.header(k, v);
    }
    assert_eq!(req.body(body).send().await.unwrap().status(), 401);
}

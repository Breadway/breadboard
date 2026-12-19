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
async fn github_bulk_connect_derives_keys_and_is_idempotent() {
    let app = tu::spawn_configured(|config| {
        config.github.webhook_secret = GH_SECRET.into();
    })
    .await;
    breadboard_server::store::upsert_github_installation(
        &app.db,
        99,
        42,
        "acme",
        "Organization",
        Some(1),
    )
    .await
    .unwrap();
    // An existing native project already uses the natural key.
    breadboard_server::store::create_project(
        &app.db,
        &breadboard_core::dto::NewProject {
            key: "ROCKET".into(),
            name: "something else".into(),
            forgejo_repo: None,
            provider: Default::default(),
            visibility: None,
        },
        Some(1),
    )
    .await
    .unwrap();

    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let auth = format!("Bearer {}", app.token);
    let body = json!({
        "repos": [
            { "repo": "acme/rocket" },
            { "repo": "github:acme/notes", "key": "NOTES" },
            { "repo": "not-a-repo" }
        ]
    });
    let result: Value = c
        .post(format!("{base}/api/github/connect"))
        .header("authorization", &auth)
        .json(&body)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let connected = result["connected"].as_array().unwrap();
    assert_eq!(connected.len(), 2);
    assert_eq!(connected[0]["repo"], "acme/rocket");
    assert_eq!(connected[0]["provider"], "github");
    assert_eq!(connected[0]["project_key"], "ROCKET2");
    assert_eq!(connected[1]["repo"], "acme/notes");
    assert_eq!(connected[1]["project_key"], "NOTES");
    assert_eq!(result["errors"].as_array().unwrap().len(), 1);

    let project: Value = c
        .get(format!("{base}/api/projects"))
        .header("authorization", &auth)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let rocket = project
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["key"] == "ROCKET2")
        .unwrap();
    assert_eq!(rocket["provider"], "github");
    assert_eq!(rocket["visibility"], "private");

    // Connecting the same repo again returns the existing mapping.
    let again: Value = c
        .post(format!("{base}/api/github/connect"))
        .header("authorization", &auth)
        .json(&json!({ "repos": [{ "repo": "acme/rocket" }] }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(again["connected"][0]["project_key"], "ROCKET2");
    assert_eq!(again["errors"].as_array().unwrap().len(), 0);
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

    // Deleting the comment on GitHub removes the synced local row.
    let deleted_comment = json!({
        "action": "deleted",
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
        tu::sign_with(GH_SECRET, deleted_comment.as_bytes()),
    ) {
        req = req.header(k, v);
    }
    assert_eq!(
        req.body(deleted_comment).send().await.unwrap().status(),
        200
    );
    let detail: Value = c
        .get(format!("{base}/api/issues/GH-1"))
        .header("authorization", format!("Bearer {}", app.token))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        detail["comments"].as_array().unwrap().is_empty(),
        "deleted GitHub comment webhook removes the synced row"
    );

    // A bad signature is rejected before any work happens.
    let mut req = c.post(format!("{base}/webhooks/github"));
    for (k, v) in github_headers("issues", "deadbeef".to_string()) {
        req = req.header(k, v);
    }
    assert_eq!(req.body(body).send().await.unwrap().status(), 401);
}

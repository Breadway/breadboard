//! Project sharing: private by default, viewer can read/comment, editor can
//! write, and only the owner can manage shares.

mod common;
use common as tu;
use serde_json::{json, Value};

fn auth(token: &str) -> String {
    format!("Bearer {token}")
}

async fn add_user(app: &tu::TestApp, forgejo_id: i64, login: &str) -> (i64, String) {
    let user_id: i64 = sqlx::query_scalar(
        "INSERT INTO users (forgejo_id, login, display_name) VALUES (?1, ?2, ?2) RETURNING id",
    )
    .bind(forgejo_id)
    .bind(login)
    .fetch_one(&app.db)
    .await
    .unwrap();
    let token = format!("{login}-token");
    sqlx::query(
        "INSERT INTO api_tokens (user_id, name, token_hash, created_at) VALUES (?1, 'test', ?2, '2026-01-01T00:00:00Z')",
    )
    .bind(user_id)
    .bind(breadboard_server::auth::sha256_hex(&token))
    .execute(&app.db)
    .await
    .unwrap();
    (user_id, token)
}

#[tokio::test]
async fn private_project_sharing_roles_and_owner_only_management() {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let owner = auth(&app.token);
    let (friend_id, friend_token) = add_user(&app, 2, "friend").await;
    let friend = auth(&friend_token);

    // A new project is private and owned by its creator.
    let project: Value = c
        .post(format!("{base}/api/projects"))
        .header("authorization", &owner)
        .json(&json!({ "key": "PRIV", "name": "private work" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(project["visibility"], "private");
    assert_eq!(project["owner_id"], 1);
    assert_eq!(project["member_count"], 0);
    let project_id = project["id"].as_i64().unwrap();

    // Another user cannot see it in any form.
    let listed: Value = c
        .get(format!("{base}/api/projects"))
        .header("authorization", &friend)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(listed, json!([]));
    let direct = c
        .get(format!("{base}/api/projects/{project_id}"))
        .header("authorization", &friend)
        .send()
        .await
        .unwrap();
    assert_eq!(direct.status(), 403);

    let issue: Value = c
        .post(format!("{base}/api/issues"))
        .header("authorization", &owner)
        .json(&json!({ "title": "shared bug", "project": "PRIV" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let key = issue["key"].as_str().unwrap().to_string();

    // Share as viewer.
    let shared = c
        .post(format!("{base}/api/projects/{project_id}/shares"))
        .header("authorization", &owner)
        .json(&json!({ "login": "friend", "role": "viewer" }))
        .send()
        .await
        .unwrap();
    assert_eq!(shared.status(), 201);

    let listed: Value = c
        .get(format!("{base}/api/projects"))
        .header("authorization", &friend)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(listed[0]["key"], "PRIV");
    assert_eq!(listed[0]["member_count"], 1);

    // Viewer reads and comments, but cannot create or move cards.
    let detail = c
        .get(format!("{base}/api/issues/{key}"))
        .header("authorization", &friend)
        .send()
        .await
        .unwrap();
    assert_eq!(detail.status(), 200);
    let comment = c
        .post(format!("{base}/api/issues/{key}/comments"))
        .header("authorization", &friend)
        .json(&json!({ "body": "I can reproduce" }))
        .send()
        .await
        .unwrap();
    assert_eq!(comment.status(), 201);
    let denied = c
        .post(format!("{base}/api/issues"))
        .header("authorization", &friend)
        .json(&json!({ "title": "viewer attempt", "project": "PRIV" }))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), 403);

    // Owner promotes to editor; writes now succeed.
    let promoted = c
        .patch(format!(
            "{base}/api/projects/{project_id}/shares/{friend_id}"
        ))
        .header("authorization", &owner)
        .json(&json!({ "role": "editor" }))
        .send()
        .await
        .unwrap();
    assert_eq!(promoted.status(), 204);
    let created = c
        .post(format!("{base}/api/issues"))
        .header("authorization", &friend)
        .json(&json!({ "title": "editor attempt", "project": "PRIV" }))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), 201);

    // An editor still cannot manage shares.
    let escalate = c
        .post(format!("{base}/api/projects/{project_id}/shares"))
        .header("authorization", &friend)
        .json(&json!({ "login": "nobody", "role": "editor" }))
        .send()
        .await
        .unwrap();
    assert_eq!(escalate.status(), 403);
}

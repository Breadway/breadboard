//! Per-user scoping for chat, agents, roadmap and operator surfaces.

mod common;
use common as tu;
use serde_json::{json, Value};

async fn add_user(app: &tu::TestApp, forgejo_id: i64, login: &str) -> String {
    let user_id: i64 = sqlx::query_scalar(
        "INSERT INTO users (forgejo_id, login, display_name) VALUES (?1, ?2, ?2) RETURNING id",
    )
    .bind(forgejo_id)
    .bind(login)
    .fetch_one(&app.db)
    .await
    .unwrap();
    let token = format!("{login}-scope-token");
    sqlx::query(
        "INSERT INTO api_tokens (user_id, name, token_hash, created_at) VALUES (?1, 'test', ?2, '2026-01-01T00:00:00Z')",
    )
    .bind(user_id)
    .bind(breadboard_server::auth::sha256_hex(&token))
    .execute(&app.db)
    .await
    .unwrap();
    token
}

#[tokio::test]
async fn chat_agents_and_roadmap_are_scoped_to_the_caller() {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let owner = format!("Bearer {}", app.token);
    let friend = format!("Bearer {}", add_user(&app, 2, "friend").await);
    add_user(&app, 3, "third").await;

    // The owner can create a shared room and DM the friend by login.
    let room: Value = c
        .post(format!("{base}/api/chat/rooms"))
        .header("authorization", &owner)
        .json(&json!({ "name": "ops" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let room_id = room["id"].as_i64().unwrap();

    let dm: Value = c
        .post(format!("{base}/api/chat/dm"))
        .header("authorization", &owner)
        .json(&json!({ "with": "friend" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let dm_id = dm["id"].as_i64().unwrap();
    assert!(dm["members"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m == "human:friend"));

    // A DM between the owner and a different person is not visible to the friend.
    let other_dm: Value = c
        .post(format!("{base}/api/chat/dm"))
        .header("authorization", &owner)
        .json(&json!({ "with": "third" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let other_dm_id = other_dm["id"].as_i64().unwrap();

    // A DM between the friend and an agent the friend does not own stays hidden.
    c.post(format!("{base}/api/agents/register"))
        .header("authorization", &owner)
        .json(&json!({ "agent_name": "owner-bot" }))
        .send()
        .await
        .unwrap();
    let hidden_dm = breadboard_server::store::find_or_create_dm(
        &app.db,
        "agent:owner-bot",
        "human:friend",
    )
    .await
    .unwrap();

    // The friend sees the DM but not the owner's shared room or other DMs.
    let rooms: Vec<Value> = c
        .get(format!("{base}/api/chat/rooms"))
        .header("authorization", &friend)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(rooms.iter().any(|r| r["id"] == dm_id));
    assert!(!rooms.iter().any(|r| r["id"] == room_id));
    assert!(!rooms.iter().any(|r| r["id"] == other_dm_id));
    assert!(!rooms.iter().any(|r| r["id"] == hidden_dm.id));

    // The friend can post in the DM and is refused in the shared room.
    assert_eq!(
        c.post(format!("{base}/api/chat/messages"))
            .header("authorization", &friend)
            .json(&json!({ "room": dm_id.to_string(), "body": "hello" }))
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::CREATED
    );
    assert_eq!(
        c.post(format!("{base}/api/chat/messages"))
            .header("authorization", &friend)
            .json(&json!({ "room": room_id.to_string(), "body": "should not land" }))
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::FORBIDDEN
    );

    // Agent and usage pages load for the friend, scoped to nothing yet.
    for path in ["/api/agents", "/api/agents/roster", "/api/usage/agents"] {
        assert_eq!(
            c.get(format!("{base}{path}"))
                .header("authorization", &friend)
                .send()
                .await
                .unwrap()
                .status(),
            reqwest::StatusCode::OK,
            "{path}"
        );
    }

    // Roadmap data follows the project boundary. A repo-less epic is
    // owner-only; a cycle on the owner's project is hidden from the friend.
    c.post(format!("{base}/api/epics"))
        .header("authorization", &owner)
        .json(&json!({ "key": "ROAD-1", "title": "owner roadmap" }))
        .send()
        .await
        .unwrap();
    let friend_epics: Vec<Value> = c
        .get(format!("{base}/api/epics"))
        .header("authorization", &friend)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(friend_epics.is_empty());

    let project: Value = c
        .post(format!("{base}/api/projects"))
        .header("authorization", &owner)
        .json(&json!({ "key": "OWN", "name": "owner project" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let project_id = project["id"].as_i64().unwrap();
    c.post(format!("{base}/api/cycles"))
        .header("authorization", &owner)
        .json(&json!({
            "name": "owner cycle",
            "starts_on": "2026-12-01",
            "ends_on": "2026-12-31",
            "project_ids": [project_id]
        }))
        .send()
        .await
        .unwrap();
    let friend_cycles: Vec<Value> = c
        .get(format!("{base}/api/cycles"))
        .header("authorization", &friend)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(friend_cycles.is_empty());

    // Attribution: a synced comment exposes its mapped author, and a locally
    // created issue records the reporter as the activity actor.
    let issue: Value = c
        .post(format!("{base}/api/issues"))
        .header("authorization", &owner)
        .json(&json!({ "title": "attribution check", "project": "OWN" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let issue_key = issue["key"].as_str().unwrap().to_string();
    let issue_id = issue["id"].as_i64().unwrap();
    sqlx::query(
        "INSERT INTO comments (issue_id, author_id, body, external_id, created_at, updated_at) \
         VALUES (?1, (SELECT id FROM users WHERE login='friend'), 'external note', 999, ?2, ?2)",
    )
    .bind(issue_id)
    .bind("2026-12-04T12:00:00Z")
    .execute(&app.db)
    .await
    .unwrap();
    let detail: Value = c
        .get(format!("{base}/api/issues/{issue_key}"))
        .header("authorization", &owner)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let comment = detail["comments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["external_id"] == 999)
        .unwrap();
    assert_eq!(comment["author_login"], "friend");
    assert_eq!(comment["author_display_name"], "friend");

    let activity: Vec<Value> = c
        .get(format!("{base}/api/issues/{issue_key}/activity"))
        .header("authorization", &owner)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let created = activity.iter().find(|a| a["field"] == "created").unwrap();
    assert_eq!(created["actor"], "tester");

    // Operator surfaces stay owner-only.
    for path in ["/api/approvals", "/api/maintenance/windows", "/events"] {
        assert_eq!(
            c.get(format!("{base}{path}"))
                .header("authorization", &friend)
                .send()
                .await
                .unwrap()
                .status(),
            reqwest::StatusCode::FORBIDDEN,
            "{path}"
        );
    }
}

//! The live stream is open to every signed-in user, and each event only
//! reaches people who can see what it is about (BB-388).

mod common;
use common as tu;
use reqwest::Method;
use serde_json::{json, Value};

struct World {
    app: tu::TestApp,
    base: String,
    http: reqwest::Client,
    owner: String,
    friend: String,
    friend_id: i64,
    other: String,
}

async fn add_user(app: &tu::TestApp, forgejo_id: i64, login: &str) -> (i64, String) {
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO users (forgejo_id, login, display_name) VALUES (?1, ?2, ?2) RETURNING id",
    )
    .bind(forgejo_id)
    .bind(login)
    .fetch_one(&app.db)
    .await
    .unwrap();
    let token = format!("{login}-live-token");
    sqlx::query(
        "INSERT INTO api_tokens (user_id, name, token_hash, created_at) VALUES (?1, 'test', ?2, '2026-01-01T00:00:00Z')",
    )
    .bind(id)
    .bind(breadboard_server::auth::sha256_hex(&token))
    .execute(&app.db)
    .await
    .unwrap();
    (id, format!("Bearer {token}"))
}

impl World {
    async fn new() -> Self {
        let app = tu::spawn().await;
        let (friend_id, friend) = add_user(&app, 2, "friend").await;
        let (_, other) = add_user(&app, 3, "other").await;
        Self {
            base: format!("http://{}", app.addr),
            http: reqwest::Client::new(),
            owner: format!("Bearer {}", app.token),
            app,
            friend,
            friend_id,
            other,
        }
    }

    async fn call(&self, who: &str, method: Method, path: &str, body: Value) -> Value {
        let res = self
            .http
            .request(method, format!("{}{path}", self.base))
            .header("authorization", who)
            .json(&body)
            .send()
            .await
            .unwrap();
        let status = res.status();
        let text = res.text().await.unwrap();
        assert!(status.is_success(), "{path}: {status} {text}");
        serde_json::from_str(&text).unwrap_or(Value::Null)
    }

    async fn project(&self, key: &str) -> i64 {
        let body = json!({ "key": key, "name": key });
        let project = self
            .call(&self.owner, Method::POST, "/api/projects", body)
            .await;
        project["id"].as_i64().unwrap()
    }

    async fn share(&self, project: i64) {
        let path = format!("/api/projects/{project}/shares");
        let body = json!({ "login": "friend", "role": "editor" });
        self.call(&self.owner, Method::POST, &path, body).await;
    }

    async fn issue(&self, project: &str) -> String {
        let body = json!({ "title": "work", "project": project });
        let issue = self
            .call(&self.owner, Method::POST, "/api/issues", body)
            .await;
        issue["key"].as_str().unwrap().to_string()
    }

    async fn stream(&self, who: &str) -> tu::EventStream {
        tu::EventStream::connect_with_auth(&self.base, who).await
    }

    /// A private marker for the friend. When it is the next event they
    /// receive, nothing published before it reached them.
    async fn mark(&self) {
        self.app
            .state
            .bus
            .publish(breadboard_core::BoardEvent::Notified {
                user_id: self.friend_id,
            });
    }
}

#[tokio::test]
async fn members_get_project_events_and_outsiders_get_none() {
    let w = World::new().await;
    let shared = w.project("SHARED").await;
    w.project("SECRET").await;
    w.share(shared).await;
    let mut events = w.stream(&w.friend).await;

    let secret = w.issue("SECRET").await;
    let path = format!("/api/issues/{secret}");
    w.call(&w.owner, Method::PATCH, &path, json!({ "status": "doing" }))
        .await;
    w.call(&w.owner, Method::DELETE, &path, json!({})).await;
    let key = w.issue("SHARED").await;

    let event = events.next_event().await;
    assert_eq!(event["type"], "card.created");
    assert_eq!(event["key"], key.as_str());

    let path = format!("/api/issues/{key}");
    w.call(&w.owner, Method::DELETE, &path, json!({})).await;
    let event = events.next_event().await;
    assert_eq!(event["type"], "card.deleted");
    assert_eq!(event["key"], key.as_str());
}

#[tokio::test]
async fn sharing_applies_to_a_stream_that_is_already_open() {
    let w = World::new().await;
    let project = w.project("TEAM").await;
    let mut events = w.stream(&w.friend).await;

    // Access is read at delivery, so let the stream pass this card before
    // sharing. Otherwise it could arrive once the share allows it.
    w.issue("TEAM").await;
    w.mark().await;
    assert_eq!(events.next_type().await, "notified");
    w.share(project).await;
    let event = events.next_event().await;
    assert_eq!(event["type"], "access.changed");
    assert_eq!(event["project_id"], project);

    w.issue("TEAM").await;
    assert_eq!(events.next_type().await, "card.created");

    let share = format!("/api/projects/{project}/shares/{}", w.friend_id);
    w.call(&w.owner, Method::PATCH, &share, json!({ "role": "viewer" }))
        .await;
    assert_eq!(events.next_type().await, "access.changed");

    w.call(&w.owner, Method::DELETE, &share, json!({})).await;
    assert_eq!(events.next_type().await, "access.changed");
    w.issue("TEAM").await;
    w.mark().await;
    assert_eq!(events.next_type().await, "notified");
}

#[tokio::test]
async fn visibility_changes_reach_the_people_they_affect() {
    let w = World::new().await;
    let project = w.project("OPEN").await;
    let path = format!("/api/projects/{project}");
    let mut events = w.stream(&w.friend).await;
    let mut owner_events = w.stream(&w.owner).await;

    for visibility in ["public", "private"] {
        w.call(
            &w.owner,
            Method::PATCH,
            &path,
            json!({ "visibility": visibility }),
        )
        .await;
        assert_eq!(events.next_type().await, "access.changed");
    }
    w.call(&w.owner, Method::PATCH, &path, json!({ "name": "Renamed" }))
        .await;
    w.issue("OPEN").await;
    w.mark().await;
    assert_eq!(events.next_type().await, "notified");
    // The owner could read it throughout, so only the new card reaches them.
    assert_eq!(owner_events.next_type().await, "card.created");
}

#[tokio::test]
async fn moving_a_card_to_a_private_project_removes_it_from_the_old_board() {
    let w = World::new().await;
    let shared = w.project("SHARED").await;
    w.project("SECRET").await;
    w.share(shared).await;
    let key = w.issue("SHARED").await;
    let mut events = w.stream(&w.friend).await;

    let path = format!("/api/issues/{key}/project");
    w.call(
        &w.owner,
        Method::PUT,
        &path,
        json!({ "project": "SECRET" }),
    )
    .await;

    let event = events.next_event().await;
    assert_eq!(event["type"], "card.deleted");
    assert_eq!(event["key"], key.as_str());
    w.mark().await;
    assert_eq!(events.next_type().await, "notified");
}

#[tokio::test]
async fn chat_events_stay_inside_the_room() {
    let w = World::new().await;
    let mut events = w.stream(&w.friend).await;

    // A shared owner room and a DM between two other people.
    let post = json!({ "room": "lobby", "body": "owner only" });
    w.call(&w.owner, Method::POST, "/api/chat/messages", post)
        .await;
    let dm = w
        .call(
            &w.owner,
            Method::POST,
            "/api/chat/dm",
            json!({ "with": "other" }),
        )
        .await;
    let post = json!({ "room": dm["id"].to_string(), "body": "not for friend" });
    w.call(&w.other, Method::POST, "/api/chat/messages", post)
        .await;
    let private = format!("/api/chat/rooms/{}", dm["id"]);
    w.call(&w.owner, Method::DELETE, &private, json!({})).await;

    let dm = w
        .call(
            &w.owner,
            Method::POST,
            "/api/chat/dm",
            json!({ "with": "friend" }),
        )
        .await;
    let post = json!({ "room": dm["id"].to_string(), "body": "hello" });
    w.call(&w.owner, Method::POST, "/api/chat/messages", post)
        .await;
    let event = events.next_event().await;
    assert_eq!(event["type"], "chat.message");
    assert_eq!(event["room_id"], dm["id"]);

    let path = format!("/api/chat/rooms/{}", dm["id"]);
    w.call(&w.owner, Method::DELETE, &path, json!({})).await;
    let event = events.next_event().await;
    assert_eq!(event["type"], "chat.room.deleted");
    assert_eq!(event["id"], dm["id"]);
}

#[tokio::test]
async fn agent_and_operator_events_stay_with_their_owner() {
    use breadboard_core::BoardEvent;
    let w = World::new().await;
    w.project("SECRET").await;
    let key = w.issue("SECRET").await;
    let mut events = w.stream(&w.friend).await;

    let claim = json!({ "agent_name": "private baker", "mode": "exclusive" });
    let path = format!("/api/issues/{key}/claim");
    w.call(&w.owner, Method::POST, &path, claim).await;
    let bus = &w.app.state.bus;
    bus.publish(BoardEvent::ApprovalUpdated {
        id: 1,
        status: "pending".into(),
    });
    bus.publish(BoardEvent::Notified { user_id: 1 });
    w.call(
        &w.owner,
        Method::POST,
        "/api/agents/private%20baker/kill",
        json!({}),
    )
    .await;

    w.mark().await;
    let event = events.next_event().await;
    assert_eq!(event["type"], "notified");
    assert_eq!(event["user_id"], w.friend_id);

    // The friend does hear about an agent of their own, including its removal.
    let body = json!({ "agent_name": "friendly loaf", "session_id": "ses_friend" });
    w.call(&w.friend, Method::POST, "/api/agents/register", body)
        .await;
    w.call(
        &w.friend,
        Method::POST,
        "/api/agents/friendly%20loaf/kill",
        json!({}),
    )
    .await;
    let event = events.next_event().await;
    assert_eq!(event["type"], "agent.removed");
    assert_eq!(event["agent"], "friendly loaf");
}

#[tokio::test]
async fn revoking_a_token_ends_its_stream() {
    let w = World::new().await;
    let mut res = w
        .http
        .get(format!("{}/events", w.base))
        .header("authorization", &w.friend)
        .send()
        .await
        .unwrap();
    assert!(res.status().is_success());
    sqlx::query("DELETE FROM api_tokens WHERE user_id = ?1")
        .bind(w.friend_id)
        .execute(&w.app.db)
        .await
        .unwrap();
    w.mark().await;
    let end = tokio::time::timeout(std::time::Duration::from_secs(3), res.chunk())
        .await
        .expect("stream stayed open")
        .unwrap();
    assert!(end.is_none(), "a revoked token received data");
}

#[tokio::test]
async fn the_stream_still_needs_a_sign_in() {
    let w = World::new().await;
    let res = w
        .http
        .get(format!("{}/events", w.base))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 401);
}

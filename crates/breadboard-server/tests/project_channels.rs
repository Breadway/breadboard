//! Each project has a chat channel for its owner and members (BB-389).

mod common;
use common as tu;
use reqwest::{Method, StatusCode};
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
    let token = format!("{login}-channel-token");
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

    async fn raw(&self, who: &str, method: Method, path: &str, body: Value) -> (StatusCode, Value) {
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
        (status, serde_json::from_str(&text).unwrap_or(Value::Null))
    }

    async fn ok(&self, who: &str, method: Method, path: &str, body: Value) -> Value {
        let (status, value) = self.raw(who, method, path, body).await;
        assert!(status.is_success(), "{path}: {status} {value}");
        value
    }

    async fn get(&self, who: &str, path: &str) -> Value {
        self.ok(who, Method::GET, path, json!({})).await
    }

    async fn project(&self, who: &str, key: &str) -> i64 {
        let body = json!({ "key": key, "name": "Bread OS" });
        let project = self.ok(who, Method::POST, "/api/projects", body).await;
        project["id"].as_i64().unwrap()
    }

    /// A shared BOS project. Returns (project id, channel id).
    async fn shared(&self) -> (i64, i64) {
        let project = self.project(&self.owner, "BOS").await;
        let path = format!("/api/projects/{project}/shares");
        let body = json!({ "login": "friend", "role": "viewer" });
        self.ok(&self.owner, Method::POST, &path, body).await;
        let rooms = self.get(&self.friend, "/api/chat/rooms").await;
        let room = rooms
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["project_id"] == project)
            .expect("the member sees the channel")
            .clone();
        assert_eq!(room["name"], "bos");
        assert_eq!(room["members"], json!(["human:friend", "human:tester"]));
        (project, room["id"].as_i64().unwrap())
    }

    async fn unshare(&self, project: i64) {
        let path = format!("/api/projects/{project}/shares/{}", self.friend_id);
        self.ok(&self.owner, Method::DELETE, &path, json!({})).await;
    }

    async fn agent(&self, who: &str, name: &str) {
        let body = json!({ "agent_name": name, "session_id": format!("ses_{}", name.replace(' ', "")) });
        self.ok(who, Method::POST, "/api/agents/register", body)
            .await;
    }

    async fn post(&self, who: &str, room: i64, body: &str) -> Value {
        let body = json!({ "room": room.to_string(), "body": body });
        self.ok(who, Method::POST, "/api/chat/messages", body).await
    }

    async fn pushes(&self, who: &str, agent: Option<&str>) -> usize {
        let query = agent.map(|a| format!("?agent={a}")).unwrap_or_default();
        let pushes = self.get(who, &format!("/api/chat/pushes{query}")).await;
        pushes.as_array().unwrap().len()
    }
}

#[tokio::test]
async fn members_and_their_agents_talk_and_outsiders_cannot() {
    let w = World::new().await;
    let (_, room) = w.shared().await;
    let messages = format!("/api/chat/rooms/{room}/messages");

    w.post(&w.owner, room, "welcome").await;
    w.post(&w.friend, room, "hi").await;
    w.agent(&w.friend, "rye runner").await;
    let body = json!({ "room": "bos", "body": "on it", "agent_name": "rye runner" });
    w.ok(&w.friend, Method::POST, "/api/chat/messages", body)
        .await;

    for who in [&w.owner, &w.friend] {
        let seen = w.get(who, &messages).await;
        let bodies: Vec<&str> = seen
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["body"].as_str().unwrap())
            .collect();
        assert_eq!(bodies, ["welcome", "hi", "on it"]);
    }
    let as_agent = format!("{messages}?agent=rye%20runner");
    assert_eq!(
        w.get(&w.friend, &as_agent).await.as_array().unwrap().len(),
        3
    );

    let (status, _) = w.raw(&w.other, Method::GET, &messages, json!({})).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let body = json!({ "room": "bos", "body": "let me in" });
    let (status, _) = w
        .raw(&w.other, Method::POST, "/api/chat/messages", body)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let rooms = w.get(&w.other, "/api/chat/rooms").await;
    assert_eq!(rooms, json!([]));
}

#[tokio::test]
async fn other_shared_rooms_stay_with_the_instance_owner() {
    let w = World::new().await;
    w.shared().await;
    let rooms = w.get(&w.friend, "/api/chat/rooms").await;
    assert_eq!(rooms.as_array().unwrap().len(), 1);
    let body = json!({ "room": "lobby", "body": "hello" });
    let (status, _) = w
        .raw(&w.friend, Method::POST, "/api/chat/messages", body)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn removing_a_share_removes_messages_uploads_and_waiting_pushes() {
    let w = World::new().await;
    let (project, room) = w.shared().await;
    let file = json!({ "filename": "a.txt", "mime": "text/plain", "data_base64": "aGk=" });
    let upload = w
        .ok(&w.owner, Method::POST, "/api/chat/uploads/base64", file)
        .await["id"]
        .clone();
    let body = json!({ "room": "bos", "body": "@friend look", "uploads": [upload] });
    w.ok(&w.owner, Method::POST, "/api/chat/messages", body)
        .await;
    let mine = w.post(&w.friend, room, "thanks").await["id"].clone();
    let upload = format!("/api/chat/uploads/{upload}");
    let (status, _) = w.raw(&w.friend, Method::GET, &upload, json!({})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(w.pushes(&w.friend, None).await, 1);

    w.unshare(project).await;
    let messages = format!("/api/chat/rooms/{room}/messages");
    let (status, _) = w.raw(&w.friend, Method::GET, &messages, json!({})).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = w.raw(&w.friend, Method::GET, &upload, json!({})).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let own = format!("/api/chat/messages/{mine}");
    let (status, _) = w.raw(&w.friend, Method::DELETE, &own, json!({})).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(w.pushes(&w.friend, None).await, 0);
    assert_eq!(w.get(&w.friend, "/api/chat/rooms").await, json!([]));

    // The conversation is still there for the owner.
    let left = w.get(&w.owner, &messages).await;
    assert_eq!(left.as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn mentions_only_reach_people_and_agents_with_access() {
    let w = World::new().await;
    let (project, room) = w.shared().await;
    w.agent(&w.friend, "rye runner").await;
    w.agent(&w.other, "nosy bun").await;

    let everyone = "@everyone and @nosy-bun and @other and @rye-runner";
    w.post(&w.owner, room, everyone).await;
    assert_eq!(w.pushes(&w.friend, None).await, 1);
    assert_eq!(w.pushes(&w.friend, Some("rye%20runner")).await, 1);

    // The same text in an owner-only room reaches nobody else.
    let lobby = w.get(&w.owner, "/api/chat/rooms").await;
    let lobby = lobby
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "lobby")
        .unwrap()["id"]
        .as_i64()
        .unwrap();
    w.post(&w.owner, lobby, everyone).await;
    w.unshare(project).await;
    w.post(&w.owner, room, everyone).await;

    // Count stored rows, not only what the API returns.
    let rows: Vec<(String, i64)> = sqlx::query_as(
        "SELECT member, COUNT(*) FROM chat_pushes GROUP BY member ORDER BY member",
    )
    .fetch_all(&w.app.db)
    .await
    .unwrap();
    assert_eq!(
        rows,
        [
            ("agent:rye runner".to_string(), 1),
            ("human:friend".to_string(), 1)
        ]
    );
}

#[tokio::test]
async fn mention_suggestions_stay_inside_the_project() {
    let w = World::new().await;
    let (_, room) = w.shared().await;
    w.agent(&w.owner, "quiet scone").await;
    w.agent(&w.owner, "crumb baron").await;
    w.agent(&w.other, "nosy bun").await;
    let body = json!({ "room": "bos", "body": "ready", "agent_name": "crumb baron" });
    w.ok(&w.owner, Method::POST, "/api/chat/messages", body)
        .await;

    let path = format!("/api/chat/mentions?room={room}");
    let list = w.get(&w.friend, &path).await;
    let slugs: Vec<&str> = list
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["slug"].as_str().unwrap())
        .collect();
    assert_eq!(slugs, ["crumb-baron", "friend", "tester"]);
    let (status, _) = w.raw(&w.other, Method::GET, &path, json!({})).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn a_channel_belongs_to_its_project_not_to_the_instance_owner() {
    let w = World::new().await;
    let project = w.project(&w.friend, "MINE").await;
    let open = format!("/api/projects/{project}/channel");
    let room = w.ok(&w.friend, Method::POST, &open, json!({})).await;
    let id = room["id"].as_i64().unwrap();
    w.post(&w.friend, id, "private plans").await;
    let again = w.ok(&w.friend, Method::POST, &open, json!({})).await;
    assert_eq!(again["id"], id, "opening twice returns the same room");

    for who in [&w.owner, &w.other] {
        let (status, _) = w.raw(who, Method::POST, &open, json!({})).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        for path in ["messages", "compact"] {
            let method = if path == "messages" {
                Method::GET
            } else {
                Method::POST
            };
            let path = format!("/api/chat/rooms/{id}/{path}");
            let (status, _) = w.raw(who, method, &path, json!({})).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
        }
        let rooms = w.get(who, "/api/chat/rooms").await;
        assert!(rooms.as_array().unwrap().iter().all(|r| r["id"] != id));
    }

    // Making the project public shares the board, not the conversation.
    let path = format!("/api/projects/{project}");
    w.ok(
        &w.friend,
        Method::PATCH,
        &path,
        json!({ "visibility": "public" }),
    )
    .await;
    let path = format!("/api/chat/rooms/{id}/messages");
    let (status, _) = w.raw(&w.other, Method::GET, &path, json!({})).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn a_taken_room_name_still_gets_a_channel_that_cannot_be_deleted() {
    let w = World::new().await;
    let body = json!({ "name": "bos" });
    let plain = w.ok(&w.owner, Method::POST, "/api/chat/rooms", body).await;
    let project = w.project(&w.owner, "BOS").await;
    let body = json!({ "name": format!("bos-project-{project}") });
    w.ok(&w.owner, Method::POST, "/api/chat/rooms", body).await;
    let path = format!("/api/projects/{project}/channel");
    let room = w.ok(&w.owner, Method::POST, &path, json!({})).await;
    assert_ne!(room["id"], plain["id"]);
    assert_eq!(room["name"], format!("bos_project_{project}"));

    let path = format!("/api/chat/rooms/{}", room["id"]);
    let (status, _) = w.raw(&w.owner, Method::DELETE, &path, json!({})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn agent_activity_does_not_quote_a_channel_the_reader_cannot_open() {
    let w = World::new().await;
    let mine = w.project(&w.friend, "MINE").await;
    let open = format!("/api/projects/{mine}/channel");
    w.ok(&w.friend, Method::POST, &open, json!({})).await;
    w.agent(&w.friend, "rye runner").await;
    let body = json!({ "room": "mine", "body": "secret plan", "agent_name": "rye runner" });
    w.ok(&w.friend, Method::POST, "/api/chat/messages", body)
        .await;

    let sent = "/api/agents/rye%20runner/events?kind=chat_sent";
    let seen = w.get(&w.friend, sent).await;
    assert_eq!(seen["events"][0]["summary"], "secret plan");
    // The instance owner may open the agent's activity, but not that channel.
    let seen = w.get(&w.owner, sent).await;
    assert_eq!(seen["events"], json!([]));
    let all = w.get(&w.owner, "/api/agents/rye%20runner/events").await;
    assert!(!all.to_string().contains("secret plan"));
    assert!(!all["events"].as_array().unwrap().is_empty());

    // Someone taken off a project loses the quotes from its channel as well.
    let (project, _) = w.shared().await;
    let body = json!({ "room": "bos", "body": "bos detail", "agent_name": "rye runner" });
    w.ok(&w.friend, Method::POST, "/api/chat/messages", body)
        .await;
    assert!(w
        .get(&w.owner, sent)
        .await
        .to_string()
        .contains("bos detail"));
    w.unshare(project).await;
    assert!(!w
        .get(&w.friend, sent)
        .await
        .to_string()
        .contains("bos detail"));
}

/// The request's own check can pass just before a share is removed. Each change
/// checks again as it is saved, so this calls the save steps directly.
#[tokio::test]
async fn nothing_in_a_channel_changes_after_the_share_is_gone() {
    use breadboard_core::ChatAuthorKind;
    use breadboard_server::{error::AppError, store};
    let w = World::new().await;
    let (project, room) = w.shared().await;
    let db = &w.app.db;
    let post = || {
        store::post_chat_message(
            db,
            room,
            "human:friend",
            "friend",
            ChatAuthorKind::Human,
            "one more",
            &[],
            w.friend_id,
        )
    };
    let first = post().await.unwrap().id;
    let second = post().await.unwrap().id;
    // All three work while the project is shared.
    let compacted = store::compact_chat_room(db, room, "so far", &[first], w.friend_id)
        .await
        .unwrap()
        .id;
    assert!(
        store::delete_chat_message(db, compacted, "human:friend", w.friend_id)
            .await
            .unwrap()
            .is_some()
    );

    w.unshare(project).await;
    let posted = post().await.map(|_| ());
    let deleted = store::delete_chat_message(db, second, "human:friend", w.friend_id)
        .await
        .map(|_| ());
    let compacted = store::compact_chat_room(db, room, "hidden", &[second], w.friend_id)
        .await
        .map(|_| ());
    for (what, result) in [
        ("post", posted),
        ("delete", deleted),
        ("compact", compacted),
    ] {
        assert!(matches!(result, Err(AppError::Forbidden)), "{what}");
    }
    let path = format!("/api/chat/rooms/{room}/messages");
    let left = w.get(&w.owner, &path).await;
    let ids: Vec<i64> = left
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_i64().unwrap())
        .collect();
    assert_eq!(ids, [second]);
}

#[tokio::test]
async fn a_refused_share_leaves_nothing_behind() {
    let w = World::new().await;
    let project = w.project(&w.owner, "BOS").await;
    let path = format!("/api/projects/{project}/shares");
    let body = json!({ "login": "friend", "role": "boss" });
    let (status, _) = w.raw(&w.owner, Method::POST, &path, body).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let channels: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM chat_rooms WHERE project_id IS NOT NULL")
            .fetch_one(&w.app.db)
            .await
            .unwrap();
    assert_eq!(channels, 0);
}

#[tokio::test]
async fn merging_project_channels_moves_history_and_future_messages() {
    let w = World::new().await;
    let (bos_project, bos_room) = w.shared().await;
    let bread_project = w.project(&w.owner, "BREAD").await;
    let path = format!("/api/projects/{bread_project}/shares");
    let body = json!({ "login": "friend", "role": "viewer" });
    w.ok(&w.owner, Method::POST, &path, body).await;
    let rooms = w.get(&w.friend, "/api/chat/rooms").await;
    let bread_room = rooms
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["project_id"] == bread_project)
        .expect("the second project's channel exists")
        ["id"]
        .as_i64()
        .unwrap();

    w.post(&w.owner, bos_room, "from bos").await;
    w.post(&w.owner, bread_room, "from bread").await;

    // Only the instance owner can merge shared rooms.
    let merge = format!("/api/chat/rooms/{bos_room}/merge");
    let body = json!({ "source_room_ids": [bread_room] });
    let (status, _) = w.raw(&w.friend, Method::POST, &merge, body.clone()).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let body = json!({ "source_room_ids": [bread_room], "name": "bos-dev" });
    let merged = w.ok(&w.owner, Method::POST, &merge, body).await;
    assert_eq!(merged["id"], bos_room);
    assert_eq!(merged["name"], "bos-dev");
    assert_eq!(merged["project_id"], bos_project);
    assert_eq!(
        merged["project_ids"],
        json!([bos_project, bread_project])
    );

    // History from both channels is now in the destination, in id order.
    let messages = w.get(&w.friend, &format!("/api/chat/rooms/{bos_room}/messages")).await;
    let bodies: Vec<&str> = messages
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["body"].as_str().unwrap())
        .collect();
    assert_eq!(bodies, ["from bos", "from bread"]);

    // The source channel is gone, and its project now resolves to the
    // merged channel for future messages.
    let old = format!("/api/chat/rooms/{bread_room}/messages");
    let (status, _) = w.raw(&w.friend, Method::GET, &old, json!({})).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let open = format!("/api/projects/{bread_project}/channel");
    let again = w.ok(&w.owner, Method::POST, &open, json!({})).await;
    assert_eq!(again["id"], bos_room);
    let posted = w.post(&w.owner, bos_room, "after merge").await;
    assert_eq!(posted["room_id"], bos_room);

    // Project people keep access through any merged project.
    let rooms = w.get(&w.friend, "/api/chat/rooms").await;
    assert_eq!(rooms.as_array().unwrap().len(), 1);
    assert_eq!(rooms[0]["name"], "bos-dev");
}

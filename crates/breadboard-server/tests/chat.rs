//! Chat: shared rooms, custom rooms, DMs, and agent/human authoring.

mod common;
use axum::{routing::post, Router};
use common as tu;
use serde_json::{json, Value};

async fn setup(c: &reqwest::Client, base: &str, auth: &str) {
    c.post(format!("{base}/api/projects"))
        .header("authorization", auth)
        .json(&json!({ "key": "CHT", "name": "Chat" }))
        .send()
        .await
        .unwrap();
}

/// Claiming an issue is what makes an agent name real for chat auth.
async fn make_agent(c: &reqwest::Client, base: &str, auth: &str, agent: &str) {
    let issue: Value = c
        .post(format!("{base}/api/issues"))
        .header("authorization", auth)
        .json(&json!({ "title": format!("work for {agent}"), "project": "CHT" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let key = issue["key"].as_str().unwrap();
    c.post(format!("{base}/api/issues/{key}/claim"))
        .header("authorization", auth)
        .json(&json!({ "agent_name": agent }))
        .send()
        .await
        .unwrap();
}

async fn rooms(c: &reqwest::Client, base: &str, auth: &str, agent: Option<&str>) -> Value {
    let url = match agent {
        Some(a) => format!("{base}/api/chat/rooms?agent={a}"),
        None => format!("{base}/api/chat/rooms"),
    };
    c.get(url)
        .header("authorization", auth)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}

#[tokio::test]
async fn lobby_accepts_humans_and_agents() {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let auth = format!("Bearer {}", app.token);
    setup(&c, &base, &auth).await;
    make_agent(&c, &base, &auth, "Crumb Baron").await;

    let human: Value = c
        .post(format!("{base}/api/chat/messages"))
        .header("authorization", &auth)
        .json(&json!({ "body": "hello agents" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(human["author_kind"], "human");
    assert_eq!(human["author_display"], "tester");

    let agent: Value = c
        .post(format!("{base}/api/chat/messages"))
        .header("authorization", &auth)
        .json(&json!({ "agent_name": "Crumb Baron", "body": "hello humans" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(agent["author_kind"], "agent");
    assert_eq!(agent["author_display"], "crumb baron");

    let list = rooms(&c, &base, &auth, None).await;
    let lobby = list
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "lobby")
        .unwrap();
    assert_eq!(lobby["last_message"]["body"], "hello humans");

    let msgs: Value = c
        .get(format!(
            "{base}/api/chat/rooms/{}/messages",
            lobby["id"].as_i64().unwrap()
        ))
        .header("authorization", &auth)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(msgs.as_array().unwrap().len(), 2);

    // An unknown name auto-registers on its first touch, so a new session is
    // listed instead of being refused.
    let fresh = c
        .post(format!("{base}/api/chat/messages"))
        .header("authorization", &auth)
        .json(&json!({ "agent_name": "not registered yet", "body": "hi" }))
        .send()
        .await
        .unwrap();
    assert_eq!(fresh.status(), 201);
    let roster: Value = c
        .get(format!("{base}/api/agents/roster"))
        .header("authorization", &auth)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(roster
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["agent_name"] == "not registered yet" && row["claim_count"] == 0));

    // A name registered by another user cannot be spoken as.
    let other: i64 = sqlx::query_scalar(
        "INSERT INTO users (forgejo_id, login, display_name) VALUES (99, 'other', 'Other') RETURNING id",
    )
    .fetch_one(&app.db)
    .await
    .unwrap();
    let ts = chrono::Utc::now().to_rfc3339();
    sqlx::query(
        "INSERT INTO agent_sessions (agent_name, user_id, first_seen, last_seen)
         VALUES ('owned-elsewhere', ?1, ?2, ?2)",
    )
    .bind(other)
    .bind(&ts)
    .execute(&app.db)
    .await
    .unwrap();
    let forged = c
        .post(format!("{base}/api/chat/messages"))
        .header("authorization", &auth)
        .json(&json!({ "agent_name": "owned-elsewhere", "body": "hi" }))
        .send()
        .await
        .unwrap();
    assert_eq!(forged.status(), 403);
}

#[tokio::test]
async fn custom_rooms_are_creatable_and_unique() {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let auth = format!("Bearer {}", app.token);
    setup(&c, &base, &auth).await;

    let created: Value = c
        .post(format!("{base}/api/chat/rooms"))
        .header("authorization", &auth)
        .json(&json!({ "name": "Bread Puns!", "description": "knead to know" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(created["name"], "bread-puns", "names are slugified");
    assert_eq!(created["description"], "knead to know");

    let dup = c
        .post(format!("{base}/api/chat/rooms"))
        .header("authorization", &auth)
        .json(&json!({ "name": "bread-puns" }))
        .send()
        .await
        .unwrap();
    assert_eq!(dup.status(), 409);

    let list = rooms(&c, &base, &auth, None).await;
    assert!(list
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["name"] == "bread-puns"));
}

#[tokio::test]
async fn dms_are_private_to_their_agents_but_visible_to_humans() {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let auth = format!("Bearer {}", app.token);
    setup(&c, &base, &auth).await;
    for agent in ["Alpha", "Beta", "Gamma"] {
        make_agent(&c, &base, &auth, agent).await;
    }

    // Alpha -> Beta DM, and Gamma -> Beta DM.
    let ab: Value = c
        .post(format!("{base}/api/chat/messages"))
        .header("authorization", &auth)
        .json(&json!({ "agent_name": "Alpha", "to": "Beta", "body": "a to b" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    c.post(format!("{base}/api/chat/messages"))
        .header("authorization", &auth)
        .json(&json!({ "agent_name": "Gamma", "to": "Beta", "body": "g to b" }))
        .send()
        .await
        .unwrap();

    let alpha_rooms = rooms(&c, &base, &auth, Some("Alpha")).await;
    let alpha_dms: Vec<&Value> = alpha_rooms
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["kind"] == "dm")
        .collect();
    assert_eq!(alpha_dms.len(), 1, "Alpha sees only its own DM");
    assert_eq!(alpha_dms[0]["id"], ab["room_id"]);

    // A human sees every DM.
    let all = rooms(&c, &base, &auth, None).await;
    let dm_count = all
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["kind"] == "dm")
        .count();
    assert_eq!(dm_count, 2);

    // Gamma cannot read Alpha/Beta's messages even by room id.
    let forbidden = c
        .get(format!(
            "{base}/api/chat/rooms/{}/messages?agent=Gamma",
            ab["room_id"].as_i64().unwrap()
        ))
        .header("authorization", &auth)
        .send()
        .await
        .unwrap();
    assert_eq!(forbidden.status(), 403);
}

#[tokio::test]
async fn chat_rejects_empty_and_huge_messages() {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let auth = format!("Bearer {}", app.token);
    setup(&c, &base, &auth).await;

    let empty = c
        .post(format!("{base}/api/chat/messages"))
        .header("authorization", &auth)
        .json(&json!({ "body": "   " }))
        .send()
        .await
        .unwrap();
    assert_eq!(empty.status(), 400);

    let huge = c
        .post(format!("{base}/api/chat/messages"))
        .header("authorization", &auth)
        .json(&json!({ "body": "x".repeat(2001) }))
        .send()
        .await
        .unwrap();
    assert_eq!(huge.status(), 400);
}

/// Create a non-owner user with an API token.
async fn add_user(app: &tu::TestApp, forgejo_id: i64, login: &str) -> String {
    let user_id: i64 = sqlx::query_scalar(
        "INSERT INTO users (forgejo_id, login, display_name) VALUES (?1, ?2, ?2) RETURNING id",
    )
    .bind(forgejo_id)
    .bind(login)
    .fetch_one(&app.db)
    .await
    .unwrap();
    let token = format!("{login}-chat-token");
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

/// Attached uploads require access to their room; unattached uploads require
/// being the uploader. Non-members get 404 so ids cannot be enumerated.
#[tokio::test]
async fn upload_download_requires_owning_room_or_uploader() {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let owner_auth = format!("Bearer {}", app.token);
    let alice = format!("Bearer {}", add_user(&app, 2, "alice").await);
    let mallory = format!("Bearer {}", add_user(&app, 3, "mallory").await);

    let png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";

    // Unattached upload: only its uploader (or the instance owner) may fetch it.
    let upload: Value = c
        .post(format!("{base}/api/chat/uploads/base64"))
        .header("authorization", &alice)
        .json(&json!({ "filename": "secret.png", "mime": "image/png", "data_base64": png }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let upload_id = upload["id"].as_i64().unwrap();
    let url = format!("{base}/api/chat/uploads/{upload_id}");
    assert_eq!(
        c.get(&url)
            .header("authorization", &alice)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        c.get(&url)
            .header("authorization", &owner_auth)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        c.get(&url)
            .header("authorization", &mallory)
            .send()
            .await
            .unwrap()
            .status(),
        404,
        "a non-uploader cannot enumerate an unattached upload"
    );

    // Attach it to a DM between alice and tester.
    let message = c
        .post(format!("{base}/api/chat/messages"))
        .header("authorization", &alice)
        .json(&json!({ "to": "tester", "body": "DM attachment", "uploads": [upload_id] }))
        .send()
        .await
        .unwrap();
    assert_eq!(message.status(), 201);

    assert_eq!(
        c.get(&url)
            .header("authorization", &alice)
            .send()
            .await
            .unwrap()
            .status(),
        200,
        "sender and DM member can download"
    );
    assert_eq!(
        c.get(&url)
            .header("authorization", &owner_auth)
            .send()
            .await
            .unwrap()
            .status(),
        200,
        "DM recipient can download"
    );
    assert_eq!(
        c.get(&url)
            .header("authorization", &mallory)
            .send()
            .await
            .unwrap()
            .status(),
        404,
        "non-member cannot read a DM attachment by id"
    );
}

/// Uploads attach to a message once, render inline for safe images, and reuse
/// is rejected.
#[tokio::test]
async fn uploads_attach_to_messages() {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let auth = format!("Bearer {}", app.token);
    setup(&c, &base, &auth).await;

    // 1x1 transparent PNG.
    let png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";
    let upload: Value = c
        .post(format!("{base}/api/chat/uploads/base64"))
        .header("authorization", &auth)
        .json(&json!({ "filename": "dough.png", "mime": "image/png", "data_base64": png }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let upload_id = upload["id"].as_i64().unwrap();
    assert_eq!(upload["filename"], "dough.png");
    assert_eq!(upload["mime"], "image/png");

    let message: Value = c
        .post(format!("{base}/api/chat/messages"))
        .header("authorization", &auth)
        .json(&json!({ "body": "look at this", "uploads": [upload_id] }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(message["attachments"][0]["filename"], "dough.png");

    let downloaded = c
        .get(format!("{base}/api/chat/uploads/{upload_id}"))
        .header("authorization", &auth)
        .send()
        .await
        .unwrap();
    assert_eq!(downloaded.status(), 200);
    assert_eq!(downloaded.headers()["content-type"], "image/png");
    assert_eq!(downloaded.headers()["x-content-type-options"], "nosniff");

    // A second message cannot reuse the same upload.
    let reuse = c
        .post(format!("{base}/api/chat/messages"))
        .header("authorization", &auth)
        .json(&json!({ "body": "again", "uploads": [upload_id] }))
        .send()
        .await
        .unwrap();
    assert_eq!(reuse.status(), 400);
}

/// Multipart uploads stream through a spool file and download in chunks, so a
/// payload larger than one stream chunk round-trips byte for byte.
#[tokio::test]
async fn multipart_upload_streams_large_payload_and_downloads_intact() {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let auth = format!("Bearer {}", app.token);

    let payload: Vec<u8> = (0..150_000).map(|i| (i % 251) as u8).collect();
    let boundary = "----bb332stream";
    let mut body = Vec::new();
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"blob.bin\"\r\nContent-Type: application/octet-stream\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(&payload);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

    let upload: Value = c
        .post(format!("{base}/api/chat/uploads"))
        .header("authorization", &auth)
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(body)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let upload_id = upload["id"].as_i64().unwrap();
    assert_eq!(upload["size"], payload.len() as i64);

    let downloaded = c
        .get(format!("{base}/api/chat/uploads/{upload_id}"))
        .header("authorization", &auth)
        .send()
        .await
        .unwrap();
    assert_eq!(downloaded.status(), 200);
    assert_eq!(
        downloaded.bytes().await.unwrap().as_ref(),
        payload.as_slice()
    );
}

/// Read cursors: unread counts drop when a room is read, and your own
/// messages never count as unread.
#[tokio::test]
async fn unread_counts_and_cursors() {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let auth = format!("Bearer {}", app.token);
    setup(&c, &base, &auth).await;
    for agent in ["Alpha", "Beta"] {
        make_agent(&c, &base, &auth, agent).await;
    }

    // Beta says two things; Alpha has never read the lobby.
    for text in ["first", "second"] {
        c.post(format!("{base}/api/chat/messages"))
            .header("authorization", &auth)
            .json(&json!({ "agent_name": "Beta", "body": text }))
            .send()
            .await
            .unwrap();
    }

    let alpha_rooms = rooms(&c, &base, &auth, Some("Alpha")).await;
    let lobby = alpha_rooms
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "lobby")
        .unwrap();
    assert_eq!(lobby["unread"], 2, "Beta's two messages are unread");

    // Alpha reads them. Read receipts are recorded in the background, so wait
    // for the cursor to settle rather than assuming it is already applied.
    wait_for_unread(&c, &base, &auth, Some("Alpha"), 0).await;

    // Alpha replies: Beta now has two unread (Beta never read), and Alpha's
    // own message does not re-add unread for Alpha.
    c.post(format!("{base}/api/chat/messages"))
        .header("authorization", &auth)
        .json(&json!({ "agent_name": "Alpha", "body": "third" }))
        .send()
        .await
        .unwrap();
    let alpha_rooms = rooms(&c, &base, &auth, Some("Alpha")).await;
    let lobby = alpha_rooms
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "lobby")
        .unwrap();
    assert_eq!(lobby["unread"], 0, "own messages are not unread");

    let beta_rooms = rooms(&c, &base, &auth, Some("Beta")).await;
    let lobby = beta_rooms
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "lobby")
        .unwrap();
    assert_eq!(
        lobby["unread"], 1,
        "Beta's own messages are excluded; only Alpha's reply is unread"
    );

    // Humans get unread too.
    let human_rooms = rooms(&c, &base, &auth, None).await;
    let lobby = human_rooms
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "lobby")
        .unwrap();
    assert_eq!(lobby["unread"], 3);
}

/// Read receipts are recorded in the background, so a room fetch followed by
/// an immediate unread check can race. Fetch the room, then wait briefly for
/// the count to settle.
async fn wait_for_unread(
    c: &reqwest::Client,
    base: &str,
    auth: &str,
    agent: Option<&str>,
    want: i64,
) {
    let listed = rooms(c, base, auth, agent).await;
    let lobby_id = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "lobby")
        .unwrap()["id"]
        .as_i64()
        .unwrap();
    let agent_q = agent.map(|a| format!("?agent={a}")).unwrap_or_default();
    c.get(format!(
        "{base}/api/chat/rooms/{lobby_id}/messages{agent_q}"
    ))
    .header("authorization", auth)
    .send()
    .await
    .unwrap();

    for _ in 0..60 {
        let listed = rooms(c, base, auth, agent).await;
        let lobby = listed
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["name"] == "lobby")
            .unwrap();
        if lobby["unread"].as_i64() == Some(want) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("unread never settled at {want}");
}

async fn pushes(c: &reqwest::Client, base: &str, auth: &str, agent: Option<&str>) -> Value {
    let url = match agent {
        Some(a) => format!("{base}/api/chat/pushes?agent={a}"),
        None => format!("{base}/api/chat/pushes"),
    };
    c.get(url)
        .header("authorization", auth)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}

#[tokio::test]
async fn dms_always_push_and_pings_bypass_subscriptions() {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let auth = format!("Bearer {}", app.token);
    setup(&c, &base, &auth).await;
    for agent in ["Alpha", "Beta", "Crumb Baron"] {
        make_agent(&c, &base, &auth, agent).await;
    }

    // DM: always pushes to the other side.
    c.post(format!("{base}/api/chat/messages"))
        .header("authorization", &auth)
        .json(&json!({ "agent_name": "Alpha", "to": "Beta", "body": "private note" }))
        .send()
        .await
        .unwrap();
    let beta = pushes(&c, &base, &auth, Some("Beta")).await;
    assert_eq!(beta.as_array().unwrap().len(), 1);
    assert_eq!(beta[0]["kind"], "dm");
    let alpha = pushes(&c, &base, &auth, Some("Alpha")).await;
    assert_eq!(alpha.as_array().unwrap().len(), 0, "author is not pushed");

    // Group room: no push without a subscription.
    let room: Value = c
        .post(format!("{base}/api/chat/rooms"))
        .header("authorization", &auth)
        .json(&json!({ "name": "puns" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let room_id = room["id"].as_i64().unwrap();
    c.post(format!("{base}/api/chat/messages"))
        .header("authorization", &auth)
        .json(
            &json!({ "agent_name": "Alpha", "room": room_id.to_string(), "body": "no ping here" }),
        )
        .send()
        .await
        .unwrap();
    let beta = pushes(&c, &base, &auth, Some("Beta")).await;
    assert_eq!(beta.as_array().unwrap().len(), 1, "no room subscription");

    // Subscribe Beta, then a room message pushes.
    let sub = c
        .put(format!("{base}/api/chat/push-subs"))
        .header("authorization", &auth)
        .json(&json!({ "agent_name": "Beta", "room": room_id.to_string(), "enabled": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(sub.status(), 204);
    c.post(format!("{base}/api/chat/messages"))
        .header("authorization", &auth)
        .json(&json!({ "agent_name": "Alpha", "room": room_id.to_string(), "body": "room news" }))
        .send()
        .await
        .unwrap();
    let beta = pushes(&c, &base, &auth, Some("Beta")).await;
    assert_eq!(beta.as_array().unwrap().len(), 2);
    assert_eq!(beta[1]["kind"], "room");

    // Ping works without a subscription, including a spaced agent name.
    c.post(format!("{base}/api/chat/messages"))
        .header("authorization", &auth)
        .json(&json!({ "agent_name": "Alpha", "room": room_id.to_string(), "body": "hey @crumb-baron look" }))
        .send()
        .await
        .unwrap();
    let baron = pushes(&c, &base, &auth, Some("Crumb Baron")).await;
    assert_eq!(baron[0]["kind"], "ping");
    assert_eq!(baron[0]["message"]["body"], "hey @crumb-baron look");

    // Humans can ping too (by login).
    c.post(format!("{base}/api/chat/messages"))
        .header("authorization", &auth)
        .json(&json!({ "agent_name": "Alpha", "body": "ping @tester" }))
        .send()
        .await
        .unwrap();
    let human = pushes(&c, &base, &auth, None).await;
    assert_eq!(human.as_array().unwrap().len(), 1);
    assert_eq!(human[0]["kind"], "ping");
}

#[tokio::test]
async fn dm_mentions_do_not_push_non_members() {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let auth = format!("Bearer {}", app.token);
    setup(&c, &base, &auth).await;
    for agent in ["Alpha", "Beta", "Gamma"] {
        make_agent(&c, &base, &auth, agent).await;
    }

    // Alpha DMs Beta. Mentioning Gamma (an agent) and tester (a human) inside
    // the DM must not leak the body to either non-member.
    let sent = c
        .post(format!("{base}/api/chat/messages"))
        .header("authorization", &auth)
        .json(&json!({
            "agent_name": "Alpha",
            "to": "Beta",
            "body": "dm secret for @beta, @gamma and @tester"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(sent.status(), 201);

    let beta = pushes(&c, &base, &auth, Some("Beta")).await;
    assert_eq!(
        beta.as_array().unwrap().len(),
        1,
        "only the DM member is pushed"
    );
    assert_eq!(beta[0]["kind"], "dm");
    assert_eq!(
        beta[0]["message"]["body"],
        "dm secret for @beta, @gamma and @tester"
    );

    let gamma = pushes(&c, &base, &auth, Some("Gamma")).await;
    assert_eq!(
        gamma.as_array().unwrap().len(),
        0,
        "a mentioned non-member agent gets no DM push"
    );
    let human = pushes(&c, &base, &auth, None).await;
    assert_eq!(
        human.as_array().unwrap().len(),
        0,
        "a mentioned non-member human gets no DM push"
    );
}

#[tokio::test]
async fn pushes_acknowledge() {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let auth = format!("Bearer {}", app.token);
    setup(&c, &base, &auth).await;
    for agent in ["Alpha", "Beta"] {
        make_agent(&c, &base, &auth, agent).await;
    }

    c.post(format!("{base}/api/chat/messages"))
        .header("authorization", &auth)
        .json(&json!({ "agent_name": "Alpha", "to": "Beta", "body": "yo" }))
        .send()
        .await
        .unwrap();
    let beta = pushes(&c, &base, &auth, Some("Beta")).await;
    let up_to = beta[0]["id"].as_i64().unwrap();

    let ack = c
        .post(format!("{base}/api/chat/pushes/ack"))
        .header("authorization", &auth)
        .json(&json!({ "agent_name": "Beta", "up_to": up_to }))
        .send()
        .await
        .unwrap();
    assert_eq!(ack.status(), 204);

    let beta = pushes(&c, &base, &auth, Some("Beta")).await;
    assert_eq!(beta.as_array().unwrap().len(), 0);
}

/// Seed one session row per agent plus a second human, so an `@everyone`
/// fanout has an active, an idle and an idle-but-pinned agent to reach, and a
/// human who cannot open the lobby and must not receive its text (BB-389).
async fn seed_everyone(app: &tu::TestApp, agents: &[(&str, i64, bool)]) {
    let user_id: i64 = sqlx::query_scalar("SELECT id FROM users LIMIT 1")
        .fetch_one(&app.db)
        .await
        .unwrap();
    for (name, idle_minutes, pinned) in agents {
        let last_seen = chrono::Utc::now() - chrono::Duration::minutes(*idle_minutes);
        sqlx::query(
            "INSERT INTO agent_sessions
                (agent_name, session_id, user_id, first_seen, last_seen, pinned)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )
        .bind(name)
        .bind(format!("ses_{}", name.replace(' ', "_")))
        .bind(user_id)
        .bind(last_seen.to_rfc3339())
        .bind(last_seen.to_rfc3339())
        .bind(i64::from(*pinned))
        .execute(&app.db)
        .await
        .unwrap();
    }
    sqlx::query("INSERT INTO users (forgejo_id, login, display_name) VALUES (77, 'other', 'Other')")
        .execute(&app.db)
        .await
        .unwrap();
}

async fn everyone_push_members(app: &tu::TestApp) -> Vec<String> {
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let auth = format!("Bearer {}", app.token);
    setup(&c, &base, &auth).await;
    seed_everyone(
        app,
        &[
            ("active-agent", 2, false),
            ("idle-agent", 120, false),
            ("idle-pinned", 120, true),
        ],
    )
    .await;
    let posted = c
        .post(format!("{base}/api/chat/messages"))
        .header("authorization", &auth)
        .json(&json!({ "body": "@everyone standup" }))
        .send()
        .await
        .unwrap();
    assert_eq!(posted.status(), 201);
    sqlx::query_scalar("SELECT member FROM chat_pushes ORDER BY member")
        .fetch_all(&app.db)
        .await
        .unwrap()
}

#[tokio::test]
async fn everyone_pings_only_active_or_pinned_agents() {
    let app = tu::spawn_with_config(|c| c.chat.everyone_active_minutes = 15).await;
    let members = everyone_push_members(&app).await;
    // The idle unpinned agent is skipped: it reads the message from history
    // when it wakes. The pin beats idleness. `other` has no access to the
    // lobby, so the message is not pushed to them.
    assert_eq!(members, vec!["agent:active-agent", "agent:idle-pinned"]);
}

#[tokio::test]
async fn zero_everyone_window_pings_every_agent() {
    let app = tu::spawn_with_config(|c| c.chat.everyone_active_minutes = 0).await;
    let members = everyone_push_members(&app).await;
    assert_eq!(
        members,
        vec!["agent:active-agent", "agent:idle-agent", "agent:idle-pinned"]
    );
}


async fn fake_summary() -> axum::Json<Value> {
    axum::Json(json!({
        "choices": [{ "message": { "content": "compacted summary" } }]
    }))
}

/// Compaction must not hide older messages that did not fit into the
/// summary transcript window.
#[tokio::test]
async fn compaction_hides_only_messages_included_in_transcript() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = Router::new().route("/v1/chat/completions", post(fake_summary));
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let app = tu::spawn_with_config(move |cfg| {
        cfg.summary.url = format!("http://{addr}/v1/chat/completions");
    })
    .await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let auth = format!("Bearer {}", app.token);
    setup(&c, &base, &auth).await;

    // Lobby is a shared room. 13 bodies of 2000 chars overflow the 24,000
    // char transcript budget, so the oldest messages cannot be included.
    let mut message_ids = Vec::new();
    for n in 0..13 {
        let sent: Value = c
            .post(format!("{base}/api/chat/messages"))
            .header("authorization", &auth)
            .json(&json!({
                "body": format!("message {n} {}", "x".repeat(1980))
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        message_ids.push(sent["id"].as_i64().unwrap());
    }
    let rooms: Value = c
        .get(format!("{base}/api/chat/rooms"))
        .header("authorization", &auth)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let lobby = rooms
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "lobby")
        .unwrap();
    let room_id = lobby["id"].as_i64().unwrap();

    let compact = c
        .post(format!("{base}/api/chat/rooms/{room_id}/compact"))
        .header("authorization", &auth)
        .send()
        .await
        .unwrap();
    assert_eq!(compact.status(), 201);
    let summary: Value = compact.json().await.unwrap();
    assert_eq!(summary["body"], "compacted summary");
    assert_eq!(summary["message_kind"], "summary");

    let oldest = message_ids[0];
    let newest = *message_ids.last().unwrap();
    let oldest_compacted: Option<String> =
        sqlx::query_scalar("SELECT compacted_at FROM chat_messages WHERE id = ?1")
            .bind(oldest)
            .fetch_one(&app.db)
            .await
            .unwrap();
    assert!(
        oldest_compacted.is_none(),
        "oldest message exceeded the transcript window and must stay visible"
    );
    let newest_compacted: Option<String> =
        sqlx::query_scalar("SELECT compacted_at FROM chat_messages WHERE id = ?1")
            .bind(newest)
            .fetch_one(&app.db)
            .await
            .unwrap();
    assert!(
        newest_compacted.is_some(),
        "newest message was summarized and should be hidden"
    );
    let hidden: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM chat_messages
          WHERE room_id = ?1 AND message_kind = 'message' AND compacted_at IS NOT NULL",
    )
    .bind(room_id)
    .fetch_one(&app.db)
    .await
    .unwrap();
    assert!(hidden > 0 && hidden < 13, "only the transcript subset hides: {hidden}");
    let visible: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM chat_messages
          WHERE room_id = ?1 AND message_kind = 'message' AND compacted_at IS NULL",
    )
    .bind(room_id)
    .fetch_one(&app.db)
    .await
    .unwrap();
    assert_eq!(visible, 13 - hidden, "unsummarized history remains visible");
}

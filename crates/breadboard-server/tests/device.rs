//! Device-authorization flow: start → (approve as an authed user) → poll → token.

mod common;

use serde_json::Value;

#[tokio::test]
async fn device_flow_end_to_end() {
    let app = common::spawn().await;
    let base = format!("http://{}", app.addr);
    let c = reqwest::Client::new();

    // 1. CLI starts the flow.
    let start: Value = c
        .post(format!("{base}/auth/device"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let device_code = start["device_code"].as_str().unwrap().to_string();
    let user_code = start["user_code"].as_str().unwrap().to_string();
    assert!(start["verification_uri_complete"]
        .as_str()
        .unwrap()
        .contains(&*urlencoding::encode(&user_code)));

    // 2. Poll before approval -> pending (202).
    let pending = c
        .post(format!("{base}/auth/device/token"))
        .json(&serde_json::json!({ "device_code": device_code }))
        .send()
        .await
        .unwrap();
    assert_eq!(pending.status(), 202);

    // 3. A signed-in user approves (bearer auth stands in for the web session).
    let approve = c
        .post(format!("{base}/auth/device/approve"))
        .bearer_auth(&app.token)
        .json(&serde_json::json!({ "user_code": user_code }))
        .send()
        .await
        .unwrap();
    assert_eq!(approve.status(), 200);

    // 4. Poll again -> the bearer token, one-time.
    let approved: Value = c
        .post(format!("{base}/auth/device/token"))
        .json(&serde_json::json!({ "device_code": device_code }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let token = approved["access_token"].as_str().unwrap().to_string();

    // second poll for the same device_code is now gone (410).
    let gone = c
        .post(format!("{base}/auth/device/token"))
        .json(&serde_json::json!({ "device_code": device_code }))
        .send()
        .await
        .unwrap();
    assert_eq!(gone.status(), 404);

    // 5. The minted token authenticates.
    let me = c
        .get(format!("{base}/api/me"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(me.status(), 200);
}

#[tokio::test]
async fn device_approve_requires_auth() {
    let app = common::spawn().await;
    let base = format!("http://{}", app.addr);
    let c = reqwest::Client::new();

    let start: Value = c
        .post(format!("{base}/auth/device"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    let unauth = c
        .post(format!("{base}/auth/device/approve"))
        .json(&serde_json::json!({ "user_code": start["user_code"] }))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), 401);
}

#[tokio::test]
async fn approval_is_atomic_and_mints_the_token_only_at_poll() {
    let app = common::spawn().await;
    let base = format!("http://{}", app.addr);
    let c = reqwest::Client::new();

    let start: Value = c
        .post(format!("{base}/auth/device"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let device_code = start["device_code"].as_str().unwrap().to_string();
    let user_code = start["user_code"].as_str().unwrap().to_string();
    let tokens_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM api_tokens")
        .fetch_one(&app.db)
        .await
        .unwrap();

    // Several human approvals race for the same code. Exactly one wins.
    let mut handles = Vec::new();
    for _ in 0..6 {
        let c = c.clone();
        let url = format!("{base}/auth/device/approve");
        let token = app.token.clone();
        let user_code = user_code.clone();
        handles.push(tokio::spawn(async move {
            let resp = c
                .post(url)
                .bearer_auth(token)
                .json(&serde_json::json!({ "user_code": user_code }))
                .send()
                .await
                .unwrap();
            let status = resp.status();
            let body: Value = resp.json().await.unwrap();
            (status, body)
        }));
    }
    let mut approved = 0;
    let mut already = 0;
    for handle in handles {
        let (status, body) = handle.await.unwrap();
        assert_eq!(status, 200);
        match body["status"].as_str() {
            Some("approved") => approved += 1,
            Some("already_approved") => already += 1,
            other => panic!("unexpected approval status: {other:?} {body}"),
        }
    }
    assert_eq!(approved, 1, "only one approval may win");
    assert_eq!(already, 5, "other approvals must observe the first");

    // Approval records the user but mints and stores no token yet.
    let tokens_after_approve: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM api_tokens")
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert_eq!(tokens_after_approve, tokens_before);
    let stored: Option<String> =
        sqlx::query_scalar("SELECT token FROM device_codes WHERE device_code = ?1")
            .bind(&device_code)
            .fetch_one(&app.db)
            .await
            .unwrap();
    assert!(
        stored.is_none(),
        "no plaintext token may sit in device_codes"
    );

    // The first poll mints the single cli token and consumes the code.
    let polled = c
        .post(format!("{base}/auth/device/token"))
        .json(&serde_json::json!({ "device_code": device_code }))
        .send()
        .await
        .unwrap();
    assert_eq!(polled.status(), 200);
    let body: Value = polled.json().await.unwrap();
    let token = body["access_token"].as_str().unwrap().to_string();
    let tokens_after_poll: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM api_tokens")
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert_eq!(tokens_after_poll, tokens_before + 1);

    let me = c
        .get(format!("{base}/api/me"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(me.status(), 200);
    let again = c
        .post(format!("{base}/auth/device/token"))
        .json(&serde_json::json!({ "device_code": device_code }))
        .send()
        .await
        .unwrap();
    assert_eq!(again.status(), 404);
}

#[tokio::test]
async fn expiry_sweep_removes_expired_codes_and_sessions() {
    let app = common::spawn().await;

    // One live code and one expired code; the harness already has a live
    // session, so only the expired extras should be removed.
    let start: Value = reqwest::Client::new()
        .post(format!("http://{}/auth/device", app.addr))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let live_code = start["device_code"].as_str().unwrap();
    sqlx::query(
        "INSERT INTO device_codes (device_code, user_code, created_at, expires_at)
         VALUES ('expired-device', 'EXPD-0001', '2020-01-01T00:00:00Z', '2020-01-01T00:10:00Z')",
    )
    .execute(&app.db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO sessions (token_hash, user_id, created_at, expires_at)
         VALUES ('expired-session-hash', 1, '2020-01-01T00:00:00Z', '2020-01-31T00:00:00Z')",
    )
    .execute(&app.db)
    .await
    .unwrap();

    let (codes, sessions) = breadboard_server::device::sweep_expired(&app.db)
        .await
        .unwrap();
    assert_eq!((codes, sessions), (1, 1));

    let live: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM device_codes WHERE device_code = ?1")
        .bind(live_code)
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert_eq!(live, 1, "a live device code survives the sweep");
    let expired_codes: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM device_codes WHERE device_code = 'expired-device'",
    )
    .fetch_one(&app.db)
    .await
    .unwrap();
    assert_eq!(expired_codes, 0);
    let expired_sessions: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sessions WHERE token_hash = 'expired-session-hash'",
    )
    .fetch_one(&app.db)
    .await
    .unwrap();
    assert_eq!(expired_sessions, 0);
    let live_sessions: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sessions")
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert_eq!(live_sessions, 1, "the live harness session survives");

    assert_eq!(
        breadboard_server::device::sweep_expired(&app.db)
            .await
            .unwrap(),
        (0, 0),
        "a second sweep is a no-op"
    );
}

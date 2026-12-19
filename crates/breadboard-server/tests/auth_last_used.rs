//! Bearer token last_used is refreshed at most once per hour.

mod common;
use chrono::{Duration, Utc};
use common as tu;

#[tokio::test]
async fn bearer_last_used_is_throttled() {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let auth = format!("Bearer {}", app.token);

    let stored = |db: sqlx::SqlitePool| async move {
        sqlx::query_scalar::<_, Option<String>>(
            "SELECT last_used FROM api_tokens WHERE token_hash = ?1",
        )
        .bind(breadboard_server::auth::sha256_hex("test-token-abcdef"))
        .fetch_one(&db)
        .await
        .unwrap()
    };

    let initial = stored(app.db.clone()).await;
    assert!(initial.is_none(), "test token starts unused");

    let res = c
        .get(format!("{base}/api/projects"))
        .header("authorization", &auth)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let first = stored(app.db.clone()).await.expect("first use recorded");
    let first_ts = chrono::DateTime::parse_from_rfc3339(&first).unwrap();
    assert!(Utc::now() - first_ts.with_timezone(&Utc) < Duration::minutes(1));

    // A second request inside the throttle window leaves last_used untouched.
    let fresh = (Utc::now() - Duration::minutes(5)).to_rfc3339();
    sqlx::query("UPDATE api_tokens SET last_used = ?2 WHERE token_hash = ?1")
        .bind(breadboard_server::auth::sha256_hex("test-token-abcdef"))
        .bind(&fresh)
        .execute(&app.db)
        .await
        .unwrap();
    let res = c
        .get(format!("{base}/api/projects"))
        .header("authorization", &auth)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(
        stored(app.db.clone()).await.as_deref(),
        Some(fresh.as_str()),
        "fresh last_used must not be rewritten on every request"
    );

    // Once an hour has passed the next request refreshes it.
    let stale = (Utc::now() - Duration::hours(2)).to_rfc3339();
    sqlx::query("UPDATE api_tokens SET last_used = ?2 WHERE token_hash = ?1")
        .bind(breadboard_server::auth::sha256_hex("test-token-abcdef"))
        .bind(&stale)
        .execute(&app.db)
        .await
        .unwrap();
    let res = c
        .get(format!("{base}/api/projects"))
        .header("authorization", &auth)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let refreshed = stored(app.db.clone()).await.expect("stale token refreshed");
    assert!(refreshed > stale, "stale last_used should advance");
    let refreshed_ts = chrono::DateTime::parse_from_rfc3339(&refreshed).unwrap();
    assert!(Utc::now() - refreshed_ts.with_timezone(&Utc) < Duration::minutes(1));
}

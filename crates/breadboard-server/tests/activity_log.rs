//! Issue activity: bounded sync_log values and paginated timeline.

mod common;
use common as tu;
use serde_json::{json, Value};

async fn setup() -> (tu::TestApp, reqwest::Client, String, String, String) {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let auth = format!("Bearer {}", app.token);
    c.post(format!("{base}/api/projects"))
        .header("authorization", &auth)
        .json(&json!({ "key": "ACT", "name": "Activity" }))
        .send()
        .await
        .unwrap();
    let issue: Value = c
        .post(format!("{base}/api/issues"))
        .header("authorization", &auth)
        .json(&json!({ "title": "activity source", "project": "ACT" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let key = issue["key"].as_str().unwrap().to_string();
    (app, c, base, auth, key)
}

#[tokio::test]
async fn large_sync_log_values_keep_preview_and_hash() {
    let (app, c, base, auth, key) = setup().await;
    let small = "short body".to_string();
    let long_one = format!("first {}", "a".repeat(2000));
    let long_two = format!("second {}", "b".repeat(2000));

    for body in [&small, &long_one, &long_two] {
        let res = c
            .patch(format!("{base}/api/issues/{key}"))
            .header("authorization", &auth)
            .json(&json!({ "body": body }))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 200);
    }

    let activity: Value = c
        .get(format!("{base}/api/issues/{key}/activity"))
        .header("authorization", &auth)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let body_entries: Vec<&Value> = activity
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry["field"] == "body")
        .collect();
    assert_eq!(body_entries.len(), 3);

    assert_eq!(body_entries[0]["old_value"], "");
    assert_eq!(body_entries[0]["new_value"], small.as_str());

    let hash_one = breadboard_server::auth::sha256_hex(&long_one);
    let first_long = body_entries[1]["new_value"].as_str().unwrap();
    assert!(first_long.starts_with(&long_one[..1000]));
    assert!(first_long.contains(&format!("sha256:{hash_one}")));
    assert!(first_long.contains(&format!("{} chars", long_one.chars().count())));
    assert!(!first_long.contains(&long_one[..].chars().take(1001).collect::<String>()));
    assert_eq!(body_entries[1]["old_value"], small.as_str());

    let hash_two = breadboard_server::auth::sha256_hex(&long_two);
    assert!(body_entries[2]["old_value"]
        .as_str()
        .unwrap()
        .contains(&format!("sha256:{hash_one}")));
    assert!(body_entries[2]["new_value"]
        .as_str()
        .unwrap()
        .contains(&format!("sha256:{hash_two}")));

    // The stored rows themselves stay bounded, not just the API rendering.
    let max_len: i64 = sqlx::query_scalar(
        "SELECT MAX(MAX(LENGTH(old_value), LENGTH(new_value)))
           FROM sync_log WHERE issue_id = (SELECT id FROM issues WHERE key = ?1) AND field = 'body'",
    )
    .bind(&key)
    .fetch_one(&app.db)
    .await
    .unwrap();
    assert!(max_len < 1500, "stored audit value should be bounded, got {max_len}");
}

#[tokio::test]
async fn issue_activity_paginates_with_limit_and_offset() {
    let (app, c, base, auth, key) = setup().await;
    let issue_id: i64 = sqlx::query_scalar("SELECT id FROM issues WHERE key = ?1")
        .bind(&key)
        .fetch_one(&app.db)
        .await
        .unwrap();
    let mut tx = app.db.begin().await.unwrap();
    for n in 0..505 {
        sqlx::query(
            "INSERT INTO sync_log (issue_id, field, old_value, new_value, source, at)
             VALUES (?1, ?2, NULL, NULL, 'breadboard', ?3)",
        )
        .bind(issue_id)
        .bind(format!("batch-{n:04}"))
        .bind(format!("2026-01-01T00:00:{:02}.000000Z", n % 60))
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    tx.commit().await.unwrap();

    let total: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sync_log WHERE issue_id = ?1")
        .bind(issue_id)
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert!(total > 500);

    let default_page: Value = c
        .get(format!("{base}/api/issues/{key}/activity"))
        .header("authorization", &auth)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(default_page.as_array().unwrap().len(), 500, "default page caps at 500");

    let page: Value = c
        .get(format!("{base}/api/issues/{key}/activity?limit=10&offset=5"))
        .header("authorization", &auth)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let entries = page.as_array().unwrap();
    assert_eq!(entries.len(), 10);
    let expected: Vec<String> = sqlx::query_scalar(
        "SELECT field FROM sync_log WHERE issue_id = ?1 ORDER BY at, id LIMIT 10 OFFSET 5",
    )
    .bind(issue_id)
    .fetch_all(&app.db)
    .await
    .unwrap();
    let actual: Vec<&str> = entries
        .iter()
        .map(|entry| entry["field"].as_str().unwrap())
        .collect();
    assert_eq!(actual, expected);

    let tail_len = total - 500;
    let tail: Value = c
        .get(format!("{base}/api/issues/{key}/activity?limit=500&offset=500"))
        .header("authorization", &auth)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(tail.as_array().unwrap().len() as i64, tail_len);
}

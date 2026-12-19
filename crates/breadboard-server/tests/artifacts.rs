//! Typed issue artifacts: upload, immutability, listing, download and expiry.

mod common;
use base64::Engine as _;
use breadboard_server::artifacts;
use chrono::{Duration, Utc};
use common as tu;
use serde_json::{json, Value};

async fn setup() -> (tu::TestApp, reqwest::Client, String, String, String) {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let auth = format!("Bearer {}", app.token);
    c.post(format!("{base}/api/projects"))
        .header("authorization", &auth)
        .json(&json!({ "key": "BREAD", "name": "bread" }))
        .send()
        .await
        .unwrap();
    let issue: Value = c
        .post(format!("{base}/api/issues"))
        .header("authorization", &auth)
        .json(&json!({ "title": "evidence", "project": "BREAD" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let key = issue["key"].as_str().unwrap().to_string();
    (app, c, base, auth, key)
}

fn png_bytes() -> String {
    base64::engine::general_purpose::STANDARD.encode(b"\x89PNG\r\n\x1a\nfake image body")
}

#[tokio::test]
async fn upload_list_download_and_immutability() {
    let (app, c, base, auth, key) = setup().await;

    let created: Value = c
        .post(format!("{base}/api/issues/{key}/artifacts/base64"))
        .header("authorization", &auth)
        .json(&json!({
            "filename": "baseline.png",
            "mime": "image/png",
            "kind": "screenshot",
            "data_base64": png_bytes(),
            "agent_name": "doughy-rye",
            "session_id": "ses_artifact_test",
            "review_ref": "PR-7"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    assert_eq!(created["kind"], "screenshot");
    assert_eq!(created["uploader_agent"], "doughy-rye");
    assert_eq!(created["session_id"], "ses_artifact_test");
    assert_eq!(created["review_ref"], "PR-7");
    assert_eq!(created["mime"], "image/png");
    assert!(created["expires_at"].as_str().unwrap() > created["created_at"].as_str().unwrap());
    let id = created["id"].as_i64().unwrap();

    let listed: Vec<Value> = c
        .get(format!("{base}/api/issues/{key}/artifacts"))
        .header("authorization", &auth)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0]["id"], id);

    let download = c
        .get(format!("{base}/api/artifacts/{id}"))
        .header("authorization", &auth)
        .send()
        .await
        .unwrap();
    assert_eq!(download.status(), 200);
    assert_eq!(
        download.headers()["content-type"].to_str().unwrap(),
        "image/png"
    );
    assert_eq!(
        download.headers()["x-content-type-options"]
            .to_str()
            .unwrap(),
        "nosniff"
    );
    assert_eq!(
        download.headers()["content-disposition"].to_str().unwrap(),
        "inline"
    );

    // The row is immutable at the database level, not merely by API.
    let update = sqlx::query("UPDATE issue_artifacts SET kind = 'diff' WHERE id = ?1")
        .bind(id)
        .execute(&app.db)
        .await;
    assert!(
        update.is_err(),
        "artifact row update unexpectedly succeeded"
    );

    // An unknown comment id cannot be attached.
    let bad_comment = c
        .post(format!("{base}/api/issues/{key}/artifacts/base64"))
        .header("authorization", &auth)
        .json(&json!({
            "filename": "x.png",
            "mime": "image/png",
            "kind": "screenshot",
            "data_base64": png_bytes(),
            "comment_id": 999999
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_comment.status(), 400);

    // A screenshot must be a raster image. Text is refused.
    let bad_mime = c
        .post(format!("{base}/api/issues/{key}/artifacts/base64"))
        .header("authorization", &auth)
        .json(&json!({
            "filename": "x.txt",
            "mime": "text/plain",
            "kind": "screenshot",
            "data_base64": png_bytes()
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_mime.status(), 415);

    // SVG is not in the raster allowlist; it must never become an inline
    // same-origin document.
    let svg = base64::engine::general_purpose::STANDARD
        .encode(br#"<svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script></svg>"#);
    let bad_svg = c
        .post(format!("{base}/api/issues/{key}/artifacts/base64"))
        .header("authorization", &auth)
        .json(&json!({
            "filename": "x.svg",
            "mime": "image/svg+xml",
            "kind": "screenshot",
            "data_base64": svg
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_svg.status(), 415);
    assert!(
        bad_svg
            .text()
            .await
            .unwrap()
            .contains("png, jpeg, gif or webp"),
        "the rejection should name the raster allowlist"
    );
}

#[tokio::test]
async fn multipart_upload_records_human_uploader() {
    let (_app, c, base, auth, key) = setup().await;

    let boundary = "----bb160test";
    let mut body = String::new();
    body.push_str(&format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"kind\"\r\n\r\ndiff\r\n"
    ));
    body.push_str(&format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"change.patch\"\r\nContent-Type: text/x-diff\r\n\r\n--- a\n+++ b\n"
    ));
    body.push_str(&format!("\r\n--{boundary}--\r\n"));

    let created: Value = c
        .post(format!("{base}/api/issues/{key}/artifacts"))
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
    assert_eq!(created["kind"], "diff");
    assert_eq!(created["uploader_agent"], "human:tester");
    assert!(created["session_id"].is_null());

    // Missing kind is refused.
    let boundary = "----bb160test2";
    let body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"x.diff\"\r\nContent-Type: text/x-diff\r\n\r\nx\r\n--{boundary}--\r\n"
    );
    let missing = c
        .post(format!("{base}/api/issues/{key}/artifacts"))
        .header("authorization", &auth)
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(body)
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), 400);
}

/// Multipart artifacts stream through a spool file and download in chunks,
/// including payloads larger than one stream chunk.
#[tokio::test]
async fn multipart_large_artifact_downloads_intact() {
    let (_app, c, base, auth, key) = setup().await;
    let payload: Vec<u8> = (0..150_000).map(|i| (i % 251) as u8).collect();
    let boundary = "----bb332artifact";
    let mut body = Vec::new();
    body.extend_from_slice(
        format!("--{boundary}\r\nContent-Disposition: form-data; name=\"kind\"\r\n\r\nci-log\r\n")
            .as_bytes(),
    );
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"run.log\"\r\nContent-Type: text/plain\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(&payload);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

    let created: Value = c
        .post(format!("{base}/api/issues/{key}/artifacts"))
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
    assert_eq!(created["size"], payload.len() as i64);
    let id = created["id"].as_i64().unwrap();

    let downloaded = c
        .get(format!("{base}/api/artifacts/{id}"))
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

#[tokio::test]
async fn html_and_text_artifacts_download_as_attachments_with_nosniff() {
    let (_app, c, base, auth, key) = setup().await;
    let html =
        base64::engine::general_purpose::STANDARD.encode(b"<html><script>alert(1)</script></html>");

    let mut ids = Vec::new();
    for (kind, filename) in [("ci-log", "run.log"), ("other", "page.html")] {
        let created: Value = c
            .post(format!("{base}/api/issues/{key}/artifacts/base64"))
            .header("authorization", &auth)
            .json(&json!({
                "filename": filename,
                "mime": "text/html",
                "kind": kind,
                "data_base64": html
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        ids.push((kind, created["id"].as_i64().unwrap()));
    }

    for (kind, id) in ids {
        let response = c
            .get(format!("{base}/api/artifacts/{id}"))
            .header("authorization", &auth)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200, "{kind} download");
        let expected = if kind == "ci-log" {
            "text/plain"
        } else {
            "application/octet-stream"
        };
        assert_eq!(
            response.headers()["content-type"].to_str().unwrap(),
            expected,
            "{kind} must not be served as html"
        );
        assert_eq!(
            response.headers()["x-content-type-options"]
                .to_str()
                .unwrap(),
            "nosniff"
        );
        assert!(
            response.headers()["content-disposition"]
                .to_str()
                .unwrap()
                .starts_with("attachment"),
            "{kind} must download, not render inline"
        );
    }
}

#[tokio::test]
async fn expired_artifacts_are_hidden_gone_and_purged() {
    let (app, c, base, auth, key) = setup().await;
    let issue_id: i64 = sqlx::query_scalar("SELECT id FROM issues WHERE key = ?1")
        .bind(&key)
        .fetch_one(&app.db)
        .await
        .unwrap();

    let stored = "artifacts/expired-test.bin";
    let dir = app.state.config.uploads_dir().join("artifacts");
    std::fs::create_dir_all(&dir).unwrap();
    let path = app.state.config.uploads_dir().join(stored);
    std::fs::write(&path, b"old evidence").unwrap();

    let now = Utc::now();
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO issue_artifacts
            (issue_id, kind, filename, mime, size, path, uploader_agent, created_at, expires_at)
         VALUES (?1, 'other', 'old.bin', 'application/octet-stream', 12, ?2, 'human:tester', ?3, ?4)
         RETURNING id",
    )
    .bind(issue_id)
    .bind(stored)
    .bind(now - Duration::days(100))
    .bind(now - Duration::days(1))
    .fetch_one(&app.db)
    .await
    .unwrap();

    let listed: Vec<Value> = c
        .get(format!("{base}/api/issues/{key}/artifacts"))
        .header("authorization", &auth)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(listed.is_empty(), "expired artifact should not be listed");

    let download = c
        .get(format!("{base}/api/artifacts/{id}"))
        .header("authorization", &auth)
        .send()
        .await
        .unwrap();
    assert_eq!(download.status(), 410);

    let purged = artifacts::purge_expired(&app.state).await.unwrap();
    assert_eq!(purged, 1);
    assert!(!path.exists(), "expired artifact file should be removed");
    let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM issue_artifacts WHERE id = ?1")
        .bind(id)
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert_eq!(remaining, 0);
}

#[test]
fn limits_and_retention_are_explicit() {
    use breadboard_core::ArtifactKind;
    assert_eq!(
        artifacts::kind_limit(ArtifactKind::Screenshot),
        10 * 1024 * 1024
    );
    assert_eq!(artifacts::kind_limit(ArtifactKind::Diff), 25 * 1024 * 1024);
    assert_eq!(
        artifacts::kind_limit(ArtifactKind::CiLog),
        artifacts::MAX_ARTIFACT_BYTES
    );
    assert_eq!(artifacts::retention(ArtifactKind::CiLog).num_days(), 30);
    assert_eq!(
        artifacts::retention(ArtifactKind::Screenshot).num_days(),
        180
    );
    const {
        assert!(
            artifacts::MAX_BASE64_BODY_BYTES > artifacts::MAX_ARTIFACT_BYTES * 4 / 3 + 1024 * 1024
        );
    }
    assert!(artifacts::is_raster_mime("image/png"));
    assert!(artifacts::is_raster_mime("IMAGE/WEBP; charset=binary"));
    assert!(!artifacts::is_raster_mime("image/svg+xml"));
    assert!(!artifacts::is_raster_mime("text/html"));
}

/// BB-281 regression: download access must resolve through the owning issue,
/// not by passing issue_id where a project id belongs. The fixture forces
/// the ids to diverge the way production data does: the artifact's issue id
/// equals a second, foreign-owned project's id, while its real project is
/// the first one. The old code checked read access on that foreign project
/// and refused the rightful reader with 403.
#[tokio::test]
async fn download_resolves_access_through_the_owning_issue_not_a_project_id() {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let auth = format!("Bearer {}", app.token);

    // The tester's project is created first (smallest project id).
    let bread: Value = c
        .post(format!("{base}/api/projects"))
        .header("authorization", &auth)
        .json(&json!({ "key": "BREAD", "name": "bread" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bread_id = bread["id"].as_i64().unwrap();

    // A second user with a private project of their own, created second so
    // its project id is the next integer up.
    let outsider_id: i64 = sqlx::query_scalar(
        "INSERT INTO users (forgejo_id, login, display_name) VALUES (99, 'outsider', 'outsider') RETURNING id",
    )
    .fetch_one(&app.db)
    .await
    .unwrap();
    let outsider_token = "outsider-token-bb281";
    sqlx::query(
        "INSERT INTO api_tokens (user_id, name, token_hash, created_at, principal_kind)
         VALUES (?1, 'test', ?2, '2026-01-01T00:00:00Z', 'human')",
    )
    .bind(outsider_id)
    .bind(breadboard_server::auth::sha256_hex(outsider_token))
    .execute(&app.db)
    .await
    .unwrap();
    let outsider_auth = format!("Bearer {outsider_token}");
    let other: Value = c
        .post(format!("{base}/api/projects"))
        .header("authorization", &outsider_auth)
        .json(&json!({ "key": "OTHER", "name": "other" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let other_id = other["id"].as_i64().unwrap();
    assert_ne!(bread_id, other_id);

    // Two issues in BREAD. Fresh-database issue ids count up from 1 in
    // creation order, so the second issue's id lands on the outsider
    // project's id under the fixture's creation sequence. Assert the
    // divergence from the database itself instead of assuming it, and push
    // issue creation until it actually diverges if the sequence shifts.
    let mut target: Option<Value> = None;
    for n in 1..=8 {
        let issue: Value = c
            .post(format!("{base}/api/issues"))
            .header("authorization", &auth)
            .json(&json!({ "title": format!("issue {n}"), "project": "BREAD" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if issue["id"].as_i64() == Some(other_id) {
            target = Some(issue);
            break;
        }
    }
    let target = target.expect("an issue id equal to the foreign project id");
    let target_project: i64 = sqlx::query_scalar("SELECT project_id FROM issues WHERE id = ?1")
        .bind(target["id"].as_i64().unwrap())
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert_eq!(target_project, bread_id, "the issue really lives in BREAD");
    let key = target["key"].as_str().unwrap().to_string();

    let created: Value = c
        .post(format!("{base}/api/issues/{key}/artifacts/base64"))
        .header("authorization", &auth)
        .json(&json!({
            "filename": "shot.png",
            "mime": "image/png",
            "kind": "screenshot",
            "data_base64": png_bytes(),
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let artifact_id = created["id"].as_i64().unwrap();

    // The owning project's reader downloads fine, even though their issue
    // id names someone else's private project in the old lookup.
    let expected = base64::engine::general_purpose::STANDARD
        .decode(png_bytes())
        .unwrap();
    let download = c
        .get(format!("{base}/api/artifacts/{artifact_id}"))
        .header("authorization", &auth)
        .send()
        .await
        .unwrap();
    assert_eq!(download.status(), 200, "issue project owner downloads");
    assert_eq!(
        download.bytes().await.unwrap().as_ref(),
        expected.as_slice()
    );

    // The foreign project owner has no read on this issue and is refused.
    let refused = c
        .get(format!("{base}/api/artifacts/{artifact_id}"))
        .header("authorization", &outsider_auth)
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), 403, "unrelated principal refused");

    // An artifact whose issue no longer exists fails closed the same way:
    // a missing issue reads as no access, never as a pass.
    let tester_id: i64 = sqlx::query_scalar("SELECT id FROM users WHERE login = 'tester'")
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert!(
        !breadboard_server::access::can_read_issue(&app.db, tester_id, 999_999)
            .await
            .unwrap(),
        "missing issue reads as no access"
    );
}

//! Upload lifecycle: deleting rows/rooms/issues removes files, and the sweep
//! expires unattached chat uploads plus unreferenced files.

mod common;
use base64::Engine as _;
use breadboard_server::uploads;
use chrono::{Duration, Utc};
use common as tu;
use serde_json::{json, Value};
use std::time::{Duration as StdDuration, SystemTime};

fn b64(data: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(data)
}

async fn setup_issue(c: &reqwest::Client, base: &str, auth: &str) -> String {
    c.post(format!("{base}/api/projects"))
        .header("authorization", auth)
        .json(&json!({ "key": "UPL", "name": "Uploads" }))
        .send()
        .await
        .unwrap();
    let issue: Value = c
        .post(format!("{base}/api/issues"))
        .header("authorization", auth)
        .json(&json!({ "title": "upload cleanup", "project": "UPL" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let key = issue["key"].as_str().unwrap().to_string();
    key
}

#[tokio::test]
async fn deleting_issue_removes_artifact_files() {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let auth = format!("Bearer {}", app.token);
    let key = setup_issue(&c, &base, &auth).await;

    let artifact: Value = c
        .post(format!("{base}/api/issues/{key}/artifacts/base64"))
        .header("authorization", &auth)
        .json(&json!({
            "filename": "evidence.txt",
            "kind": "other",
            "data_base64": b64(b"artifact body")
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let artifact_id = artifact["id"].as_i64().unwrap();
    let stored: String = sqlx::query_scalar("SELECT path FROM issue_artifacts WHERE id = ?1")
        .bind(artifact_id)
        .fetch_one(&app.db)
        .await
        .unwrap();
    let file = app.state.config.uploads_dir().join(&stored);
    assert!(file.exists(), "uploaded artifact file exists before delete");

    let deleted = c
        .delete(format!("{base}/api/issues/{key}"))
        .header("authorization", &auth)
        .send()
        .await
        .unwrap();
    assert_eq!(deleted.status(), 204);
    assert!(!file.exists(), "issue deletion must remove artifact files");
}

#[tokio::test]
async fn deleting_chat_message_and_room_removes_upload_files() {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let auth = format!("Bearer {}", app.token);

    // Message deletion removes its attachment row and file.
    let upload: Value = c
        .post(format!("{base}/api/chat/uploads/base64"))
        .header("authorization", &auth)
        .json(&json!({ "filename": "note.txt", "data_base64": b64(b"note body") }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let upload_id = upload["id"].as_i64().unwrap();
    let stored: String = sqlx::query_scalar("SELECT path FROM chat_uploads WHERE id = ?1")
        .bind(upload_id)
        .fetch_one(&app.db)
        .await
        .unwrap();
    let file = app.state.config.uploads_dir().join(&stored);
    assert!(file.exists());
    let message: Value = c
        .post(format!("{base}/api/chat/messages"))
        .header("authorization", &auth)
        .json(&json!({ "body": "with attachment", "uploads": [upload_id] }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let message_id = message["id"].as_i64().unwrap();
    let deleted = c
        .delete(format!("{base}/api/chat/messages/{message_id}"))
        .header("authorization", &auth)
        .send()
        .await
        .unwrap();
    assert_eq!(deleted.status(), 204);
    assert!(!file.exists(), "message deletion must remove upload files");
    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM chat_uploads WHERE id = ?1")
        .bind(upload_id)
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert_eq!(rows, 0);

    // Room deletion removes attachments of every message in it.
    let room: Value = c
        .post(format!("{base}/api/chat/rooms"))
        .header("authorization", &auth)
        .json(&json!({ "name": "cleanup-room", "description": "temp" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let room_id = room["id"].as_i64().unwrap();
    let upload2: Value = c
        .post(format!("{base}/api/chat/uploads/base64"))
        .header("authorization", &auth)
        .json(&json!({ "filename": "room.txt", "data_base64": b64(b"room body") }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let upload2_id = upload2["id"].as_i64().unwrap();
    let stored2: String = sqlx::query_scalar("SELECT path FROM chat_uploads WHERE id = ?1")
        .bind(upload2_id)
        .fetch_one(&app.db)
        .await
        .unwrap();
    let file2 = app.state.config.uploads_dir().join(&stored2);
    c.post(format!("{base}/api/chat/messages"))
        .header("authorization", &auth)
        .json(&json!({
            "room": "cleanup-room",
            "body": "in room",
            "uploads": [upload2_id]
        }))
        .send()
        .await
        .unwrap();
    assert!(file2.exists());
    let deleted_room = c
        .delete(format!("{base}/api/chat/rooms/{room_id}"))
        .header("authorization", &auth)
        .send()
        .await
        .unwrap();
    assert_eq!(deleted_room.status(), 204);
    assert!(
        !file2.exists(),
        "room deletion must remove message upload files"
    );
}

#[tokio::test]
async fn sweep_expires_unattached_uploads_and_orphan_files() {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let auth = format!("Bearer {}", app.token);
    let key = setup_issue(&c, &base, &auth).await;

    // Old unattached draft vs fresh unattached draft.
    let old_upload: Value = c
        .post(format!("{base}/api/chat/uploads/base64"))
        .header("authorization", &auth)
        .json(&json!({ "filename": "old.txt", "data_base64": b64(b"old draft") }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let old_id = old_upload["id"].as_i64().unwrap();
    let old_path: String = sqlx::query_scalar("SELECT path FROM chat_uploads WHERE id = ?1")
        .bind(old_id)
        .fetch_one(&app.db)
        .await
        .unwrap();
    let old_file = app.state.config.uploads_dir().join(&old_path);
    sqlx::query("UPDATE chat_uploads SET created_at = ?2 WHERE id = ?1")
        .bind(old_id)
        .bind((Utc::now() - Duration::days(31)).to_rfc3339())
        .execute(&app.db)
        .await
        .unwrap();
    let fresh_upload: Value = c
        .post(format!("{base}/api/chat/uploads/base64"))
        .header("authorization", &auth)
        .json(&json!({ "filename": "fresh.txt", "data_base64": b64(b"fresh draft") }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let fresh_id = fresh_upload["id"].as_i64().unwrap();

    // Referenced artifact file that is old must survive orphan cleanup.
    let artifact: Value = c
        .post(format!("{base}/api/issues/{key}/artifacts/base64"))
        .header("authorization", &auth)
        .json(&json!({
            "filename": "keep.txt",
            "kind": "other",
            "data_base64": b64(b"keep me")
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let artifact_path: String =
        sqlx::query_scalar("SELECT path FROM issue_artifacts WHERE id = ?1")
            .bind(artifact["id"].as_i64().unwrap())
            .fetch_one(&app.db)
            .await
            .unwrap();
    let artifact_file = app.state.config.uploads_dir().join(&artifact_path);
    let old_time = SystemTime::now()
        .checked_sub(StdDuration::from_secs(48 * 3600))
        .unwrap();
    std::fs::File::options()
        .write(true)
        .open(&artifact_file)
        .unwrap()
        .set_modified(old_time)
        .unwrap();

    // Unreferenced files: one old, one fresh.
    let dir = app.state.config.uploads_dir();
    let orphan_old = dir.join("orphan-old.bin");
    std::fs::write(&orphan_old, b"orphan").unwrap();
    std::fs::File::options()
        .write(true)
        .open(&orphan_old)
        .unwrap()
        .set_modified(old_time)
        .unwrap();
    let orphan_fresh = dir.join("orphan-fresh.bin");
    std::fs::write(&orphan_fresh, b"fresh orphan").unwrap();
    let inflight_spool = dir.join(".upload-inflight.tmp");
    std::fs::write(&inflight_spool, b"in-flight spool").unwrap();

    let (expired, orphans) = uploads::sweep(&app.state).await.unwrap();
    assert_eq!(expired, 1);
    assert!(orphans >= 1);
    assert!(!old_file.exists(), "expired unattached upload file removed");
    let old_rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM chat_uploads WHERE id = ?1")
        .bind(old_id)
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert_eq!(old_rows, 0);
    let fresh_rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM chat_uploads WHERE id = ?1")
        .bind(fresh_id)
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert_eq!(fresh_rows, 1);
    assert!(!orphan_old.exists(), "old unreferenced file removed");
    assert!(
        orphan_fresh.exists(),
        "fresh unreferenced file kept during grace"
    );
    assert!(
        inflight_spool.exists(),
        "in-flight spool temp file younger than grace kept"
    );
    assert!(artifact_file.exists(), "referenced artifact file kept");
}

#[tokio::test]
async fn spooled_upload_failed_insert_cleans_up_final_and_temp_files() {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let auth = format!("Bearer {}", app.token);
    let key = setup_issue(&c, &base, &auth).await;

    // Force both insert paths to fail after the spooled file has been moved
    // into its final path, then assert neither final nor temp files remain.
    sqlx::query("DROP TABLE chat_uploads")
        .execute(&app.db)
        .await
        .unwrap();
    sqlx::query("DROP TABLE issue_artifacts")
        .execute(&app.db)
        .await
        .unwrap();

    let boundary = "----bb322spool";
    let chat_body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"spool.txt\"\r\nContent-Type: text/plain\r\n\r\nspooled chat\r\n--{boundary}--\r\n"
    );
    let chat = c
        .post(format!("{base}/api/chat/uploads"))
        .header("authorization", &auth)
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(chat_body)
        .send()
        .await
        .unwrap();
    assert_eq!(chat.status(), 500, "dropped table makes insert fail");

    let boundary = "----bb322artifact";
    let artifact_body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"kind\"\r\n\r\nother\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"spool.txt\"\r\nContent-Type: text/plain\r\n\r\nspooled artifact\r\n--{boundary}--\r\n"
    );
    let artifact = c
        .post(format!("{base}/api/issues/{key}/artifacts"))
        .header("authorization", &auth)
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(artifact_body)
        .send()
        .await
        .unwrap();
    assert_eq!(artifact.status(), 500, "dropped table makes insert fail");

    let dir = app.state.config.uploads_dir();
    let mut leftovers = Vec::new();
    let mut pending = vec![dir];
    while let Some(current) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
                pending.push(path);
            } else {
                leftovers.push(path.display().to_string());
            }
        }
    }
    assert!(
        leftovers.is_empty(),
        "failed spooled inserts must remove final and temp files: {leftovers:?}"
    );
}

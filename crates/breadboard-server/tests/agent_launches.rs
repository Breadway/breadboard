//! Agent launches (BB-156): a human operator launches an agent on a chosen
//! machine through its allowlisted runner. The server never runs shell, never
//! picks a machine itself, and records every attempt: failures fail closed
//! and show on the agent card with their reason.

mod common;

use std::sync::{Arc, Mutex};

use breadboard_server::auth::sha256_hex;
use breadboard_server::config::LaunchMachineConfig;
use chrono::Utc;
use common as tu;
use hmac::{Hmac, Mac};
use serde_json::{json, Value};
use sha2::Sha256;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

type HmacSha256 = Hmac<Sha256>;

/// A fake machine runner over raw TCP, like the approvals Gotify stub. The
/// response is reconfigurable so one server can play several failure modes.
struct FakeRunner {
    url: String,
    requests: Arc<Mutex<Vec<(String, String)>>>,
    response: Arc<Mutex<(u16, String)>>,
}

async fn start_fake_runner(status: u16, body: &str) -> FakeRunner {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let response = Arc::new(Mutex::new((status, body.to_string())));
    let sink = requests.clone();
    let reply = response.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let sink = sink.clone();
            let reply = reply.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                let mut content_length = 0usize;
                loop {
                    let Ok(n) = socket.read(&mut chunk).await else {
                        return;
                    };
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&buf);
                    if let Some((head, body)) = text.split_once("\r\n\r\n") {
                        if content_length == 0 {
                            content_length = head
                                .lines()
                                .find_map(|line| {
                                    line.strip_prefix("content-length:")
                                        .or_else(|| line.strip_prefix("Content-Length:"))
                                })
                                .and_then(|v| v.trim().parse().ok())
                                .unwrap_or(0);
                        }
                        if body.len() >= content_length {
                            sink.lock()
                                .unwrap()
                                .push((head.to_string(), body.to_string()));
                            break;
                        }
                    }
                }
                let (status, body) = reply.lock().unwrap().clone();
                let head = format!(
                    "HTTP/1.1 {status} Test\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                let _ = socket.write_all(format!("{head}{body}").as_bytes()).await;
            });
        }
    });
    FakeRunner {
        url: format!("http://{addr}"),
        requests,
        response,
    }
}

impl FakeRunner {
    fn set_response(&self, status: u16, body: &str) {
        *self.response.lock().unwrap() = (status, body.to_string());
    }

    fn captured(&self) -> Vec<(String, String)> {
        self.requests.lock().unwrap().clone()
    }
}

/// Spawn an app with one launch machine whose secret comes from the given env
/// var, and set that secret for this test.
async fn spawn_with_machine(
    machine: &str,
    url: &str,
    secret_env: &str,
    secret: Option<&str>,
) -> tu::TestApp {
    if let Some(secret) = secret {
        std::env::set_var(secret_env, secret);
    } else {
        std::env::remove_var(secret_env);
    }
    let url = url.to_string();
    let machine = machine.to_string();
    let secret_env = secret_env.to_string();
    tu::spawn_with_config(move |cfg| {
        cfg.launch.machines = vec![LaunchMachineConfig {
            name: machine,
            url,
            secret_env,
        }];
    })
    .await
}

fn base(app: &tu::TestApp) -> String {
    format!("http://{}", app.addr)
}

fn auth(app: &tu::TestApp) -> String {
    format!("Bearer {}", app.token)
}

async fn roster_entry(app: &tu::TestApp, name: &str) -> Value {
    let c = reqwest::Client::new();
    let roster: Value = c
        .get(format!("{}/api/agents/roster", base(app)))
        .header("authorization", auth(app))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    roster
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["agent_name"] == name)
        .cloned()
        .unwrap_or(Value::Null)
}

fn launch_body(name: &str, machine: &str) -> Value {
    json!({
        "agent_name": name,
        "machine": machine,
        "area": "breadboard web",
        "model": "test-model-1",
        "opening_prompt": "Start with BB-156",
        "persistent": true,
        "restart_policy": "on-failure",
    })
}

async fn post_launch(app: &tu::TestApp, body: &Value) -> (u16, Value) {
    let c = reqwest::Client::new();
    let res = c
        .post(format!("{}/api/agents/launch", base(app)))
        .header("authorization", auth(app))
        .json(body)
        .send()
        .await
        .unwrap();
    let status = res.status().as_u16();
    let value: Value = res.json().await.unwrap_or(Value::Null);
    (status, value)
}

/// Recompute the runner signature the way the runner does: HMAC over
/// `{timestamp}.{raw body}` using the exact bytes captured off the wire.
fn header_value(head: &str, name: &str) -> Option<String> {
    head.lines().find_map(|line| {
        let (k, v) = line.split_once(':')?;
        if k.trim().eq_ignore_ascii_case(name) {
            Some(v.trim().to_string())
        } else {
            None
        }
    })
}

fn sign(secret: &str, timestamp: &str, body: &[u8]) -> String {
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).expect("hmac accepts any key size");
    mac.update(timestamp.as_bytes());
    mac.update(b".");
    mac.update(body);
    hex::encode(mac.finalize().into_bytes())
}

#[tokio::test]
async fn happy_path_launches_signed_and_appears_on_roster() {
    let runner = start_fake_runner(200, r#"{"session_id":"ses_launched_1"}"#).await;
    let app = spawn_with_machine(
        "hermes-test",
        &runner.url,
        "BREADBOARD_TEST_LAUNCH_SECRET_HAPPY",
        Some("runner-secret-happy"),
    )
    .await;

    let (status, record) = post_launch(&app, &launch_body("crumb-launch", "hermes-test")).await;
    assert_eq!(status, 200, "record: {record}");
    assert_eq!(record["status"], "launched");
    assert_eq!(record["session_id"], "ses_launched_1");
    assert_eq!(record["agent_name"], "crumb-launch");
    assert_eq!(record["machine"], "hermes-test");

    // The runner received exactly one typed job at the contract path, no
    // shell anywhere in it, signed with the machine secret.
    let captured = runner.captured();
    assert_eq!(captured.len(), 1);
    let (head, raw_body) = &captured[0];
    let job: Value = serde_json::from_str(raw_body).unwrap();
    assert!(head.starts_with("POST /v1/launch"), "contract path: {head}");
    assert_eq!(job["agent_name"], "crumb-launch");
    assert_eq!(job["machine"], "hermes-test");
    assert_eq!(job["area"], "breadboard web");
    assert_eq!(job["model"], "test-model-1");
    assert_eq!(job["opening_prompt"], "Start with BB-156");
    assert_eq!(job["persistent"], true);
    assert_eq!(job["restart_policy"], "on-failure");
    assert_eq!(job["launch_id"], record["launch_id"]);
    let timestamp = header_value(head, "x-breadboard-timestamp").expect("timestamp header");
    let signature = header_value(head, "x-breadboard-signature").expect("signature header");
    assert_eq!(
        sign("runner-secret-happy", &timestamp, raw_body.as_bytes()),
        signature,
        "signature covers timestamp and the exact body bytes under the machine secret"
    );

    // The roster card carries machine, area, model and persistence, and the
    // persistent launch pinned the row against automatic prune.
    let entry = roster_entry(&app, "crumb-launch").await;
    assert_eq!(entry["launch_machine"], "hermes-test");
    assert_eq!(entry["host"], "hermes-test");
    assert_eq!(entry["launch_area"], "breadboard web");
    assert_eq!(entry["launch_model"], "test-model-1");
    assert_eq!(entry["persistent"], true);
    assert_eq!(entry["restart_policy"], "on-failure");
    assert_eq!(entry["launch_status"], "launched");
    assert_eq!(entry["session_id"], "ses_launched_1");
    assert_eq!(entry["pinned"], true);
}

#[tokio::test]
async fn agent_credential_cannot_launch() {
    let runner = start_fake_runner(200, r#"{"session_id":"ses_nope"}"#).await;
    let app = spawn_with_machine(
        "hermes-test",
        &runner.url,
        "BREADBOARD_TEST_LAUNCH_SECRET_AGENT",
        Some("runner-secret-agent"),
    )
    .await;
    // An agent-principal token for the same user (BB-258 pattern).
    let user_id: i64 = sqlx::query_scalar("SELECT id FROM users WHERE login = 'tester'")
        .fetch_one(&app.db)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO api_tokens (user_id, name, token_hash, created_at, principal_kind, principal_agent_name)
         VALUES (?1, 'agent-test', ?2, ?3, 'agent', ?4)",
    )
    .bind(user_id)
    .bind(sha256_hex("agent-launch-token"))
    .bind(Utc::now().to_rfc3339())
    .bind("crumb-launch")
    .execute(&app.db)
    .await
    .unwrap();

    let c = reqwest::Client::new();
    let res = c
        .post(format!("{}/api/agents/launch", base(&app)))
        .header("authorization", "Bearer agent-launch-token")
        .json(&launch_body("crumb-launch", "hermes-test"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 403);
    assert!(runner.captured().is_empty(), "runner never called");
    assert_eq!(
        roster_entry(&app, "crumb-launch").await,
        Value::Null,
        "refused before any launch row existed"
    );
}

#[tokio::test]
async fn unknown_machine_fails_closed_and_shows_on_card() {
    let app = tu::spawn().await;
    let (status, body) = post_launch(&app, &launch_body("crumb-nowhere", "nowhere")).await;
    assert_eq!(status, 409, "body: {body}");
    assert_eq!(body["launch"]["status"], "failed");
    let error = body["error"].as_str().unwrap();
    assert!(error.contains("not configured"), "error: {error}");

    let entry = roster_entry(&app, "crumb-nowhere").await;
    assert_eq!(entry["launch_status"], "failed");
    assert!(
        entry["launch_error"]
            .as_str()
            .unwrap()
            .contains("not configured"),
        "card carries the failure: {entry}"
    );
    assert_eq!(
        entry["abandoned"], false,
        "failure card is not hidden as abandoned"
    );
}

#[tokio::test]
async fn unreachable_runner_is_recorded_without_secrets() {
    // Bind then drop a listener to get a closed port on this host.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let closed = listener.local_addr().unwrap();
    drop(listener);
    let app = spawn_with_machine(
        "hermes-test",
        &format!("http://{closed}"),
        "BREADBOARD_TEST_LAUNCH_SECRET_DOWN",
        Some("runner-secret-down"),
    )
    .await;

    let (status, body) = post_launch(&app, &launch_body("crumb-down", "hermes-test")).await;
    assert_eq!(status, 502, "body: {body}");
    assert_eq!(body["launch"]["status"], "failed");
    let text = body.to_string();
    assert!(text.contains("unreachable"), "error: {text}");
    assert!(
        !text.contains("runner-secret-down"),
        "the machine secret never appears in launch evidence: {text}"
    );
    let entry = roster_entry(&app, "crumb-down").await;
    assert_eq!(entry["launch_status"], "failed");
}

#[tokio::test]
async fn runner_errors_and_missing_session_id_fail_with_reason() {
    let runner = start_fake_runner(
        503,
        r#"{"error":"launch command is not configured on this machine"}"#,
    )
    .await;
    let app = spawn_with_machine(
        "hermes-test",
        &runner.url,
        "BREADBOARD_TEST_LAUNCH_SECRET_ERR",
        Some("runner-secret-err"),
    )
    .await;

    let (status, body) = post_launch(&app, &launch_body("crumb-err", "hermes-test")).await;
    assert_eq!(status, 502, "body: {body}");
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("launch command is not configured"),
        "runner reason surfaces: {body}"
    );

    runner.set_response(200, r#"{}"#);
    let (status, body) = post_launch(&app, &launch_body("crumb-nosession", "hermes-test")).await;
    assert_eq!(status, 502, "body: {body}");
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("did not report a session id"),
        "missing session id is a failure, not a silent success: {body}"
    );
}

#[tokio::test]
async fn already_live_name_is_refused_without_calling_runner() {
    let runner = start_fake_runner(200, r#"{"session_id":"ses_second"}"#).await;
    let app = spawn_with_machine(
        "hermes-test",
        &runner.url,
        "BREADBOARD_TEST_LAUNCH_SECRET_LIVE",
        Some("runner-secret-live"),
    )
    .await;
    let c = reqwest::Client::new();
    c.post(format!("{}/api/agents/register", base(&app)))
        .header("authorization", auth(&app))
        .json(&json!({
            "agent_name": "crumb-live",
            "session_id": "ses_original",
            "host": "hestia",
        }))
        .send()
        .await
        .unwrap();

    let (status, body) = post_launch(&app, &launch_body("crumb-live", "hermes-test")).await;
    assert_eq!(status, 409, "body: {body}");
    assert!(
        body["error"].as_str().unwrap().contains("already live"),
        "error: {body}"
    );
    assert!(
        runner.captured().is_empty(),
        "no second session was started"
    );
    let entry = roster_entry(&app, "crumb-live").await;
    assert_eq!(
        entry["session_id"], "ses_original",
        "original holder untouched"
    );
}

#[tokio::test]
async fn in_flight_launch_for_same_name_blocks_a_second_attempt() {
    let runner = start_fake_runner(200, r#"{"session_id":"ses_late"}"#).await;
    let app = spawn_with_machine(
        "hermes-test",
        &runner.url,
        "BREADBOARD_TEST_LAUNCH_SECRET_FLIGHT",
        Some("runner-secret-flight"),
    )
    .await;
    let user_id: i64 = sqlx::query_scalar("SELECT id FROM users WHERE login = 'tester'")
        .fetch_one(&app.db)
        .await
        .unwrap();
    let now = Utc::now().to_rfc3339();
    sqlx::query(
        "INSERT INTO agent_launches
            (agent_name, machine, model, status, requested_by, requested_by_login, created_at, updated_at)
         VALUES ('crumb-flight', 'hermes-test', 'test-model-1', 'pending', ?1, 'tester', ?2, ?2)",
    )
    .bind(user_id)
    .bind(&now)
    .execute(&app.db)
    .await
    .unwrap();

    let (status, body) = post_launch(&app, &launch_body("crumb-flight", "hermes-test")).await;
    assert_eq!(status, 409, "body: {body}");
    assert!(
        body["error"].as_str().unwrap().contains("still in flight"),
        "error: {body}"
    );
    assert!(
        runner.captured().is_empty(),
        "the duplicate never reached the runner"
    );
}

#[tokio::test]
async fn validation_rejects_bad_shapes_without_a_row() {
    let app = spawn_with_machine(
        "hermes-test",
        "http://127.0.0.1:1",
        "BREADBOARD_TEST_LAUNCH_SECRET_VALID",
        Some("runner-secret-valid"),
    )
    .await;

    // Restart policy without persistent is a contradiction, refused up front.
    let mut body = launch_body("crumb-invalid", "hermes-test");
    body["persistent"] = json!(false);
    let (status, _) = post_launch(&app, &body).await;
    assert_eq!(status, 400);

    // Model is required by the form contract.
    let mut body = launch_body("crumb-invalid", "hermes-test");
    body["model"] = json!("  ");
    let (status, _) = post_launch(&app, &body).await;
    assert_eq!(status, 400);

    assert_eq!(
        roster_entry(&app, "crumb-invalid").await,
        Value::Null,
        "validation failures create no launch row and no card"
    );
}

#[tokio::test]
async fn machines_and_name_suggestions_serve_the_form() {
    let app = spawn_with_machine(
        "hermes-test",
        "http://127.0.0.1:1",
        "BREADBOARD_TEST_LAUNCH_SECRET_FORM",
        Some("runner-secret-form"),
    )
    .await;
    let machines: Value = reqwest::Client::new()
        .get(format!("{}/api/agents/launch-machines", base(&app)))
        .header("authorization", auth(&app))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let machines = machines.as_array().unwrap();
    assert_eq!(machines.len(), 1);
    assert_eq!(machines[0]["name"], "hermes-test");
    assert_eq!(machines[0]["available"], true);
    assert!(
        machines[0].get("url").is_none() && machines[0].get("secret").is_none(),
        "machine listing carries no URL or secret: {machines:?}"
    );

    // A known name is never suggested; suggestions stay curated and bounded.
    let c = reqwest::Client::new();
    c.post(format!("{}/api/agents/register", base(&app)))
        .header("authorization", auth(&app))
        .json(&json!({ "agent_name": "crumb-marshal", "session_id": "ses_form_suggest" }))
        .send()
        .await
        .unwrap();
    let names: Value = c
        .get(format!("{}/api/agents/launch-names", base(&app)))
        .header("authorization", auth(&app))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let names = names["names"].as_array().unwrap();
    assert!(
        !names.is_empty() && names.len() <= 8,
        "suggestions: {names:?}"
    );
    assert!(
        names.iter().all(|n| n.as_str() != Some("crumb-marshal")),
        "known name excluded from suggestions: {names:?}"
    );
}

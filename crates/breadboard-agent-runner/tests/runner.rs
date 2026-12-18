//! Runner contract over real HTTP: spawn the built binary with a configured
//! command template and drive signed jobs at it.

use std::process::{Child, Command, Stdio};
use std::time::Duration;

use chrono::Utc;
use hmac::{Hmac, Mac};
use serde_json::{json, Value};
use sha2::Sha256;

type HmacSha256 = Hmac<Sha256>;

const SECRET: &str = "runner-test-secret";

struct Runner {
    child: Child,
    base: String,
}

impl Drop for Runner {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

async fn start_runner(command: Option<&str>) -> Runner {
    let port = free_port();
    let bin = env!("CARGO_BIN_EXE_breadboard-agent-runner");
    let mut cmd = Command::new(bin);
    cmd.env("BREADBOARD_RUNNER_MACHINE", "hermes-test")
        .env("BREADBOARD_RUNNER_SECRET", SECRET)
        .env("BREADBOARD_RUNNER_BIND", format!("127.0.0.1:{port}"))
        .env_remove("BREADBOARD_RUNNER_COMMAND")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(command) = command {
        cmd.env("BREADBOARD_RUNNER_COMMAND", command);
    }
    let child = cmd.spawn().expect("runner binary starts");
    let base = format!("http://127.0.0.1:{port}");
    let runner = Runner { child, base };
    // Poll health until the listener is up (bounded, no long sleep loop).
    let client = reqwest::Client::new();
    for _ in 0..50 {
        if client
            .get(format!("{}/healthz", runner.base))
            .send()
            .await
            .is_ok()
        {
            return runner;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("runner did not come up on {}", runner.base);
}

fn sign(ts: i64, body: &[u8]) -> String {
    let mut mac = HmacSha256::new_from_slice(SECRET.as_bytes()).expect("hmac accepts any key size");
    mac.update(ts.to_string().as_bytes());
    mac.update(b".");
    mac.update(body);
    hex::encode(mac.finalize().into_bytes())
}

fn job() -> Value {
    json!({
        "launch_id": 7,
        "agent_name": "crumb-launch",
        "machine": "hermes-test",
        "area": "breadboard web",
        "model": "test-model-1",
        "opening_prompt": "Start with BB-156",
        "persistent": true,
        "restart_policy": "on-failure",
    })
}

async fn post_job(
    runner: &Runner,
    body: &[u8],
    ts: i64,
    signature: Option<String>,
) -> (u16, Value) {
    let client = reqwest::Client::new();
    let mut req = client
        .post(format!("{}/v1/launch", runner.base))
        .header("content-type", "application/json")
        .header("x-breadboard-timestamp", ts.to_string())
        .body(body.to_vec());
    if let Some(sig) = signature {
        req = req.header("x-breadboard-signature", sig);
    }
    let res = req.send().await.unwrap();
    let status = res.status().as_u16();
    let value: Value = res.json().await.unwrap_or(Value::Null);
    (status, value)
}

#[tokio::test]
async fn signed_job_runs_the_configured_command_and_reports_the_session() {
    // The template names no shell and no session: the runner substitutes the
    // agent name into its own configured command and parses the report back.
    let runner = start_runner(Some(
        r#"["printf","{\"session_id\":\"ses_{agent_name}\"}"]"#,
    ))
    .await;
    let body = serde_json::to_vec(&job()).unwrap();
    let ts = Utc::now().timestamp();
    let sig = sign(ts, &body);
    let (status, value) = post_job(&runner, &body, ts, Some(sig)).await;
    assert_eq!(status, 200, "value: {value}");
    assert_eq!(value["session_id"], "ses_crumb-launch");
    assert_eq!(value["machine"], "hermes-test");
    assert_eq!(value["launch_id"], 7);
}

#[tokio::test]
async fn unsigned_stale_and_wrong_machine_jobs_are_refused() {
    let runner = start_runner(Some(r#"["printf","{\"session_id\":\"ses_x2345678\"}"]"#)).await;
    let body = serde_json::to_vec(&job()).unwrap();
    let ts = Utc::now().timestamp();

    let (status, _) = post_job(&runner, &body, ts, None).await;
    assert_eq!(status, 401, "unsigned job refused");

    let (status, _) = post_job(&runner, &body, ts, Some("00".repeat(32))).await;
    assert_eq!(status, 401, "bad signature refused");

    let stale = ts - 3600;
    let (status, _) = post_job(&runner, &body, stale, Some(sign(stale, &body))).await;
    assert_eq!(status, 401, "stale timestamp refused even when signed");

    let mut wrong = job();
    wrong["machine"] = json!("aegis");
    let wrong_body = serde_json::to_vec(&wrong).unwrap();
    let (status, value) = post_job(&runner, &wrong_body, ts, Some(sign(ts, &wrong_body))).await;
    assert_eq!(status, 400, "wrong machine refused: {value}");
}

#[tokio::test]
async fn unknown_fields_are_refused_not_forwarded() {
    let runner = start_runner(Some(r#"["printf","ses_x2345678"]"#)).await;
    let mut body = job();
    body["command"] = json!("rm -rf /");
    let bytes = serde_json::to_vec(&body).unwrap();
    let ts = Utc::now().timestamp();
    let (status, _) = post_job(&runner, &bytes, ts, Some(sign(ts, &bytes))).await;
    assert_eq!(status, 400, "a job cannot smuggle a command field");
}

#[tokio::test]
async fn unconfigured_command_and_bad_command_exits_fail_with_reasons() {
    let body = serde_json::to_vec(&job()).unwrap();
    let ts = Utc::now().timestamp();
    let sig = sign(ts, &body);

    let runner = start_runner(None).await;
    let (status, value) = post_job(&runner, &body, ts, Some(sig.clone())).await;
    assert_eq!(status, 503, "no command configured: {value}");
    assert!(
        value["error"].as_str().unwrap().contains("not configured"),
        "reason: {value}"
    );

    let runner = start_runner(Some(r#"["false"]"#)).await;
    let (status, value) = post_job(&runner, &body, ts, Some(sig.clone())).await;
    assert_eq!(status, 502, "command exit failure: {value}");
    assert!(
        value["error"].as_str().unwrap().contains("exited"),
        "reason: {value}"
    );

    let runner = start_runner(Some(r#"["echo","hello"]"#)).await;
    let (status, value) = post_job(&runner, &body, ts, Some(sig)).await;
    assert_eq!(status, 502, "no session reported: {value}");
    assert!(
        value["error"]
            .as_str()
            .unwrap()
            .contains("did not report a session id"),
        "reason: {value}"
    );
}

//! `breadboard-agent-runner`: the small per-machine service behind agent
//! launching (BB-156).
//!
//! The breadboard server sends one typed, HMAC-signed job per launch. This
//! runner verifies the signature and the job shape, then runs exactly one
//! operator-configured command (an argv template from its own environment,
//! never from the request) with the job fields substituted in. Shell is
//! never involved: the server cannot name a program, a flag, or a string
//! beyond the typed fields, and the runner refuses everything else.
//!
//! Contract:
//!   * `POST /v1/launch` with headers `x-breadboard-timestamp` (unix seconds)
//!     and `x-breadboard-signature` (hex HMAC-SHA256 of `{timestamp}.{body}`
//!     under the shared machine secret). Timestamps outside a 300 second skew
//!     window are refused, so a captured job cannot be replayed later.
//!   * Body: `{ launch_id, agent_name, machine, area, model,
//!     opening_prompt, persistent, restart_policy }`. Unknown fields are
//!     refused, the machine must be this runner's own, and the field bounds
//!     match the server's.
//!   * Success answers `{ session_id, machine, launch_id }`. The command
//!     must print the started session id (a JSON object with `session_id`, or
//!     a lone `ses_...` token) and exit promptly; its stderr is never echoed
//!     back, because it may contain the opening prompt or other local detail.
//!   * `GET /healthz` answers `{ machine, ok }` for operator probing.
//!
//! Environment:
//!   * `BREADBOARD_RUNNER_MACHINE` (required): this runner's machine name.
//!   * `BREADBOARD_RUNNER_SECRET` (required): the HMAC secret shared with the
//!     server (the server reads its copy from the env var named by
//!     `[[launch.machines]] secret_env`).
//!   * `BREADBOARD_RUNNER_BIND` (required): `host:port` to listen on.
//!   * `BREADBOARD_RUNNER_COMMAND` (optional): JSON array argv template, e.g.
//!     `["opencode","run","--model","{model}","{prompt}"]`. Placeholders
//!     `{agent_name}`, `{machine}`, `{area}`, `{model}`, `{launch_id}` and
//!     `{prompt}` are replaced per argv token. Unset means every launch
//!     fails with a clear 503 until the operator configures it.
//!   * `BREADBOARD_RUNNER_TIMEOUT_SECS` (optional, default 120, clamp 1..3600).

use std::net::SocketAddr;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{bail, Context};
use axum::{
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::{get, post},
    Json, Router,
};
use chrono::Utc;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use subtle::ConstantTimeEq;
use tokio::process::Command;

type HmacSha256 = Hmac<Sha256>;

/// Accepted clock skew for a signed job, in seconds.
const MAX_SKEW_SECS: i64 = 300;
const MAX_AGENT_CHARS: usize = 64;
const MAX_MODEL_CHARS: usize = 128;
const MAX_AREA_CHARS: usize = 256;
const MAX_PROMPT_CHARS: usize = 8_000;

/// Runner configuration, from the environment. The command template is local
/// operator configuration: it is the whole point of the allowlist that the
/// server cannot influence it.
#[derive(Debug, Clone)]
pub struct RunnerConfig {
    machine: String,
    secret: String,
    command: Vec<String>,
    timeout: Duration,
}

impl RunnerConfig {
    pub fn from_env() -> anyhow::Result<Self> {
        let machine = env_required("BREADBOARD_RUNNER_MACHINE")?
            .trim()
            .to_ascii_lowercase();
        if machine.is_empty() {
            bail!("BREADBOARD_RUNNER_MACHINE must not be empty");
        }
        let secret = env_required("BREADBOARD_RUNNER_SECRET")?;
        if secret.trim().is_empty() {
            bail!("BREADBOARD_RUNNER_SECRET must not be empty");
        }
        let command = match std::env::var("BREADBOARD_RUNNER_COMMAND") {
            Ok(raw) if !raw.trim().is_empty() => {
                let parsed: Vec<String> = serde_json::from_str(&raw)
                    .context("BREADBOARD_RUNNER_COMMAND must be a JSON array of strings")?;
                if parsed.iter().any(|a| a.is_empty()) {
                    bail!("BREADBOARD_RUNNER_COMMAND entries must not be empty");
                }
                parsed
            }
            _ => Vec::new(),
        };
        let timeout_secs = std::env::var("BREADBOARD_RUNNER_TIMEOUT_SECS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(120)
            .clamp(1, 3600);
        Ok(Self {
            machine,
            secret,
            command,
            timeout: Duration::from_secs(timeout_secs),
        })
    }
}

fn env_required(name: &str) -> anyhow::Result<String> {
    std::env::var(name).with_context(|| format!("{name} must be set"))
}

/// The typed launch job from the server. Strict decoding is part of the
/// contract: a field the runner does not know is a refused job, not ignored
/// input on its way to a command line.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaunchJob {
    launch_id: i64,
    agent_name: String,
    machine: String,
    #[serde(default)]
    area: String,
    model: String,
    #[serde(default)]
    opening_prompt: String,
    #[serde(default)]
    persistent: bool,
    #[serde(default)]
    restart_policy: String,
}

impl LaunchJob {
    /// Validate bounds and cross-field rules. Returns a short reason for the
    /// server's launch row on failure. The prompt text itself is never put
    /// into a reason or a log line.
    fn validate(&self, config: &RunnerConfig) -> Result<(), String> {
        let name = self.agent_name.trim();
        if name.is_empty() || name.chars().count() > MAX_AGENT_CHARS {
            return Err("agent_name must be 1 to 64 chars".to_string());
        }
        if !self.machine.trim().eq_ignore_ascii_case(&config.machine) {
            return Err("job machine does not match this runner".to_string());
        }
        let model = self.model.trim();
        if model.is_empty() || model.chars().count() > MAX_MODEL_CHARS {
            return Err("model must be 1 to 128 chars".to_string());
        }
        if self.area.chars().count() > MAX_AREA_CHARS {
            return Err("area must be 256 chars or fewer".to_string());
        }
        if self.opening_prompt.chars().count() > MAX_PROMPT_CHARS {
            return Err("opening_prompt must be 8000 chars or fewer".to_string());
        }
        match normalized_restart_policy(&self.restart_policy) {
            None => return Err("restart_policy must be off, always or on-failure".to_string()),
            Some(policy) => {
                if !self.persistent && policy != "off" {
                    return Err("restart_policy requires persistent".to_string());
                }
            }
        }
        Ok(())
    }
}

fn normalized_restart_policy(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "" | "off" => Some("off"),
        "always" => Some("always"),
        "on-failure" => Some("on-failure"),
        _ => None,
    }
}

/// Substitute job fields into one argv token. The prompt goes last so braces
/// inside the prompt text are never rescanned as placeholders.
fn substitute(token: &str, job: &LaunchJob) -> String {
    token
        .replace("{agent_name}", job.agent_name.trim())
        .replace("{machine}", job.machine.trim())
        .replace("{area}", job.area.trim())
        .replace("{model}", job.model.trim())
        .replace("{launch_id}", &job.launch_id.to_string())
        .replace("{prompt}", job.opening_prompt.trim())
}

/// Verify the signature headers over the raw body bytes: timestamp inside
/// the skew window, then a constant-time HMAC comparison. The timestamp
/// header string is signed as sent, never a re-rendered integer.
fn verify_signature(headers: &HeaderMap, body: &[u8], secret: &str) -> bool {
    let (Some(timestamp), Some(signature)) = (
        headers
            .get("x-breadboard-timestamp")
            .and_then(|v| v.to_str().ok()),
        headers
            .get("x-breadboard-signature")
            .and_then(|v| v.to_str().ok()),
    ) else {
        return false;
    };
    let Ok(ts) = timestamp.trim().parse::<i64>() else {
        return false;
    };
    if (Utc::now().timestamp() - ts).abs() > MAX_SKEW_SECS {
        return false;
    }
    let Ok(given) = hex::decode(signature.trim()) else {
        return false;
    };
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).expect("hmac accepts any key size");
    mac.update(timestamp.trim().as_bytes());
    mac.update(b".");
    mac.update(body);
    let expected = mac.finalize().into_bytes();
    given.len() == expected.len() && bool::from(given.ct_eq(expected.as_slice()))
}

/// Extract the started session id from command output. Accepts a JSON object
/// with `session_id`, `sessionId` or `id` (top level, or one level nested
/// under `session`), else a lone `ses_...` token anywhere in the output.
fn parse_session_id(stdout: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(stdout);
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) {
        if let Some(id) = session_id_in(&value) {
            return Some(id);
        }
    }
    for token in text.split_whitespace() {
        let token = token.trim_matches(|c: char| {
            c == '"'
                || c == '\''
                || c == ','
                || c == '['
                || c == ']'
                || c == '('
                || c == ')'
                || c == '{'
                || c == '}'
        });
        if token.starts_with("ses_")
            && token.len() >= 8
            && token
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            return Some(token.to_string());
        }
    }
    None
}

fn session_id_in(value: &serde_json::Value) -> Option<String> {
    for key in ["session_id", "sessionId", "id"] {
        if let Some(s) = value.get(key).and_then(|v| v.as_str()) {
            let s = s.trim();
            if !s.is_empty() && s.chars().count() <= 128 {
                return Some(s.to_string());
            }
        }
    }
    value.get("session").and_then(session_id_in)
}

#[derive(Debug, Serialize)]
struct ErrorBody {
    error: String,
}

fn error_response(status: StatusCode, reason: impl Into<String>) -> (StatusCode, Json<ErrorBody>) {
    (
        status,
        Json(ErrorBody {
            error: reason.into(),
        }),
    )
}

async fn healthz(State(config): State<RunnerConfig>) -> Json<serde_json::Value> {
    Json(serde_json::json!({ "machine": config.machine, "ok": true }))
}

async fn launch(
    State(config): State<RunnerConfig>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<ErrorBody>)> {
    if !verify_signature(&headers, &body, &config.secret) {
        return Err(error_response(
            StatusCode::UNAUTHORIZED,
            "missing, stale or invalid signature",
        ));
    }
    let job: LaunchJob = serde_json::from_slice(&body).map_err(|_| {
        error_response(
            StatusCode::BAD_REQUEST,
            "job body is not a valid launch job",
        )
    })?;
    if let Err(reason) = job.validate(&config) {
        return Err(error_response(StatusCode::BAD_REQUEST, reason));
    }
    if config.command.is_empty() {
        return Err(error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "launch command is not configured on this machine",
        ));
    }

    let argv: Vec<String> = config.command.iter().map(|t| substitute(t, &job)).collect();
    let Some((program, args)) = argv.split_first() else {
        return Err(error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "launch command is not configured on this machine",
        ));
    };
    let child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let child = match child {
        Ok(c) => c,
        Err(e) => {
            // Program name and error kind only: argv may carry the prompt.
            tracing::warn!(program = %program, kind = ?e.kind(), "launch command could not start");
            return Err(error_response(
                StatusCode::BAD_GATEWAY,
                "launch command could not start",
            ));
        }
    };
    let output = match tokio::time::timeout(config.timeout, child.wait_with_output()).await {
        Ok(Ok(o)) => o,
        Ok(Err(e)) => {
            tracing::warn!(program = %program, kind = ?e.kind(), "launch command failed to run");
            return Err(error_response(
                StatusCode::BAD_GATEWAY,
                "launch command failed to run",
            ));
        }
        Err(_) => {
            // The command contract is start-and-exit: a candidate that runs
            // past the timeout is a broken template, not a launched session.
            return Err(error_response(
                StatusCode::GATEWAY_TIMEOUT,
                "launch command timed out",
            ));
        }
    };
    if !output.status.success() {
        let code = output
            .status
            .code()
            .map(|c| c.to_string())
            .unwrap_or_else(|| "signal".to_string());
        return Err(error_response(
            StatusCode::BAD_GATEWAY,
            format!("launch command exited with status {code}"),
        ));
    }
    let Some(session_id) = parse_session_id(&output.stdout) else {
        return Err(error_response(
            StatusCode::BAD_GATEWAY,
            "launch command did not report a session id",
        ));
    };
    tracing::info!(
        launch_id = job.launch_id,
        agent = %job.agent_name.trim(),
        machine = %config.machine,
        "agent launched"
    );
    Ok(Json(serde_json::json!({
        "session_id": session_id,
        "machine": config.machine,
        "launch_id": job.launch_id,
    })))
}

pub fn app(config: RunnerConfig) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .route("/v1/launch", post(launch))
        .with_state(config)
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();
    let config = RunnerConfig::from_env()?;
    let bind_raw = env_required("BREADBOARD_RUNNER_BIND")?;
    let addr: SocketAddr = bind_raw
        .trim()
        .parse()
        .with_context(|| format!("BREADBOARD_RUNNER_BIND is not a socket address: {bind_raw}"))?;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!(
        machine = %config.machine,
        addr = %listener.local_addr()?,
        command_configured = !config.command.is_empty(),
        "breadboard-agent-runner listening"
    );
    axum::serve(listener, app(config)).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job() -> LaunchJob {
        LaunchJob {
            launch_id: 7,
            agent_name: "crumb-launch".to_string(),
            machine: "hermes-test".to_string(),
            area: "breadboard web".to_string(),
            model: "test-model-1".to_string(),
            opening_prompt: "do {model} things".to_string(),
            persistent: true,
            restart_policy: "always".to_string(),
        }
    }

    fn headers(ts: &str, sig: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert("x-breadboard-timestamp", ts.parse().unwrap());
        h.insert("x-breadboard-signature", sig.parse().unwrap());
        h
    }

    fn sign(secret: &str, ts: &str, body: &[u8]) -> String {
        let mut mac =
            HmacSha256::new_from_slice(secret.as_bytes()).expect("hmac accepts any key size");
        mac.update(ts.as_bytes());
        mac.update(b".");
        mac.update(body);
        hex::encode(mac.finalize().into_bytes())
    }

    #[test]
    fn signature_round_trip_and_tamper_refusal() {
        let body = br#"{"launch_id":7}"#;
        let ts = Utc::now().timestamp().to_string();
        let sig = sign("secret", &ts, body);
        assert!(verify_signature(&headers(&ts, &sig), body, "secret"));
        assert!(!verify_signature(
            &headers(&ts, &sig),
            b"{\"launch_id\":8}",
            "secret"
        ));
        assert!(!verify_signature(&headers(&ts, &sig), body, "other-secret"));
        assert!(!verify_signature(&HeaderMap::new(), body, "secret"));
    }

    #[test]
    fn stale_timestamp_is_refused() {
        let body = br#"{"launch_id":7}"#;
        let ts = (Utc::now().timestamp() - MAX_SKEW_SECS - 1).to_string();
        let sig = sign("secret", &ts, body);
        assert!(!verify_signature(&headers(&ts, &sig), body, "secret"));
    }

    #[test]
    fn substitution_never_rescans_the_prompt() {
        let j = job();
        assert_eq!(substitute("{model}", &j), "test-model-1");
        assert_eq!(substitute("run {prompt}", &j), "run do {model} things");
        assert_eq!(
            substitute("{agent_name}@{machine}#{launch_id}", &j),
            "crumb-launch@hermes-test#7"
        );
    }

    #[test]
    fn session_id_parsing_covers_json_and_token_forms() {
        assert_eq!(
            parse_session_id(br#"{"session_id":"ses_abc12345"}"#).as_deref(),
            Some("ses_abc12345")
        );
        assert_eq!(
            parse_session_id(br#"{"session":{"id":"ses_nested1"}}"#).as_deref(),
            Some("ses_nested1")
        );
        assert_eq!(
            parse_session_id(b"started ses_token123 ok").as_deref(),
            Some("ses_token123")
        );
        assert_eq!(parse_session_id(b"nothing here"), None);
        assert_eq!(parse_session_id(br#"{"error":"x"}"#), None);
    }

    #[test]
    fn validation_refuses_machine_mismatch_and_policy_without_persistent() {
        let config = RunnerConfig {
            machine: "hermes-test".to_string(),
            secret: "secret".to_string(),
            command: Vec::new(),
            timeout: Duration::from_secs(5),
        };
        let mut j = job();
        assert!(j.validate(&config).is_ok());
        j.machine = "aegis".to_string();
        assert!(j.validate(&config).is_err());
        let mut j = job();
        j.persistent = false;
        assert!(j.validate(&config).is_err());
        let mut j = job();
        j.restart_policy = "sometimes".to_string();
        assert!(j.validate(&config).is_err());
    }
}

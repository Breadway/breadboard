//! Create and launch an agent on a chosen machine (BB-156).
//!
//! The server never executes shell and never picks a machine for the caller.
//! An operator submits a typed launch job; the server checks it against the
//! configured machines in `[[launch.machines]]`, sends it to that machine's
//! runner (`breadboard-agent-runner`) as an HMAC-signed POST, and records the
//! outcome in `agent_launches`. Every attempt past field validation gets a
//! row: a failure to reach the machine, a refused duplicate, or a runner
//! error lands on the agent card with its reason instead of only in a log.
//!
//! Fail closed everywhere: an unconfigured machine, a missing runner secret,
//! a live name, an in-flight launch for the same name, or a runner that does
//! not answer with a session id all fail the attempt. There is no fallback
//! to another machine and no claim is created by launching; the started
//! session still claims work under the normal exclusivity and budget rules.

use axum::{extract::State, http::StatusCode, response::IntoResponse, Json};
use chrono::Utc;
use hmac::{Hmac, Mac};
use serde::Serialize;
use sha2::Sha256;

use crate::{
    auth::AuthContext,
    config::LaunchMachineConfig,
    dto::{AgentLaunchMachine, AgentLaunchRecord, AgentLaunchRequest},
    error::{AppError, AppResult},
    names, store, AppState,
};

type HmacSha256 = Hmac<Sha256>;

const MAX_MACHINE_CHARS: usize = 64;
const MAX_MODEL_CHARS: usize = 128;
const MAX_AREA_CHARS: usize = 256;
const MAX_PROMPT_CHARS: usize = 8_000;
const MAX_SESSION_CHARS: usize = 128;
/// A pending row younger than this counts as an in-flight launch for the name.
const IN_FLIGHT_SECS: i64 = 180;
/// Runner error text kept in the launch row is bounded so a chatty runner
/// cannot fill the roster card (or the database) with its output.
const MAX_ERROR_CHARS: usize = 300;

/// Restart policy for a persistent agent, as stored and sent to the runner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RestartPolicy {
    Off,
    Always,
    OnFailure,
}

impl RestartPolicy {
    fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "off" => Some(Self::Off),
            "always" => Some(Self::Always),
            "on-failure" => Some(Self::OnFailure),
            _ => None,
        }
    }

    fn as_str(&self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Always => "always",
            Self::OnFailure => "on-failure",
        }
    }
}

/// The typed job sent to a machine runner. Field-for-field the runner's
/// contract: anything else the runner receives is refused by its own strict
/// decoding, and it executes only its locally configured command template.
#[derive(Debug, Clone, Serialize)]
struct LaunchJob {
    launch_id: i64,
    agent_name: String,
    machine: String,
    area: String,
    model: String,
    opening_prompt: String,
    persistent: bool,
    restart_policy: &'static str,
}

/// The result of one attempt: the stored record plus the HTTP status the
/// handler answers with. Failures are records, not errors, because the row
/// is the evidence the card shows.
pub struct LaunchOutcome {
    pub record: AgentLaunchRecord,
    pub http_status: u16,
}

/// Operator gate for every launch surface. Launching starts real sessions on
/// real machines, so it requires a human principal (BB-258: agent credentials
/// never suffice, whatever name the request presents) on the instance owner
/// account, matching the other operator-only surfaces.
async fn require_launch_operator(app: &AppState, auth: &AuthContext) -> AppResult<()> {
    auth.require_human()?;
    if !crate::auth::is_instance_owner(app, auth.user.id).await? {
        return Err(AppError::forbidden_msg(
            "launching agents is limited to the instance owner",
        ));
    }
    Ok(())
}

/// Sign a runner job: HMAC-SHA256 over `{timestamp}.{body}` with the machine
/// secret, hex encoded. The runner recomputes over the raw body bytes and
/// refuses timestamps outside its skew window, so a captured job cannot be
/// replayed later or pointed at another runner.
fn sign(secret: &str, timestamp: i64, body: &[u8]) -> String {
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).expect("hmac accepts any key size");
    mac.update(timestamp.to_string().as_bytes());
    mac.update(b".");
    mac.update(body);
    hex::encode(mac.finalize().into_bytes())
}

/// A short, non-sensitive classification of a reqwest failure. Never include
/// the URL or the raw error display: reqwest embeds the request URL in its
/// message, and the runner URL is deployment detail the card should not carry.
fn runner_error_class(error: &reqwest::Error) -> &'static str {
    if error.is_timeout() {
        "timeout"
    } else if error.is_connect() {
        "connect"
    } else if error.is_body() {
        "body"
    } else if error.is_decode() {
        "decode"
    } else {
        "request"
    }
}

/// Bound error text from a runner or a local check to one card-sized line.
fn bound_error(raw: &str) -> String {
    let one_line: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(MAX_ERROR_CHARS)
        .collect();
    one_line.trim().to_string()
}

/// Field validation. Failures here are plain 400s with no launch row: the
/// request never became an attempt. Everything after this point records a row.
struct ValidatedLaunch {
    agent_name: String,
    machine: String,
    area: String,
    model: String,
    opening_prompt: String,
    persistent: bool,
    restart_policy: RestartPolicy,
}

fn validate(req: &AgentLaunchRequest) -> AppResult<ValidatedLaunch> {
    let agent_name = names::normalize(&req.agent_name);
    store::validate_agent_name(&agent_name)?;

    let machine = req.machine.trim().to_ascii_lowercase();
    if machine.is_empty() {
        return Err(AppError::bad_request("machine must not be empty"));
    }
    if machine.chars().count() > MAX_MACHINE_CHARS {
        return Err(AppError::bad_request("machine must be 64 chars or fewer"));
    }

    let model = req.model.trim().to_string();
    if model.is_empty() {
        return Err(AppError::bad_request("model must not be empty"));
    }
    if model.chars().count() > MAX_MODEL_CHARS {
        return Err(AppError::bad_request("model must be 128 chars or fewer"));
    }

    let area = req.area.trim().to_string();
    if area.chars().count() > MAX_AREA_CHARS {
        return Err(AppError::bad_request("area must be 256 chars or fewer"));
    }

    let opening_prompt = req.opening_prompt.trim().to_string();
    if opening_prompt.chars().count() > MAX_PROMPT_CHARS {
        return Err(AppError::bad_request(
            "opening_prompt must be 8000 chars or fewer",
        ));
    }

    let restart_policy = RestartPolicy::parse(&req.restart_policy)
        .ok_or_else(|| AppError::bad_request("restart_policy must be off, always or on-failure"))?;
    if !req.persistent && restart_policy != RestartPolicy::Off {
        return Err(AppError::bad_request(
            "restart_policy requires persistent to be true",
        ));
    }

    Ok(ValidatedLaunch {
        agent_name,
        machine,
        area,
        model,
        opening_prompt,
        persistent: req.persistent,
        restart_policy,
    })
}

/// Record a failed attempt and package it for the handler. When the attempt
/// holds a launch_rate run slot (BB-164), the slot is finished as failed;
/// a rate refusal itself passes None because try_acquire already recorded
/// the skipped_cap or skipped_cooldown row. The slot is finished first
/// (BB-285): recording the failure can itself hit a store error, and the
/// run slot must reach a terminal state either way.
async fn fail(
    app: &AppState,
    launch_id: i64,
    reason: &str,
    http_status: u16,
    rate_run_id: Option<i64>,
) -> AppResult<LaunchOutcome> {
    let reason = bound_error(reason);
    if let Some(run_id) = rate_run_id {
        let _ = crate::automation::finish_run(&app.db, run_id, false, &reason).await;
    }
    let record = store::fail_agent_launch(&app.db, launch_id, &reason).await?;
    tracing::warn!(
        launch_id,
        agent = %record.agent_name,
        machine = %record.machine,
        "agent launch failed"
    );
    Ok(LaunchOutcome {
        record,
        http_status,
    })
}

/// Why the configured machine cannot be attempted, or None when it can. The
/// secret value itself is never named, only whether it is resolvable.
fn machine_blocker(machine: &LaunchMachineConfig) -> Option<String> {
    if machine.url.trim().is_empty() {
        return Some(format!(
            "machine {} has no runner URL configured on this server",
            machine.normalized_name()
        ));
    }
    if machine.secret().is_none() {
        let var = if machine.secret_env.trim().is_empty() {
            "its secret_env setting is empty".to_string()
        } else {
            format!("secret env var {} is not set", machine.secret_env.trim())
        };
        return Some(format!(
            "machine {} is not launchable: {var}",
            machine.normalized_name()
        ));
    }
    None
}

/// POST the signed job to the machine runner and return the session id it
/// reports. Any other outcome is a short reason string, secret-free.
async fn call_runner(
    app: &AppState,
    machine: &LaunchMachineConfig,
    secret: &str,
    job: &LaunchJob,
) -> Result<String, String> {
    let body = serde_json::to_vec(job).expect("launch job serializes");
    let timestamp = Utc::now().timestamp();
    let signature = sign(secret, timestamp, &body);
    let url = format!("{}/v1/launch", machine.url.trim().trim_end_matches('/'));
    let response = app
        .http
        .post(&url)
        .timeout(app.config.launch.timeout())
        .header("content-type", "application/json")
        .header("x-breadboard-timestamp", timestamp.to_string())
        .header("x-breadboard-signature", signature)
        .body(body)
        .send()
        .await;
    let mut response = match response {
        Ok(r) => r,
        Err(e) => {
            return Err(format!(
                "runner on machine {} unreachable ({})",
                job.machine,
                runner_error_class(&e)
            ));
        }
    };
    let status = response.status();
    let mut bytes = Vec::new();
    while let Ok(Some(chunk)) = response.chunk().await {
        if bytes.len() + chunk.len() > 16 * 1024 {
            bytes.extend_from_slice(&chunk[..(16usize * 1024).saturating_sub(bytes.len())]);
            break;
        }
        bytes.extend_from_slice(&chunk);
    }
    if !status.is_success() {
        let runner_error = serde_json::from_slice::<serde_json::Value>(&bytes)
            .ok()
            .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_string))
            .map(|e| bound_error(&e))
            .filter(|e| !e.is_empty());
        return Err(runner_error.unwrap_or_else(|| {
            format!(
                "runner on machine {} returned HTTP {}",
                job.machine,
                status.as_u16()
            )
        }));
    }
    let session_id = serde_json::from_slice::<serde_json::Value>(&bytes)
        .ok()
        .and_then(|v| {
            v.get("session_id")
                .and_then(|s| s.as_str())
                .map(str::to_string)
        })
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && s.chars().count() <= MAX_SESSION_CHARS);
    session_id.ok_or_else(|| {
        format!(
            "runner on machine {} did not report a session id",
            job.machine
        )
    })
}

/// Attempt one launch end to end. Validation failures are errors; every
/// attempt past validation is a recorded outcome, launched or failed.
pub async fn launch_agent(
    app: &AppState,
    user_id: i64,
    login: &str,
    req: &AgentLaunchRequest,
) -> AppResult<LaunchOutcome> {
    let want = validate(req)?;

    // Rate gate (BB-164): claim a launch_rate slot before recording the
    // attempt. Disabled falls through with no run id and no rows written,
    // exactly the pre-gate path. A cap or cooldown refusal is already
    // recorded by the gate; the attempt itself is still recorded as a
    // failed launch row (the same failure path every other refusal uses)
    // and the runner is never called.
    let outcome = crate::automation::try_acquire(
        &app.db,
        "launch_rate",
        &format!("launch {} on {}", want.agent_name, want.machine),
        None,
    )
    .await?;
    let (rate_run_id, rate_refusal) = match outcome.decision {
        crate::automation::AcquireDecision::Disabled => (None, None),
        crate::automation::AcquireDecision::Allowed => (outcome.run_id, None),
        crate::automation::AcquireDecision::CapReached => (
            None,
            Some("launch rate limit reached for today; launch refused and the runner was not called (see automation runs)"),
        ),
        crate::automation::AcquireDecision::Cooldown => (
            None,
            Some("launch rate cooldown is active; launch refused and the runner was not called (see automation runs)"),
        ),
    };

    let record = match store::insert_agent_launch(
        &app.db,
        user_id,
        login,
        &want.agent_name,
        &want.machine,
        &want.area,
        &want.model,
        &want.opening_prompt,
        want.persistent,
        want.restart_policy.as_str(),
    )
    .await
    {
        Ok(record) => record,
        Err(e) => {
            if let Some(run_id) = rate_run_id {
                let _ = crate::automation::finish_run(
                    &app.db,
                    run_id,
                    false,
                    "launch row could not be recorded",
                )
                .await;
            }
            return Err(e);
        }
    };
    let launch_id = record.launch_id;
    if let Some(reason) = rate_refusal {
        return fail(app, launch_id, reason, StatusCode::CONFLICT.as_u16(), None).await;
    }

    // Everything past the insert runs through `attempt_launch` so a store
    // error returned with `?` from any step after the rate slot was acquired
    // still finishes the slot as failed instead of stranding it in started
    // (BB-285). The finish is best effort and terminal-only: outcomes that
    // already finished the slot keep their recorded result.
    let attempt = attempt_launch(app, user_id, &record, launch_id, &want, rate_run_id).await;
    match attempt {
        Ok(outcome) => Ok(outcome),
        Err(e) => {
            if let Some(run_id) = rate_run_id {
                let _ = crate::automation::finish_run(
                    &app.db,
                    run_id,
                    false,
                    "launch attempt could not be recorded",
                )
                .await;
            }
            Err(e)
        }
    }
}

/// One launch attempt past the insert: pending and live-name checks, the
/// runner call, and completion recording. Outcomes are recorded through
/// `fail` (which finishes the rate slot first) or finished here on success;
/// store errors propagate to `launch_agent`, which finishes the slot.
async fn attempt_launch(
    app: &AppState,
    user_id: i64,
    record: &AgentLaunchRecord,
    launch_id: i64,
    want: &ValidatedLaunch,
    rate_run_id: Option<i64>,
) -> AppResult<LaunchOutcome> {
    // An older pending attempt for the same name wins: this one never calls
    // the runner, so two operators racing the same name start at most one
    // session.
    if let Some(pending) =
        store::pending_agent_launch(&app.db, &want.agent_name, IN_FLIGHT_SECS).await?
    {
        if pending.launch_id < launch_id {
            return fail(
                app,
                launch_id,
                &format!(
                    "another launch (#{} on {}) for this agent is still in flight",
                    pending.launch_id, pending.machine
                ),
                StatusCode::CONFLICT.as_u16(),
                rate_run_id,
            )
            .await;
        }
    }

    if store::agent_name_is_live(&app.db, &want.agent_name).await? {
        return fail(
            app,
            launch_id,
            "agent name is already live on a session; not launched again",
            StatusCode::CONFLICT.as_u16(),
            rate_run_id,
        )
        .await;
    }

    let Some(machine) = app.config.launch.machine(&want.machine) else {
        return fail(
            app,
            launch_id,
            &format!("machine {} is not configured on this server", want.machine),
            StatusCode::CONFLICT.as_u16(),
            rate_run_id,
        )
        .await;
    };
    if let Some(blocker) = machine_blocker(machine) {
        return fail(
            app,
            launch_id,
            &blocker,
            StatusCode::CONFLICT.as_u16(),
            rate_run_id,
        )
        .await;
    }
    let secret = machine.secret().expect("machine_blocker proved a secret");

    let job = LaunchJob {
        launch_id,
        agent_name: want.agent_name.clone(),
        machine: want.machine.clone(),
        area: want.area.clone(),
        model: want.model.clone(),
        opening_prompt: want.opening_prompt.clone(),
        persistent: want.persistent,
        restart_policy: want.restart_policy.as_str(),
    };
    let session_id = match call_runner(app, machine, &secret, &job).await {
        Ok(id) => id,
        Err(reason) => {
            return fail(
                app,
                launch_id,
                &reason,
                StatusCode::BAD_GATEWAY.as_u16(),
                rate_run_id,
            )
            .await;
        }
    };

    match store::complete_agent_launch(&app.db, user_id, record, &session_id, want.persistent)
        .await?
    {
        true => {
            if let Some(run_id) = rate_run_id {
                let _ = crate::automation::finish_run(&app.db, run_id, true, "launched").await;
            }
            let record = store::agent_launch_by_id(&app.db, launch_id).await?;
            tracing::info!(
                launch_id,
                agent = %record.agent_name,
                machine = %record.machine,
                "agent launched"
            );
            Ok(LaunchOutcome {
                record,
                http_status: StatusCode::OK.as_u16(),
            })
        }
        false => {
            fail(
                app,
                launch_id,
                "agent name was taken by a live session during launch",
                StatusCode::CONFLICT.as_u16(),
                rate_run_id,
            )
            .await
        }
    }
}


/// `POST /api/agents/launch`: create and launch an agent on a chosen machine.
/// A launched attempt answers 200 with the record; a recorded failure answers
/// 409 (refused before the runner call: unconfigured machine, live name,
/// in-flight duplicate, launch rate limit) or 502 (the runner call itself
/// failed), always with
/// `{ error, launch }` so the form shows the same reason the card records.
pub async fn launch_handler(
    State(app): State<AppState>,
    auth: AuthContext,
    Json(body): Json<AgentLaunchRequest>,
) -> AppResult<axum::response::Response> {
    require_launch_operator(&app, &auth).await?;
    let outcome = launch_agent(&app, auth.user.id, &auth.user.login, &body).await?;
    let status =
        StatusCode::from_u16(outcome.http_status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    if outcome.record.status == "launched" {
        Ok((status, Json(outcome.record)).into_response())
    } else {
        let error = outcome
            .record
            .error
            .clone()
            .unwrap_or_else(|| "launch failed".to_string());
        Ok((
            status,
            Json(serde_json::json!({ "error": error, "launch": outcome.record })),
        )
            .into_response())
    }
}

/// `GET /api/agents/launch-machines`: the configured machines for the form.
/// Names and availability only; URLs and secrets never leave the server.
pub async fn machines_handler(
    State(app): State<AppState>,
    auth: AuthContext,
) -> AppResult<Json<Vec<AgentLaunchMachine>>> {
    require_launch_operator(&app, &auth).await?;
    Ok(Json(
        app.config
            .launch
            .machines
            .iter()
            .filter(|m| !m.normalized_name().is_empty())
            .map(|m| AgentLaunchMachine {
                name: m.normalized_name(),
                available: m.available(),
            })
            .collect(),
    ))
}

/// `GET /api/agents/launch-names`: free curated names for the form's name
/// picker. Custom names are validated by the launch itself.
pub async fn names_handler(
    State(app): State<AppState>,
    auth: AuthContext,
) -> AppResult<Json<serde_json::Value>> {
    require_launch_operator(&app, &auth).await?;
    let known = store::known_agent_names(&app.db).await?;
    Ok(Json(serde_json::json!({
        "names": names::pick_names(&known, 8),
    })))
}

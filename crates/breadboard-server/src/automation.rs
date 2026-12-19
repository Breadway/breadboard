//! Configurable automation (BB-164): trigger settings, run accounting and
//! the gates the server-side automations check before firing.
//!
//! The rule the whole module exists for: every trigger ships disabled, and a
//! disabled trigger writes no run rows and fires nothing, so the defaults
//! burn no quota on their own. Enabling a trigger makes its runs pass
//! through [`try_acquire`], which enforces the daily cap and the cooldown
//! and records every outcome in `automation_runs`: an acquired run, a
//! failure, or a visible `skipped_cap` / `skipped_cooldown` refusal. A cap
//! stops the automation; it never retries around the limit.
//!
//! Two triggers already exist as pre-automation behaviour (the PR-merge
//! status cascade in sync, and stale-claim reaping in roster maintenance).
//! Their settings default to disabled, which means the legacy behaviour
//! continues unchanged; enabling verification / gated reaping switches the
//! gated path on. The remaining triggers (CI failure cards, the nightly
//! sweep, dispatch and launch rate limits) expose settings plus the
//! acquire/finish accounting API now; their enforcement points land with
//! the features they govern (see the BB-164 card notes).

use axum::{
    extract::{Path, Query, State},
    Json,
};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use sqlx::{FromRow, SqlitePool};

use crate::{
    auth::{AuthContext, AuthUser, PrincipalKind},
    dto::{
        AutomationAcquireRequest, AutomationAcquireResponse, AutomationFinishRequest,
        AutomationRunRecord, AutomationSetting, AutomationSettingsUpdate,
    },
    error::{AppError, AppResult},
    AppState,
};

fn now_rfc3339() -> String {
    crate::timestamps::now()
}

fn parse_ts(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s)
        .map(|d| d.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now())
}

/// One automation trigger and its factory defaults. Single source of truth
/// for keys, labels and defaults; the settings rows are seeded from here.
#[derive(Debug, Clone, Copy)]
pub struct TriggerDef {
    pub key: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    pub cooldown_mins: i64,
    pub max_runs_per_day: i64,
}

pub const TRIGGERS: &[TriggerDef] = &[
    TriggerDef {
        key: "ci_failure",
        label: "CI failure creates a card",
        description:
            "When CI fails on a bread repo, create an issue card for it and dispatch it to the owning agent named in Owner (subject to this cap and cooldown; see BB-282).",
        cooldown_mins: 60,
        max_runs_per_day: 20,
    },
    TriggerDef {
        key: "pr_merged_verify",
        label: "PR merged verifies its issue",
        description:
            "On merge, verify before completing: a target with the verify-before-done label, other still-open linked PRs, a reached cap or a cooldown all hold it in review instead of the plain merge-to-done inference. Off keeps the current inference unchanged.",
        cooldown_mins: 0,
        max_runs_per_day: 0,
    },
    TriggerDef {
        key: "stale_claim",
        label: "Stale claim reaping gate",
        description:
            "When on, each roster maintenance pass claims a run slot before reaping stale claims (threshold stays agents.claim_reap_after_hours); a reached cap or cooldown skips that pass and says so in the run log. Off keeps the current reaping behaviour unchanged.",
        cooldown_mins: 60,
        max_runs_per_day: 24,
    },
    TriggerDef {
        key: "nightly_sweep",
        label: "Nightly sweep (external scheduler)",
        description:
            "In-server timer (automation.sweep_interval_mins) schedules one sweep card per area (the owning agent's launch areas) and dispatches it to Owner, each run subject to this cap and cooldown (BB-283).",
        cooldown_mins: 0,
        max_runs_per_day: 2,
    },
    TriggerDef {
        key: "dispatch_rate",
        label: "Dispatch rate limit",
        description:
            "Caps dispatches per day (and optionally spaces them by the cooldown) so a loop cannot enqueue endless work. Enforced by the dispatch path: a refused acquire fails the dispatch closed with the refusal recorded.",
        cooldown_mins: 0,
        max_runs_per_day: 0,
    },
    TriggerDef {
        key: "launch_rate",
        label: "Launch rate limit",
        description:
            "Caps agent launches per day (and optionally spaces them by the cooldown) so a loop cannot spawn endless sessions. Enforced by the launch path: a refused acquire fails the launch closed with the reason on the launch record.",
        cooldown_mins: 0,
        max_runs_per_day: 0,
    },
];

pub fn trigger_def(key: &str) -> Option<&'static TriggerDef> {
    TRIGGERS.iter().find(|d| d.key == key)
}

#[derive(Debug, Clone, FromRow)]
struct SettingRow {
    key: String,
    enabled: i64,
    owner: String,
    cooldown_mins: i64,
    max_runs_per_day: i64,
    updated_at: String,
}

/// Seed any missing trigger rows at factory defaults (disabled). Idempotent
/// and cheap enough to run on every settings read.
pub async fn ensure_rows(db: &SqlitePool) -> AppResult<()> {
    let ts = now_rfc3339();
    for def in TRIGGERS {
        sqlx::query(
            "INSERT OR IGNORE INTO automation_settings
                (key, enabled, owner, cooldown_mins, max_runs_per_day, updated_at)
             VALUES (?1, 0, '', ?2, ?3, ?4)",
        )
        .bind(def.key)
        .bind(def.cooldown_mins)
        .bind(def.max_runs_per_day)
        .bind(&ts)
        .execute(db)
        .await?;
    }
    Ok(())
}

async fn row_for(db: &SqlitePool, key: &str) -> AppResult<SettingRow> {
    ensure_rows(db).await?;
    let row: SettingRow = sqlx::query_as(
        "SELECT key, enabled, owner, cooldown_mins, max_runs_per_day, updated_at
           FROM automation_settings WHERE key = ?1",
    )
    .bind(key)
    .fetch_one(db)
    .await?;
    Ok(row)
}

/// Runs acquired (started, ran or failed) since UTC midnight, for cap math.
async fn runs_today(conn: &mut sqlx::SqliteConnection, key: &str) -> AppResult<i64> {
    let day_start = crate::timestamps::format(
        Utc::now()
            .date_naive()
            .and_hms_opt(0, 0, 0)
            .map(|d| d.and_utc())
            .unwrap_or_else(Utc::now),
    );
    let n: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM automation_runs
          WHERE trigger_key = ?1 AND status IN ('started', 'ran', 'failed')
            AND julianday(created_at) >= julianday(?2)",
    )
    .bind(key)
    .bind(&day_start)
    .fetch_one(&mut *conn)
    .await?;
    Ok(n)
}

async fn last_run_at(conn: &mut sqlx::SqliteConnection, key: &str) -> AppResult<Option<String>> {
    let last: Option<String> = sqlx::query_scalar(
        "SELECT MAX(created_at) FROM automation_runs
          WHERE trigger_key = ?1 AND status IN ('started', 'ran', 'failed')",
    )
    .bind(key)
    .fetch_one(&mut *conn)
    .await?;
    Ok(last)
}

fn to_setting(row: SettingRow, runs_today: i64, last_run_at: Option<String>) -> AutomationSetting {
    let def = trigger_def(&row.key);
    AutomationSetting {
        key: row.key.clone(),
        label: def
            .map(|d| d.label.to_string())
            .unwrap_or_else(|| row.key.clone()),
        description: def.map(|d| d.description.to_string()).unwrap_or_default(),
        enabled: row.enabled != 0,
        owner: row.owner,
        cooldown_mins: row.cooldown_mins,
        max_runs_per_day: row.max_runs_per_day,
        runs_today,
        last_run_at: last_run_at.map(|s| parse_ts(&s)),
        updated_at: parse_ts(&row.updated_at),
    }
}

/// Effective settings for every trigger, with today's run counts.
pub async fn all_settings(db: &SqlitePool) -> AppResult<Vec<AutomationSetting>> {
    ensure_rows(db).await?;
    let rows: Vec<SettingRow> = sqlx::query_as(
        "SELECT key, enabled, owner, cooldown_mins, max_runs_per_day, updated_at
           FROM automation_settings ORDER BY key ASC",
    )
    .fetch_all(db)
    .await?;
    let mut conn = db.acquire().await?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let today = runs_today(&mut conn, &row.key).await?;
        let last = last_run_at(&mut conn, &row.key).await?;
        out.push(to_setting(row, today, last));
    }
    Ok(out)
}

/// Effective setting for one trigger (factory defaults if unseeded).
pub async fn setting_for(db: &SqlitePool, key: &str) -> AppResult<Option<AutomationSetting>> {
    if trigger_def(key).is_none() {
        return Ok(None);
    }
    let row = row_for(db, key).await?;
    let mut conn = db.acquire().await?;
    let today = runs_today(&mut conn, key).await?;
    let last = last_run_at(&mut conn, key).await?;
    Ok(Some(to_setting(row, today, last)))
}

fn validate_update(input: &AutomationSettingsUpdate) -> AppResult<()> {
    if input.owner.chars().count() > 128 {
        return Err(AppError::bad_request("owner must be 128 chars or fewer"));
    }
    if !(0..=10_080).contains(&input.cooldown_mins) {
        return Err(AppError::bad_request(
            "cooldown_mins must be between 0 and 10080",
        ));
    }
    if !(0..=100_000).contains(&input.max_runs_per_day) {
        return Err(AppError::bad_request(
            "max_runs_per_day must be between 0 and 100000",
        ));
    }
    Ok(())
}

pub async fn update_setting(
    db: &SqlitePool,
    key: &str,
    input: &AutomationSettingsUpdate,
    user_id: i64,
) -> AppResult<AutomationSetting> {
    validate_update(input)?;
    ensure_rows(db).await?;
    sqlx::query(
        "UPDATE automation_settings
            SET enabled = ?2, owner = ?3, cooldown_mins = ?4, max_runs_per_day = ?5,
                updated_at = ?6, updated_by = ?7
          WHERE key = ?1",
    )
    .bind(key)
    .bind(i64::from(input.enabled))
    .bind(input.owner.trim())
    .bind(input.cooldown_mins)
    .bind(input.max_runs_per_day)
    .bind(now_rfc3339())
    .bind(user_id)
    .execute(db)
    .await?;
    setting_for(db, key).await?.ok_or(AppError::NotFound)
}

/// What an acquire attempt decided. `Disabled` writes no row: with defaults
/// on, nothing fires and nothing is recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcquireDecision {
    Disabled,
    Allowed,
    CapReached,
    Cooldown,
}

#[derive(Debug, Clone)]
pub struct AcquireOutcome {
    pub decision: AcquireDecision,
    pub run_id: Option<i64>,
}

impl AcquireOutcome {
    pub fn decision_str(&self) -> &'static str {
        match self.decision {
            AcquireDecision::Disabled => "disabled",
            AcquireDecision::Allowed => "allowed",
            AcquireDecision::CapReached => "cap_reached",
            AcquireDecision::Cooldown => "cooldown",
        }
    }
}

fn bound_detail(detail: &str) -> String {
    detail
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(500)
        .collect::<String>()
        .trim()
        .to_string()
}

/// Try to claim one run slot for a trigger, atomically: cap and cooldown
/// are checked and the outcome row inserted under the writer lock, so two
/// racing triggers cannot both pass the same last slot.
pub async fn try_acquire(
    db: &SqlitePool,
    key: &str,
    detail: &str,
    issue_id: Option<i64>,
) -> AppResult<AcquireOutcome> {
    let def = trigger_def(key).ok_or(AppError::NotFound)?;
    let row = row_for(db, key).await?;
    if row.enabled == 0 {
        return Ok(AcquireOutcome {
            decision: AcquireDecision::Disabled,
            run_id: None,
        });
    }
    let detail = bound_detail(detail);
    let mut tx = crate::db::begin_write(db).await?;
    // Backstop for slots stranded by a process death mid-run, where no error
    // return ever ran the finish calls at the acquire call sites (BB-285):
    // a started slot older than a day is reaped to failed inside this same
    // transaction, before cap accounting. Holders in process are synchronous
    // and short lived, and a day old started row belongs to a daily capped
    // trigger, so no live holder is reaped here; the finish-first ordering
    // at the call sites is what closes slots promptly, this only cleans up
    // after a crash. Disabled triggers never reach here, so the disabled
    // path still writes nothing.
    let stale_cutoff = crate::timestamps::format(Utc::now() - chrono::Duration::days(1));
    let reaped = sqlx::query(
        "UPDATE automation_runs
            SET status = 'failed',
                detail = substr(
                    CASE WHEN detail = ''
                        THEN 'reaped: started slot never finished'
                        ELSE detail || '; reaped: started slot never finished'
                    END,
                    1, 500),
                updated_at = ?3
          WHERE trigger_key = ?1 AND status = 'started'
            AND julianday(created_at) < julianday(?2)",
    )
    .bind(key)
    .bind(&stale_cutoff)
    .bind(now_rfc3339())
    .execute(&mut *tx)
    .await?;
    if reaped.rows_affected() > 0 {
        tracing::warn!(
            trigger_key = key,
            reaped = reaped.rows_affected(),
            "reaped stale started automation slots"
        );
    }
    let today = runs_today(&mut tx, key).await?;
    let refusal = if row.max_runs_per_day > 0 && today >= row.max_runs_per_day {
        Some(("skipped_cap", AcquireDecision::CapReached))
    } else if row.cooldown_mins > 0 {
        match last_run_at(&mut tx, key).await? {
            Some(last) => {
                let elapsed = (Utc::now() - parse_ts(&last)).num_minutes();
                if elapsed < row.cooldown_mins {
                    Some(("skipped_cooldown", AcquireDecision::Cooldown))
                } else {
                    None
                }
            }
            None => None,
        }
    } else {
        None
    };
    if let Some((status, decision)) = refusal {
        let detail = format!(
            "{}{}",
            detail,
            if detail.is_empty() {
                String::new()
            } else {
                " ".to_string()
            }
        );
        let _ = def; // trigger existence already validated above.
        let ts = now_rfc3339();
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO automation_runs (trigger_key, status, detail, issue_id, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?5) RETURNING id",
        )
        .bind(key)
        .bind(status)
        .bind(&detail)
        .bind(issue_id)
        .bind(&ts)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        return Ok(AcquireOutcome {
            decision,
            run_id: Some(id),
        });
    }
    let ts = now_rfc3339();
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO automation_runs (trigger_key, status, detail, issue_id, created_at, updated_at)
         VALUES (?1, 'started', ?2, ?3, ?4, ?4) RETURNING id",
    )
    .bind(key)
    .bind(&detail)
    .bind(issue_id)
    .bind(&ts)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(AcquireOutcome {
        decision: AcquireDecision::Allowed,
        run_id: Some(id),
    })
}

/// Close out an acquired run. Detail stays bounded and secret-free by
/// construction at the call sites; it is never echoed into settings APIs
/// beyond the runs list the operator owns. Only a row still in `started`
/// transitions: a late, duplicate or racing finish reports NotFound instead
/// of rewriting a terminal row, so an error path that finishes a slot the
/// happy path already closed cannot corrupt the accounting (BB-285).
pub async fn finish_run(
    db: &SqlitePool,
    run_id: i64,
    success: bool,
    detail: &str,
) -> AppResult<()> {
    let updated = sqlx::query(
        "UPDATE automation_runs SET status = ?2, detail = ?3, updated_at = ?4
          WHERE id = ?1 AND status = 'started'",
    )
    .bind(run_id)
    .bind(if success { "ran" } else { "failed" })
    .bind(bound_detail(detail))
    .bind(now_rfc3339())
    .execute(db)
    .await?;
    if updated.rows_affected() == 0 {
        return Err(AppError::NotFound);
    }
    Ok(())
}

#[derive(Debug, Clone, FromRow)]
struct RunRow {
    id: i64,
    trigger_key: String,
    status: String,
    detail: String,
    issue_id: Option<i64>,
    created_at: String,
    updated_at: String,
}

impl From<RunRow> for AutomationRunRecord {
    fn from(row: RunRow) -> Self {
        Self {
            id: row.id,
            trigger_key: row.trigger_key,
            status: row.status,
            detail: row.detail,
            issue_id: row.issue_id,
            created_at: parse_ts(&row.created_at),
            updated_at: parse_ts(&row.updated_at),
        }
    }
}

pub async fn recent_runs(db: &SqlitePool, limit: i64) -> AppResult<Vec<AutomationRunRecord>> {
    let limit = limit.clamp(1, 200);
    let rows: Vec<RunRow> = sqlx::query_as(
        "SELECT id, trigger_key, status, detail, issue_id, created_at, updated_at
           FROM automation_runs ORDER BY id DESC LIMIT ?1",
    )
    .bind(limit)
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().map(Into::into).collect())
}

// --- gates for the two pre-existing behaviours ---------------------------

/// Outcome of the PR-merge verification gate for one closing target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeGate {
    /// Trigger off (or raced off): keep the legacy merge cascade exactly.
    Legacy,
    /// Verified: complete as the cascade would (the verify-before-done
    /// label still holds the target in review for a human).
    Complete,
    /// Not verified (other linked PRs still open, cap reached, cooldown):
    /// hold in review and say so in the run log.
    Hold(String),
}

/// Decide one merged-PR target under `pr_merged_verify`. Acquires a run
/// slot only when the trigger is enabled; disabled writes nothing.
pub async fn merge_gate(
    state: &AppState,
    target: &breadboard_core::Issue,
    pr_issue_id: i64,
) -> MergeGate {
    let setting = match setting_for(&state.db, "pr_merged_verify").await {
        Ok(Some(s)) => s,
        _ => return MergeGate::Legacy,
    };
    if !setting.enabled {
        return MergeGate::Legacy;
    }
    let detail = format!("merge verification for {}", target.key);
    let outcome = match try_acquire(&state.db, "pr_merged_verify", &detail, Some(target.id)).await {
        Ok(o) => o,
        Err(e) => {
            tracing::warn!(key = %target.key, error = %e, "automation acquire failed; holding merge target in review");
            return MergeGate::Hold("automation run could not be acquired".to_string());
        }
    };
    match outcome.decision {
        AcquireDecision::Disabled => MergeGate::Legacy,
        AcquireDecision::CapReached => MergeGate::Hold("daily automation cap reached".to_string()),
        AcquireDecision::Cooldown => MergeGate::Hold("automation cooldown active".to_string()),
        AcquireDecision::Allowed => {
            let run_id = outcome.run_id.expect("allowed carries a run id");
            let open_prs: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM issue_links l JOIN issues p ON p.id = l.issue_id
                  WHERE l.target_id = ?1 AND l.kind = 'closes'
                    AND p.\"type\" = 'pr' AND p.id != ?2 AND p.status != 'done'",
            )
            .bind(target.id)
            .bind(pr_issue_id)
            .fetch_one(&state.db)
            .await
            .unwrap_or(0);
            if open_prs > 0 {
                let _ = finish_run(
                    &state.db,
                    run_id,
                    true,
                    &format!("held in review: {open_prs} other linked PR(s) still open"),
                )
                .await;
                MergeGate::Hold(format!("{open_prs} other linked PR(s) still open"))
            } else {
                let _ = finish_run(
                    &state.db,
                    run_id,
                    true,
                    "verified: no other open linked PRs",
                )
                .await;
                MergeGate::Complete
            }
        }
    }
}

/// Outcome of the stale-claim reaping gate for one maintenance pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReapGate {
    /// Trigger off: reap exactly as before this setting existed.
    Legacy,
    /// Trigger on and a run slot was acquired: reap, then finish the run.
    Acquired(i64),
    /// Trigger on but capped or cooling down: skip this pass, recorded.
    Skip(String),
}

pub async fn reap_gate(db: &SqlitePool) -> AppResult<ReapGate> {
    let setting = match setting_for(db, "stale_claim").await? {
        Some(s) => s,
        None => return Ok(ReapGate::Legacy),
    };
    if !setting.enabled {
        return Ok(ReapGate::Legacy);
    }
    let outcome = try_acquire(db, "stale_claim", "roster maintenance pass", None).await?;
    Ok(match outcome.decision {
        AcquireDecision::Disabled => ReapGate::Legacy,
        AcquireDecision::Allowed => {
            ReapGate::Acquired(outcome.run_id.expect("allowed carries a run id"))
        }
        AcquireDecision::CapReached => ReapGate::Skip("daily automation cap reached".to_string()),
        AcquireDecision::Cooldown => ReapGate::Skip("automation cooldown active".to_string()),
    })
}

// --- Nightly sweep scheduling (BB-283) -----------------------------------

/// What one sweep tick decided. The loop logs it; tests assert on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SweepOutcome {
    /// Trigger disabled (or raced off): nothing written beyond the
    /// settings seed read.
    Disabled,
    /// Enabled but no owning agent configured: nothing acquired, nothing
    /// scheduled. The owner field in Settings is the configure-me signal.
    NoOwner,
    /// Enabled with an owner, but no sweep project could be resolved. One
    /// failed run is recorded so the misconfiguration is visible.
    NoProject,
    /// Tick completed: `areas` scopes were considered, `created` cards
    /// were filed (the rest deduped, capped or cooled down, all recorded).
    Completed { areas: usize, created: usize },
}

// --- CI failure ingestion (BB-282) ---------------------------------------

/// One normalized CI failure candidate from a webhook delivery. The webhook
/// layer authenticates (existing HMAC check) and strict-decodes the fields
/// below; this struct is the only shape the ingestion logic trusts.
#[derive(Debug, Clone)]
pub struct CiFailureEvent {
    pub provider: breadboard_core::GitProvider,
    pub repo: String,
    pub workflow_name: String,
    pub action: String,
    pub conclusion: String,
    pub head_branch: Option<String>,
    pub head_sha: Option<String>,
    pub html_url: Option<String>,
    pub pr_number: Option<i64>,
    pub run_id: Option<i64>,
}

fn ci_ref_part(ev: &CiFailureEvent) -> String {
    if let Some(sha) = ev
        .head_sha
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return format!("{}@{}", ev.repo, sha.chars().take(7).collect::<String>());
    }
    if let Some(run) = ev.run_id {
        return format!("{}@run-{}", ev.repo, run);
    }
    if let Some(pr) = ev.pr_number {
        return format!("{}#{}", ev.repo, pr);
    }
    if let Some(branch) = ev
        .head_branch
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return format!("{}:{}", ev.repo, branch);
    }
    format!("{}@unknown-ref", ev.repo)
}

fn ci_title(ev: &CiFailureEvent) -> String {
    format!(
        "CI failed: {} ({})",
        bound_detail(ev.workflow_name.trim())
            .chars()
            .take(80)
            .collect::<String>(),
        ci_ref_part(ev)
    )
}

fn ci_body(ev: &CiFailureEvent, owner: &str) -> String {
    let mut body = format!(
        "CI failure reported by webhook ingestion (BB-282).\n\n- Workflow or check: {}\n- Repository: {}\n- Branch: {}\n- Head: {}\n",
        ev.workflow_name.trim(),
        ev.repo,
        ev.head_branch.as_deref().unwrap_or("unknown"),
        ev.head_sha.as_deref().unwrap_or("unknown"),
    );
    if let Some(pr) = ev.pr_number {
        body.push_str(&format!("- Pull request: #{pr}\n"));
    }
    if let Some(url) = ev.html_url.as_deref() {
        body.push_str(&format!("- Run: {url}\n"));
    }
    body.push_str(&format!(
        "\nCreated by the ci_failure automation trigger for owning agent {}.\n",
        if owner.is_empty() {
            "(unconfigured)"
        } else {
            owner
        }
    ));
    body
}

/// A provider URL is only carried into the card body when it is a plain
/// http(s) URL with no whitespace or markup characters. Anything else is
/// dropped (fail closed on the link, not on the whole event).
fn safe_ci_url(raw: Option<String>) -> Option<String> {
    let url = raw?.trim().to_string();
    if url.is_empty()
        || !(url.starts_with("https://") || url.starts_with("http://"))
        || url
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '"' | '<' | '>' | '`'))
    {
        return None;
    }
    Some(url)
}

/// The instance owner for attribution of automation-created work: the
/// oldest account, matching the operator surfaces. None on a userless DB.
async fn automation_user_id(db: &SqlitePool) -> Option<i64> {
    sqlx::query_scalar("SELECT MIN(id) FROM users")
        .fetch_optional(db)
        .await
        .ok()
        .flatten()
        .flatten()
}

/// Resolve the project sweep cards file into: the configured
/// `automation.sweep_project` key when set, else the single unarchived
/// project when there is exactly one.
async fn sweep_project(db: &SqlitePool, state: &AppState) -> Option<(i64, String)> {
    if let Some(key) = state
        .config
        .automation
        .sweep_project
        .as_deref()
        .map(str::trim)
        .filter(|k| !k.is_empty())
    {
        return sqlx::query_as("SELECT id, key FROM projects WHERE key = ?1 AND archived = 0")
            .bind(key)
            .fetch_optional(db)
            .await
            .ok()
            .flatten();
    }
    let rows: Vec<(i64, String)> =
        sqlx::query_as("SELECT id, key FROM projects WHERE archived = 0 ORDER BY key")
            .fetch_all(db)
            .await
            .ok()?;
    match rows.len() {
        1 => rows.into_iter().next(),
        _ => None,
    }
}

/// One still-open issue with an exact deterministic title in a project:
/// the sweep dedupe lookup (one card per area per day).
async fn find_open_titled_issue(
    db: &SqlitePool,
    project_id: i64,
    title: &str,
) -> AppResult<Option<breadboard_core::Issue>> {
    let found: Option<(i64, String)> = sqlx::query_as(
        "SELECT id, key FROM issues
          WHERE project_id = ?1 AND title = ?2 AND status != 'done'
          ORDER BY id ASC LIMIT 1",
    )
    .bind(project_id)
    .bind(title)
    .fetch_optional(db)
    .await?;
    match found {
        Some((_, key)) => Ok(Some(crate::store::get_issue_by_key(db, &key).await?)),
        None => Ok(None),
    }
}

/// Find a still-open issue with the deterministic CI failure title in this
/// project. This is the dedupe key: redeliveries of the same failure event
/// compute the same title and reuse the card instead of filing duplicates.
async fn find_open_ci_issue(
    db: &SqlitePool,
    project_id: i64,
    title: &str,
) -> AppResult<Option<breadboard_core::Issue>> {
    let found: Option<(i64, String)> = sqlx::query_as(
        "SELECT id, key FROM issues
          WHERE project_id = ?1 AND title = ?2 AND status != 'done'
          ORDER BY id ASC LIMIT 1",
    )
    .bind(project_id)
    .bind(title)
    .fetch_optional(db)
    .await?;
    match found {
        Some((_, key)) => Ok(Some(crate::store::get_issue_by_key(db, &key).await?)),
        None => Ok(None),
    }
}

/// One nightly sweep tick (BB-283).
///
/// Decision record: scheduling lives in-server as a timer loop following
/// the existing maintenance-loop pattern in main.rs, rather than an
/// external operator scheduler. The server already runs interval loops
/// for roster maintenance, approvals expiry and usage import; the sweep
/// needs the same acquire accounting and can now be tested in-tree. An
/// external scheduler would own the cadence outside the repo and could
/// not be verified here. The timer only ever *schedules*: each area gets
/// one card per day (deterministic title dedupe) dispatched to the owning
/// agent through the BB-155 path, so dispatch_rate and the sweeper's own
/// claim budgets still govern the actual work, and the sweep agent does
/// the auditing. Areas are the owning agent's distinct launch areas; an
/// owner with no launches sweeps the single `all areas` scope.
pub async fn run_sweep_tick(state: &AppState) -> anyhow::Result<SweepOutcome> {
    let setting = match setting_for(&state.db, "nightly_sweep").await? {
        Some(s) if s.enabled => s,
        _ => return Ok(SweepOutcome::Disabled),
    };
    let owner = setting.owner.trim().to_string();
    if owner.is_empty() {
        tracing::warn!("nightly_sweep enabled without an owner; scheduling nothing");
        return Ok(SweepOutcome::NoOwner);
    }

    let Some((project_id, _project_key)) = sweep_project(&state.db, state).await else {
        // Visible misconfiguration: spend one slot recording the failure so
        // the Settings run list shows why nothing is being scheduled.
        let outcome = try_acquire(
            &state.db,
            "nightly_sweep",
            "nightly sweep: no sweep project configured",
            None,
        )
        .await?;
        if let AcquireDecision::Allowed = outcome.decision {
            if let Some(run_id) = outcome.run_id {
                let _ = finish_run(
                    &state.db,
                    run_id,
                    false,
                    "no sweep project configured (set automation.sweep_project, or keep exactly one unarchived project)",
                )
                .await;
            }
        }
        return Ok(SweepOutcome::NoProject);
    };

    let mut areas: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT area FROM agent_launches
          WHERE lower(agent_name) = lower(?1) AND trim(area) != ''
          ORDER BY area ASC",
    )
    .bind(&owner)
    .fetch_all(&state.db)
    .await?;
    if areas.is_empty() {
        areas.push("all areas".to_string());
    }

    let actor = match automation_user_id(&state.db).await {
        Some(user_id) => crate::store::DispatchActor {
            user_id,
            login: "automation".to_string(),
            agent_name: None,
        },
        None => {
            return Ok(SweepOutcome::NoProject);
        }
    };
    let today = Utc::now().date_naive().to_string();
    let mut created = 0usize;
    for area in &areas {
        let title = format!("Nightly sweep: {} ({})", area, today);
        if find_open_titled_issue(&state.db, project_id, &title)
            .await?
            .is_some()
        {
            continue;
        }
        let detail = format!("nightly sweep: {area}");
        let outcome = try_acquire(&state.db, "nightly_sweep", &detail, None).await?;
        let run_id = match outcome.decision {
            AcquireDecision::Disabled => return Ok(SweepOutcome::Disabled),
            AcquireDecision::CapReached | AcquireDecision::Cooldown => continue,
            AcquireDecision::Allowed => outcome.run_id.expect("allowed carries a run id"),
        };
        let body = format!(
            "Nightly sweep for area \"{area}\" scheduled by the nightly_sweep automation (BB-283).\n\nAudit this area and file findings as issues; do not fix them in the sweep. One card per area per day: redeliveries and later ticks reuse this card while it stays open.\n"
        );
        let new_issue = crate::dto::NewIssue {
            title: title.clone(),
            body,
            project: Some(project_id.to_string()),
            status: None,
            priority: Some(breadboard_core::Priority::Medium),
            estimate: None,
            assignee_id: None,
            epic_id: None,
            cycle_id: None,
            labels: vec!["nightly-sweep".to_string(), "automation".to_string()],
        };
        match crate::store::create_issue(&state.db, &new_issue, Some(actor.user_id)).await {
            Ok(issue) => {
                created += 1;
                let note = format!("Nightly sweep for area \"{area}\" (BB-283).");
                let finish_detail = match crate::store::create_issue_dispatch(
                    &state.db,
                    &issue,
                    &owner,
                    &actor,
                    &note,
                    &state.config.claim_limits(),
                )
                .await
                {
                    Ok(record) => {
                        crate::dispatch::notify_dispatch(state, &actor, &record).await;
                        format!("card {} created; dispatched to {owner}", issue.key)
                    }
                    Err(e) => format!("card {} created; dispatch refused: {e}", issue.key),
                };
                finish_run(&state.db, run_id, true, &finish_detail).await?;
            }
            Err(e) => {
                finish_run(&state.db, run_id, false, "sweep card creation failed").await?;
                return Err(anyhow::Error::from(e));
            }
        }
    }
    Ok(SweepOutcome::Completed {
        areas: areas.len(),
        created,
    })
}

/// The sweep scheduler loop: one tick per `automation.sweep_interval_mins`
/// (0 disables the loop). The first tick runs after one interval, never at
/// startup, so deploying or restarting the server schedules nothing by
/// itself. Each tick goes through the acquire gate, so caps, cooldowns and
/// the disabled default all apply exactly as for event-driven triggers.
pub fn spawn_sweep_scheduler(state: AppState) -> tokio::task::JoinHandle<()> {
    let mins = state.config.automation.sweep_interval_mins;
    let mut shutdown = state.shutdown.subscribe();
    tokio::spawn(async move {
        if mins == 0 {
            tracing::info!("nightly sweep scheduler disabled (automation.sweep_interval_mins = 0)");
            return;
        }
        let period = std::time::Duration::from_secs(mins * 60);
        loop {
            if *shutdown.borrow() {
                break;
            }
            tokio::select! {
                _ = crate::shutdown::cancelled(&mut shutdown) => break,
                _ = tokio::time::sleep(period) => {}
            }
            if *shutdown.borrow() {
                break;
            }
            match run_sweep_tick(&state).await {
                Ok(outcome) => {
                    tracing::debug!(?outcome, "nightly sweep tick");
                }
                Err(e) => {
                    tracing::warn!(%e, "nightly sweep tick failed; next tick will retry");
                }
            }
        }
    })
}

/// Dispatch a CI failure card to the owning agent named in the ci_failure
/// settings, through the normal dispatch path (dispatch_rate gate included)
/// and its DM wake-up. Returns (dispatched, detail) for the run record:
/// every refusal is a detail string, never a silent drop.
async fn dispatch_ci_issue(
    state: &AppState,
    issue: &breadboard_core::Issue,
    ev: &CiFailureEvent,
    owner: &str,
) -> (bool, String) {
    if owner.trim().is_empty() {
        return (
            false,
            "card created; no owning agent configured (set the ci_failure owner to dispatch)"
                .to_string(),
        );
    }
    let Some(user_id) = automation_user_id(&state.db).await else {
        return (
            false,
            "card created; no user exists to attribute the dispatch".to_string(),
        );
    };
    let actor = crate::store::DispatchActor {
        user_id,
        login: "automation".to_string(),
        agent_name: None,
    };
    let note = format!(
        "CI failure in {} ({}): {}",
        ev.repo,
        ev.workflow_name.trim(),
        ev.html_url.as_deref().unwrap_or("see the card")
    );
    match crate::store::create_issue_dispatch(
        &state.db,
        issue,
        owner,
        &actor,
        &note,
        &state.config.claim_limits(),
    )
    .await
    {
        Ok(record) => {
            crate::dispatch::notify_dispatch(state, &actor, &record).await;
            (true, format!("dispatched to {owner}"))
        }
        Err(e) => (false, format!("card created; dispatch refused: {e}")),
    }
}

/// Ingest one normalized CI event. Fail-closed contract: anything that is
/// not a completed failure with a usable repository and workflow name is
/// ignored (the webhook still answers 200 so the host does not retry
/// poison deliveries). Disabled trigger, unknown repo, cap and cooldown
/// all stop here with at most the recorded refusal; no card is created.
pub async fn ingest_ci_failure(state: &AppState, ev: CiFailureEvent) -> anyhow::Result<()> {
    if ev.action != "completed" || ev.conclusion != "failure" {
        return Ok(());
    }
    let workflow_name = ev.workflow_name.trim().to_string();
    if workflow_name.is_empty() || workflow_name.chars().count() > 200 {
        tracing::warn!(repo = %ev.repo, "ci_failure event ignored: unusable workflow name");
        return Ok(());
    }
    let repo_ok = ev.repo.split_once('/').is_some_and(|(owner, name)| {
        !owner.is_empty()
            && !name.is_empty()
            && ev
                .repo
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/'))
    });
    if !repo_ok {
        tracing::warn!(repo = %ev.repo, "ci_failure event ignored: unusable repository");
        return Ok(());
    }
    let ev = CiFailureEvent {
        workflow_name,
        html_url: safe_ci_url(ev.html_url),
        ..ev
    };

    let project = match crate::store::get_project_by_repo(&state.db, ev.provider, &ev.repo).await {
        Ok(p) => p,
        Err(_) => {
            tracing::debug!(repo = %ev.repo, "ci_failure ignored: repo has no synced project");
            return Ok(());
        }
    };

    let setting = match setting_for(&state.db, "ci_failure").await? {
        Some(s) => s,
        None => return Ok(()),
    };
    if !setting.enabled {
        return Ok(());
    }
    let owner = setting.owner.trim().to_string();
    let title = ci_title(&ev);

    // Dedupe before the gate: a redelivery of an already-carded failure
    // reuses the card (and tops up its dispatch if none stands) without
    // burning another ci_failure slot.
    if let Some(existing) = find_open_ci_issue(&state.db, project.id, &title).await? {
        let active = crate::store::dispatch_for_issue(&state.db, existing.id)
            .await?
            .is_some_and(|d| d.status == "active" || d.status == "claimed");
        if !active {
            let (_dispatched, detail) = dispatch_ci_issue(state, &existing, &ev, &owner).await;
            tracing::info!(key = %existing.key, %detail, "ci_failure redelivery reused the existing card");
        }
        return Ok(());
    }

    let detail = format!("CI failure {} on {}", ev.workflow_name, ev.repo);
    let outcome = try_acquire(&state.db, "ci_failure", &detail, None).await?;
    match outcome.decision {
        AcquireDecision::Disabled => return Ok(()),
        AcquireDecision::CapReached | AcquireDecision::Cooldown => return Ok(()),
        AcquireDecision::Allowed => {}
    }
    let run_id = outcome.run_id.expect("allowed carries a run id");

    let reporter = automation_user_id(&state.db).await;
    let new_issue = crate::dto::NewIssue {
        title: title.clone(),
        body: ci_body(&ev, &owner),
        project: Some(project.id.to_string()),
        status: None,
        priority: Some(breadboard_core::Priority::High),
        estimate: None,
        assignee_id: None,
        epic_id: None,
        cycle_id: None,
        labels: vec!["ci-failure".to_string()],
    };
    let created = crate::store::create_issue(&state.db, &new_issue, reporter).await;
    match created {
        Ok(issue) => {
            let (dispatched, dispatch_detail) = dispatch_ci_issue(state, &issue, &ev, &owner).await;
            let finish_detail = if owner.is_empty() {
                dispatch_detail
            } else if dispatched {
                format!("card {} created; {}", issue.key, dispatch_detail)
            } else {
                dispatch_detail
            };
            finish_run(&state.db, run_id, true, &finish_detail).await?;
            tracing::info!(
                key = %issue.key,
                dispatched,
                "ci_failure card created"
            );
            Ok(())
        }
        Err(e) => {
            finish_run(&state.db, run_id, false, "card creation failed").await?;
            Err(anyhow::Error::from(e).context("creating the ci_failure card"))
        }
    }
}

// --- handlers -------------------------------------------------------------

/// Settings surfaces are operator configuration: human principal on the
/// instance owner account only, so agent credentials cannot read or flip
/// quota switches. (Acquire/finish below are the scheduler-facing side and
/// accept any authenticated caller; they can only append run accounting.)
async fn require_settings_operator(app: &AppState, auth: &AuthContext) -> AppResult<()> {
    auth.require_human()?;
    if auth.principal != PrincipalKind::Human {
        return Err(AppError::Forbidden);
    }
    if !crate::auth::is_instance_owner(app, auth.user.id).await? {
        return Err(AppError::Forbidden);
    }
    Ok(())
}

/// `GET /api/automation/settings`: every trigger, effective values.
pub async fn settings_handler(
    State(app): State<AppState>,
    auth: AuthContext,
) -> AppResult<Json<Vec<AutomationSetting>>> {
    require_settings_operator(&app, &auth).await?;
    Ok(Json(all_settings(&app.db).await?))
}

/// `PUT /api/automation/settings/{key}`: replace one trigger's settings.
pub async fn update_setting_handler(
    State(app): State<AppState>,
    auth: AuthContext,
    Path(key): Path<String>,
    Json(body): Json<AutomationSettingsUpdate>,
) -> AppResult<Json<AutomationSetting>> {
    require_settings_operator(&app, &auth).await?;
    if trigger_def(&key).is_none() {
        return Err(AppError::NotFound);
    }
    Ok(Json(
        update_setting(&app.db, &key, &body, auth.user.id).await?,
    ))
}

#[derive(Debug, Deserialize)]
pub struct RunsQuery {
    pub limit: Option<i64>,
}

/// `GET /api/automation/runs?limit=`: recent run audit rows, newest first.
/// This is where a reached cap stays visible.
pub async fn runs_handler(
    State(app): State<AppState>,
    auth: AuthContext,
    Query(q): Query<RunsQuery>,
) -> AppResult<Json<Vec<AutomationRunRecord>>> {
    require_settings_operator(&app, &auth).await?;
    Ok(Json(recent_runs(&app.db, q.limit.unwrap_or(50)).await?))
}

/// `POST /api/automation/{key}/acquire`: claim a run slot (external
/// schedulers and future enforcement points). Disabled triggers answer
/// `disabled` and write nothing.
pub async fn acquire_handler(
    State(app): State<AppState>,
    _user: AuthUser,
    Path(key): Path<String>,
    Json(body): Json<AutomationAcquireRequest>,
) -> AppResult<Json<AutomationAcquireResponse>> {
    let outcome = try_acquire(&app.db, &key, &body.detail, None).await?;
    Ok(Json(AutomationAcquireResponse {
        trigger_key: key,
        decision: outcome.decision_str().to_string(),
        run_id: outcome.run_id,
    }))
}

/// `POST /api/automation/runs/{id}/finish`: close an acquired run.
pub async fn finish_handler(
    State(app): State<AppState>,
    _user: AuthUser,
    Path(id): Path<i64>,
    Json(body): Json<AutomationFinishRequest>,
) -> AppResult<Json<serde_json::Value>> {
    finish_run(&app.db, id, body.success, &body.detail).await?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

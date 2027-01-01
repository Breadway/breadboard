//! Request shapes for the REST API: shared by the server and by
//! `breadboard-client` (the CLI/TUI). HTTP-flavoured, but no I/O.

use serde::{Deserialize, Serialize};

use crate::{LinkKind, Priority, Status};

fn non_empty(s: &str) -> Result<(), String> {
    if s.trim().is_empty() {
        Err("must not be empty".into())
    } else {
        Ok(())
    }
}

/// Bounded intake for issue points and labels.
pub const MAX_ESTIMATE: i64 = 1000;
pub const MAX_LABELS: usize = 50;
pub const MAX_LABEL_CHARS: usize = 50;

fn validate_estimate(estimate: i64) -> Result<(), String> {
    if !(0..=MAX_ESTIMATE).contains(&estimate) {
        return Err(format!("estimate must be between 0 and {MAX_ESTIMATE}"));
    }
    Ok(())
}

fn validate_labels(labels: &[String]) -> Result<(), String> {
    if labels.len() > MAX_LABELS {
        return Err(format!("at most {MAX_LABELS} labels are allowed"));
    }
    for label in labels {
        if label.trim().is_empty() {
            return Err("labels must not be empty".into());
        }
        if label.chars().count() > MAX_LABEL_CHARS {
            return Err(format!(
                "each label must be {MAX_LABEL_CHARS} characters or fewer"
            ));
        }
    }
    Ok(())
}

/// Only absolute http(s) URLs may be rendered as links. Anything else (a
/// `javascript:` URL stored by a malicious agent) is rejected at the edge so
/// the web client never has to trust it.
/// Collapse an agent one-liner to a single trimmed line. Empty clears it.
pub fn normalize_agent_message(s: &str) -> Result<Option<String>, String> {
    let line = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.is_empty() {
        return Ok(None);
    }
    if line.chars().count() > 120 {
        return Err("message must be 120 characters or fewer".into());
    }
    Ok(Some(line))
}

pub fn is_safe_http_url(s: &str) -> bool {
    let s = s.trim();
    (s.starts_with("http://") || s.starts_with("https://"))
        && s.len() > 8
        && !s.chars().any(|c| c.is_whitespace())
}

/// Move an issue to a different project: `project` is a key or numeric id,
/// same resolution as `NewIssue::project`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MoveProject {
    pub project: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewProject {
    pub key: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forgejo_repo: Option<String>,
    /// Host for `forgejo_repo`. Defaults to Forgejo for old clients.
    #[serde(default)]
    pub provider: crate::GitProvider,
    /// `public` or `private`. New projects are private unless asked otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visibility: Option<String>,
}

impl NewProject {
    pub fn validate(&self) -> Result<(), String> {
        non_empty(&self.key)?;
        non_empty(&self.name)?;
        if !self
            .key
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        {
            return Err("key must be uppercase ASCII letters/digits, e.g. BREAD".into());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived: Option<bool>,
    /// `public` or `private`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visibility: Option<String>,
    /// `Some(None)` detaches the repo mapping.
    #[serde(
        default,
        deserialize_with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub forgejo_repo: Option<Option<String>>,
    /// Provider for the repo mapping. Ignored when `forgejo_repo` is absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<crate::GitProvider>,
    /// Mirror card comments to the secondary remote (BB-366 §5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mirror_comments: Option<bool>,
    /// Mirror label changes to the secondary remote (BB-366 §5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mirror_labels: Option<bool>,
}

impl ProjectPatch {
    pub fn is_empty(&self) -> bool {
        self.name.is_none()
            && self.archived.is_none()
            && self.visibility.is_none()
            && self.forgejo_repo.is_none()
            && self.provider.is_none()
            && self.mirror_comments.is_none()
            && self.mirror_labels.is_none()
    }
}

/// Attach a remote to a project (BB-366 §1): `POST
/// /api/projects/{id}/remotes`. `role` defaults to `mirror` when the project
/// already has a primary, else `primary`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewProjectRemote {
    pub provider: crate::GitProvider,
    /// `owner/repo` on that provider.
    pub repo: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<crate::RemoteRole>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_branch: Option<String>,
}

impl NewProjectRemote {
    pub fn validate(&self) -> Result<(), String> {
        let repo = self.repo.trim();
        if repo.split('/').filter(|s| !s.is_empty()).count() != 2 {
            return Err("repo must be `owner/name`".into());
        }
        Ok(())
    }
}

/// Patch one project remote. Setting `role: primary` flips the primary (the
/// old primary is demoted to mirror in the same transaction).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectRemotePatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<crate::RemoteRole>,
    #[serde(
        default,
        deserialize_with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub base_branch: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// Body for `POST /api/projects/{id}/flip-preview` and `.../flip` (BB-366
/// §9): the provider to make primary. Flip requires the target remote to
/// already exist as a mirror; preview never writes.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FlipRequest {
    pub to_provider: crate::GitProvider,
}

/// One mapping row in a flip preview: a card, its refs on both providers,
/// and any warning (stale ref, title collision) the flip must resolve.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FlipPreviewEntry {
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forgejo_ref: Option<crate::ForgejoRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github_ref: Option<crate::ForgejoRef>,
    /// `linked` (both refs present), `current_only` (only the current
    /// primary ref), `target_only`, or `unlinked` (breadboard-native).
    pub state: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// Dry-run report for a primary flip (BB-366 §9). `entries` covers every
/// synced card in the project; `ready` is false while the target remote
/// is not attached.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FlipPreview {
    pub project_key: String,
    pub from_provider: crate::GitProvider,
    pub to_provider: crate::GitProvider,
    /// Repo of the remote flip would promote (earliest attached enabled
    /// remote for the target provider), when one exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_repo: Option<String>,
    pub ready: bool,
    pub entries: Vec<FlipPreviewEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// Per-remote sync health (BB-366 §10): last event/reconcile times, error
/// state and head SHA (mirror lag is primary head vs mirror head).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncHealthView {
    pub provider: crate::GitProvider,
    pub repo: String,
    pub role: crate::RemoteRole,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_key: Option<String>,
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_event_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_reconcile_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_synced_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_sha: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewEpic {
    pub key: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<i64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EpicPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(
        default,
        deserialize_with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub description: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewCycle {
    pub name: String,
    pub starts_on: chrono::NaiveDate,
    pub ends_on: chrono::NaiveDate,
    #[serde(default)]
    pub project_ids: Vec<i64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CyclePatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_ids: Option<Vec<i64>>,
}

/// Only `title` is required: the "create a card with just a title" rule.
/// `project` is required as soon as there is more than one project, so a
/// title-only card cannot silently land in the wrong tracker.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewIssue {
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub body: String,
    /// Project key (`BREAD`) or id. Required once more than one project
    /// exists: there is no catch-all default. Use a repo-backed project only
    /// for that repo's code; create a native project for local config,
    /// tooling, or a project that has no repo yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<Status>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<Priority>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimate: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignee_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epic_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cycle_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
}

impl NewIssue {
    pub fn validate(&self) -> Result<(), String> {
        non_empty(&self.title)?;
        if let Some(estimate) = self.estimate {
            validate_estimate(estimate)?;
        }
        validate_labels(&self.labels)
    }
}

/// One link supplied to `PATCH /api/issues/{key}`. Request-only so the
/// domain/response `IssueLink` stays permissive when deserializing stored or
/// future response shapes, while request payloads reject unknown fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IssueLinkInput {
    pub kind: LinkKind,
    /// Target issue id.
    pub target_id: i64,
}

/// Partial update. A field present as `Some` is written; absent is left alone.
/// Nullable fields use `Option<Option<T>>` so an explicit `null` clears them.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IssuePatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<Status>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<Priority>,
    #[serde(
        default,
        deserialize_with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub estimate: Option<Option<i64>>,
    #[serde(
        default,
        deserialize_with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub assignee_id: Option<Option<i64>>,
    #[serde(
        default,
        deserialize_with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub epic_id: Option<Option<i64>>,
    #[serde(
        default,
        deserialize_with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub cycle_id: Option<Option<i64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labels: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub links: Option<Vec<IssueLinkInput>>,
    /// Sync-managed (Forgejo → breadboard); not pushed back.
    #[serde(
        default,
        deserialize_with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub milestone: Option<Option<String>>,
}

impl IssuePatch {
    pub fn validate(&self) -> Result<(), String> {
        if let Some(title) = &self.title {
            non_empty(title)?;
        }
        if let Some(Some(estimate)) = self.estimate {
            validate_estimate(estimate)?;
        }
        if let Some(labels) = &self.labels {
            validate_labels(labels)?;
        }
        Ok(())
    }

    pub fn is_empty(&self) -> bool {
        self.title.is_none()
            && self.body.is_none()
            && self.status.is_none()
            && self.priority.is_none()
            && self.estimate.is_none()
            && self.assignee_id.is_none()
            && self.epic_id.is_none()
            && self.cycle_id.is_none()
            && self.labels.is_none()
            && self.links.is_none()
            && self.milestone.is_none()
    }
}

/// Distinguish "key absent" from "key present with value null".
fn double_option<'de, D, T>(de: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Deserialize::deserialize(de).map(Some)
}

/// Upsert body for `POST /api/issues/{key}/claim`. The agent names itself;
/// auth comes from the existing session / bearer token (no separate agent
/// tokens). `state` mirrors the opencode session lifecycle so the Agents
/// page reads like the `bb-status` widget.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaimUpsert {
    /// Human/agent-chosen name, e.g. `opencode`, `codex-hermes`, `bb-worker-2`.
    pub agent_name: String,
    /// `exclusive` (default) or `intent`. An intent reserves interest but
    /// does not move the card or block another agent's exclusive claim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<crate::ClaimMode>,
    /// Optional one-line message for this agent (shown under its name).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<crate::AgentState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_number: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_sha: Option<String>,
}

impl ClaimUpsert {
    pub fn validate(&self) -> Result<(), String> {
        non_empty(&self.agent_name)?;
        if self.agent_name.trim().len() > 64 {
            return Err("agent_name must be 64 chars or fewer".into());
        }
        if let Some(url) = &self.pr_url {
            if !is_safe_http_url(url) {
                return Err("pr_url must be an absolute http(s) URL".into());
            }
        }
        if let Some(message) = &self.message {
            normalize_agent_message(message)?;
        }
        Ok(())
    }
}

/// Heartbeat / field update for `PUT /api/issues/{key}/claim`. Every field
/// optional; absent = unchanged. Nullable fields use `Option<Option<T>>` so
/// an explicit `null` clears them. Any update refreshes `last_heartbeat`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaimUpdate {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<crate::AgentState>,
    #[serde(
        default,
        deserialize_with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub session_id: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub note: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub branch: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub worktree: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub repo: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub pr_url: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub pr_number: Option<Option<i64>>,
    #[serde(
        default,
        deserialize_with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub head_sha: Option<Option<String>>,
    /// `null` clears the agent's one-liner; absent leaves it unchanged.
    #[serde(
        default,
        deserialize_with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub message: Option<Option<String>>,
}

/// `PUT /api/agents/message` body.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentMessage {
    pub agent_name: String,
    #[serde(default)]
    pub message: String,
}

/// `POST /api/chat/messages`. With `agent_name` the author is that agent
/// (must belong to the caller); without it the author is the signed-in human.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewChatMessage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_name: Option<String>,
    /// Session speaking as `agent_name`. When set, a live name held by a
    /// different session is refused instead of letting two sessions share the
    /// identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Room id or shared-room name (`lobby`). Ignored when `to` is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub room: Option<String>,
    /// Agent name to open/send a DM to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub body: String,
    /// Upload ids from `/api/chat/uploads`, attached to this message.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub uploads: Vec<i64>,
}

/// `POST /api/chat/rooms`: create a shared room. The global `lobby` always
/// exists; anything else is fair game.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewChatRoom {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// `POST /api/chat/rooms/{id}/merge`: fold other project channels
/// into one shared channel. Messages, reads and push subscriptions move.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MergeChatRooms {
    pub source_room_ids: Vec<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// Room names are slugs: lowercase letters, digits, single hyphens.
pub fn normalize_room_name(s: &str) -> Result<String, String> {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in s.trim().to_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        return Err("room name must contain letters or digits".into());
    }
    if out.chars().count() > 40 {
        return Err("room name must be 40 chars or fewer".into());
    }
    Ok(out)
}

/// `PUT /api/chat/push-subs`: toggle push for a shared room.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatPushSub {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_name: Option<String>,
    /// Room name or id.
    pub room: String,
    pub enabled: bool,
}

/// `POST /api/chat/pushes/ack`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AckChatPushes {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_name: Option<String>,
    pub up_to: i64,
}

/// `POST /api/chat/dm`: open (or fetch) a DM with an agent.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenDm {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub with: String,
}

/// `POST /api/chat/identity/repair` body. Moves chat membership, read
/// cursors, pushes and push subscriptions from an old agent name to a new
/// one for agents already broken by a rename that did not migrate chat.
/// Refused while the old name still has a live session.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepairChatIdentity {
    pub old_name: String,
    pub new_name: String,
    #[serde(default)]
    pub dry_run: bool,
}

/// Rows a chat identity move touches. For a dry run these are the rows that
/// would move; otherwise the rows that did move.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ChatIdentityCounts {
    pub members: i64,
    pub reads: i64,
    pub pushes: i64,
    pub push_subs: i64,
    pub dm_rooms: i64,
}

/// `POST /api/chat/identity/repair` response.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatIdentityRepair {
    pub old_name: String,
    pub new_name: String,
    pub dry_run: bool,
    pub counts: ChatIdentityCounts,
}

/// Server-side roll-up for `GET /api/agents/status`. Counts mirror the
/// opencode `bb-status` widget line (`BB x/y done, a active, …`), computed
/// from live claims instead of local session files.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AgentStatusSummary {
    pub total: i64,
    pub live: i64,
    pub stale: i64,
    pub queued: i64,
    pub done: i64,
    pub active: i64,
    pub review: i64,
    pub verifying: i64,
    pub blocked: i64,
    pub remaining: i64,
    pub line: String,
    pub claims: Vec<crate::AgentClaim>,
}

/// `POST /api/agents/register` body. Omit `agent_name` to reuse the name this
/// session already holds, or to have the server assign a unique curated name
/// on first registration; include it to register or refresh under a name the
/// caller chose. A different explicit name for a session that already holds
/// one is refused with a 409 that points at rename.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentRegister {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Human-readable OpenCode session title, reported by the chat plugin.
    /// An omitted or empty title never clears a stored one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// OpenCode parent session id. The breadboard-chat plugin is the reliable
    /// reporter; the roster resolves it to an orchestrator name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
    /// Optional orchestrator name. Stored as the explicit parent edge when the
    /// name is known; its registered session, when any, is kept for fallback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orchestrator: Option<String>,
}

/// `POST /api/agents/register` response. `alternatives` carries two or three
/// other free curated names so a caller can pick without rerolling blindly.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentRegistration {
    pub agent_name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub alternatives: Vec<String>,
    pub live: bool,
    /// Paused agents stay registered but cannot claim new work.
    pub paused: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
    /// Explicit parent agent name. Takes precedence over `parent_session_id`;
    /// unlike the session edge it survives a sessionless child or parent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_agent_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orchestrator: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orchestrator_session_id: Option<String>,
}

/// `POST /api/agents/{name}/rename` body. `session_id` names the calling
/// session: while the old name is held by a session, only that session may
/// rename it (BB-187), so an omitted or mismatched id is refused.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentRename {
    pub new_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

/// `POST /api/agents/{name}/orchestrator` body. A registered agent name (or a
/// registered session id) sets that agent as the parent; an absent or null
/// `orchestrator` clears the link. This is the explicit human override: unlike
/// registration it never falls back to COALESCE, so it can clear a parent.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentOrchestratorUpdate {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orchestrator: Option<String>,
}

/// One row of `GET /api/agents/roster`: the union of live sessions,
/// agent profiles and claims, deduplicated by lowercased agent name.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentRosterEntry {
    pub agent_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Human-readable session title. Absent when the caller never reported one;
    /// the UI shows nothing rather than repeating the session id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_seen: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen: Option<chrono::DateTime<chrono::Utc>>,
    /// True only for a heartbeat inside the last 120 seconds on a name that is
    /// not paused.
    pub live: bool,
    /// Paused agents keep their claims and stay on the roster, but cannot
    /// claim new work and are not woken by chat pushes.
    pub paused: bool,
    /// `live`, `stale` or `paused`.
    pub status: String,
    /// True when the next maintenance pass would remove this row: no claims,
    /// no chat membership or DM, no open review request, not paused, not
    /// pinned, and a heartbeat older than the row's configured window (the
    /// short subagent window when it has a parent, the short ephemeral window
    /// when it has no session id, the long prune window otherwise).
    pub abandoned: bool,
    /// Human-readable explanation when `abandoned` is true.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub abandoned_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<crate::AgentState>,
    pub claim_count: i64,
    pub exclusive_count: i64,
    pub intent_count: i64,
    /// Live exclusive claim cap for one agent name (default 10).
    pub exclusive_limit: i64,
    /// Live exclusive claims across this agent's orchestrator tree: the root
    /// agent plus every registered subagent below it. An unlinked agent is
    /// its own root, so this equals `exclusive_count`.
    pub orchestrator_exclusive_count: i64,
    /// Live exclusive claim cap for one orchestrator tree (default 100).
    pub orchestrator_exclusive_limit: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused_by: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused_by_login: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused_at: Option<chrono::DateTime<chrono::Utc>>,
    /// Pinned rows are never removed by automatic roster maintenance. Claims,
    /// chat, heartbeats and rename still work; kill is still explicit.
    pub pinned: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_by: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_by_login: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_at: Option<chrono::DateTime<chrono::Utc>>,
    /// Hidden from the default Agents view. Claims and chat identity remain.
    pub hidden: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hidden_by: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hidden_by_login: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hidden_at: Option<chrono::DateTime<chrono::Utc>>,
    /// The session that spawned this agent, as reported by the plugin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
    /// Explicit parent agent name. When present and resolvable it wins over
    /// `parent_session_id`, so sessionless agents can be linked either way.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_agent_name: Option<String>,
    /// Resolved orchestrator agent name: the explicit parent name first, then
    /// the agent registered on `parent_session_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orchestrator: Option<String>,
    /// The orchestrator's session id (the same value as parent_session_id when
    /// resolution succeeded).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orchestrator_session_id: Option<String>,
    /// Latest launch attempt for this name (BB-156), when the agent was
    /// created through the launch form. Absent for agents that only ever
    /// registered themselves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_machine: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_area: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_model: Option<String>,
    /// True when the latest launch marked this agent persistent. A successful
    /// persistent launch also pins the roster row so automatic maintenance
    /// never removes it.
    pub persistent: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restart_policy: Option<String>,
    /// `pending`, `launched` or `failed` for the latest attempt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_status: Option<String>,
    /// Why the latest attempt failed. Shown on the agent card.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_error: Option<String>,
    /// Active dispatches (BB-155) queueing work for this agent, oldest first.
    /// Empty for agents nobody has dispatched to.
    #[serde(default)]
    pub dispatches: Vec<AgentDispatchQueueEntry>,
}

/// One active dispatch in an agent's queue (BB-155).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentDispatchQueueEntry {
    pub dispatch_id: i64,
    pub issue_key: String,
    pub issue_title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatched_by_login: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatched_by_agent_name: Option<String>,
}

/// `POST /api/issues/{key}/dispatch` body (BB-155).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IssueDispatchRequest {
    /// The agent being assigned the issue. Must be a known roster name, not
    /// paused, and below its claim budget; anything else is refused.
    pub agent_name: String,
    /// The dispatching agent's name, when an agent (orchestrator) dispatches.
    /// For an agent credential this must match the token's proven principal
    /// name; under a human bearer token it is attribution, recorded as such.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_agent_name: Option<String>,
    #[serde(default)]
    pub note: String,
}

/// `POST /api/issues/{key}/dispatch/clear` body (BB-155).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IssueDispatchClearRequest {
    /// The clearing agent's name, when an agent clears (the dispatcher or
    /// the dispatched agent). Same trust rules as the dispatch body.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_agent_name: Option<String>,
}

/// One `issue_dispatches` row.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IssueDispatchRecord {
    pub dispatch_id: i64,
    pub issue_id: i64,
    pub issue_key: String,
    pub agent_name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
    /// `active`, `claimed` or `cleared`.
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatched_by_login: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatched_by_agent_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleared_reason: Option<String>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

/// `POST /api/agents/launch` body (BB-156). Operator only: the server sends a
/// typed job to the chosen machine's runner and never executes shell itself.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentLaunchRequest {
    pub agent_name: String,
    /// Machine name as configured in `[[launch.machines]]` on the server.
    pub machine: String,
    #[serde(default)]
    pub area: String,
    pub model: String,
    #[serde(default)]
    pub opening_prompt: String,
    #[serde(default)]
    pub persistent: bool,
    /// `off`, `always` or `on-failure`. Requires `persistent` unless `off`.
    #[serde(default)]
    pub restart_policy: String,
}

/// One configured launch machine, as the form sees it. Deliberately carries no
/// runner URL and no secret: only whether the machine is configured enough to
/// attempt a launch.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentLaunchMachine {
    pub name: String,
    pub available: bool,
}

/// `POST /api/agents/launch` response, and one `agent_launches` row.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentLaunchRecord {
    pub launch_id: i64,
    pub agent_name: String,
    pub machine: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub area: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub model: String,
    pub persistent: bool,
    pub restart_policy: String,
    /// `pending`, `launched` or `failed`.
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_by_login: Option<String>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

/// One automation trigger's effective settings (BB-164). Every trigger is
/// disabled until the operator enables it; `max_runs_per_day` of 0 means no
/// daily cap (cooldown still applies). `runs_today` counts acquired runs
/// (started, ran, failed) on the current UTC day.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutomationSetting {
    pub key: String,
    pub label: String,
    pub description: String,
    pub enabled: bool,
    pub owner: String,
    pub cooldown_mins: i64,
    pub max_runs_per_day: i64,
    pub runs_today: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_at: Option<chrono::DateTime<chrono::Utc>>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

/// `PUT /api/automation/settings/{key}` body.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AutomationSettingsUpdate {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub owner: String,
    #[serde(default)]
    pub cooldown_mins: i64,
    #[serde(default)]
    pub max_runs_per_day: i64,
}

/// One `automation_runs` row: an acquired run, a failure, or a refusal.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutomationRunRecord {
    pub id: i64,
    pub trigger_key: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue_id: Option<i64>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

/// `POST /api/automation/{key}/acquire` body.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AutomationAcquireRequest {
    #[serde(default)]
    pub detail: String,
}

/// Acquire answer: `allowed` carries the run id to finish later; `disabled`
/// writes no row; `cap_reached` and `cooldown` record the refusal.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutomationAcquireResponse {
    pub trigger_key: String,
    pub decision: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<i64>,
}

/// `POST /api/automation/runs/{id}/finish` body.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AutomationFinishRequest {
    #[serde(default)]
    pub success: bool,
    #[serde(default)]
    pub detail: String,
}

/// `POST /api/agents/{name}/kill` response. Kill removes the name instead of
/// leaving a killed roster row, so there is no roster entry to return.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentRemoval {
    pub agent_name: String,
    pub removed: bool,
    pub claims_released: i64,
    pub profile_removed: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct IssueFilter {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<Status>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cycle_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub epic_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assignee_id: Option<i64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub mine: bool,
    /// Page size. Omitted means the server default (500), capped at 2000.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// Rows to skip, for pagination with `limit`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offset: Option<u32>,
    /// Set by the server from the session: only issues in projects this user
    /// can read. Not part of the public filter contract.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub visible_to_user: Option<i64>,
}

/// File a review request against an issue and the PR under review.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewReviewRequest {
    /// Human login or agent name. Shared records, one field.
    pub reviewer: String,
    /// When omitted the server infers it from a known user, then a known
    /// agent name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewer_kind: Option<crate::ReviewerKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_number: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_repo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl NewReviewRequest {
    pub fn validate(&self) -> Result<(), String> {
        non_empty(&self.reviewer)?;
        if self.reviewer.trim().chars().count() > 120 {
            return Err("reviewer must be 120 characters or fewer".into());
        }
        if self.pr_url.is_none() && self.pr_number.is_none() {
            return Err("a review request needs a pr_url or pr_number".into());
        }
        if let Some(url) = &self.pr_url {
            if !is_safe_http_url(url) {
                return Err("pr_url must be an absolute http(s) URL".into());
            }
        }
        if let Some(repo) = &self.pr_repo {
            if !repo.contains('/') || repo.split('/').filter(|s| !s.is_empty()).count() != 2 {
                return Err("pr_repo must be owner/name".into());
            }
        }
        if let Some(note) = &self.note {
            if note.chars().count() > 4000 {
                return Err("note must be 4000 characters or fewer".into());
            }
        }
        Ok(())
    }
}

/// Record a review outcome. `agent_name` is optional identity for an agent
/// reviewer using a human session; humans omit it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewRequestPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<crate::ReviewState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_name: Option<String>,
}

impl ReviewRequestPatch {
    pub fn validate(&self) -> Result<(), String> {
        if self.state.is_none() && self.note.is_none() {
            return Err("nothing to update".into());
        }
        if let Some(note) = &self.note {
            if note.chars().count() > 4000 {
                return Err("note must be 4000 characters or fewer".into());
            }
        }
        Ok(())
    }
}

// --- approvals ------------------------------------------------------------

/// Constant limits shared by the REST handlers and the MCP tool descriptions.
pub const MAX_APPROVAL_ATTACHMENTS: usize = 8;
pub const MAX_APPROVAL_CHECKLIST: usize = 20;
pub const MAX_APPROVAL_BODY_CHARS: usize = 64_000;

/// A screenshot to attach to an ask. Either point at an artifact already
/// uploaded to the ask's issue (`artifact_id`) or upload base64 data; the
/// server stores uploads in the existing artifact table.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalAttachmentSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caption: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_base64: Option<String>,
}

impl ApprovalAttachmentSpec {
    pub fn validate(&self) -> Result<(), String> {
        if self.artifact_id.is_some() == self.data_base64.is_some() {
            return Err("an attachment needs exactly one of artifact_id or data_base64".into());
        }
        if let Some(caption) = &self.caption {
            if caption.chars().count() > 300 {
                return Err("an attachment caption must be 300 characters or fewer".into());
            }
        }
        Ok(())
    }
}

/// Proposed maintenance window supplied with a maintenance ask or as its own
/// proposal. Times are RFC3339 instants; `timezone` is the IANA name used to
/// render them.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewMaintenanceWindow {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub starts_at: chrono::DateTime<chrono::Utc>,
    pub ends_at: chrono::DateTime<chrono::Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    #[serde(default)]
    pub services: Vec<String>,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub risks: String,
    #[serde(default)]
    pub rollback: String,
    #[serde(default)]
    pub runbook_md: String,
}

impl NewMaintenanceWindow {
    pub fn validate(&self) -> Result<(), String> {
        validate_window(
            self.starts_at,
            self.ends_at,
            &self.services,
            &self.reason,
            &self.risks,
            &self.rollback,
            &self.runbook_md,
        )
    }
}

/// Partial update of a proposed window, used by the agent's proposal endpoint
/// and by an operator sending a revised slot back.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MaintenanceWindowPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starts_at: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ends_at: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub services: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub risks: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollback: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runbook_md: Option<String>,
}

impl MaintenanceWindowPatch {
    pub fn is_empty(&self) -> bool {
        self.title.is_none()
            && self.starts_at.is_none()
            && self.ends_at.is_none()
            && self.timezone.is_none()
            && self.services.is_none()
            && self.reason.is_none()
            && self.risks.is_none()
            && self.rollback.is_none()
            && self.runbook_md.is_none()
    }
}

fn validate_window(
    starts_at: chrono::DateTime<chrono::Utc>,
    ends_at: chrono::DateTime<chrono::Utc>,
    services: &[String],
    reason: &str,
    risks: &str,
    rollback: &str,
    runbook_md: &str,
) -> Result<(), String> {
    if ends_at <= starts_at {
        return Err("a maintenance window must end after it starts".into());
    }
    let minutes = (ends_at - starts_at).num_minutes();
    if minutes < 15 {
        return Err("a maintenance window must be at least 15 minutes".into());
    }
    if minutes > 24 * 60 {
        return Err("a maintenance window must be 24 hours or less".into());
    }
    if services.len() > 50 {
        return Err("a window may list at most 50 services".into());
    }
    if services
        .iter()
        .any(|s| s.trim().is_empty() || s.chars().count() > 120)
    {
        return Err("each service name must be 1 to 120 characters".into());
    }
    for (name, value) in [
        ("reason", reason),
        ("risks", risks),
        ("rollback", rollback),
        ("runbook_md", runbook_md),
    ] {
        if value.chars().count() > 20_000 {
            return Err(format!("{name} must be 20000 characters or fewer"));
        }
    }
    Ok(())
}

/// Create an ask as the owning agent. `project` and `issue` are a key/id; the
/// issue wins for the project when both are supplied.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewApprovalAsk {
    pub agent_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<crate::ApprovalKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub urgency: Option<crate::ApprovalUrgency>,
    pub title: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub body_md: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<String>,
    #[serde(default)]
    pub checklist: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub risk_md: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollback_md: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline: Option<String>,
    #[serde(default)]
    pub attachments: Vec<ApprovalAttachmentSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<NewMaintenanceWindow>,
}

impl NewApprovalAsk {
    pub fn validate(&self) -> Result<(), String> {
        non_empty(&self.agent_name)?;
        non_empty(&self.title)?;
        if self.title.chars().count() > 300 {
            return Err("title must be 300 characters or fewer".into());
        }
        validate_ask_body(&self.summary, &self.body_md, &self.checklist)?;
        if let Some(kind) = self.kind {
            if kind == crate::ApprovalKind::Maintenance && self.window.is_none() {
                return Err("a maintenance ask needs a proposed window".into());
            }
            if kind != crate::ApprovalKind::Maintenance && self.window.is_some() {
                return Err("only a maintenance ask can carry a window".into());
            }
        }
        if self.attachments.len() > MAX_APPROVAL_ATTACHMENTS {
            return Err(format!(
                "an ask may carry at most {MAX_APPROVAL_ATTACHMENTS} screenshots"
            ));
        }
        for attachment in &self.attachments {
            attachment.validate()?;
        }
        if let Some(window) = &self.window {
            window.validate()?;
        }
        Ok(())
    }
}

/// Resubmit the same ask after a changes request. Omitted fields keep their
/// current value; attachments append to the existing gallery.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalRevision {
    pub agent_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_md: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub urgency: Option<crate::ApprovalUrgency>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checklist: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub risk_md: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollback_md: Option<String>,
    #[serde(
        default,
        deserialize_with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub expires_at: Option<Option<chrono::DateTime<chrono::Utc>>>,
    #[serde(
        default,
        deserialize_with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub deadline: Option<Option<String>>,
    #[serde(default)]
    pub attachments: Vec<ApprovalAttachmentSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<MaintenanceWindowPatch>,
}

impl ApprovalRevision {
    pub fn validate(&self) -> Result<(), String> {
        non_empty(&self.agent_name)?;
        if let Some(title) = &self.title {
            non_empty(title)?;
        }
        if let Some(checklist) = &self.checklist {
            validate_checklist(checklist)?;
        }
        if self.attachments.len() > MAX_APPROVAL_ATTACHMENTS {
            return Err(format!(
                "a revision may carry at most {MAX_APPROVAL_ATTACHMENTS} screenshots"
            ));
        }
        for attachment in &self.attachments {
            attachment.validate()?;
        }
        Ok(())
    }
}

/// A non-decision message in the ask thread. An agent supplies its identity;
/// an operator omits `agent_name`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalComment {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub body_md: String,
}

impl ApprovalComment {
    pub fn validate(&self) -> Result<(), String> {
        non_empty(&self.body_md)?;
        if self.body_md.chars().count() > MAX_APPROVAL_BODY_CHARS {
            return Err(format!(
                "a comment must be {MAX_APPROVAL_BODY_CHARS} characters or fewer"
            ));
        }
        Ok(())
    }
}

/// Operator decision. `agent_name` is supplied by a caller acting as an agent
/// so the server can refuse it explicitly instead of silently accepting.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalDecisionInput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_name: Option<String>,
    pub decision: crate::ApprovalDecision,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note_md: Option<String>,
    /// A revised slot to record with the decision. Approving uses it as the
    /// approved window; any other decision leaves the window proposed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<MaintenanceWindowPatch>,
}

impl ApprovalDecisionInput {
    pub fn validate(&self) -> Result<(), String> {
        if let Some(note) = &self.note_md {
            if note.chars().count() > MAX_APPROVAL_BODY_CHARS {
                return Err(format!(
                    "a decision note must be {MAX_APPROVAL_BODY_CHARS} characters or fewer"
                ));
            }
        }
        Ok(())
    }
}

/// Withdraw as the owning agent. `agent_name` is required.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalWithdrawal {
    pub agent_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// A freeze period for the maintenance calendar. Created by an operator.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewFreezePeriod {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    pub label: String,
    pub starts_at: chrono::DateTime<chrono::Utc>,
    pub ends_at: chrono::DateTime<chrono::Utc>,
}

impl NewFreezePeriod {
    pub fn validate(&self) -> Result<(), String> {
        non_empty(&self.label)?;
        if self.label.chars().count() > 200 {
            return Err("a freeze label must be 200 characters or fewer".into());
        }
        if self.ends_at <= self.starts_at {
            return Err("a freeze must end after it starts".into());
        }
        Ok(())
    }
}

/// Define a maintenance window on its own (an ask may be created after it) or
/// replace a proposal. Always creates/replaces the ask's window when `ask_id`
/// is present; otherwise it creates a standalone window row.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewMaintenanceProposal {
    pub agent_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask_id: Option<i64>,
    #[serde(flatten)]
    pub window: NewMaintenanceWindow,
    /// Optional ask context when this proposal should create an ask too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask_body_md: Option<String>,
}

fn validate_ask_body(summary: &str, body_md: &str, checklist: &[String]) -> Result<(), String> {
    if summary.chars().count() > 1000 {
        return Err("summary must be 1000 characters or fewer".into());
    }
    if body_md.chars().count() > MAX_APPROVAL_BODY_CHARS {
        return Err(format!(
            "body_md must be {MAX_APPROVAL_BODY_CHARS} characters or fewer"
        ));
    }
    validate_checklist(checklist)
}

fn validate_checklist(checklist: &[String]) -> Result<(), String> {
    if checklist.len() > MAX_APPROVAL_CHECKLIST {
        return Err(format!(
            "a checklist may have at most {MAX_APPROVAL_CHECKLIST} items"
        ));
    }
    if checklist
        .iter()
        .any(|item| item.trim().is_empty() || item.chars().count() > 500)
    {
        return Err("each checklist item must be 1 to 500 characters".into());
    }
    Ok(())
}

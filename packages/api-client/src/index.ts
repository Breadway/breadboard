// TypeScript client for breadboard-server (REST + SSE).
//
// Mirrors the routes in Documentation.md. All `/api/*` calls send credentials
// (session cookie) and throw `ApiError` on non-2xx.

export type Status = "backlog" | "todo" | "doing" | "review" | "done";
export type Priority = "none" | "low" | "medium" | "high" | "urgent";
export type IssueType = "issue" | "pr";
export type LinkKind = "blocks" | "blocked-by" | "relates-to" | "closes" | "closed-by";

export const STATUSES: Status[] = ["backlog", "todo", "doing", "review", "done"];
export const PRIORITIES: Priority[] = ["none", "low", "medium", "high", "urgent"];

export interface Health {
  status: string;
  version: string;
  db: boolean;
  dev_login?: boolean;
  github_login?: boolean;
  forgejo_login?: boolean;
}

export type GitProvider = "forgejo" | "github";

export interface ConnectionView {
  connected: boolean;
  login?: string;
  avatar_url?: string;
}

export interface GitHubInstallation {
  id: number;
  account_login: string;
  account_type: string;
}

export interface Connections {
  forgejo_configured: boolean;
  github_configured: boolean;
  forgejo: ConnectionView;
  github: ConnectionView;
  github_installations: GitHubInstallation[];
}

export interface ProjectShare {
  user_id: number;
  login: string;
  display_name: string;
  avatar_url: string | null;
  role: "owner" | "editor" | "viewer";
}

export interface ProjectInvite {
  id: number;
  role: "editor" | "viewer";
  created_at: string;
  expires_at: string;
}

export interface InvitePreview {
  project_name: string;
  invited_by: string;
  role: "editor" | "viewer";
  /** The signed-in caller already has everything this link gives. */
  joined: boolean;
}

export interface GitHubRepo {
  full_name: string;
  private: boolean;
  installation: string;
}

export interface User {
  id: number;
  forgejo_id: number;
  login: string;
  display_name: string;
  avatar_url: string | null;
  /** True for the instance owner (the oldest account). */
  is_owner?: boolean;
  /** Principal kind of the credential behind `/api/me` (BB-258). */
  principal_kind?: string;
}

export type RemoteRole = "primary" | "mirror";

export interface ProjectRemote {
  id: number;
  project_id: number;
  provider: GitProvider;
  repo: string;
  role: RemoteRole;
  base_branch?: string | null;
  enabled: boolean;
}

export interface Project {
  id: number;
  key: string;
  name: string;
  forgejo_repo: string | null;
  provider: GitProvider;
  owner_id: number | null;
  visibility: "public" | "private";
  member_count: number;
  remotes?: ProjectRemote[];
  mirror_comments?: boolean;
  mirror_labels?: boolean;
  next_number: number;
  archived: boolean;
}

export interface CheckRun {
  name: string;
  status: string;
  conclusion?: string | null;
  url?: string | null;
}

export interface PrCiState {
  issue_id: number;
  provider: GitProvider;
  pr_state: string;
  review_decision?: string | null;
  head_sha?: string | null;
  checks: CheckRun[];
  updated_at: string;
}

export interface SyncHealthView {
  provider: GitProvider;
  repo: string;
  role: RemoteRole;
  project_key?: string | null;
  enabled: boolean;
  last_event_at?: string | null;
  last_reconcile_at?: string | null;
  last_synced_at?: string | null;
  last_error?: string | null;
  head_sha?: string | null;
}

export interface FlipPreviewEntry {
  key: string;
  forgejo_ref?: ForgejoRef | null;
  github_ref?: ForgejoRef | null;
  state: string;
  warnings: string[];
}

export interface FlipPreview {
  project_key: string;
  from_provider: GitProvider;
  to_provider: GitProvider;
  ready: boolean;
  entries: FlipPreviewEntry[];
  warnings: string[];
}

export interface Epic {
  id: number;
  key: string;
  title: string;
  description: string | null;
  project_id: number | null;
  archived: boolean;
  created_at: string;
  updated_at: string;
}

export interface Cycle {
  id: number;
  name: string;
  starts_on: string;
  ends_on: string;
  closed: boolean;
  project_ids: number[];
}

export interface NewCycle {
  name: string; starts_on: string; ends_on: string; project_ids?: number[];
}

export interface ForgejoRef {
  repo: string;
  number: number;
  provider: GitProvider;
}

export interface IssueLink {
  kind: LinkKind;
  target_id: number;
}

export interface Issue {
  id: number;
  key: string;
  project_id: number;
  title: string;
  body: string;
  status: Status;
  priority: Priority;
  type: IssueType;
  estimate: number | null;
  assignee_id: number | null;
  reporter_id: number | null;
  epic_id: number | null;
  cycle_id: number | null;
  labels: string[];
  links: IssueLink[];
  /** Most recent release handoff note, when one exists. */
  last_handoff?: HandoffNote | null;
  forgejo_ref: ForgejoRef | null;
  provider: GitProvider;
  /** Mirror-provider counterpart ref (BB-366), when seen on the secondary remote. */
  secondary_ref?: ForgejoRef | null;
  /** Read-only PR visibility (BB-366 §4). */
  pr_state?: string | null;
  review_decision?: string | null;
  head_sha?: string | null;
  checks?: CheckRun[];
  milestone: string | null;
  created_at: string;
  updated_at: string;
}

/** One session that touched an issue. Survives release. */
export interface IssueSession {
  issue_id: number;
  key: string;
  title: string;
  status: Status;
  session_id: string;
  agent_name: string;
  first_seen: string;
  last_seen: string;
  last_state: AgentState | null;
}

/** A required release handoff: what is done, what is next, what is risky. */
export interface HandoffNote {
  id: number;
  issue_id: number;
  key: string;
  session_id: string | null;
  agent_name: string;
  mode: ClaimMode;
  state: AgentState;
  note: string;
  created_at: string;
}

export interface Comment {
  id: number;
  issue_id: number;
  author_id: number | null;
  author_login?: string;
  author_display_name?: string;
  body: string;
  external_id: number | null;
  secondary_external_id?: number | null;
  source_provider?: GitProvider | null;
  external_url?: string | null;
  created_at: string;
  updated_at: string;
}

export type IssueDetail = Issue & { comments: Comment[]; sessions: IssueSession[]; pr_ci?: PrCiState | null };

export type EpicView = Epic & {
  progress: Record<string, number>;
  total: number;
};

export interface ActivityEntry {
  field: string;
  old_value: string | null;
  new_value: string | null;
  source: string;
  actor: string | null;
  at: string;
}

export type ReviewState = "requested" | "accepted" | "changes_requested" | "approved";
export type ReviewerKind = "human" | "agent";

/** One reviewer on one issue/PR pair. Humans and agents share the record. */
export interface ReviewRequest {
  id: number;
  issue_id: number;
  issue_key: string;
  issue_title: string;
  issue_status: Status;
  pr_url: string | null;
  pr_number: number | null;
  pr_repo: string | null;
  requested_by: number | null;
  requested_by_login: string | null;
  reviewer_id: number | null;
  reviewer: string;
  reviewer_kind: ReviewerKind;
  state: ReviewState;
  note: string | null;
  requested_at: string;
  updated_at: string;
  responded_at: string | null;
  escalated_at: string | null;
}

export interface NewReviewRequest {
  reviewer: string;
  reviewer_kind?: ReviewerKind;
  pr_url?: string;
  pr_number?: number;
  pr_repo?: string;
  note?: string;
}

export interface ReviewRequestPatch {
  state?: ReviewState;
  note?: string;
  agent_name?: string;
}


// --- approvals (BB-252/BB-253) -------------------------------------------

export type ApprovalKind = "approval" | "info" | "maintenance";
export type ApprovalUrgency = "low" | "normal" | "high";
export type ApprovalStatus =
  | "pending"
  | "approved"
  | "declined"
  | "changes"
  | "answered"
  | "withdrawn"
  | "expired";
export type ApprovalEventKind =
  | "created"
  | "revised"
  | "comment"
  | "approved"
  | "declined"
  | "changes"
  | "info"
  | "withdrawn"
  | "expired";
export type ApprovalActorKind = "agent" | "human" | "system";
/** What the operator decides. `info` sends instructions and closes the ask. */
export type ApprovalDecision = "approve" | "decline" | "changes" | "info";
export type MaintenanceStatus =
  | "proposed"
  | "approved"
  | "in_progress"
  | "completed"
  | "cancelled";

export interface ApprovalEvent {
  id: number;
  ask_id: number;
  kind: ApprovalEventKind;
  actor_kind: ApprovalActorKind;
  actor_name: string;
  body_md: string;
  created_at: string;
  /** Revision number, decision, revised window and similar context. */
  meta: Record<string, string>;
}

/** Screenshot linked to an ask. The file itself lives in the artifact store. */
export interface ApprovalAttachment {
  id: number;
  ask_id: number;
  artifact_id: number;
  caption: string;
  sort: number;
  filename: string;
  mime: string;
  size: number;
  created_at: string;
}

export interface MaintenanceWindow {
  id: number;
  ask_id: number | null;
  project_id: number | null;
  project_key: string | null;
  agent_name: string;
  title: string;
  starts_at: string;
  ends_at: string;
  timezone: string;
  services: string[];
  reason: string;
  risks: string;
  rollback: string;
  runbook_md: string;
  status: MaintenanceStatus;
  decided_by: number | null;
  decided_at: string | null;
  created_at: string;
  updated_at: string;
}

/** A change freeze or blackout. Overlaps are shown, never blocking. */
export interface FreezePeriod {
  id: number;
  project_id: number | null;
  project_key: string | null;
  label: string;
  starts_at: string;
  ends_at: string;
  created_at: string;
}

export interface ApprovalAsk {
  id: number;
  project_id: number | null;
  project_key: string | null;
  project_name: string | null;
  issue_id: number | null;
  issue_key: string | null;
  issue_title: string | null;
  issue_status: Status | null;
  agent_name: string;
  session_id: string | null;
  kind: ApprovalKind;
  urgency: ApprovalUrgency;
  title: string;
  summary: string;
  body_md: string;
  environment: string | null;
  status: ApprovalStatus;
  revision: number;
  checklist: string[];
  risk_md: string | null;
  rollback_md: string | null;
  expires_at: string | null;
  deadline: string | null;
  /** True while the newest event is newer than your read cursor. */
  unread: boolean;
  decided_by: number | null;
  decided_by_login: string | null;
  decided_at: string | null;
  decision_note_md: string | null;
  created_at: string;
  updated_at: string;
  events: ApprovalEvent[];
  attachments: ApprovalAttachment[];
  window: MaintenanceWindow | null;
}

export interface ApprovalCounts {
  needs: number;
  unread: number;
  all: number;
  approval: number;
  maintenance: number;
  info: number;
  changes: number;
  answered: number;
}

/** Either an artifact already on the ask's issue, or an upload. */
export interface ApprovalAttachmentSpec {
  artifact_id?: number;
  caption?: string;
  filename?: string;
  mime?: string;
  data_base64?: string;
}

export interface NewApprovalAsk {
  agent_name: string;
  session_id?: string;
  project?: string;
  issue?: string;
  kind?: ApprovalKind;
  urgency?: ApprovalUrgency;
  title: string;
  summary?: string;
  body_md?: string;
  environment?: string;
  checklist?: string[];
  risk_md?: string;
  rollback_md?: string;
  expires_at?: string;
  deadline?: string;
  attachments?: ApprovalAttachmentSpec[];
  window?: NewMaintenanceWindow;
}

export interface NewMaintenanceWindow {
  project?: string;
  title?: string;
  starts_at: string;
  ends_at: string;
  timezone?: string;
  services?: string[];
  reason?: string;
  risks?: string;
  rollback?: string;
  runbook_md?: string;
}

export interface MaintenanceWindowPatch {
  title?: string;
  starts_at?: string;
  ends_at?: string;
  timezone?: string;
  services?: string[];
  reason?: string;
  risks?: string;
  rollback?: string;
  runbook_md?: string;
}

/** Identity for moving a proposed window from an agent. */
export interface MaintenanceWindowUpdate extends MaintenanceWindowPatch {
  agent_name: string;
  session_id?: string;
}

export interface ApprovalRevision {
  agent_name: string;
  session_id?: string;
  title?: string;
  summary?: string;
  body_md?: string;
  urgency?: ApprovalUrgency;
  checklist?: string[];
  risk_md?: string;
  rollback_md?: string;
  expires_at?: string | null;
  deadline?: string | null;
  attachments?: ApprovalAttachmentSpec[];
  window?: MaintenanceWindowPatch;
}

export interface ApprovalCommentInput {
  body_md: string;
  agent_name?: string;
  session_id?: string;
}

export interface ApprovalDecisionInput {
  decision: ApprovalDecision;
  note_md?: string;
  window?: MaintenanceWindowPatch;
}

export interface ApprovalWithdrawal {
  agent_name: string;
  session_id?: string;
  note?: string;
}

export interface NewFreezePeriod {
  project?: string;
  label: string;
  starts_at: string;
  ends_at: string;
}

export interface ApprovalListOptions {
  filter?: "needs" | "all" | "approval" | "maintenance" | "info" | "changes" | "answered";
  status?: ApprovalStatus;
  kind?: ApprovalKind;
  project?: string;
  issue?: string;
  urgency?: ApprovalUrgency;
  agent?: string;
  unread?: boolean;
  q?: string;
  limit?: number;
  offset?: number;
}

export type NotificationKind =
  | "assigned"
  | "mention"
  | "cycle_started"
  | "cycle_ended"
  | "review"
  | "digest";

export interface Notification {
  id: number;
  user_id: number;
  kind: NotificationKind;
  issue_id: number | null;
  body: string;
  read: boolean;
  created_at: string;
}

export interface Inbox {
  unread: number;
  notifications: Notification[];
}

export interface NotificationPrefs {
  assigned: boolean;
  mention: boolean;
  cycle: boolean;
  digest: boolean;
  /** Receive Gotify pings for urgent and incident approval asks. */
  approvals: boolean;
}

export interface RepoView {
  provider: GitProvider;
  repo: string;
  role?: RemoteRole;
  project_key: string | null;
  enabled: boolean;
  last_synced_at: string | null;
}

export interface GitHubConnectChoice {
  repo: string;
  key?: string;
  name?: string;
}

export interface GitHubConnectResult {
  connected: RepoView[];
  errors: string[];
}

export interface ImportRequest {
  /** Project key to file everything under. */
  project: string;
  markdown: string;
  dry_run?: boolean;
  repair?: boolean;
}

export interface ImportResult {
  epics_created: string[];
  issues_created: string[];
  skipped: string[];
  remote_would_create: string[];
  pending_writebacks: { key: string; error: string }[];
}

export interface NewIssue {
  title: string;
  body?: string;
  project?: string;
  status?: Status;
  priority?: Priority;
  estimate?: number | null;
  assignee_id?: number | null;
  epic_id?: number | null;
  cycle_id?: number | null;
  labels?: string[];
}

export interface IssuePatch {
  title?: string;
  body?: string;
  status?: Status;
  priority?: Priority;
  estimate?: number | null;
  assignee_id?: number | null;
  epic_id?: number | null;
  cycle_id?: number | null;
  labels?: string[];
  links?: IssueLink[];
}

export interface IssueFilter {
  project?: string;
  status?: Status;
  cycle_id?: number;
  epic_id?: number;
  assignee_id?: number;
  mine?: boolean;
  /** Page size. The server defaults to 500 and caps at 2000. */
  limit?: number;
  offset?: number;
}

export type AgentState =
  | "planned"
  | "implementing"
  | "awaiting-review"
  | "reworking"
  | "awaiting-ci"
  | "awaiting-merge"
  | "verifying"
  | "blocked"
  | "needs-user"
  | "done";

export type ClaimMode = "exclusive" | "intent";

export const AGENT_STATES: AgentState[] = [
  "planned",
  "implementing",
  "awaiting-review",
  "reworking",
  "awaiting-ci",
  "awaiting-merge",
  "verifying",
  "blocked",
  "needs-user",
  "done",
];

/** Only absolute http(s) URLs may become links (blocks javascript: etc). */
export function safeHttpUrl(url: string | null | undefined): string | null {
  if (!url) return null;
  const u = url.trim();
  return /^https?:\/\/[^\s]+$/i.test(u) ? u : null;
}

export interface AgentClaim {
  id: number;
  issue_id: number;
  key: string;
  issue_title: string;
  issue_status: Status;
  claimed_by: number;
  claimed_by_login: string;
  agent_name: string;
  message: string | null;
  mode: ClaimMode;
  session_id: string | null;
  state: AgentState;
  note: string | null;
  branch: string | null;
  worktree: string | null;
  repo: string | null;
  pr_url: string | null;
  pr_number: number | null;
  head_sha: string | null;
  board_status: Status;
  claimed_at: string;
  updated_at: string;
  last_heartbeat: string;
}

export interface ClaimUpsert {
  agent_name: string;
  /** One-line message shown under the agent name (max 120 chars). */
  message?: string;
  /** exclusive (default): real work, first-wins. intent: soft reservation. */
  mode?: ClaimMode;
  session_id?: string;
  state?: AgentState;
  note?: string;
  branch?: string;
  worktree?: string;
  repo?: string;
  pr_url?: string;
  pr_number?: number;
  head_sha?: string;
}

export interface ClaimUpdate {
  agent_name?: string;
  state?: AgentState;
  message?: string | null;
  session_id?: string | null;
  note?: string | null;
  branch?: string | null;
  worktree?: string | null;
  repo?: string | null;
  pr_url?: string | null;
  pr_number?: number | null;
  head_sha?: string | null;
}

export type ChatRoomKind = "room" | "dm";
export type ChatAuthorKind = "agent" | "human";

export interface ChatUpload {
  id: number;
  filename: string;
  mime: string;
  size: number;
}

export type ArtifactKind = "bench" | "screenshot" | "ci-log" | "diff" | "trace" | "other";

export const ARTIFACT_KINDS: ArtifactKind[] = [
  "bench",
  "screenshot",
  "ci-log",
  "diff",
  "trace",
  "other",
];

/** Immutable evidence attached to an issue. */
export interface IssueArtifact {
  id: number;
  issue_id: number;
  kind: ArtifactKind;
  /** Optional comment this evidence belongs to. */
  comment_id: number | null;
  /** Optional review request key or URL. */
  review_ref: string | null;
  filename: string;
  mime: string;
  size: number;
  /** Agent name, or `human:<login>` for a web upload. */
  uploader_agent: string;
  session_id: string | null;
  created_at: string;
  expires_at: string;
}

export interface NewIssueArtifact {
  filename: string;
  kind: ArtifactKind;
  data_base64: string;
  mime?: string;
  comment_id?: number | null;
  review_ref?: string | null;
  agent_name?: string;
  session_id?: string;
}

export type ChatMessageKind = "message" | "summary";

export interface ChatMention {
  name: string;
  slug: string;
  kind: "agent" | "human" | "room";
}

export interface ChatMessage {
  id: number;
  room_id: number;
  author_member: string;
  author_display: string;
  author_kind: ChatAuthorKind;
  /** Missing on older servers, where every message is a normal one. */
  message_kind?: ChatMessageKind;
  body: string;
  attachments: ChatUpload[];
  created_at: string;
}

export type ChatPushKind = "dm" | "ping" | "room";

export interface ChatPush {
  id: number;
  kind: ChatPushKind;
  room_id: number;
  room_name: string | null;
  message: ChatMessage;
}

export interface ChatRoom {
  id: number;
  kind: ChatRoomKind;
  name: string | null;
  description: string | null;
  /** Primary project for a project channel; its people include every member of project_ids. */
  project_id: number | null;
  /** Every project this channel serves; more than one after channels are merged. */
  project_ids?: number[];
  members: string[];
  /** Messages newer than your read cursor, excluding your own. */
  unread: number;
  last_message: ChatMessage | null;
}

export interface AgentStatusSummary {
  total: number;
  live: number;
  stale: number;
  queued: number;
  done: number;
  active: number;
  review: number;
  verifying: number;
  blocked: number;
  remaining: number;
  line: string;
  claims: AgentClaim[];
}

/** Token and cost roll-up imported from OpenCode's session store. */
export interface UsageTotals {
  /** Billed spend: reported cost from metered providers only. */
  cost: number;
  /** Computed allowance consumption in the selected range. */
  allowance_usd: number;
  /**
   * Metered tokens whose source rows reported no cost. No price source exists
   * for them, so clients label the spend unpriced instead of showing $0.
   */
  unpriced_tokens: number;
  /** Allowance tokens with no rate configured for that model. */
  unrated_tokens: number;
  input_tokens: number;
  output_tokens: number;
  reasoning_tokens: number;
  cache_read_tokens: number;
  cache_write_tokens: number;
  total_tokens: number;
  session_count: number;
}

/** What the share fields in one summary are a fraction of. */
export type UsageShareBasis = "cost" | "allowance" | "dollars" | "tokens";

export interface UsageModelShare {
  model: string;
  provider?: string;
  billing: "metered" | "allowance";
  /** Billed cost for a metered row; always 0 for an allowance row. */
  cost: number;
  /** Computed allowance consumption for an allowance row; 0 for metered. */
  allowance_usd: number;
  unpriced_tokens: number;
  unrated_tokens: number;
  total_tokens: number;
  /** Fraction of the subject's dollars, or of its tokens when none exist. */
  share: number;
}

export interface UsageAgentShare {
  agent_name: string;
  cost: number;
  allowance_usd: number;
  unpriced_tokens: number;
  unrated_tokens: number;
  total_tokens: number;
  share: number;
}

export interface UsageSession {
  session_id: string;
  agent_name?: string;
  cost: number;
  allowance_usd: number;
  unpriced_tokens: number;
  unrated_tokens: number;
  total_tokens: number;
  first_day: string;
  last_day: string;
  models: string[];
}

/** One rolling rate-limit window over a model's monthly allowance. */
export interface UsageAllowanceWindow {
  label: "5h" | "weekly" | "monthly";
  used_usd: number;
  /** The window's share of the monthly allowance (20%, 50%, 100%). */
  limit_usd: number;
  over_limit: boolean;
  from: string;
  to: string;
}

export interface UsageModelAllowance {
  provider: string;
  model: string;
  /** Monthly allowance for this model. */
  allowance_usd: number;
  plan_price_usd: number;
  /** Monthly allowance divided by plan price, not a price multiplier. */
  multiplier: number;
  /** Computed consumption in the selected range. */
  used_usd: number;
  unrated_tokens: number;
  windows: UsageAllowanceWindow[];
}

export interface UsageSummary extends UsageTotals {
  api_equivalent?: {
    usd: number;
    unrated_tokens: number;
    shared: boolean;
    models: { provider: string | null; model: string; usd: number; total_tokens: number; unrated_tokens: number }[];
  };
  subject: string;
  kind: "agent" | "issue";
  range: string;
  from?: string;
  to: string;
  share_basis: UsageShareBasis;
  models: UsageModelShare[];
  sessions: UsageSession[];
  allowances?: UsageModelAllowance[];
  over_allowance?: boolean;
  agents?: UsageAgentShare[];
  spend_warn_usd: number;
  over_threshold: boolean;
}

/** One automation trigger's effective settings (BB-164). Disabled by default;
 *  max_runs_per_day 0 means no daily cap. */
export interface AutomationSetting {
  key: string;
  label: string;
  description: string;
  enabled: boolean;
  owner: string;
  cooldown_mins: number;
  max_runs_per_day: number;
  runs_today: number;
  last_run_at?: string | null;
  updated_at: string;
}

export interface AutomationSettingsUpdate {
  enabled: boolean;
  owner: string;
  cooldown_mins: number;
  max_runs_per_day: number;
}

/** One automation run audit row: an acquired run, a failure, or a refusal. */
export interface AutomationRunRecord {
  id: number;
  trigger_key: string;
  status: "started" | "ran" | "failed" | "skipped_cap" | "skipped_cooldown";
  detail?: string;
  issue_id?: number | null;
  created_at: string;
  updated_at: string;
}

export interface AutomationAcquireResponse {
  trigger_key: string;
  decision: "allowed" | "disabled" | "cap_reached" | "cooldown";
  run_id?: number | null;
}

export interface UsageSettings {
  /** Global spend warning threshold in USD. 0 disables warnings. */
  spend_warn_usd: number;
}

export interface UsageImportReport {
  path: string;
  sessions: number;
  rows: number;
  skipped_sessions: number;
}

export type UsageRange = "24h" | "7d" | "30d" | "90d" | "all";

/** How the model on a commit was established. */
export type CommitModelSource = "reported" | "session" | "unknown";

/** How a commit lookup found a record for a rewritten SHA. */
export type CommitMatch = "exact" | "patch_id" | "tree_sha";

export interface CommitAttribution {
  id: number;
  repo: string;
  sha: string;
  issue_id: number | null;
  issue_key: string | null;
  agent_name: string;
  session_id: string | null;
  orchestrator: string | null;
  orchestrator_session_id: string | null;
  /** Raw model id, without a provider prefix. Null means unknown. */
  model: string | null;
  provider: string | null;
  model_source: CommitModelSource;
  patch_id: string | null;
  tree_sha: string | null;
  note: string | null;
  created_at: string;
}

export interface CommitLookup {
  repo: string;
  sha: string;
  known: boolean;
  matched_by?: CommitMatch;
  attribution?: CommitAttribution;
  message?: string;
}

/** `POST /api/commits`. `issue` is a key or numeric id. */
export interface NewCommitAttribution {
  repo: string;
  sha: string;
  issue: string;
  agent_name?: string;
  session_id?: string;
  /** Explicit model id; omit to resolve from this exact session or stay unknown. */
  model?: string;
  provider?: string;
  /** `git patch-id --stable`, for matching a rebased commit. */
  patch_id?: string;
  /** Tree SHA, for matching a squash of this commit's branch tip. */
  tree_sha?: string;
  note?: string;
}

/** `POST /api/agents/register`. Omit `agent_name` to ask the server for a
 *  curated name. */
export interface AgentRegister {
  agent_name?: string;
  session_id?: string;
  /** Human-readable OpenCode session title; an empty value never clears one. */
  session_title?: string;
  host?: string;
  pid?: number;
  note?: string;
  /** OpenCode parent session id; the chat plugin reports this. */
  parent_session_id?: string;
  /** Optional orchestrator name; stored as the explicit name edge when known. */
  orchestrator?: string;
}

export interface AgentRegistration {
  agent_name: string;
  /** Two or three other free curated names. */
  alternatives: string[];
  live: boolean;
  paused: boolean;
  session_id?: string | null;
  session_title?: string | null;
  parent_session_id?: string | null;
  /** Explicit parent agent name, which wins over the session edge when set. */
  parent_agent_name?: string | null;
  orchestrator?: string | null;
  orchestrator_session_id?: string | null;
}

/** One roster row: the union of sessions, profiles and claims by lowercased
 *  name. A roster entry may have zero claims. */
export interface AgentRosterEntry {
  agent_name: string;
  session_id?: string | null;
  /** Human-readable session title; absent means the UI shows nothing extra. */
  session_title?: string | null;
  host?: string | null;
  pid?: number | null;
  note?: string | null;
  first_seen?: string | null;
  last_seen?: string | null;
  live: boolean;
  paused: boolean;
  status: "live" | "stale" | "paused";
  /** True when roster maintenance would prune this row. */
  abandoned: boolean;
  /** Why the row qualifies for pruning, when `abandoned` is true. */
  abandoned_reason?: string | null;
  message?: string | null;
  state?: AgentState | null;
  claim_count: number;
  exclusive_count: number;
  intent_count: number;
  /** Live exclusive claim cap for one agent name (default 10). */
  exclusive_limit: number;
  /** Live exclusive claims across this agent's orchestrator tree. */
  orchestrator_exclusive_count: number;
  /** Live exclusive claim cap for one orchestrator tree (default 100). */
  orchestrator_exclusive_limit: number;
  user_id?: number | null;
  login?: string | null;
  paused_by?: number | null;
  paused_by_login?: string | null;
  paused_at?: string | null;
  /** Pin keeps automatic roster maintenance from removing this row. */
  pinned: boolean;
  pinned_by?: number | null;
  pinned_by_login?: string | null;
  pinned_at?: string | null;
  /** Hidden from the default Agents view. Claims and chat identity remain. */
  hidden: boolean;
  hidden_by?: number | null;
  hidden_by_login?: string | null;
  hidden_at?: string | null;
  /** The session that spawned this agent, as reported by the chat plugin. */
  parent_session_id?: string | null;
  /** Explicit parent agent name. When resolvable it wins over the session id. */
  parent_agent_name?: string | null;
  /** Resolved orchestrator: the parent name first, then the parent session. */
  orchestrator?: string | null;
  orchestrator_session_id?: string | null;
  /** Latest launch attempt for this name (BB-156), when launched from the form. */
  launch_id?: number | null;
  launch_machine?: string | null;
  launch_area?: string | null;
  launch_model?: string | null;
  /** True when the latest launch marked this agent persistent. */
  persistent: boolean;
  restart_policy?: string | null;
  /** `pending`, `launched` or `failed` for the latest attempt. */
  launch_status?: string | null;
  /** Why the latest launch failed; shown on the card. */
  launch_error?: string | null;
  /** Active dispatches queueing work for this agent (BB-155), oldest first. */
  dispatches: AgentDispatchQueueEntry[];
}

/** One active dispatch in an agent's queue (BB-155). */
export interface AgentDispatchQueueEntry {
  dispatch_id: number;
  issue_key: string;
  issue_title: string;
  note?: string;
  dispatched_by_login?: string | null;
  dispatched_by_agent_name?: string | null;
}

/** `POST /api/issues/{key}/dispatch` body (BB-155). */
export interface IssueDispatchRequest {
  /** Agent being assigned the issue. */
  agent_name: string;
  /** Dispatching agent name, when an agent dispatches. For an agent
   *  credential this must match the token identity (403 otherwise); under a
   *  human bearer token it is attribution. Omit when a human dispatches. */
  from_agent_name?: string;
  note?: string;
}

/** One `issue_dispatches` row. */
export interface IssueDispatchRecord {
  dispatch_id: number;
  issue_id: number;
  issue_key: string;
  agent_name: string;
  note?: string;
  status: "active" | "claimed" | "cleared";
  dispatched_by_login?: string | null;
  dispatched_by_agent_name?: string | null;
  cleared_reason?: string | null;
  created_at: string;
  updated_at: string;
}

/** `POST /api/agents/launch` body (BB-156). Operator only. */
export interface AgentLaunchRequest {
  agent_name: string;
  machine: string;
  area?: string;
  model: string;
  opening_prompt?: string;
  persistent?: boolean;
  /** `off`, `always` or `on-failure`; requires persistent unless off. */
  restart_policy?: string;
}

/** One `agent_launches` row, as returned by the launch endpoint. */
export interface AgentLaunchRecord {
  launch_id: number;
  agent_name: string;
  machine: string;
  area?: string;
  model?: string;
  persistent: boolean;
  restart_policy: string;
  status: "pending" | "launched" | "failed";
  session_id?: string | null;
  error?: string | null;
  requested_by_login?: string | null;
  created_at: string;
  updated_at: string;
}

/** One configured launch machine for the form. No URL or secret is exposed. */
export interface AgentLaunchMachine {
  name: string;
  available: boolean;
}

/** One typed action in an agent's activity timeline. */
export type AgentEventKind =
  | "registered"
  | "claimed"
  | "released"
  | "state_change"
  | "paused"
  | "removed"
  | "pr_opened"
  | "pr_merged"
  | "ci_result"
  | "chat_sent"
  | "handoff";

export const AGENT_EVENT_KINDS: AgentEventKind[] = [
  "registered",
  "claimed",
  "released",
  "state_change",
  "paused",
  "removed",
  "pr_opened",
  "pr_merged",
  "ci_result",
  "chat_sent",
  "handoff",
];

/** `GET /api/agents/{name}/events` row. Links are optional: a state change
 *  points at an issue, a chat event at a room/message, a PR event at its URL. */
export interface AgentEvent {
  id: number;
  agent_name: string;
  kind: AgentEventKind;
  issue_id?: number | null;
  issue_key?: string | null;
  pr_url?: string | null;
  pr_number?: number | null;
  room_id?: number | null;
  message_id?: number | null;
  summary: string;
  detail?: string | null;
  actor?: string | null;
  at: string;
}

/** Newest-first cursor page; pass `next_before` as `before` for the next. */
export interface AgentEventPage {
  events: AgentEvent[];
  has_more: boolean;
  next_before?: number | null;
}

/** Kill response: the name is removed, so there is no roster entry. */
export interface AgentRemoval {
  agent_name: string;
  removed: boolean;
  claims_released: number;
  profile_removed: boolean;
}

// Mirrors breadboard_core::event::BoardEvent (serde tag = "type").
export type BoardEvent =
  | { type: "card.created"; id: number; key: string }
  | { type: "card.updated"; id: number; key: string }
  | { type: "card.moved"; id: number; key: string; from: Status; to: Status }
  | { type: "card.assigned"; id: number; key: string; assignee_id: number | null }
  | { type: "card.deleted"; id: number; key: string }
  | { type: "cycle.started"; id: number; name: string; issues: number }
  | { type: "cycle.ended"; id: number; name: string }
  | {
      type: "sync.drift";
      issue_id: number;
      key: string;
      field: string;
      breadboard_value: string;
      forgejo_value: string;
      winner: "breadboard" | "forgejo" | "github";
      provider?: string;
      at: string;
    }
  | { type: "notified"; user_id: number }
  | { type: "agent.claimed"; id: number; key: string; agent: string; mode: string; session_id: string | null; state: string }
  | { type: "agent.updated"; id: number; key: string; agent: string; mode: string; session_id: string | null; state: string; claim: AgentClaim }
  | { type: "agent.released"; id: number; key: string }
  | { type: "agent.removed"; agent: string; removed_by: number | null; claims_released: number }
  | { type: "agent.paused"; agent: string; paused_by: number | null }
  | { type: "agent.resumed"; agent: string; resumed_by: number | null }
  | { type: "agent.hidden"; agent: string; hidden_by: number | null }
  | { type: "agent.unhidden"; agent: string; unhidden_by: number | null }
  | { type: "agent.orchestrator"; agent: string; previous: string | null; orchestrator: string | null; changed_by: number | null }
  | { type: "chat.message"; room_id: number; id: number }
  | { type: "chat.room.deleted"; id: number }
  | { type: "approval.updated"; id: number; status: string }
  | { type: "access.changed"; project_id: number }
  | {
      type: "review.updated";
      id: number;
      issue_id: number;
      key: string;
      reviewer: string;
      state: string;
      escalated: boolean;
    };

export class ApiError extends Error {
  constructor(
    readonly status: number,
    message: string,
    /** Structured fields some errors carry, e.g. a 409 name collision. */
    readonly details?: {
      agent_name?: string;
      session_id?: string | null;
      alternatives?: string[];
    },
  ) {
    super(message);
    this.name = "ApiError";
  }
}

export class BreadboardClient {
  readonly baseUrl: string;
  #token?: string;

  /** In a browser, `token` is omitted and the session cookie is used. Outside
   *  a browser (MCP server, scripts), pass a bearer token. */
  constructor(baseUrl = "", token?: string) {
    this.baseUrl = baseUrl.replace(/\/$/, "");
    this.#token = token;
  }

  private async req<T>(method: string, path: string, body?: unknown): Promise<T> {
    const headers: Record<string, string> = {};
    if (body !== undefined) headers["content-type"] = "application/json";
    if (this.#token) headers.authorization = `Bearer ${this.#token}`;
    const res = await fetch(`${this.baseUrl}${path}`, {
      method,
      credentials: "include",
      headers,
      body: body !== undefined ? JSON.stringify(body) : undefined,
    });
    if (!res.ok) {
      let msg = res.statusText;
      let details: ConstructorParameters<typeof ApiError>[2];
      try {
        const j = (await res.json()) as {
          error?: string;
          agent_name?: string;
          session_id?: string | null;
          alternatives?: string[];
        };
        if (j?.error) msg = j.error;
        if (j?.agent_name || j?.session_id || j?.alternatives) {
          details = {
            agent_name: j.agent_name,
            session_id: j.session_id,
            alternatives: j.alternatives,
          };
        }
      } catch {
        /* keep statusText */
      }
      throw new ApiError(res.status, msg, details);
    }
    if (res.status === 204) return undefined as T;
    const text = await res.text();
    if (!text || text.trim() === "") {
      return undefined as T;
    }
    try {
      return JSON.parse(text) as T;
    } catch {
      // tolerate empty or non-JSON body for void endpoints (e.g. older reconcile)
      return undefined as T;
    }
  }

  health = () => this.req<Health>("GET", "/healthz");
  me = () => this.req<User>("GET", "/api/me");

  connections = () => this.req<Connections>("GET", "/api/connections");
  githubDisconnect = () => this.req<void>("POST", "/auth/github/disconnect");
  listGitHubRepos = () => this.req<GitHubRepo[]>("GET", "/api/github/repos");
  connectGithub = (repos: GitHubConnectChoice[]) =>
    this.req<GitHubConnectResult>("POST", "/api/github/connect", { repos });

  listProjects = () => this.req<Project[]>("GET", "/api/projects");
  getProject = (id: number) => this.req<Project>("GET", `/api/projects/${id}`);
  createProject = (p: {
    key: string;
    name: string;
    forgejo_repo?: string;
    provider?: GitProvider;
    visibility?: "public" | "private";
  }) => this.req<Project>("POST", "/api/projects", p);
  updateProject = (
    id: number,
    patch: {
      name?: string;
      archived?: boolean;
      visibility?: "public" | "private";
      provider?: GitProvider;
      forgejo_repo?: string | null;
      mirror_comments?: boolean;
      mirror_labels?: boolean;
    },
  ) => this.req<Project>("PATCH", `/api/projects/${id}`, patch);

  // Project remotes + flip tooling (BB-366).
  listProjectRemotes = (id: number) =>
    this.req<ProjectRemote[]>("GET", `/api/projects/${id}/remotes`);
  addProjectRemote = (
    id: number,
    body: { provider: GitProvider; repo: string; role?: RemoteRole; base_branch?: string },
  ) => this.req<ProjectRemote>("POST", `/api/projects/${id}/remotes`, body);
  updateProjectRemote = (
    id: number,
    remoteId: number,
    patch: { role?: RemoteRole; base_branch?: string | null; enabled?: boolean },
  ) => this.req<ProjectRemote>("PATCH", `/api/projects/${id}/remotes/${remoteId}`, patch);
  removeProjectRemote = (id: number, remoteId: number) =>
    this.req<void>("DELETE", `/api/projects/${id}/remotes/${remoteId}`);
  flipPreview = (id: number, toProvider: GitProvider) =>
    this.req<FlipPreview>("POST", `/api/projects/${id}/flip-preview`, { to_provider: toProvider });
  flipProject = (id: number, toProvider: GitProvider) =>
    this.req<Project>("POST", `/api/projects/${id}/flip`, { to_provider: toProvider });
  rollbackProject = (id: number, toProvider: GitProvider) =>
    this.req<Project>("POST", `/api/projects/${id}/rollback`, { to_provider: toProvider });
  syncHealth = () => this.req<SyncHealthView[]>("GET", "/api/sync/health");
  getIssuePrCi = (key: string) => this.req<PrCiState>("GET", `/api/issues/${key}/pr-ci`);

  listShares = (id: number) => this.req<ProjectShare[]>("GET", `/api/projects/${id}/shares`);
  addShare = (id: number, login: string, role: "editor" | "viewer") =>
    this.req<ProjectShare>("POST", `/api/projects/${id}/shares`, { login, role });
  updateShare = (id: number, userId: number, role: "editor" | "viewer") =>
    this.req<void>("PATCH", `/api/projects/${id}/shares/${userId}`, { role });
  removeShare = (id: number, userId: number) =>
    this.req<void>("DELETE", `/api/projects/${id}/shares/${userId}`);
  listInvites = (id: number) =>
    this.req<ProjectInvite[]>("GET", `/api/projects/${id}/invites`);
  /** `url` is only returned here; the server keeps a hash of its secret. */
  createInvite = (id: number, role: "editor" | "viewer") =>
    this.req<ProjectInvite & { url: string }>("POST", `/api/projects/${id}/invites`, { role });
  revokeInvite = (id: number, inviteId: number) =>
    this.req<void>("DELETE", `/api/projects/${id}/invites/${inviteId}`);
  previewInvite = (token: string) =>
    this.req<InvitePreview>("POST", "/api/invites/preview", { token });
  acceptInvite = (token: string) =>
    this.req<{ project_id: number; project_name: string }>("POST", "/api/invites/accept", { token });
  searchUsers = (q: string) =>
    this.req<User[]>("GET", `/api/users?q=${encodeURIComponent(q)}`);

  listRepos = () => this.req<RepoView[]>("GET", "/api/repos");
  addRepo = (repo: string, key: string, name?: string, provider: GitProvider = "forgejo") =>
    this.req<RepoView>("POST", "/api/repos", { repo, key, name, provider });
  removeRepo = (repo: string, provider: GitProvider = "forgejo") =>
    this.req<void>("DELETE", `/api/repos/${repo}?provider=${provider}`);
  reconcile = () => this.req<void>("POST", "/api/sync/reconcile");
  importMarkdown = (req: ImportRequest) => this.req<ImportResult>("POST", "/api/import", req);

  inbox = (unread = false) =>
    this.req<Inbox>("GET", `/api/notifications${unread ? "?unread=true" : ""}`);
  markRead = (id: number) => this.req<void>("POST", `/api/notifications/${id}/read`);
  markAllRead = () => this.req<void>("POST", "/api/notifications/read-all");
  getNotificationPrefs = () => this.req<NotificationPrefs>("GET", "/api/notifications/prefs");
  setNotificationPrefs = (p: NotificationPrefs) =>
    this.req<NotificationPrefs>("PUT", "/api/notifications/prefs", p);

  listEpics = () => this.req<EpicView[]>("GET", "/api/epics");
  getEpic = (id: number) => this.req<EpicView>("GET", `/api/epics/${id}`);
  createEpic = (e: { key: string; title: string; description?: string; project_id?: number }) =>
    this.req<Epic>("POST", "/api/epics", e);
  updateEpic = (
    id: number,
    patch: { title?: string; description?: string | null; archived?: boolean },
  ) => this.req<Epic>("PATCH", `/api/epics/${id}`, patch);
  deleteEpic = (id: number) => this.req<void>("DELETE", `/api/epics/${id}`);

  listCycles = () => this.req<Cycle[]>("GET", "/api/cycles");
  createCycle = (c: NewCycle) =>
    this.req<Cycle>("POST", "/api/cycles", c);
  updateCycle = (id: number, patch: { project_ids: number[] }) =>
    this.req<Cycle>("PATCH", `/api/cycles/${id}`, patch);
  startCycle = (id: number) => this.req<Cycle>("POST", `/api/cycles/${id}/start`);
  endCycle = (id: number) => this.req<Cycle>("POST", `/api/cycles/${id}/end`);

  listIssues = (filter: IssueFilter = {}) => {
    const q = new URLSearchParams();
    for (const [k, v] of Object.entries(filter)) {
      if (v !== undefined && v !== false) q.set(k, String(v));
    }
    const qs = q.toString();
    return this.req<Issue[]>("GET", `/api/issues${qs ? `?${qs}` : ""}`);
  };
  /** Every page for a filter. `listIssues` returns one bounded page; callers
   *  that need the full set (MCP tools, scripts) use this. */
  listAllIssues = async (filter: IssueFilter = {}): Promise<Issue[]> => {
    const pageSize = filter.limit ?? 500;
    const out: Issue[] = [];
    for (let pageNo = 0; pageNo < 40; pageNo++) {
      const offset = (filter.offset ?? 0) + pageNo * pageSize;
      const page = await this.listIssues({ ...filter, limit: pageSize, offset });
      out.push(...page);
      if (page.length < pageSize) break;
    }
    return out;
  };
  getIssue = (key: string) => this.req<IssueDetail>("GET", `/api/issues/${key}`);
  createIssue = (i: NewIssue) => this.req<Issue>("POST", "/api/issues", i);
  patchIssue = (key: string, patch: IssuePatch) =>
    this.req<Issue>("PATCH", `/api/issues/${key}`, patch);
  deleteIssue = (key: string) => this.req<void>("DELETE", `/api/issues/${key}`);
  moveIssueProject = (key: string, project: string) =>
    this.req<Issue>("PUT", `/api/issues/${key}/project`, { project });
  addComment = (key: string, body: string) =>
    this.req<Comment>("POST", `/api/issues/${key}/comments`, { body });
  /** Text that stays on breadboard. Refused unless you can edit the project. */
  getPrivateNote = (key: string) =>
    this.req<{ body: string; updated_at: string }>(
      "GET",
      `/api/issues/${encodeURIComponent(key)}/private`,
    );
  getActivity = (key: string) =>
    this.req<ActivityEntry[]>("GET", `/api/issues/${key}/activity`);
  listIssueCommits = (key: string) =>
    this.req<CommitAttribution[]>("GET", `/api/issues/${key}/commits`);
  recordCommit = (commit: NewCommitAttribution) =>
    this.req<CommitAttribution>("POST", "/api/commits", commit);
  getCommitAttribution = (
    repo: string,
    sha: string,
    opts: { patch_id?: string; tree_sha?: string } = {},
  ) => {
    const q = new URLSearchParams({ repo, sha });
    if (opts.patch_id) q.set("patch_id", opts.patch_id);
    if (opts.tree_sha) q.set("tree_sha", opts.tree_sha);
    return this.req<CommitLookup>("GET", `/api/commits/lookup?${q.toString()}`);
  };

  listIssueReviews = (key: string) =>
    this.req<ReviewRequest[]>("GET", `/api/issues/${key}/reviews`);
  listReviews = (opts: { reviewer?: string; outstanding?: boolean; issue?: string; limit?: number } = {}) => {
    const q = new URLSearchParams();
    if (opts.reviewer) q.set("reviewer", opts.reviewer);
    if (opts.outstanding) q.set("outstanding", "true");
    if (opts.issue) q.set("issue", opts.issue);
    if (opts.limit) q.set("limit", String(opts.limit));
    const qs = q.toString();
    return this.req<ReviewRequest[]>("GET", `/api/reviews${qs ? `?${qs}` : ""}`);
  };
  requestReview = (key: string, request: NewReviewRequest) =>
    this.req<ReviewRequest>("POST", `/api/issues/${key}/reviews`, request);
  updateReview = (id: number, patch: ReviewRequestPatch) =>
    this.req<ReviewRequest>("PATCH", `/api/reviews/${id}`, patch);
  withdrawReview = (id: number) =>
    this.req<void>("DELETE", `/api/reviews/${id}`);

  // --- approvals ----------------------------------------------------------
  listApprovals = (opts: ApprovalListOptions = {}) => {
    const q = new URLSearchParams();
    for (const [key, value] of Object.entries(opts)) {
      if (value === undefined || value === null || value === "") continue;
      q.set(key, String(value));
    }
    const qs = q.toString();
    return this.req<ApprovalAsk[]>("GET", `/api/approvals${qs ? `?${qs}` : ""}`);
  };
  approvalCounts = () => this.req<ApprovalCounts>("GET", "/api/approvals/counts");
  getApproval = (id: number, opts: { agent?: string } = {}) => {
    const q = new URLSearchParams();
    if (opts.agent) q.set("agent", opts.agent);
    const qs = q.toString();
    return this.req<ApprovalAsk>("GET", `/api/approvals/${id}${qs ? `?${qs}` : ""}`);
  };
  createApproval = (ask: NewApprovalAsk) =>
    this.req<ApprovalAsk>("POST", "/api/approvals", ask);
  /** Audit trail for one ask: every transition with actor, kind and time. */
  approvalEvents = (id: number) =>
    this.req<ApprovalEvent[]>("GET", `/api/approvals/${id}/events`);
  reviseApproval = (id: number, revision: ApprovalRevision) =>
    this.req<ApprovalAsk>("POST", `/api/approvals/${id}/revisions`, revision);
  commentOnApproval = (id: number, comment: ApprovalCommentInput) =>
    this.req<ApprovalAsk>("POST", `/api/approvals/${id}/comments`, comment);
  decideApproval = (id: number, decision: ApprovalDecisionInput) =>
    this.req<ApprovalAsk>("POST", `/api/approvals/${id}/decision`, decision);
  withdrawApproval = (id: number, withdrawal: ApprovalWithdrawal) =>
    this.req<ApprovalAsk>("POST", `/api/approvals/${id}/withdraw`, withdrawal);
  listMaintenanceWindows = (
    opts: { from?: string; to?: string; status?: MaintenanceStatus; project?: string; agent?: string } = {},
  ) => {
    const q = new URLSearchParams();
    for (const [key, value] of Object.entries(opts)) {
      if (value === undefined || value === null || value === "") continue;
      q.set(key, String(value));
    }
    const qs = q.toString();
    return this.req<MaintenanceWindow[]>("GET", `/api/maintenance/windows${qs ? `?${qs}` : ""}`);
  };
  updateMaintenanceWindow = (id: number, patch: MaintenanceWindowUpdate) =>
    this.req<MaintenanceWindow>("PATCH", `/api/maintenance/windows/${id}`, patch);
  listFreezes = (opts: { from?: string; to?: string; project?: string } = {}) => {
    const q = new URLSearchParams();
    for (const [key, value] of Object.entries(opts)) {
      if (value === undefined || value === null || value === "") continue;
      q.set(key, String(value));
    }
    const qs = q.toString();
    return this.req<FreezePeriod[]>("GET", `/api/maintenance/freezes${qs ? `?${qs}` : ""}`);
  };
  createFreeze = (freeze: NewFreezePeriod) =>
    this.req<FreezePeriod>("POST", "/api/maintenance/freezes", freeze);

  listIssueArtifacts = (key: string) =>
    this.req<IssueArtifact[]>("GET", `/api/issues/${key}/artifacts`);
  /** Multipart upload from the browser (session cookie). */
  uploadIssueArtifact = async (
    key: string,
    file: File,
    opts: {
      kind: ArtifactKind;
      comment_id?: number | null;
      review_ref?: string | null;
      agent_name?: string;
      session_id?: string;
    },
  ): Promise<IssueArtifact> => {
    const fd = new FormData();
    fd.append("file", file);
    fd.append("kind", opts.kind);
    if (opts.comment_id != null) fd.append("comment_id", String(opts.comment_id));
    if (opts.review_ref) fd.append("review_ref", opts.review_ref);
    if (opts.agent_name) fd.append("agent_name", opts.agent_name);
    if (opts.session_id) fd.append("session_id", opts.session_id);
    const headers: Record<string, string> = {};
    if (this.#token) headers.authorization = `Bearer ${this.#token}`;
    const res = await fetch(`${this.baseUrl}/api/issues/${key}/artifacts`, {
      method: "POST",
      credentials: "include",
      headers,
      body: fd,
    });
    if (!res.ok) throw new ApiError(res.status, await res.text().catch(() => res.statusText));
    return (await res.json()) as IssueArtifact;
  };
  /** Base64 upload for MCP/CLI clients. */
  uploadIssueArtifactBase64 = (key: string, artifact: NewIssueArtifact) =>
    this.req<IssueArtifact>("POST", `/api/issues/${key}/artifacts/base64`, artifact);
  artifactUrl = (id: number) => `${this.baseUrl}/api/artifacts/${id}`;

  listAgents = () => this.req<AgentClaim[]>("GET", "/api/agents");
  agentStatus = () => this.req<AgentStatusSummary>("GET", "/api/agents/status");
  listAgentRoster = () => this.req<AgentRosterEntry[]>("GET", "/api/agents/roster");
  registerAgent = (body: AgentRegister = {}) =>
    this.req<AgentRegistration>("POST", "/api/agents/register", body);
  /** Dispatch an issue to a named agent (BB-155). Refusals (paused, unknown,
   *  budget-full, already claimed) throw ApiError with the server reason. */
  dispatchIssue = (key: string, body: IssueDispatchRequest) =>
    this.req<IssueDispatchRecord>("POST", `/api/issues/${encodeURIComponent(key)}/dispatch`, body);
  getIssueDispatch = (key: string) =>
    this.req<{ dispatch: IssueDispatchRecord | null }>(
      "GET",
      `/api/issues/${encodeURIComponent(key)}/dispatch`,
    );
  clearIssueDispatch = (key: string, fromAgentName?: string) =>
    this.req<IssueDispatchRecord>(
      "POST",
      `/api/issues/${encodeURIComponent(key)}/dispatch/clear`,
      fromAgentName ? { from_agent_name: fromAgentName } : {},
    );
  listAgentDispatches = (name: string) =>
    this.req<IssueDispatchRecord[]>(
      "GET",
      `/api/agents/${encodeURIComponent(name)}/dispatches`,
    );
  /** Create and launch an agent on a chosen machine (BB-156). Operator only;
   *  a recorded failure throws ApiError carrying the server's reason, and the
   *  failed attempt is already visible on the roster. */
  launchAgent = (body: AgentLaunchRequest) =>
    this.req<AgentLaunchRecord>("POST", "/api/agents/launch", body);
  listLaunchMachines = () =>
    this.req<AgentLaunchMachine[]>("GET", "/api/agents/launch-machines");
  launchNameSuggestions = () =>
    this.req<{ names: string[] }>("GET", "/api/agents/launch-names");
  killAgent = (name: string) =>
    this.req<AgentRemoval>("POST", `/api/agents/${encodeURIComponent(name)}/kill`);
  pauseAgent = (name: string) =>
    this.req<AgentRosterEntry>("POST", `/api/agents/${encodeURIComponent(name)}/pause`);
  resumeAgent = (name: string) =>
    this.req<AgentRosterEntry>("POST", `/api/agents/${encodeURIComponent(name)}/resume`);
  pinAgent = (name: string) =>
    this.req<AgentRosterEntry>("POST", `/api/agents/${encodeURIComponent(name)}/pin`);
  unpinAgent = (name: string) =>
    this.req<AgentRosterEntry>("POST", `/api/agents/${encodeURIComponent(name)}/unpin`);
  hideAgent = (name: string) =>
    this.req<AgentRosterEntry>("POST", `/api/agents/${encodeURIComponent(name)}/hide`);
  unhideAgent = (name: string) =>
    this.req<AgentRosterEntry>("POST", `/api/agents/${encodeURIComponent(name)}/unhide`);
  renameAgent = (name: string, new_name: string, session_id?: string) =>
    this.req<AgentRosterEntry>("POST", `/api/agents/${encodeURIComponent(name)}/rename`, {
      new_name,
      ...(session_id ? { session_id } : {}),
    });
  setAgentOrchestrator = (name: string, orchestrator: string | null) =>
    this.req<AgentRosterEntry>("POST", `/api/agents/${encodeURIComponent(name)}/orchestrator`, {
      orchestrator,
    });
  listAgentUsage = (range: UsageRange = "7d") =>
    this.req<UsageSummary[]>("GET", `/api/usage/agents?range=${range}`);
  getAgentUsage = (name: string, range: UsageRange = "7d") =>
    this.req<UsageSummary>(
      "GET",
      `/api/usage/agents/${encodeURIComponent(name)}?range=${range}`,
    );
  getIssueUsage = (key: string, range: UsageRange = "7d") =>
    this.req<UsageSummary>("GET", `/api/usage/issues/${encodeURIComponent(key)}?range=${range}`);
  getUsageSettings = () => this.req<UsageSettings>("GET", "/api/usage/settings");
  setUsageSettings = (settings: UsageSettings) =>
    this.req<UsageSettings>("PUT", "/api/usage/settings", settings);
  importUsage = (path?: string) =>
    this.req<UsageImportReport>("POST", "/api/usage/import", path ? { path } : {});
  /** Automation trigger settings (BB-164). Operator only. */
  getAutomationSettings = () =>
    this.req<AutomationSetting[]>("GET", "/api/automation/settings");
  setAutomationSetting = (key: string, body: AutomationSettingsUpdate) =>
    this.req<AutomationSetting>(
      "PUT",
      `/api/automation/settings/${encodeURIComponent(key)}`,
      body,
    );
  getAutomationRuns = (limit = 50) =>
    this.req<AutomationRunRecord[]>("GET", `/api/automation/runs?limit=${limit}`);
  /** Claim one run slot. A configured-out trigger answers decision
   *  "disabled" and writes nothing. */
  acquireAutomationRun = (key: string, detail?: string) =>
    this.req<AutomationAcquireResponse>(
      "POST",
      `/api/automation/${encodeURIComponent(key)}/acquire`,
      { detail: detail ?? "" },
    );
  finishAutomationRun = (runId: number, success: boolean, detail?: string) =>
    this.req<{ ok: boolean }>("POST", `/api/automation/runs/${runId}/finish`, {
      success,
      detail: detail ?? "",
    });
  /** One agent's activity timeline, newest first. `before` is the cursor from
   *  the previous page (`next_before`). */
  agentEvents = (
    name: string,
    opts: { kinds?: AgentEventKind[]; since?: string; until?: string; limit?: number; before?: number } = {},
  ) => {
    const q = new URLSearchParams();
    if (opts.kinds?.length) q.set("kind", opts.kinds.join(","));
    if (opts.since) q.set("since", opts.since);
    if (opts.until) q.set("until", opts.until);
    if (opts.limit) q.set("limit", String(opts.limit));
    if (opts.before) q.set("before", String(opts.before));
    const qs = q.toString();
    return this.req<AgentEventPage>(
      "GET",
      `/api/agents/${encodeURIComponent(name)}/events${qs ? `?${qs}` : ""}`,
    );
  };
  claimIssue = (key: string, claim: ClaimUpsert) =>
    this.req<AgentClaim>("POST", `/api/issues/${key}/claim`, claim);
  heartbeatClaim = (key: string, update: ClaimUpdate, agent?: string) =>
    this.req<AgentClaim>("PUT", `/api/issues/${key}/claim${agent ? `?agent=${encodeURIComponent(agent)}` : ""}`, update);
  releaseClaim = (
    key: string,
    agent?: string,
    note?: string,
    noNote = false,
  ) => {
    const q = new URLSearchParams();
    if (agent) q.set("agent", agent);
    if (note != null) q.set("note", note);
    if (noNote) q.set("no_note", "true");
    const qs = q.toString();
    return this.req<void>(
      "DELETE",
      `/api/issues/${key}/claim${qs ? `?${qs}` : ""}`,
    );
  };
  releaseClaimById = (id: number, note?: string, noNote = false) => {
    const q = new URLSearchParams();
    if (note != null) q.set("note", note);
    if (noNote) q.set("no_note", "true");
    const qs = q.toString();
    return this.req<void>("DELETE", `/api/claims/${id}${qs ? `?${qs}` : ""}`);
  };
  getIssueSessions = (key: string) =>
    this.req<IssueSession[]>("GET", `/api/issues/${key}/sessions`);
  getIssueHandoffs = (key: string) =>
    this.req<HandoffNote[]>("GET", `/api/issues/${key}/handoffs`);
  getSessionIssues = (sessionID: string) =>
    this.req<IssueSession[]>(
      "GET",
      `/api/sessions/${encodeURIComponent(sessionID)}/issues`,
    );
  listChatRooms = (agent?: string) =>
    this.req<ChatRoom[]>("GET", `/api/chat/rooms${agent ? `?agent=${encodeURIComponent(agent)}` : ""}`);
  createChatRoom = (name: string, description?: string) =>
    this.req<ChatRoom>("POST", "/api/chat/rooms", { name, description });
  listChatMessages = (
    room: number,
    opts: { agent?: string; after?: number; limit?: number } = {},
  ) => {
    const q = new URLSearchParams();
    if (opts.agent) q.set("agent", opts.agent);
    if (opts.after) q.set("after", String(opts.after));
    if (opts.limit) q.set("limit", String(opts.limit));
    const qs = q.toString();
    return this.req<ChatMessage[]>("GET", `/api/chat/rooms/${room}/messages${qs ? `?${qs}` : ""}`);
  };
  /** Everyone you can mention, or only those taking part in one room. */
  chatMentions = (room?: number) =>
    this.req<ChatMention[]>("GET", `/api/chat/mentions${room == null ? "" : `?room=${room}`}`);
  openProjectChannel = (id: number) => this.req<ChatRoom>("POST", `/api/projects/${id}/channel`);
  deleteChatRoom = (id: number) => this.req<void>("DELETE", `/api/chat/rooms/${id}`);
  mergeChatRooms = (
    id: number,
    source_room_ids: number[],
    opts: { name?: string; description?: string } = {},
  ) =>
    this.req<ChatRoom>("POST", `/api/chat/rooms/${id}/merge`, {
      source_room_ids,
      name: opts.name,
      description: opts.description,
    });
  deleteChatMessage = (id: number, agent?: string) =>
    this.req<void>(
      "DELETE",
      `/api/chat/messages/${id}${agent ? `?agent=${encodeURIComponent(agent)}` : ""}`,
    );
  compactChatRoom = (id: number) =>
    this.req<ChatMessage>("POST", `/api/chat/rooms/${id}/compact`);
  postChatMessage = (body: {
    body: string;
    room?: string;
    to?: string;
    agent_name?: string;
    session_id?: string;
    uploads?: number[];
  }) => this.req<ChatMessage>("POST", "/api/chat/messages", body);

  /** Multipart upload from the browser (session cookie). */
  uploadChatFile = async (file: File): Promise<ChatUpload> => {
    const fd = new FormData();
    fd.append("file", file);
    const headers: Record<string, string> = {};
    if (this.#token) headers.authorization = `Bearer ${this.#token}`;
    const res = await fetch(`${this.baseUrl}/api/chat/uploads`, {
      method: "POST",
      credentials: "include",
      headers,
      body: fd,
    });
    if (!res.ok) throw new ApiError(res.status, await res.text().catch(() => res.statusText));
    return (await res.json()) as ChatUpload;
  };

  /** Base64 upload for MCP/CLI clients. */
  uploadChatBase64 = (filename: string, data_base64: string, mime?: string) =>
    this.req<ChatUpload>("POST", "/api/chat/uploads/base64", { filename, mime, data_base64 });
  listChatPushes = (agent?: string, after?: number, limit?: number) => {
    const q = new URLSearchParams();
    if (agent) q.set("agent", agent);
    if (after) q.set("after", String(after));
    if (limit) q.set("limit", String(limit));
    const qs = q.toString();
    return this.req<ChatPush[]>("GET", `/api/chat/pushes${qs ? `?${qs}` : ""}`);
  };
  ackChatPushes = (up_to: number, agent?: string) =>
    this.req<void>("POST", "/api/chat/pushes/ack", { up_to, agent_name: agent });
  getChatPushSubs = (agent?: string) =>
    this.req<number[]>(
      "GET",
      `/api/chat/push-subs${agent ? `?agent=${encodeURIComponent(agent)}` : ""}`,
    );
  setChatPushSub = (room: string, enabled: boolean, agent?: string) =>
    this.req<void>("PUT", "/api/chat/push-subs", { room, enabled, agent_name: agent });

  openDm = (withAgent: string, agent_name?: string, session_id?: string) =>
    this.req<ChatRoom>("POST", "/api/chat/dm", { with: withAgent, agent_name, session_id });

  setAgentMessage = (agent_name: string, message: string) =>
    this.req<{ agent_name: string; message: string | null }>("PUT", "/api/agents/message", {
      agent_name,
      message,
    });

  /**
   * Subscribe to the live event stream. `onStatus(true|false)` reports the
   * live/disconnected state (EventSource reconnects on its own). Returns an
   * unsubscribe function.
   */
  subscribe(
    onEvent: (event: BoardEvent) => void,
    onStatus?: (live: boolean) => void,
  ): () => void {
    const es = new EventSource(`${this.baseUrl}/events`, { withCredentials: true });
    es.onopen = () => onStatus?.(true);
    es.onmessage = (msg) => {
      onStatus?.(true);
      try {
        onEvent(JSON.parse(msg.data) as BoardEvent);
      } catch {
        /* ignore malformed frame */
      }
    };
    es.onerror = () => onStatus?.(es.readyState === EventSource.OPEN);
    return () => es.close();
  }
}

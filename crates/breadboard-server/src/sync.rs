//! The provider sync engine (Forgejo + GitHub, BB-366): apply inbound
//! changes (webhook + reconcile), push breadboard changes back, and run the
//! periodic reconcile loop.
//!
//! Conflict model: per-field, the side with the newer issue-level `updated_at`
//! wins, and a value that already matches is a no-op (this absorbs the webhook
//! echo of our own writeback). Every applied change is logged to `sync_log` by
//! the store layer. Any inbound diff (webhook fast path or reconcile pass) also
//! emits a `sync.drift` event carrying both values and the winning side, so a
//! last-write-wins overwrite of a concurrent edit stays visible and recoverable.
//!
//! Multi-remote rules (BB-366): each project has one primary remote (system
//! of record) and optional mirrors. Primary events drive fields; mirror
//! events only attach refs and write activity — they never create duplicate
//! cards, move board status, or win conflicts. Card status stays
//! breadboard-native: GitHub open/close/merge events update refs/activity
//! and the read-only PR CI snapshot but do not auto-move the card, while
//! Forgejo-primary projects keep today's close→done mirroring and merge
//! cascade.

use anyhow::Context;
use breadboard_core::{
    BoardEvent, GitProvider, Issue, IssueType, Project, RemoteRole, Status, SyncSource,
};
use chrono::{DateTime, Utc};
use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};

use crate::dto::IssuePatch;
use crate::error::AppResult;
use crate::forgejo::{split_repo, RemoteComment, RemoteIssue, RemoteIssuePatch, RemoteUser};
use crate::{store, AppState};

fn parse_ts(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|d| d.with_timezone(&Utc))
}

/// Hard cap on changed issues whose comments one repo fetches per reconcile
/// pass. Only whole remote `updated_at` tie groups are processed; a boundary
/// group that would overflow is deferred to the next pass.
const MAX_RECONCILE_COMMENT_ISSUES: usize = 100;

/// Forgejo only tracks open/closed; breadboard's finer statuses survive except
/// across the done boundary. `pub` for tests.
pub fn map_status(fg_closed: bool, current: Status) -> Status {
    match (fg_closed, current) {
        (true, s) if s != Status::Done => Status::Done,
        (false, Status::Done) => Status::Todo,
        (_, s) => s,
    }
}

/// Remove the hidden `breadboard-import` marker writeback appends for dedup
/// (and any whitespace before it) from the end of a body. The marker is only
/// a transport detail; it must never enter a local body or a later update.
fn strip_import_marker(s: &str) -> String {
    const PREFIX: &str = "<!-- breadboard-import:";
    const SUFFIX: &str = " -->";
    let mut out = s.trim_end();
    while let Some(start) = out.rfind(PREFIX) {
        let marker = &out[start..];
        let Some(key) = marker
            .strip_prefix(PREFIX)
            .and_then(|rest| rest.strip_suffix(SUFFIX))
        else {
            break;
        };
        if key.is_empty()
            || !key
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '-')
        {
            break;
        }
        out = out[..start].trim_end();
    }
    out.to_string()
}

fn norm_body(s: &str) -> String {
    strip_import_marker(&s.replace("\r\n", "\n"))
}

const CLOSE_KEYWORDS: &[&str] = &[
    "close", "closes", "closed", "fix", "fixes", "fixed", "resolve", "resolves", "resolved",
];

/// Scan `text` for a closing keyword, then for each occurrence extract every
/// consecutive reference token that follows (comma/"and"/whitespace
/// separated: "closes #4, #5", "fixes ECO-4 and ECO-5"). `extract` is tried
/// against the lowercased remainder at each token boundary and returns
/// `Some((value, bytes_consumed))` on a match.
fn scan_after_close_keywords<T>(
    text: &str,
    mut extract: impl FnMut(&str) -> Option<(T, usize)>,
) -> Vec<T> {
    let mut out = Vec::new();
    let lower = text.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_alphabetic() && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric()) {
            let start = i;
            let mut j = i;
            while j < bytes.len() && bytes[j].is_ascii_alphabetic() {
                j += 1;
            }
            if CLOSE_KEYWORDS.contains(&&lower[start..j]) {
                let mut k = j;
                loop {
                    while k < bytes.len() && matches!(bytes[k], b' ' | b',' | b':') {
                        k += 1;
                    }
                    if lower[k..].starts_with("and ") {
                        k += 4;
                        continue;
                    }
                    if let Some((val, consumed)) = extract(&lower[k..]) {
                        out.push(val);
                        k += consumed;
                        continue;
                    }
                    break;
                }
            }
            i = j;
        } else {
            i += 1;
        }
    }
    out
}

fn dedup(mut v: Vec<i64>) -> Vec<i64> {
    let mut seen = Vec::with_capacity(v.len());
    v.retain(|n| {
        if seen.contains(n) {
            false
        } else {
            seen.push(*n);
            true
        }
    });
    v
}

/// Forgejo issue numbers referenced by a closing keyword ("closes #4",
/// "Fixes #4, #5") in a PR body: the same convention Forgejo/GitHub use for
/// auto-closing.
fn parse_closes_refs(text: &str) -> Vec<i64> {
    dedup(scan_after_close_keywords(text, |tail| {
        let rest = tail.strip_prefix('#')?;
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        if digits.is_empty() {
            return None;
        }
        Some((digits.parse().ok()?, 1 + digits.len()))
    }))
}

/// breadboard-key references ("ECO-4", case-insensitive on the prefix)
/// governed by a closing keyword. Agents and humans alike naturally
/// reference the key they can actually see (in `board`/`list_issues`, on the
/// card) rather than the underlying Forgejo issue number the two only
/// coincidentally share early on: without this, a PR body like "Fixes
/// ECO-17" silently fails to link at all.
fn parse_closes_key_refs(text: &str, project_key: &str) -> Vec<i64> {
    let prefix = format!("{}-", project_key.to_ascii_lowercase());
    dedup(scan_after_close_keywords(text, |tail| {
        let rest = tail.strip_prefix(prefix.as_str())?;
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        if digits.is_empty() {
            return None;
        }
        Some((digits.parse().ok()?, prefix.len() + digits.len()))
    }))
}

/// Sync a PR's "closes" relationships: link it to the issue(s) its body
/// references, and handle status cascade for its closing targets.
///
/// Provider split (BB-366 §3): the status cascade below is Forgejo-primary
/// behavior and is unchanged there. On a GitHub remote only the links are
/// maintained — card status is breadboard-native workflow state and a
/// provider merge alone never auto-moves it (the merge is recorded in the
/// PR card's activity + CI snapshot instead).
///
/// Rules (documented in Documentation.md):
/// - Links are always created/ensured.
/// - A closed PR (merged or not) appears as `done` on the board.
/// - On merge (`pr_merged`): targets go to `done`, unless the target carries
///   the label `verify-before-done` (case-insensitive), in which case the
///   target goes to `review` instead. This override applies at the moment the
///   close is first observed (`just_closed`); a later, explicit move to `done`
///   is not reverted by subsequent syncs. With the BB-164 `pr_merged_verify`
///   trigger enabled, the merge first passes a verification gate (run slot
///   under its cap and cooldown, no other linked PRs still open); a hold
///   keeps the target in review. Disabled keeps this legacy cascade.
/// - On closed-unmerged (`pr_closed && !pr_merged`): never move targets to
///   `done` and never change their status. Only a merged PR's closing
///   transition, or an explicit reopen of the target, may change it; an
///   abandoned PR must not undo work completed by a different merged PR.
/// - An open PR only maintains links; it does not change target statuses.
/// - Reopening a PR (now open) does not cascade done; a later merge can.
/// - Non-PR issues continue to mirror close/reopen to done/todo as before.
///
/// Idempotent and safe to call on every PR sync.
#[allow(clippy::too_many_arguments)]
async fn sync_pr_closes(
    state: &AppState,
    provider: GitProvider,
    repo: &str,
    pr_issue_id: i64,
    pr_number: i64,
    body: &str,
    pr_closed: bool,
    pr_merged: bool,
    just_closed: bool,
    source: SyncSource,
) {
    // GitHub maintains links only (BB-366 §3); Forgejo keeps the cascade.
    let cascade = provider == GitProvider::Forgejo;
    let mut targets = Vec::new();
    for number in parse_closes_refs(body) {
        if let Ok(Some(t)) = store::find_issue_for_sync(&state.db, provider, repo, number).await {
            targets.push(t);
        }
    }
    if let Ok(project) = store::get_project_by_repo(&state.db, provider, repo).await {
        for n in parse_closes_key_refs(body, &project.key) {
            if let Ok(t) = store::get_issue_by_key(&state.db, &format!("{}-{n}", project.key)).await
            {
                targets.push(t);
            }
        }
    }

    let mut seen = std::collections::HashSet::new();
    for target in targets {
        if target.id == pr_issue_id || !seen.insert(target.id) {
            continue;
        }
        let has_verify = target
            .labels
            .iter()
            .any(|l| l.eq_ignore_ascii_case("verify-before-done"));

        // `desired` is only the cascade *change*: links are always ensured by
        // the same atomic write, whether or not the target moves.
        //
        // BB-164: with the pr_merged_verify trigger enabled, the merge first
        // passes the verification gate (a run slot under the trigger's cap
        // and cooldown, no other linked PRs still open). A hold keeps the
        // target in review instead of inferring done. Disabled (the
        // default) keeps the legacy cascade below exactly as it was.
        let gate = if pr_merged && just_closed && cascade {
            crate::automation::merge_gate(state, &target, pr_issue_id).await
        } else {
            crate::automation::MergeGate::Legacy
        };
        let desired = if !cascade {
            // GitHub: links only, never a status cascade (BB-366 §3).
            None
        } else if !pr_closed {
            // Open PR: just the links; no status effect on targets.
            None
        } else if pr_merged {
            match gate {
                crate::automation::MergeGate::Hold(ref _why) => {
                    // Never drag an already-completed target back, and never
                    // re-assert review on a target already there.
                    if target.status == Status::Review || target.status == Status::Done {
                        None
                    } else {
                        Some(Status::Review)
                    }
                }
                crate::automation::MergeGate::Legacy | crate::automation::MergeGate::Complete => {
                    // A labelled target is held in review when the merge is first
                    // seen. Once it has been verified and moved to done, later syncs
                    // must not drag it back to review.
                    let desired = if has_verify {
                        Status::Review
                    } else {
                        Status::Done
                    };
                    if (has_verify && !just_closed && target.status == Status::Done)
                        || target.status == desired
                    {
                        None
                    } else {
                        Some(desired)
                    }
                }
            }
        } else {
            // closed-unmerged: never complete and never undo a completion.
            // Only a merged PR's closing transition, or an explicit reopen of
            // the target, may change its status. Reverting `done` here used to
            // undo work that a different, merged PR had completed.
            None
        };

        let updated = match store::sync_pr_close_target(
            &state.db,
            pr_issue_id,
            target.id,
            desired,
            source,
        )
        .await
        {
            Ok(Some(updated)) => updated,
            Ok(None) => {
                if pr_merged && just_closed {
                    emit_pr_merged(state, provider, repo, pr_number, &target).await;
                }
                continue;
            }
            Err(e) => {
                tracing::warn!(key = %target.key, error = %e, "cascading PR close failed; a later sync will heal it");
                continue;
            }
        };
        if pr_merged && just_closed {
            emit_pr_merged(state, provider, repo, pr_number, &target).await;
        }
        emit_change_events(state, &target, &updated);
        if !cascade {
            continue;
        }
        let Some(fref) = &updated.forgejo_ref else {
            continue;
        };
        let client = match state.git_for(fref.provider, &fref.repo).await {
            Ok(client) if client.is_configured() => client,
            _ => continue,
        };
        if let Ok((owner, r)) = split_repo(&fref.repo) {
            let want_state = if updated.status.is_closed() {
                "closed"
            } else {
                "open"
            };
            if let Err(e) = client
                .patch_issue(
                    owner,
                    r,
                    fref.number,
                    RemoteIssuePatch {
                        state: Some(want_state),
                        ..Default::default()
                    },
                )
                .await
            {
                tracing::warn!(key = %updated.key, error = %e, "cascaded status writeback failed");
            }
        }
    }
}

/// Record one `pr_merged` entry per agent claim on a PR target. The merge is
/// already observed by the sync pass; this writes the timeline row at that
/// point instead of inferring merges later.
async fn emit_pr_merged(
    state: &AppState,
    provider: GitProvider,
    repo: &str,
    pr_number: i64,
    target: &Issue,
) {
    let url = match provider {
        GitProvider::Forgejo => format!(
            "{}/{repo}/pulls/{pr_number}",
            state.config.forgejo.base_url.trim_end_matches('/')
        ),
        GitProvider::Github => format!(
            "{}/{repo}/pull/{pr_number}",
            state.config.github.web_url.trim_end_matches('/')
        ),
    };
    let claims = match store::list_issue_claims(&state.db, target.id).await {
        Ok(claims) => claims,
        Err(error) => {
            tracing::warn!(key = %target.key, %error, "could not list claims for merge event");
            return;
        }
    };
    for claim in claims {
        crate::agent_events::record_best_effort(
            &state.db,
            crate::agent_events::AgentEventInsert::new(
                &claim.agent_name,
                breadboard_core::AgentEventKind::PrMerged,
            )
            .issue(target.id, &target.key)
            .pr(Some(&url), Some(pr_number))
            .summary(format!("Merged {url}")),
        )
        .await;
    }
}

/// Resolve the project + role for an inbound `(provider, repo)` event
/// (BB-366 §1). Falls back to the legacy primary mapping
/// (`projects.provider` + `forgejo_repo`) so rows written before remotes
/// existed keep syncing as primary.
async fn resolve_remote_role(
    state: &AppState,
    provider: GitProvider,
    repo: &str,
) -> Option<(Project, RemoteRole)> {
    if let Ok(Some(remote)) = store::get_remote(&state.db, provider, repo).await {
        let project = store::get_project(&state.db, remote.project_id).await.ok()?;
        return Some((project, remote.role));
    }
    if let Ok(project) = store::get_project_by_repo(&state.db, provider, repo).await {
        return Some((project, RemoteRole::Primary));
    }
    None
}

/// Effective `sync_log` source for an event on a remote with this role:
/// mirror sightings are provenance-tagged, everything else passes through.
fn effective_source(source: SyncSource, provider: GitProvider, role: RemoteRole) -> SyncSource {
    if role == RemoteRole::Mirror {
        return match provider {
            GitProvider::Forgejo => SyncSource::ForgejoMirror,
            GitProvider::Github => SyncSource::GithubMirror,
        };
    }
    source
}

/// Record a PR state transition (open → closed/merged) in the card's
/// activity feed and CI snapshot (BB-366 §4). Returns true when the PR was
/// newly observed closed/merged. Board status is never touched here.
async fn record_pr_state(
    state: &AppState,
    provider: GitProvider,
    issue: &Issue,
    remote: &RemoteIssue,
    source: SyncSource,
) -> bool {
    let new_word = if remote.is_merged() {
        "merged"
    } else if remote.is_closed() {
        "closed"
    } else {
        "open"
    };
    let prev_word = store::get_pr_ci_state(&state.db, issue.id)
        .await
        .ok()
        .flatten()
        .map(|ci| ci.pr_state)
        .unwrap_or_else(|| "open".to_string());
    let just_closed = prev_word != new_word && (new_word == "closed" || new_word == "merged");
    if prev_word != new_word {
        if let Err(e) = store::append_sync_log(
            &state.db,
            issue.id,
            "pr_state",
            Some(&prev_word),
            Some(new_word),
            source,
        )
        .await
        {
            tracing::warn!(key = %issue.key, error = %e, "recording pr_state transition failed");
        }
    }
    if let Err(e) = store::upsert_pr_ci_state(
        &state.db,
        issue.id,
        provider,
        Some(new_word),
        None,
        remote.head_sha.as_deref(),
        None,
    )
    .await
    {
        tracing::warn!(key = %issue.key, error = %e, "updating pr_ci_state failed");
    }
    just_closed
}

/// Refresh a PR card's checks + review decision from the provider API
/// (best-effort; webhook events usually beat reconcile to it). BB-366 §4.
pub(crate) async fn refresh_pr_ci(
    state: &AppState,
    client: &crate::git::GitClient,
    owner: &str,
    name: &str,
    issue: &Issue,
) {
    let Some(fref) = &issue.forgejo_ref else { return };
    let checks = match &issue.head_sha {
        Some(sha) => client.check_runs_for_ref(owner, name, sha).await.ok(),
        None => None,
    };
    let review = client
        .pull_review_decision(owner, name, fref.number)
        .await
        .ok()
        .flatten();
    if checks.is_none() && review.is_none() {
        return;
    }
    if let Err(e) = store::upsert_pr_ci_state(
        &state.db,
        issue.id,
        fref.provider,
        None,
        review.as_deref(),
        issue.head_sha.as_deref(),
        checks.as_deref(),
    )
    .await
    {
        tracing::warn!(key = %issue.key, error = %e, "refreshing pr_ci_state failed");
    }
}

async fn resolve_user(
    state: &AppState,
    provider: GitProvider,
    fg: Option<&RemoteUser>,
) -> anyhow::Result<Option<i64>> {
    let Some(u) = fg else { return Ok(None) };
    let display = if u.full_name.trim().is_empty() {
        u.login.clone()
    } else {
        u.full_name.clone()
    };
    let user = store::upsert_identity_user(
        &state.db,
        provider,
        &u.id.to_string(),
        &u.login,
        &display,
        u.avatar_url.as_deref(),
        None,
    )
    .await
    .context("upserting synced user")?;
    Ok(Some(user.id))
}

/// Apply one remote issue (from a webhook or the reconcile pass).
pub async fn apply_issue(
    state: &AppState,
    provider: GitProvider,
    repo: &str,
    fg: &RemoteIssue,
    source: SyncSource,
) -> anyhow::Result<()> {
    let assignee_id = resolve_user(state, provider, fg.first_assignee()).await?;
    let labels = fg.label_names();
    let fg_created_at = crate::timestamps::normalize_or_warn(&fg.created_at, "forgejo.created_at");
    let fg_updated_at = crate::timestamps::normalize_or_warn(&fg.updated_at, "forgejo.updated_at");

    // BB-366: resolve project + remote role first; mirror sightings dedupe
    // onto the primary card and never import (see below).
    let resolved = resolve_remote_role(state, provider, repo).await;
    let (project_opt, role) = match &resolved {
        Some((p, r)) => (Some(p.clone()), *r),
        None => (None, RemoteRole::Primary),
    };
    let source = effective_source(source, provider, role);
    let _ = store::record_remote_event(&state.db, provider, repo).await;

    // Lookup: canonical ref, then secondary (mirror) ref, then the
    // cross-provider title heuristic for cards linked on the other host.
    let mut existing = store::find_issue_by_forgejo(&state.db, provider, repo, fg.number).await?;
    if existing.is_none() {
        existing = store::find_issue_by_secondary(&state.db, provider, repo, fg.number).await?;
    }
    if existing.is_none() {
        if let Some(project) = &project_opt {
            if let Some(candidate) = store::find_issue_by_title(
                &state.db,
                project.id,
                fg.title.trim(),
                provider,
                fg.is_pr(),
                &norm_body(&fg.body),
            )
            .await?
            {
                let other = match provider {
                    GitProvider::Forgejo => GitProvider::Github,
                    GitProvider::Github => GitProvider::Forgejo,
                };
                if candidate.ref_for(other).is_some() && candidate.provider != provider {
                    match store::attach_secondary_ref(
                        &state.db,
                        candidate.id,
                        provider,
                        repo,
                        fg.number,
                        source,
                    )
                    .await
                    {
                        Ok(merged) => {
                            tracing::info!(key = %merged.key, %repo, number = fg.number, "merged cross-provider sighting into existing card");
                            existing = Some(merged);
                        }
                        Err(e) => {
                            tracing::warn!(key = %candidate.key, error = %e, "cross-provider merge failed; treating as new sighting below");
                        }
                    }
                }
            }
        }
    }

    let Some(before) = existing else {
        if role == RemoteRole::Mirror {
            // BB-366 §2/§8: mirror events never create cards. The primary
            // reconcile pass remains the safety net for first sightings.
            tracing::debug!(%repo, provider = %provider.as_str(), number = fg.number, "mirror sighting with no primary card; not creating a phantom");
            return Ok(());
        }
        if store::issue_tombstoned(&state.db, provider, repo, fg.number).await? {
            tracing::info!(number = fg.number, %repo, "skipping import of locally deleted issue");
            return Ok(());
        }
        // New to breadboard, but first check whether this is the echo of an
        // issue breadboard itself just created (writeback_new_issue's own
        // link_issue call can lose this race to the webhook). If so, claim
        // that pending local issue instead of importing a duplicate.
        let project = match project_opt {
            Some(p) => p,
            None => match store::get_project_by_repo(&state.db, provider, repo).await {
                Ok(p) => p,
                Err(_) => {
                    tracing::warn!(%repo, "synced repo has no mapped project; skipping issue import");
                    return Ok(());
                }
            },
        };
        if let Some(claimed) = store::claim_unlinked_issue(
            &state.db,
            project.id,
            fg.title.trim(),
            provider,
            repo,
            fg.number,
        )
        .await?
        {
            tracing::info!(key = %claimed.key, number = fg.number, %repo, "claimed pending local issue instead of duplicating");
            return Ok(());
        }
        let status = map_status(fg.is_closed(), Status::Backlog);
        let issue = store::import_issue(
            &state.db,
            &project,
            provider,
            repo,
            fg.number,
            fg.title.trim(),
            &norm_body(&fg.body),
            status,
            fg.is_pr(),
            &labels,
            assignee_id,
            fg.milestone.as_ref().map(|m| m.title.as_str()),
            &fg_created_at,
            &fg_updated_at,
            source,
        )
        .await?;
        if fg.is_pr() {
            record_pr_state(state, provider, &issue, fg, source).await;
            sync_pr_closes(
                state,
                provider,
                repo,
                issue.id,
                fg.number,
                &fg.body,
                fg.is_closed(),
                fg.is_merged(),
                true,
                source,
            )
            .await;
        }
        state.bus.publish(BoardEvent::CardCreated {
            id: issue.id,
            key: issue.key,
        });
        return Ok(());
    };

    // Attach this provider's ref as secondary when the card is canonical
    // on the other host (dedupe merge bookkeeping, BB-366 §2).
    let before = if before.ref_for(provider).is_none() && before.provider != provider {
        match store::attach_secondary_ref(&state.db, before.id, provider, repo, fg.number, source).await {
            Ok(merged) => merged,
            Err(e) => {
                tracing::warn!(key = %before.key, error = %e, "attaching incoming provider ref failed");
                before
            }
        }
    } else {
        before
    };

    if role == RemoteRole::Mirror {
        // BB-366 §2/§3: mirror events update refs/activity only — no field
        // wins, no status moves, no closes cascade, no duplicate cards.
        let _ = store::append_sync_log(
            &state.db,
            before.id,
            "mirror_ref",
            None,
            Some(&format!("{}:{repo}#{}", provider.as_str(), fg.number)),
            source,
        )
        .await;
        state.bus.publish(BoardEvent::CardUpdated {
            id: before.id,
            key: before.key.clone(),
        });
        return Ok(());
    }

    // Post-flip completion (BB-366 review): a primary sighting of a card
    // still canonical on the old provider promotes it, so field diffs and
    // later writeback target the new primary instead of the mirror.
    let before = if before.provider != provider {
        match store::promote_card_to_provider(&state.db, before.id, provider, repo, fg.number, source)
            .await
        {
            Ok(promoted) => promoted,
            Err(e) => {
                tracing::warn!(key = %before.key, error = %e, "promoting card to primary provider failed; continuing with existing refs");
                before
            }
        }
    } else {
        before
    };

    let fg_newer = match (parse_ts(&fg_updated_at), Some(before.updated_at)) {
        (Some(fg_t), Some(bb_t)) => fg_t >= bb_t,
        _ => true,
    };

    // Diff the mapped fields. Any field the two sides disagree on is a
    // conflict: record it with both values and the winning side, on both the
    // reconcile pass and the webhook fast path, so a whole-issue last-writer
    // overwrite is visible and recoverable instead of silent. Forgejo's value
    // is still applied when Forgejo is the newer side.
    let mut patch = IssuePatch::default();
    let is_reconcile = matches!(
        source,
        SyncSource::ForgejoReconcile | SyncSource::GithubReconcile
    );
    struct Drift {
        field: &'static str,
        breadboard_value: String,
        forgejo_value: String,
        fg_won: bool,
    }
    let mut drift: Vec<Drift> = Vec::new();
    // Forgejo-primary mirrors open/closed to the board workflow as before;
    // GitHub-primary never moves card status from provider state (BB-366 §3).
    let target_status = if provider == GitProvider::Forgejo {
        map_status(fg.is_closed(), before.status)
    } else {
        before.status
    };

    macro_rules! field {
        ($name:literal, $differs:expr, $bb:expr, $fg:expr, $apply:block) => {
            if $differs {
                if fg_newer {
                    $apply
                }
                drift.push(Drift {
                    field: $name,
                    breadboard_value: $bb,
                    forgejo_value: $fg,
                    fg_won: fg_newer,
                });
            }
        };
    }

    let fg_title = fg.title.trim();
    field!(
        "title",
        fg_title != before.title,
        before.title.clone(),
        fg_title.to_string(),
        {
            patch.title = Some(fg_title.to_string());
        }
    );
    let (fg_body, before_body) = (norm_body(&fg.body), norm_body(&before.body));
    field!(
        "body",
        fg_body != before_body,
        before_body.clone(),
        fg_body.clone(),
        {
            patch.body = Some(fg_body.clone());
        }
    );
    field!(
        "status",
        target_status != before.status,
        before.status.as_str().to_string(),
        target_status.as_str().to_string(),
        {
            patch.status = Some(target_status);
        }
    );
    field!(
        "assignee_id",
        assignee_id != before.assignee_id,
        opt_id(before.assignee_id),
        opt_id(assignee_id),
        {
            patch.assignee_id = Some(assignee_id);
        }
    );
    field!(
        "labels",
        !same_set(&labels, &before.labels),
        before.labels.join(", "),
        labels.join(", "),
        {
            patch.labels = Some(labels.clone());
        }
    );
    let fg_milestone = fg.milestone.as_ref().map(|m| m.title.clone());
    field!(
        "milestone",
        fg_milestone != before.milestone,
        before.milestone.clone().unwrap_or_default(),
        fg_milestone.clone().unwrap_or_default(),
        {
            patch.milestone = Some(fg_milestone.clone());
        }
    );

    if !drift.is_empty() {
        let at = crate::timestamps::now();
        for d in drift {
            let event = BoardEvent::SyncDrift {
                issue_id: before.id,
                key: before.key.clone(),
                field: d.field.to_string(),
                breadboard_value: d.breadboard_value,
                forgejo_value: d.forgejo_value,
                winner: (if d.fg_won {
                    provider.as_str()
                } else {
                    "breadboard"
                })
                .to_string(),
                provider: provider.as_str().to_string(),
                at: at.clone(),
            };
            crate::notify::emit_bread(state, &event);
            state.bus.publish(event);
        }
    }

    if patch.is_empty() {
        // An unchanged PR still owns its closing links. A target imported
        // after the PR, or a link write lost to a busy database, would
        // otherwise stay unlinked until some field changed. Reconcile re-runs
        // the idempotent link pass instead.
        if before.issue_type == IssueType::Pr {
            // Record any PR state transition even when no synced field
            // moved (a merge changes no title/body/labels): BB-366 §4
            // activity + CI snapshot, never board status on GitHub.
            let just_closed = record_pr_state(state, provider, &before, fg, source).await;
            if is_reconcile {
                sync_pr_closes(
                    state,
                    provider,
                    repo,
                    before.id,
                    fg.number,
                    &before.body,
                    fg.is_closed(),
                    fg.is_merged(),
                    just_closed,
                    source,
                )
                .await;
            }
        }
        return Ok(());
    }

    let after = store::update_issue(&state.db, &before.key, &patch, None, source).await?;
    emit_change_events(state, &before, &after);
    if after.assignee_id != before.assignee_id {
        if let Some(a) = after.assignee_id {
            crate::notify::assigned(state, &after, a, None).await;
        }
    }
    if after.issue_type == IssueType::Pr {
        let just_closed = record_pr_state(state, provider, &after, fg, source).await;
        // Forgejo keeps its status-derived just_closed semantics (the
        // verify-before-done tests key on it); GitHub uses the recorded
        // provider-state transition.
        let (pr_closed_arg, just_closed_arg) = if provider == GitProvider::Forgejo {
            (after.status == Status::Done, before.status != Status::Done)
        } else {
            (fg.is_closed(), just_closed)
        };
        sync_pr_closes(
            state,
            provider,
            repo,
            after.id,
            fg.number,
            &after.body,
            pr_closed_arg,
            fg.is_merged(),
            just_closed_arg,
            source,
        )
        .await;
    }
    Ok(())
}

/// Apply one remote comment (BB-366 §5): primary comments upsert by
/// provider id; mirror comments dedupe by identical body against the card
/// (echo suppression) and only attach their provider id when the text is
/// already there. External comments appear once, attributed.
pub async fn apply_comment(
    state: &AppState,
    provider: GitProvider,
    repo: &str,
    issue_number: i64,
    fg: &RemoteComment,
) -> anyhow::Result<()> {
    let Some(issue) = store::find_issue_for_sync(&state.db, provider, repo, issue_number).await?
    else {
        return Ok(());
    };
    let role = resolve_remote_role(state, provider, repo)
        .await
        .map(|(_, r)| r)
        .unwrap_or(RemoteRole::Primary);
    let author_id = resolve_user(state, provider, fg.user.as_ref()).await?;
    let created_at = crate::timestamps::normalize_or_warn(&fg.created_at, "forgejo.comment.created_at");
    let updated_at = crate::timestamps::normalize_or_warn(&fg.updated_at, "forgejo.comment.updated_at");
    let secondary = provider != issue.provider;

    if role == RemoteRole::Mirror {
        // Echo suppression: identical body already on the card → attach
        // this provider's id to the existing row, never a second comment.
        if let Some(existing) = store::find_comment_by_body(&state.db, issue.id, &fg.body).await? {
            let already = if secondary {
                existing.secondary_external_id == Some(fg.id)
            } else {
                existing.external_id == Some(fg.id)
            };
            if !already {
                store::attach_comment_ref(&state.db, existing.id, secondary, fg.id, None).await?;
            }
            return Ok(());
        }
        // Genuinely new text first seen on the mirror: still surface it
        // once (it dedupes against the primary's copy by body when that
        // arrives), attributed via the secondary slot below.
    } else if !secondary {
        // A primary comment whose body matches a mirror-sourced row
        // attaches there instead of duplicating (§5).
        if let Some(existing) = store::find_comment_by_body(&state.db, issue.id, &fg.body).await? {
            if existing.external_id.is_none()
                && existing.source_provider == Some(match provider {
                    GitProvider::Forgejo => GitProvider::Github,
                    GitProvider::Github => GitProvider::Forgejo,
                })
            {
                store::attach_comment_ref(&state.db, existing.id, false, fg.id, None).await?;
                state.bus.publish(BoardEvent::CardUpdated {
                    id: issue.id,
                    key: issue.key,
                });
                return Ok(());
            }
        }
    }

    store::upsert_synced_comment(
        &state.db,
        provider,
        issue.id,
        fg.id,
        author_id,
        &fg.body,
        None,
        &created_at,
        &updated_at,
    )
    .await?;
    state.bus.publish(BoardEvent::CardUpdated {
        id: issue.id,
        key: issue.key,
    });
    Ok(())
}

/// Reconciled comments for one changed remote issue.
async fn sync_issue_comments(
    state: &AppState,
    client: &crate::git::GitClient,
    provider: GitProvider,
    repo: &str,
    number: i64,
) -> anyhow::Result<usize> {
    let (owner, name) = split_repo(repo)?;
    let comments = client.issue_comments(owner, name, number).await?;
    let count = comments.len();
    for comment in &comments {
        apply_comment(state, provider, repo, number, comment).await?;
    }
    Ok(count)
}

/// Delete one remote-synced comment by external id (an `issue_comment`
/// deleted webhook). Local comments without an external id are never touched.
pub async fn delete_remote_comment(
    state: &AppState,
    provider: GitProvider,
    repo: &str,
    issue_number: i64,
    external_id: i64,
) -> anyhow::Result<()> {
    let Some(issue) = store::find_issue_for_sync(&state.db, provider, repo, issue_number).await?
    else {
        return Ok(());
    };
    if store::delete_synced_comment(&state.db, issue.id, external_id).await? {
        state.bus.publish(BoardEvent::CardUpdated {
            id: issue.id,
            key: issue.key,
        });
    }
    Ok(())
}

/// Remove the local card when its remote issue is deleted (issue deleted
/// webhook or reconcile snapshot). Writes no tombstone, so a restored remote
/// issue can be imported again.
pub async fn delete_remote_issue(
    state: &AppState,
    provider: GitProvider,
    repo: &str,
    number: i64,
) -> anyhow::Result<()> {
    let Some(issue) = store::find_issue_for_sync(&state.db, provider, repo, number).await? else {
        return Ok(());
    };
    // A deletion seen on the secondary (mirror) ref only clears that ref;
    // the card itself is canonical and survives (BB-366 §2).
    if issue.provider != provider {
        if store::clear_secondary_ref(&state.db, issue.id, provider, repo, number).await? {
            let _ = store::append_sync_log(
                &state.db,
                issue.id,
                "secondary_ref",
                Some(&format!("{}:{repo}#{number}", provider.as_str())),
                None,
                SyncSource::Breadboard,
            )
            .await;
            state.bus.publish(BoardEvent::CardUpdated {
                id: issue.id,
                key: issue.key.clone(),
            });
        }
        return Ok(());
    }
    if store::delete_synced_issue(&state.db, issue.id, provider, repo, number).await? {
        state.bus.publish(BoardEvent::CardDeleted {
            id: issue.id,
            key: issue.key.clone(),
        });
        tracing::info!(%repo, number, key = %issue.key, "removed local issue deleted on remote");
    }
    Ok(())
}

/// Push a breadboard change back to the canonical provider. Called after a
/// successful PATCH. The webhook echo this generates is absorbed by the
/// equality check in [`apply_issue`]. When the project opted into label
/// mirroring (BB-366 §5), the secondary remote receives the same labels.
pub async fn writeback(state: &AppState, before: &Issue, after: &Issue) {
    // Post-flip completion on the write path too (BB-366 review): a card
    // not yet seen on the new primary since the flip would otherwise keep
    // writing to the old (now mirror) provider.
    let promoted = promote_if_primary(state, after).await;
    writeback_canonical(state, before, &promoted).await;
    if !same_set(&after.labels, &before.labels) {
        mirror_labels(state, &promoted).await;
    }
}

/// If the issue's project primary provider differs from the card's
/// canonical provider and the card already carries a ref on the primary,
/// swap canonical/secondary so writes follow the flip. Returns the
/// (possibly refreshed) issue.
async fn promote_if_primary(state: &AppState, issue: &Issue) -> Issue {
    let Ok(project) = store::get_project(&state.db, issue.project_id).await else {
        return issue.clone();
    };
    let primary = project
        .primary_remote()
        .map(|r| r.provider)
        .unwrap_or(project.provider);
    if primary == issue.provider {
        return issue.clone();
    }
    let Some(r) = issue.ref_for(primary) else {
        return issue.clone();
    };
    let (repo, number) = (r.repo.clone(), r.number);
    match store::promote_card_to_provider(&state.db, issue.id, primary, &repo, number, SyncSource::Breadboard)
        .await
    {
        Ok(promoted) => promoted,
        Err(e) => {
            tracing::warn!(key = %issue.key, error = %e, "promoting card for writeback failed; writing to existing canonical");
            issue.clone()
        }
    }
}

/// Mirror the card's labels to its secondary remote when the project opted
/// in (`projects.mirror_labels`). Best-effort, logged on failure.
async fn mirror_labels(state: &AppState, after: &Issue) {
    let Ok(project) = store::get_project(&state.db, after.project_id).await else {
        return;
    };
    if !project.mirror_labels {
        return;
    }
    let Some(sec) = &after.secondary_ref else {
        return;
    };
    let client = match state.git_for(sec.provider, &sec.repo).await {
        Ok(client) if client.is_configured() => client,
        _ => return,
    };
    if !matches!(store::repo_enabled(&state.db, sec.provider, &sec.repo).await, Ok(true)) {
        return;
    }
    let Ok((owner, name)) = split_repo(&sec.repo) else {
        return;
    };
    if let Err(e) = client.replace_labels(owner, name, sec.number, &after.labels).await {
        tracing::warn!(key = %after.key, error = %e, "mirror label writeback failed");
    }
}

async fn writeback_canonical(state: &AppState, before: &Issue, after: &Issue) {
    let Some(fref) = &after.forgejo_ref else {
        return;
    };
    let provider = fref.provider;
    let client = match state.git_for(provider, &fref.repo).await {
        Ok(client) if client.is_configured() => client,
        _ => return,
    };
    match store::repo_enabled(&state.db, provider, &fref.repo).await {
        Ok(true) => {}
        _ => return,
    }
    let Ok((owner, repo)) = split_repo(&fref.repo) else {
        return;
    };

    // Labels round-trip for both issues and PRs; the rest is issues-only
    // (PRs are mirrored read-mostly).
    if !same_set(&after.labels, &before.labels) {
        if let Err(e) = client
            .replace_labels(owner, repo, fref.number, &after.labels)
            .await
        {
            tracing::warn!(key = %after.key, error = %e, "writeback (labels) failed");
        }
    }
    if after.issue_type == breadboard_core::IssueType::Pr {
        return;
    }

    let title = (after.title != before.title).then_some(after.title.as_str());
    let body = (norm_body(&after.body) != norm_body(&before.body)).then(|| norm_body(&after.body));
    let state_change =
        if after.status != before.status && after.status.is_closed() != before.status.is_closed() {
            Some(if after.status.is_closed() {
                "closed"
            } else {
                "open"
            })
        } else {
            None
        };
    let assignees: Option<Vec<String>> = if after.assignee_id != before.assignee_id {
        match after.assignee_id {
            Some(id) => match store::login_for_provider(&state.db, id, provider).await {
                Ok(login) => Some(vec![login]),
                Err(_) => Some(vec![]),
            },
            None => Some(vec![]),
        }
    } else {
        None
    };

    let fg_patch = RemoteIssuePatch {
        title,
        body: body.as_deref(),
        state: state_change,
        assignees: assignees.as_deref(),
    };
    if !fg_patch.is_empty() {
        if let Err(e) = client.patch_issue(owner, repo, fref.number, fg_patch).await {
            tracing::warn!(key = %after.key, error = %e, "writeback (patch) failed");
        }
    }
}

/// If a newly-created breadboard issue belongs to a project mapped to an enabled
/// repo, create it on the remote host too and link it. Returns the linked issue
/// (or the original if nothing was pushed). Best-effort: logs on failure.
pub async fn writeback_new_issue(state: &AppState, issue: Issue) -> Issue {
    writeback_new_issue_result(state, issue).await.0
}

/// Create and link a new issue, retaining a useful failure reason for callers
/// that need to expose a retryable pending-writeback state.
pub async fn writeback_new_issue_result(state: &AppState, issue: Issue) -> (Issue, Option<String>) {
    if issue.forgejo_ref.is_some() {
        return (issue, None);
    }
    let Ok(project) = store::get_project(&state.db, issue.project_id).await else {
        return (issue, None);
    };
    let Some(repo) = project.forgejo_repo else {
        return (issue, None);
    };
    let provider = project.provider;
    if !matches!(
        store::repo_enabled(&state.db, provider, &repo).await,
        Ok(true)
    ) {
        return (issue, None);
    }
    let client = match state.git_for(provider, &repo).await {
        Ok(client) if client.is_configured() => client,
        _ => {
            return (
                issue,
                Some(format!(
                    "{} writeback is not configured for {repo}",
                    provider.label()
                )),
            )
        }
    };
    let (owner, name) = match split_repo(&repo) {
        Ok(parts) => parts,
        Err(e) => return (issue, Some(e.to_string())),
    };

    // Embed a stable, private HTML comment so a timed-out POST can be
    // discovered on retry rather than creating another remote issue.
    let marker = format!("<!-- breadboard-import:{} -->", issue.key);
    if let Ok(Some(found)) = client.find_import_issue(owner, name, &marker).await {
        return match link_and_apply_done(state, &issue, provider, owner, name, &repo, found.number)
            .await
        {
            Ok(linked) => (linked, None),
            Err(error) => (issue, Some(error.to_string())),
        };
    }

    let assignees: Vec<String> = match issue.assignee_id {
        Some(id) => match store::login_for_provider(&state.db, id, provider).await {
            Ok(login) => vec![login],
            Err(_) => vec![],
        },
        None => vec![],
    };

    let remote_body = format!("{}\n\n{}", norm_body(&issue.body), marker);
    let fg = match client
        .create_issue(owner, name, &issue.title, &remote_body, &assignees)
        .await
    {
        Ok(fg) => fg,
        Err(e) => {
            tracing::warn!(key = %issue.key, error = %e, "remote issue creation failed");
            return (issue, Some(e.to_string()));
        }
    };

    // Link immediately after creation. If the webhook wins the race, its
    // atomic claim links this exact pending card and this operation observes
    // the existing link instead of creating an orphaned duplicate.

    if !issue.labels.is_empty() {
        if let Err(e) = client
            .replace_labels(owner, name, fg.number, &issue.labels)
            .await
        {
            tracing::warn!(key = %issue.key, error = %e, "setting labels on new remote issue failed");
        }
    }

    match link_and_apply_done(state, &issue, provider, owner, name, &repo, fg.number).await {
        Ok(linked) => {
            tracing::info!(key = %linked.key, number = fg.number, %repo, "created on remote");
            (linked, None)
        }
        Err(e) => {
            // A concurrent webhook may have linked the created issue first.
            // Apply the Done close to that row too rather than leaving the
            // remote issue open.
            if let Ok(Some(linked)) =
                store::find_issue_by_forgejo(&state.db, provider, &repo, fg.number).await
            {
                close_remote_if_done(state, &linked, provider, owner, name, &repo, fg.number).await;
                return (linked, None);
            }
            tracing::warn!(key = %issue.key, error = %e, "linking new remote issue failed");
            (issue, Some(e.to_string()))
        }
    }
}

/// Whether this issue has a remote to write to. Callers use it to tell the
/// client that a background writeback is pending instead of waiting on the
/// remote host.
pub async fn writeback_needed(state: &AppState, issue: &Issue) -> bool {
    let (provider, repo) = match &issue.forgejo_ref {
        Some(fref) => (fref.provider, fref.repo.clone()),
        None => match store::get_project(&state.db, issue.project_id).await {
            Ok(project) => match project.forgejo_repo {
                Some(repo) => (project.provider, repo),
                None => return false,
            },
            Err(_) => return false,
        },
    };
    match state.git_for(provider, &repo).await {
        Ok(client) if client.is_configured() => {}
        _ => return false,
    }
    matches!(
        store::repo_enabled(&state.db, provider, &repo).await,
        Ok(true)
    )
}

/// Guard so the request-path spawn and the reconcile retry cannot write back
/// the same card at once and create two remote issues. Keyed by database as
/// well as card id, because one process can host several servers (tests).
fn writeback_in_flight() -> &'static Mutex<HashSet<(std::path::PathBuf, i64)>> {
    static IN_FLIGHT: OnceLock<Mutex<HashSet<(std::path::PathBuf, i64)>>> = OnceLock::new();
    IN_FLIGHT.get_or_init(|| Mutex::new(HashSet::new()))
}

fn writeback_key(state: &AppState, issue_id: i64) -> (std::path::PathBuf, i64) {
    (state.config.database_path.clone(), issue_id)
}

async fn writeback_pending_issue(state: &AppState, issue: Issue) {
    let key_id = writeback_key(state, issue.id);
    if !writeback_in_flight().lock().unwrap().insert(key_id.clone()) {
        return;
    }
    let key = issue.key.clone();
    let (linked, error) = writeback_new_issue_result(state, issue).await;
    writeback_in_flight()
        .lock()
        .unwrap()
        .remove(&writeback_key(state, linked.id));
    if let Some(error) = error {
        tracing::warn!(key = %key, error = %error, "forgejo writeback still pending; the reconcile loop will retry");
        return;
    }
    if linked.forgejo_ref.is_some() {
        state.bus.publish(BoardEvent::CardUpdated {
            id: linked.id,
            key: linked.key.clone(),
        });
        tracing::info!(key = %linked.key, "created on forgejo (background writeback)");
    }
}

/// Push a newly created local card to Forgejo without blocking the request.
pub fn spawn_writeback_new_issue(state: &AppState, issue: Issue) {
    let state = state.clone();
    tokio::spawn(async move {
        writeback_pending_issue(&state, issue).await;
    });
}

/// Push an edit to Forgejo without blocking the request.
pub fn spawn_writeback(state: &AppState, before: Issue, after: Issue) {
    let state = state.clone();
    tokio::spawn(async move {
        writeback(&state, &before, &after).await;
    });
}

/// Retry cards whose create writeback failed or never ran. Called from the
/// reconcile loop so a remote failure is recovered without the caller holding
/// a request open or retrying by hand.
pub async fn retry_pending_writebacks(state: &AppState) {
    let issues = match store::list_unlinked_for_writeback(&state.db, 50).await {
        Ok(issues) => issues,
        Err(error) => {
            tracing::warn!(error = %error, "listing pending writebacks failed");
            return;
        }
    };
    for issue in issues {
        writeback_pending_issue(state, issue).await;
    }
}

/// Link a local card to a remote issue that already exists and, when the card
/// is `Done`, close that remote issue. Every retry path uses this so a retry
/// that only restores the link cannot leave local and remote state divergent.
#[allow(clippy::too_many_arguments)]
async fn link_and_apply_done(
    state: &AppState,
    issue: &Issue,
    provider: GitProvider,
    owner: &str,
    name: &str,
    repo: &str,
    number: i64,
) -> AppResult<Issue> {
    let linked = store::link_issue(&state.db, issue.id, provider, repo, number).await?;
    close_remote_if_done(state, &linked, provider, owner, name, repo, number).await;
    Ok(linked)
}

#[allow(clippy::too_many_arguments)]
async fn close_remote_if_done(
    state: &AppState,
    linked: &Issue,
    provider: GitProvider,
    owner: &str,
    name: &str,
    repo: &str,
    number: i64,
) {
    if linked.status != Status::Done {
        return;
    }
    let client = match state.git_for(provider, repo).await {
        Ok(client) => client,
        Err(error) => {
            tracing::warn!(key = %linked.key, error = %error, "closing done issue failed");
            return;
        }
    };
    if let Err(error) = client
        .patch_issue(
            owner,
            name,
            number,
            RemoteIssuePatch {
                state: Some("closed"),
                ..Default::default()
            },
        )
        .await
    {
        tracing::warn!(key = %linked.key, error = %error, "closing done imported issue failed");
    }
}

/// Move an issue to a different project. Best-effort closes the old remote
/// issue (it belongs to the old project's repo, if any) with a note pointing
/// at the new key, then re-creates it fresh on the new project's repo via
/// `writeback_new_issue` if one is mapped.
pub async fn move_project(state: &AppState, key: &str, new_project: &Project) -> AppResult<Issue> {
    let (issue, old_ref, old_secondary_ref) =
        store::move_issue_project(&state.db, key, new_project).await?;

    for old in [old_secondary_ref, old_ref].into_iter().flatten() {
        if let Ok(client) = state.git_for(old.provider, &old.repo).await {
            if client.is_configured() {
                if let Ok((owner, repo)) = split_repo(&old.repo) {
                    let _ = client
                        .create_comment(
                            owner,
                            repo,
                            old.number,
                            &format!("Moved to {}: closing here.", issue.key),
                        )
                        .await;
                    if let Err(e) = client
                        .patch_issue(
                            owner,
                            repo,
                            old.number,
                            RemoteIssuePatch {
                                state: Some("closed"),
                                ..Default::default()
                            },
                        )
                        .await
                    {
                        tracing::warn!(key = %issue.key, error = %e, "closing old remote issue after project move failed");
                    }
                }
            }
        }
    }

    Ok(writeback_new_issue(state, issue).await)
}

/// Push a breadboard-authored comment to the remote host, recording the
/// returned id so the webhook echo is deduped. Best-effort: logs on failure.
pub async fn writeback_comment(state: &AppState, issue_in: &Issue, comment_id: i64, body: &str) {
    // Follow the flip (BB-366 review): promote first so the comment lands
    // on the primary host, not the demoted mirror.
    let promoted = promote_if_primary(state, issue_in).await;
    let issue = &promoted;
    let Some(fref) = &issue.forgejo_ref else {
        return;
    };
    let client = match state.git_for(fref.provider, &fref.repo).await {
        Ok(client) if client.is_configured() => client,
        _ => return,
    };
    if !matches!(
        store::repo_enabled(&state.db, fref.provider, &fref.repo).await,
        Ok(true)
    ) {
        return;
    }
    let Ok((owner, repo)) = split_repo(&fref.repo) else {
        return;
    };
    match client.create_comment(owner, repo, fref.number, body).await {
        Ok(created) => {
            store::set_comment_external_id(&state.db, comment_id, created.id)
                .await
                .ok();
        }
        Err(e) => tracing::warn!(key = %issue.key, error = %e, "comment writeback failed"),
    }

    // Optional mirror (§5 per-project setting, default off): post the same
    // comment to the secondary remote; echo suppression on apply keeps the
    // round trip loop-free.
    let Ok(project) = store::get_project(&state.db, issue.project_id).await else {
        return;
    };
    if !project.mirror_comments {
        return;
    }
    let Some(sec) = &issue.secondary_ref else {
        return;
    };
    let mirror = match state.git_for(sec.provider, &sec.repo).await {
        Ok(client) if client.is_configured() => client,
        _ => return,
    };
    if !matches!(store::repo_enabled(&state.db, sec.provider, &sec.repo).await, Ok(true)) {
        return;
    }
    let Ok((m_owner, m_repo)) = split_repo(&sec.repo) else {
        return;
    };
    match mirror.create_comment(m_owner, m_repo, sec.number, body).await {
        Ok(created) => {
            store::set_comment_secondary_external_id(&state.db, comment_id, created.id)
                .await
                .ok();
        }
        Err(e) => tracing::warn!(key = %issue.key, error = %e, "mirror comment writeback failed"),
    }
}

/// One reconcile pass over every enabled remote (BB-366 §3/§10). Passes are
/// single-flight: a trigger that arrives while another pass runs is skipped
/// instead of starting a second walk over the same repos. Per-remote
/// failures are recorded on the remote's health row (loud, never silently
/// stale). Mirror remotes reconcile in dedupe-only mode: no comment
/// backfill and no vanished-issue snapshot deletion.
pub async fn reconcile_once(state: &AppState) -> anyhow::Result<()> {
    let Ok(_pass) = state.reconcile.try_lock() else {
        tracing::info!("reconcile pass already running; skipping this trigger");
        return Ok(());
    };
    let repos = store::enabled_remotes(&state.db).await?;
    for remote in repos {
        let provider = remote.provider;
        let repo = remote.repo.clone();
        let role = remote.role;
        let last_synced = remote.last_synced_at.as_deref();
        let source = effective_source(
            match provider {
                GitProvider::Forgejo => SyncSource::ForgejoReconcile,
                GitProvider::Github => SyncSource::GithubReconcile,
            },
            provider,
            role,
        );
        let started = crate::timestamps::now();
        let (owner, name) = match split_repo(&repo) {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(%repo, error = %e, "bad repo name in repo_sync_state");
                continue;
            }
        };
        let client = match state.git_for(provider, &repo).await {
            Ok(client) if client.is_configured() => client,
            Ok(_) => continue,
            Err(e) => {
                // Auth/permission drift (§6/§10): surface on the health row.
                tracing::warn!(%repo, provider = provider.as_str(), error = %e, "sync client unavailable");
                store::set_remote_error(&state.db, provider, &repo, Some(&e.to_string()))
                    .await
                    .ok();
                continue;
            }
        };
        let _ = store::record_remote_event(&state.db, provider, &repo).await;
        match client
            .issues_since_conditional(owner, name, last_synced, remote.etag.as_deref())
            .await
        {
            Ok((issues, new_etag, not_modified)) => {
                if not_modified {
                    store::set_remote_synced_at(&state.db, provider, &repo, &started, new_etag.as_deref())
                        .await
                        .ok();
                    tracing::info!(%repo, provider = provider.as_str(), "reconcile unchanged (etag)");
                    continue;
                }
                let count = issues.len();
                let mut apply_failed = false;
                for fg in &issues {
                    if let Err(e) = apply_issue(state, provider, &repo, fg, source).await {
                        apply_failed = true;
                        tracing::warn!(%repo, number = fg.number, error = %e, "reconcile apply failed");
                    }
                }
                // Refresh read-only CI snapshots for GitHub PRs (§4).
                if provider == GitProvider::Github && role == RemoteRole::Primary {
                    for fg in &issues {
                        if fg.is_pr() {
                            if let Ok(Some(issue)) =
                                store::find_issue_for_sync(&state.db, provider, &repo, fg.number).await
                            {
                                refresh_pr_ci(state, &client, owner, name, &issue).await;
                            }
                        }
                    }
                }

                // Reconcile comments for changed issues, ordered by remote
                // updated_at (number breaks ties). Only whole updated_at tie
                // groups are processed within a hard cap of
                // MAX_RECONCILE_COMMENT_ISSUES per repo per pass. When the next
                // group would overflow, defer that group and set the cursor to
                // its timestamp so the next inclusive `since` pass starts
                // there and never splits the tie group.
                let epoch = DateTime::<Utc>::from_timestamp(0, 0).unwrap_or_default();
                let mut comment_targets: Vec<(DateTime<Utc>, String, i64)> = issues
                    .iter()
                    .map(|fg| {
                        (
                            parse_ts(&fg.updated_at).unwrap_or(epoch),
                            fg.updated_at.clone(),
                            fg.number,
                        )
                    })
                    .collect();
                comment_targets.sort_by(|a, b| a.0.cmp(&b.0).then(a.2.cmp(&b.2)));
                let mut end = 0usize;
                let mut deferred_at: Option<String> = None;
                let mut tie_group_blocked = false;
                while end < comment_targets.len() {
                    let group_ts = comment_targets[end].0;
                    let mut group_end = end + 1;
                    while group_end < comment_targets.len()
                        && comment_targets[group_end].0 == group_ts
                    {
                        group_end += 1;
                    }
                    if group_end > MAX_RECONCILE_COMMENT_ISSUES {
                        if end == 0 {
                            // One timestamp group alone exceeds the cap. It
                            // cannot be split with the timestamp cursor, so
                            // defer the whole pass instead of exceeding the cap.
                            tie_group_blocked = true;
                        } else {
                            deferred_at = Some(comment_targets[end].1.clone());
                        }
                        break;
                    }
                    end = group_end;
                }
                // Mirror remotes never backfill comments (BB-366 §2):
                // refs/activity only, so no tie-group deferral either.
                if role == RemoteRole::Mirror {
                    deferred_at = None;
                    tie_group_blocked = false;
                }
                let mut comment_failed = false;
                for (_, _, number) in &comment_targets[..end] {
                    if role != RemoteRole::Primary {
                        continue;
                    }
                    if let Err(e) =
                        sync_issue_comments(state, &client, provider, &repo, *number).await
                    {
                        comment_failed = true;
                        tracing::warn!(%repo, number, error = %e, "reconcile comments failed");
                    }
                }
                // Vanished remote issues (primary remotes only, BB-366 §2):
                // only a complete full snapshot can suggest absence, and only
                // synced local cards need checking. A list can lag behind a
                // new issue, so each missing one is looked up directly and
                // removed only when the remote says it is gone (BB-421). A
                // repository with issues turned off proves nothing either.
                // Absence on a mirror proves nothing about the primary card.
                let mut lookup_failed = false;
                match if role == RemoteRole::Primary {
                    store::synced_issue_refs(&state.db, provider, &repo).await
                } else {
                    Ok(Vec::new())
                } {
                    Ok(local) if !local.is_empty() => {
                        match client.issues_snapshot(owner, name).await {
                            Ok((snapshot, true)) => {
                                let on_remote: HashSet<i64> =
                                    snapshot.iter().map(|issue| issue.number).collect();
                                let mut missing: Vec<_> = local
                                    .into_iter()
                                    .filter(|(_, _, number)| !on_remote.contains(number))
                                    .collect();
                                let mut current_name = String::new();
                                if !missing.is_empty() {
                                    let info = client.repo_info(owner, name).await.and_then(|info| {
                                        anyhow::ensure!(info.tracks_issues(), "issues are turned off");
                                        Ok(info)
                                    });
                                    match info {
                                        Ok(info) => current_name = info.full_name,
                                        Err(e) => {
                                            lookup_failed = true;
                                            tracing::warn!(%repo, missing = missing.len(), error = %e, "could not confirm missing issues; keeping their cards");
                                            missing.clear();
                                        }
                                    }
                                }
                                for (id, key, number) in missing {
                                    match client.issue_is_gone(owner, name, number, &current_name).await {
                                        Ok(true) => {}
                                        Ok(false) => {
                                            tracing::info!(%repo, number, key = %key, "issue missing from the remote list still exists; keeping its card");
                                            continue;
                                        }
                                        Err(e) => {
                                            lookup_failed = true;
                                            tracing::warn!(%repo, number, key = %key, error = %e, "could not confirm a missing issue; keeping its card");
                                            continue;
                                        }
                                    }
                                    match store::delete_synced_issue(
                                        &state.db, id, provider, &repo, number,
                                    )
                                    .await
                                    {
                                        Ok(true) => {
                                            state.bus.publish(BoardEvent::CardDeleted {
                                                id,
                                                key: key.clone(),
                                            });
                                            tracing::info!(%repo, number, key = %key, "reconcile removed local card missing on remote");
                                        }
                                        Ok(false) => {}
                                        Err(e) => {
                                            tracing::warn!(%repo, number, key = %key, error = %e, "deleting vanished remote issue failed");
                                        }
                                    }
                                }
                            }
                            Ok((_, false)) => {
                                tracing::warn!(%repo, "reconcile snapshot truncated; skipping vanished issue detection");
                            }
                            Err(e) => {
                                tracing::warn!(%repo, error = %e, "reconcile snapshot failed; skipping vanished issue detection");
                            }
                        }
                    }
                    Ok(_) => {}
                    Err(e) => tracing::warn!(%repo, error = %e, "listing synced issues failed"),
                }
                if apply_failed || comment_failed || tie_group_blocked || lookup_failed {
                    // Keep the previous cursor on any apply, comment or lookup failure
                    // so the next pass retries the failed work; record the
                    // failure on the health row instead of going stale (§10).
                    store::set_remote_error(
                        &state.db,
                        provider,
                        &repo,
                        Some("reconcile incomplete: apply, comment or lookup failure; cursor unchanged"),
                    )
                    .await
                    .ok();
                    tracing::warn!(
                        %repo,
                        provider = provider.as_str(),
                        count,
                        apply_failed,
                        comment_failed,
                        tie_group_blocked,
                        lookup_failed,
                        "reconcile pass incomplete; leaving cursor unchanged"
                    );
                } else if let Some(deferred) = deferred_at {
                    // No ETag stored for a deferred cursor: the stored ETag
                    // describes the full list, and a 304 next pass would
                    // skip the deferred tie group (§3 conditional fetch).
                    store::set_remote_synced_at(&state.db, provider, &repo, &deferred, None)
                        .await
                        .ok();
                    tracing::info!(
                        %repo,
                        provider = provider.as_str(),
                        count,
                        comments = end,
                        cursor = %deferred,
                        "reconcile pass deferred a comment tie group"
                    );
                } else {
                    store::set_remote_synced_at(&state.db, provider, &repo, &started, new_etag.as_deref())
                        .await
                        .ok();
                    tracing::info!(%repo, provider = provider.as_str(), count, "reconcile pass complete");
                }
            }
            Err(e) => {
                tracing::warn!(%repo, provider = provider.as_str(), error = %e, "reconcile fetch failed");
                store::set_remote_error(&state.db, provider, &repo, Some(&e.to_string()))
                    .await
                    .ok();
            }
        }
    }
    // Retry local cards whose create writeback never completed.
    retry_pending_writebacks(state).await;
    Ok(())
}

/// Spawn the background reconcile loop.
pub fn spawn_reconcile(state: AppState) -> tokio::task::JoinHandle<()> {
    let interval_mins = state.config.forgejo.reconcile_interval_mins.max(1);
    let mut shutdown = state.shutdown.subscribe();
    tokio::spawn(async move {
        // Let startup traffic settle: a restart should not immediately walk
        // every repo while clients are loading the board for the first time.
        tokio::select! {
            _ = crate::shutdown::cancelled(&mut shutdown) => return,
            _ = tokio::time::sleep(std::time::Duration::from_secs(30)) => {}
        }
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(interval_mins * 60));
        // A pass that overruns the interval must not fire the missed ticks back
        // to back; wait a full interval after it finishes instead.
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            if *shutdown.borrow() {
                break;
            }
            tokio::select! {
                _ = crate::shutdown::cancelled(&mut shutdown) => break,
                _ = tick.tick() => {}
            }
            if *shutdown.borrow() {
                break;
            }
            if let Err(e) = reconcile_once(&state).await {
                tracing::warn!(error = %e, "reconcile loop error");
            }
        }
    })
}

// --- helpers -------------------------------------------------------------

fn same_set(a: &[String], b: &[String]) -> bool {
    let mut a: Vec<&String> = a.iter().collect();
    let mut b: Vec<&String> = b.iter().collect();
    a.sort();
    b.sort();
    a == b
}

/// Render an optional user id for a drift record's value fields.
fn opt_id(id: Option<i64>) -> String {
    id.map_or_else(|| "none".to_string(), |n| n.to_string())
}

fn emit_change_events(state: &AppState, before: &Issue, after: &Issue) {
    if after.status != before.status {
        state.bus.publish(BoardEvent::CardMoved {
            id: after.id,
            key: after.key.clone(),
            from: before.status,
            to: after.status,
        });
    }
    if after.assignee_id != before.assignee_id {
        state.bus.publish(BoardEvent::CardAssigned {
            id: after.id,
            key: after.key.clone(),
            assignee_id: after.assignee_id,
        });
    }
    state.bus.publish(BoardEvent::CardUpdated {
        id: after.id,
        key: after.key.clone(),
    });
}

#[cfg(test)]
mod tests {
    use super::{parse_closes_key_refs, parse_closes_refs};

    #[test]
    fn closes_ref_parsing() {
        assert_eq!(parse_closes_refs("Closes #2, #3, #4"), vec![2, 3, 4]);
        assert_eq!(parse_closes_refs("fixes #5 and #6"), vec![5, 6]);
        assert_eq!(parse_closes_refs("Resolved: #7"), vec![7]);
        assert_eq!(
            parse_closes_refs("this discloses #8"),
            Vec::<i64>::new(),
            "discloses must not match closes as a substring"
        );
        assert_eq!(parse_closes_refs("no refs here"), Vec::<i64>::new());
        assert_eq!(parse_closes_refs("see #9 for context"), Vec::<i64>::new());
    }

    #[test]
    fn closes_key_ref_parsing() {
        // The real case that slipped through: an agent referenced breadboard's
        // own key instead of the underlying Forgejo issue number.
        assert_eq!(
            parse_closes_key_refs("Fixes ECO-17 (\"Text clipping\")", "ECO"),
            vec![17]
        );
        assert_eq!(
            parse_closes_key_refs("Closes ECO-2, ECO-3 and eco-4", "ECO"),
            vec![2, 3, 4]
        );
        assert_eq!(
            parse_closes_key_refs("Closes BB-5", "ECO"),
            Vec::<i64>::new(),
            "must not match a different project's key"
        );
        assert_eq!(
            parse_closes_key_refs("see ECO-6 for context", "ECO"),
            Vec::<i64>::new(),
            "no closing keyword, no link"
        );
    }
}

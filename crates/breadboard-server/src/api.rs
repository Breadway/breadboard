//! REST handlers for projects, epics, cycles, and issues.
//!
//! Every mutation publishes a [`BoardEvent`] on the bus (→ SSE clients, and
//! milestone 7 → `bread.board.*`). Synced-field changes are logged to
//! `sync_log` by the store layer; Forgejo writeback lands in milestone 4.

use axum::extract::{Multipart, Path, Query, State};
use axum::http::StatusCode;
use axum::http::{header, HeaderMap, HeaderValue};
use axum::response::Response;
use axum::Json;
use breadboard_core::{BoardEvent, Comment, Cycle, Epic, Issue, Project, SyncSource};
use serde::{Deserialize, Serialize};

use crate::auth::{self, AuthContext, AuthUser};
use crate::dto::{
    CyclePatch, EpicPatch, IssueFilter, IssuePatch, MoveProject, NewCycle, NewEpic, NewIssue,
    NewProject, ProjectPatch,
};
use crate::error::{AppError, AppResult};
use crate::{access, live, notify, store, sync, AppState};

// --- projects --------------------------------------------------------------

pub async fn list_projects(
    State(app): State<AppState>,
    user: AuthUser,
) -> AppResult<Json<Vec<Project>>> {
    Ok(Json(store::list_projects_for(&app.db, user.0.id).await?))
}

pub async fn get_project(
    State(app): State<AppState>,
    user: AuthUser,
    Path(id): Path<i64>,
) -> AppResult<Json<Project>> {
    access::require_read_project(&app.db, user.0.id, id).await?;
    Ok(Json(store::get_project(&app.db, id).await?))
}

pub async fn create_project(
    State(app): State<AppState>,
    user: AuthUser,
    Json(mut body): Json<NewProject>,
) -> AppResult<(StatusCode, Json<Project>)> {
    if let Some(repo) = body.forgejo_repo.take() {
        let (prefix, bare) =
            crate::git::parse_repo_ref(&repo).map_err(|e| AppError::bad_request(e.to_string()))?;
        if let Some(provider) = prefix {
            body.provider = provider;
        }
        body.forgejo_repo = Some(bare);
    }
    let project = store::create_project(&app.db, &body, Some(user.0.id)).await?;
    Ok((StatusCode::CREATED, Json(project)))
}

pub async fn update_project(
    State(app): State<AppState>,
    user: AuthUser,
    Path(id): Path<i64>,
    Json(mut patch): Json<ProjectPatch>,
) -> AppResult<Json<Project>> {
    match patch.forgejo_repo.take() {
        Some(Some(repo)) => {
            let (prefix, bare) =
                crate::git::parse_repo_ref(&repo).map_err(|e| AppError::bad_request(e.to_string()))?;
            if let Some(provider) = prefix {
                patch.provider = Some(provider);
            }
            patch.forgejo_repo = Some(Some(bare));
        }
        other => patch.forgejo_repo = other,
    }
    access::require_owner_project(&app.db, user.0.id, id).await?;
    let before = store::get_project(&app.db, id).await?;
    let readers_before = live::project_readers(&app.db, id).await?;
    let project = store::update_project(&app.db, id, &patch).await?;
    if project.visibility != before.visibility {
        let readers_after = live::project_readers(&app.db, id).await?;
        // Only people who gained or lost access need to reload.
        let affected = readers_before
            .iter()
            .filter(|user| !readers_after.contains(user))
            .chain(readers_after.iter().filter(|user| !readers_before.contains(user)))
            .copied()
            .collect();
        app.bus
            .publish_to(BoardEvent::AccessChanged { project_id: id }, affected);
    }
    Ok(Json(project))
}

// --- project remotes + flip tooling (BB-366 §1/§9/§10) ----------------------

pub async fn list_project_remotes(
    State(app): State<AppState>,
    user: AuthUser,
    Path(id): Path<i64>,
) -> AppResult<Json<Vec<breadboard_core::ProjectRemote>>> {
    access::require_read_project(&app.db, user.0.id, id).await?;
    Ok(Json(store::list_project_remotes(&app.db, id).await?))
}

pub async fn add_project_remote(
    State(app): State<AppState>,
    user: AuthUser,
    Path(id): Path<i64>,
    Json(body): Json<crate::dto::NewProjectRemote>,
) -> AppResult<(StatusCode, Json<breadboard_core::ProjectRemote>)> {
    access::require_edit_project(&app.db, user.0.id, id).await?;
    body.validate().map_err(AppError::bad_request)?;
    let (prefix, repo) = crate::git::parse_repo_ref(body.repo.trim())
        .map_err(|e| AppError::bad_request(e.to_string()))?;
    let provider = prefix.unwrap_or(body.provider);
    let project = store::get_project(&app.db, id).await?;
    let role = body.role.unwrap_or(match project.primary_remote() {
        None => breadboard_core::RemoteRole::Primary,
        Some(_) => breadboard_core::RemoteRole::Mirror,
    });
    if role == breadboard_core::RemoteRole::Primary {
        if let Some(existing) = project.primary_remote() {
            if existing.provider != provider {
                return Err(AppError::Conflict(format!(
                    "project already has a {} primary remote; use POST /flip to switch primaries",
                    existing.provider.label()
                )));
            }
        }
    }
    let remote = store::upsert_remote(&app.db, id, provider, &repo, role, body.base_branch.as_deref())
        .await?;
    let state = app.clone();
    tokio::spawn(async move {
        if let Err(e) = sync::reconcile_once(&state).await {
            tracing::warn!(error = %e, "reconcile after remote add failed");
        }
    });
    Ok((StatusCode::CREATED, Json(remote)))
}

pub async fn update_project_remote(
    State(app): State<AppState>,
    user: AuthUser,
    Path((id, remote_id)): Path<(i64, i64)>,
    Json(patch): Json<crate::dto::ProjectRemotePatch>,
) -> AppResult<Json<breadboard_core::ProjectRemote>> {
    access::require_edit_project(&app.db, user.0.id, id).await?;
    let remote =
        store::update_remote(&app.db, id, remote_id, patch.role, patch.base_branch, patch.enabled)
            .await?;
    Ok(Json(remote))
}

pub async fn remove_project_remote(
    State(app): State<AppState>,
    user: AuthUser,
    Path((id, remote_id)): Path<(i64, i64)>,
) -> AppResult<StatusCode> {
    access::require_edit_project(&app.db, user.0.id, id).await?;
    store::delete_remote(&app.db, id, remote_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Dry-run flip report (BB-366 §9): maps every synced card in the project
/// to its refs on both providers and flags stale refs / title collisions
/// the flip would have to resolve. Never writes.
pub async fn flip_preview(
    State(app): State<AppState>,
    user: AuthUser,
    Path(id): Path<i64>,
    Json(body): Json<crate::dto::FlipRequest>,
) -> AppResult<Json<crate::dto::FlipPreview>> {
    access::require_edit_project(&app.db, user.0.id, id).await?;
    let project = store::get_project(&app.db, id).await?;
    let to = body.to_provider;
    let from = project.provider;
    let mut warnings: Vec<String> = Vec::new();
    // Candidate selection mirrors flip_project_primary exactly: the
    // earliest-attached ENABLED remote for the target provider (not
    // repo-ordered, never a disabled row).
    let target_remote = project
        .remotes
        .iter()
        .filter(|r| r.provider == to && r.enabled)
        .min_by_key(|r| r.id)
        .cloned();
    if target_remote.is_none() {
        if project.remote_for(to).is_some() {
            warnings.push(format!(
                "only disabled {} remote(s) attached; enable one before flipping",
                to.label()
            ));
        } else {
            warnings.push(format!(
                "no {} remote attached to this project; attach one as mirror before flipping",
                to.label()
            ));
        }
    }
    let filter = crate::dto::IssueFilter {
        project: Some(project.key.clone()),
        limit: Some(2000),
        ..Default::default()
    };
    let issues = store::list_issues_all(&app.db, &filter).await?;
    let mut title_counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for issue in &issues {
        if issue.ref_for(to).is_none() {
            *title_counts.entry(issue.title.to_lowercase()).or_default() += 1;
        }
    }
    let mut entries = Vec::with_capacity(issues.len());
    for issue in &issues {
        let mut entry_warnings: Vec<String> = Vec::new();
        for provider in breadboard_core::GitProvider::ALL {
            if let Some(r) = issue.ref_for(provider) {
                // Stale = ref repo matches NO attached remote on that
                // provider (several same-provider remotes are legitimate).
                let attached: Vec<&str> = project
                    .remotes
                    .iter()
                    .filter(|remote| remote.provider == provider)
                    .map(|remote| remote.repo.as_str())
                    .collect();
                if attached.is_empty() {
                    entry_warnings.push(format!(
                        "{} ref {} has no attached remote on this project",
                        provider.label(),
                        r.repo
                    ));
                } else if !attached.iter().any(|repo| *repo == r.repo) {
                    entry_warnings.push(format!(
                        "stale {} ref {} does not match attached remotes {}",
                        provider.label(),
                        r.repo,
                        attached.join(", ")
                    ));
                }
            }
        }
        if issue.ref_for(to).is_none()
            && title_counts.get(&issue.title.to_lowercase()).copied().unwrap_or(0) > 1
        {
            entry_warnings.push(
                "title collision: another card shares this title without a target ref".into(),
            );
        }
        let (has_fj, has_gh) = (
            issue.ref_for(breadboard_core::GitProvider::Forgejo).is_some(),
            issue.ref_for(breadboard_core::GitProvider::Github).is_some(),
        );
        let state = match (has_fj, has_gh) {
            (true, true) => "linked",
            (true, false) => {
                if from == breadboard_core::GitProvider::Forgejo
                    && to == breadboard_core::GitProvider::Github
                {
                    "current_only"
                } else {
                    "target_only"
                }
            }
            (false, true) => {
                if from == breadboard_core::GitProvider::Github
                    && to == breadboard_core::GitProvider::Forgejo
                {
                    "current_only"
                } else {
                    "target_only"
                }
            }
            (false, false) => "unlinked",
        };
        entries.push(crate::dto::FlipPreviewEntry {
            key: issue.key.clone(),
            forgejo_ref: issue.ref_for(breadboard_core::GitProvider::Forgejo).cloned(),
            github_ref: issue.ref_for(breadboard_core::GitProvider::Github).cloned(),
            state: state.to_string(),
            warnings: entry_warnings,
        });
    }
    let ready = target_remote.is_some();
    Ok(Json(crate::dto::FlipPreview {
        project_key: project.key.clone(),
        from_provider: from,
        to_provider: to,
        target_repo: target_remote.as_ref().map(|r| r.repo.clone()),
        ready,
        entries,
        warnings,
    }))
}

/// Switch the project's primary provider (BB-366 §9). Card keys never
/// change; cards known on the target swap canonical/secondary refs with an
/// audit row. Rollback is the same operation back while the mirror is fresh.
pub async fn flip_project(
    State(app): State<AppState>,
    user: AuthUser,
    Path(id): Path<i64>,
    Json(body): Json<crate::dto::FlipRequest>,
) -> AppResult<Json<Project>> {
    access::require_edit_project(&app.db, user.0.id, id).await?;
    let (project, count) = store::flip_project_primary(&app.db, id, body.to_provider).await?;
    tracing::info!(project = %project.key, to = %body.to_provider.as_str(), swapped = count, "primary provider flipped");
    let state = app.clone();
    tokio::spawn(async move {
        if let Err(e) = sync::reconcile_once(&state).await {
            tracing::warn!(error = %e, "reconcile after flip failed");
        }
    });
    Ok(Json(project))
}

/// Rollback: flip back to the previous primary. Identical mechanics to flip.
pub async fn rollback_project(
    State(app): State<AppState>,
    user: AuthUser,
    Path(id): Path<i64>,
    Json(body): Json<crate::dto::FlipRequest>,
) -> AppResult<Json<Project>> {
    flip_project(State(app), user, Path(id), Json(body)).await
}

/// Per-remote sync health (BB-366 §10), scoped to projects the caller can
/// read (same visibility rule as `GET /api/repos`).
pub async fn sync_health(
    State(app): State<AppState>,
    user: AuthUser,
) -> AppResult<Json<Vec<crate::dto::SyncHealthView>>> {
    let rows = store::list_repos_for(&app.db, user.0.id).await?;
    Ok(Json(
        rows.into_iter()
            .map(|r| crate::dto::SyncHealthView {
                provider: r.provider,
                repo: r.repo,
                role: r.role,
                project_key: r.project_key,
                enabled: r.enabled,
                last_event_at: r.last_event_at,
                last_reconcile_at: r.last_reconcile_at,
                last_synced_at: r.last_synced_at,
                last_error: r.last_error,
                head_sha: r.head_sha,
            })
            .collect(),
    ))
}

// --- epics ----------------------------------------------------------------

#[derive(Serialize)]
pub struct EpicView {
    #[serde(flatten)]
    epic: Epic,
    /// Child-issue counts, keyed by status.
    progress: std::collections::BTreeMap<String, i64>,
    total: i64,
}

fn epic_view_with_progress(epic: Epic, counts: [(String, i64); 5]) -> EpicView {
    let total = counts.iter().map(|(_, n)| *n).sum();
    EpicView {
        epic,
        progress: counts.into_iter().collect(),
        total,
    }
}

async fn epic_view(app: &AppState, epic: Epic) -> AppResult<EpicView> {
    let counts = store::epic_progress(&app.db, epic.id).await?;
    Ok(epic_view_with_progress(epic, counts))
}

async fn require_epic_access(
    app: &AppState,
    user: &AuthUser,
    epic: &Epic,
    edit: bool,
) -> AppResult<()> {
    if auth::is_instance_owner(app, user.0.id).await? {
        return Ok(());
    }
    let Some(project_id) = epic.project_id else {
        return Err(AppError::Forbidden);
    };
    if edit {
        access::require_edit_project(&app.db, user.0.id, project_id).await
    } else {
        access::require_read_project(&app.db, user.0.id, project_id).await
    }
}

pub async fn list_epics(
    State(app): State<AppState>,
    user: AuthUser,
) -> AppResult<Json<Vec<EpicView>>> {
    let owner = auth::is_instance_owner(&app, user.0.id).await?;
    let epics = store::list_epics_for(&app.db, user.0.id, owner).await?;
    let ids: Vec<i64> = epics.iter().map(|epic| epic.id).collect();
    let mut progress = store::epic_progress_for(&app.db, &ids).await?;
    let out = epics
        .into_iter()
        .map(|epic| {
            let counts = progress
                .remove(&epic.id)
                .unwrap_or_else(store::empty_epic_progress);
            epic_view_with_progress(epic, counts)
        })
        .collect();
    Ok(Json(out))
}

pub async fn get_epic(
    State(app): State<AppState>,
    user: AuthUser,
    Path(id): Path<i64>,
) -> AppResult<Json<EpicView>> {
    let epic = store::get_epic(&app.db, id).await?;
    require_epic_access(&app, &user, &epic, false).await?;
    Ok(Json(epic_view(&app, epic).await?))
}

pub async fn create_epic(
    State(app): State<AppState>,
    user: AuthUser,
    Json(body): Json<NewEpic>,
) -> AppResult<(StatusCode, Json<Epic>)> {
    match body.project_id {
        Some(project_id) => access::require_edit_project(&app.db, user.0.id, project_id).await?,
        None if !auth::is_instance_owner(&app, user.0.id).await? => {
            return Err(AppError::Forbidden)
        }
        None => {}
    }
    let epic = store::create_epic(&app.db, &body).await?;
    Ok((StatusCode::CREATED, Json(epic)))
}

pub async fn update_epic(
    State(app): State<AppState>,
    user: AuthUser,
    Path(id): Path<i64>,
    Json(patch): Json<EpicPatch>,
) -> AppResult<Json<Epic>> {
    let epic = store::get_epic(&app.db, id).await?;
    require_epic_access(&app, &user, &epic, true).await?;
    Ok(Json(store::update_epic(&app.db, id, &patch).await?))
}

pub async fn delete_epic(
    State(app): State<AppState>,
    user: AuthUser,
    Path(id): Path<i64>,
) -> AppResult<StatusCode> {
    let epic = store::get_epic(&app.db, id).await?;
    require_epic_access(&app, &user, &epic, true).await?;
    store::delete_epic(&app.db, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

// --- cycles -------------------------------------------------------------

async fn require_cycle_edit(
    app: &AppState,
    user: &AuthUser,
    cycle: &Cycle,
) -> AppResult<()> {
    if auth::is_instance_owner(app, user.0.id).await? {
        return Ok(());
    }
    if cycle.project_ids.is_empty() {
        return Err(AppError::Forbidden);
    }
    for project_id in &cycle.project_ids {
        access::require_edit_project(&app.db, user.0.id, *project_id).await?;
    }
    Ok(())
}

pub async fn list_cycles(
    State(app): State<AppState>,
    user: AuthUser,
) -> AppResult<Json<Vec<Cycle>>> {
    let owner = auth::is_instance_owner(&app, user.0.id).await?;
    Ok(Json(
        store::list_cycles_for(&app.db, user.0.id, owner).await?,
    ))
}

pub async fn create_cycle(
    State(app): State<AppState>,
    user: AuthUser,
    Json(body): Json<NewCycle>,
) -> AppResult<(StatusCode, Json<Cycle>)> {
    if !auth::is_instance_owner(&app, user.0.id).await? {
        if body.project_ids.is_empty() {
            return Err(AppError::Forbidden);
        }
        for project_id in &body.project_ids {
            access::require_edit_project(&app.db, user.0.id, *project_id).await?;
        }
    }
    let cycle = store::create_cycle(&app.db, &body).await?;
    Ok((StatusCode::CREATED, Json(cycle)))
}

pub async fn update_cycle(
    State(app): State<AppState>,
    user: AuthUser,
    Path(id): Path<i64>,
    Json(body): Json<CyclePatch>,
) -> AppResult<Json<Cycle>> {
    let before = store::get_cycle(&app.db, id).await?;
    require_cycle_edit(&app, &user, &before).await?;
    let cycle = match body.project_ids {
        Some(ids) => {
            if !auth::is_instance_owner(&app, user.0.id).await? {
                for project_id in &ids {
                    access::require_edit_project(&app.db, user.0.id, *project_id).await?;
                }
            }
            store::update_cycle_projects(&app.db, id, &ids).await?
        }
        None => before,
    };
    Ok(Json(cycle))
}

pub async fn start_cycle(
    State(app): State<AppState>,
    user: AuthUser,
    Path(id): Path<i64>,
) -> AppResult<Json<Cycle>> {
    let before = store::get_cycle(&app.db, id).await?;
    require_cycle_edit(&app, &user, &before).await?;
    let cycle = store::set_cycle_closed(&app.db, id, false).await?;
    let issues = store::count_cycle_issues(&app.db, id).await?;
    app.bus.publish(BoardEvent::CycleStarted {
        id: cycle.id,
        name: cycle.name.clone(),
        issues,
    });
    notify::emit_bread(
        &app,
        &BoardEvent::CycleStarted {
            id: cycle.id,
            name: cycle.name.clone(),
            issues,
        },
    );
    notify::cycle(&app, cycle.id, &cycle.name, true).await;
    Ok(Json(cycle))
}

pub async fn end_cycle(
    State(app): State<AppState>,
    user: AuthUser,
    Path(id): Path<i64>,
) -> AppResult<Json<Cycle>> {
    let before = store::get_cycle(&app.db, id).await?;
    require_cycle_edit(&app, &user, &before).await?;
    let cycle = store::set_cycle_closed(&app.db, id, true).await?;
    app.bus.publish(BoardEvent::CycleEnded {
        id: cycle.id,
        name: cycle.name.clone(),
    });
    notify::emit_bread(
        &app,
        &BoardEvent::CycleEnded {
            id: cycle.id,
            name: cycle.name.clone(),
        },
    );
    notify::cycle(&app, cycle.id, &cycle.name, false).await;
    Ok(Json(cycle))
}

// --- issues -----------------------------------------------------------

#[derive(Serialize)]
pub struct IssueDetail {
    #[serde(flatten)]
    issue: Issue,
    comments: Vec<Comment>,
    /// Sessions that touched this issue, most recent action first. A released
    /// claim keeps its link, so this is the handoff history a fresh session
    /// reads before starting.
    sessions: Vec<breadboard_core::IssueSession>,
    /// Read-only PR CI/review snapshot (BB-366 §4) when this card is a PR
    /// known to a provider; `None` for plain issues.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pr_ci: Option<breadboard_core::PrCiState>,
}

pub async fn list_issues(
    State(app): State<AppState>,
    user: AuthUser,
    Query(mut filter): Query<IssueFilter>,
) -> AppResult<Json<Vec<Issue>>> {
    if filter.mine {
        filter.assignee_id = Some(user.0.id);
    }
    filter.visible_to_user = Some(user.0.id);
    Ok(Json(store::list_issues(&app.db, &filter).await?))
}

pub async fn create_issue(
    State(app): State<AppState>,
    user: AuthUser,
    Json(mut body): Json<NewIssue>,
) -> AppResult<(StatusCode, HeaderMap, Json<Issue>)> {
    if let Some(project_ref) = &body.project {
        let project = store::find_project(&app.db, project_ref).await?;
        access::require_edit_project(&app.db, user.0.id, project.id).await?;
    } else {
        // Resolve the "only one project" default against projects this user
        // can actually edit, so a shared board does not file into someone
        // else's tracker.
        let projects = store::list_projects_for(&app.db, user.0.id).await?;
        let mut editable = Vec::new();
        for project in projects.into_iter().filter(|p| !p.archived) {
            if access::require_edit_project(&app.db, user.0.id, project.id)
                .await
                .is_ok()
            {
                editable.push(project);
            }
        }
        match editable.as_slice() {
            [one] => body.project = Some(one.key.clone()),
            [] => {
                return Err(AppError::bad_request(
                    "no project exists yet: create one first (POST /api/projects)",
                ))
            }
            _ => {
                let keys: Vec<&str> = editable.iter().map(|p| p.key.as_str()).collect();
                return Err(AppError::bad_request(format!(
                    "project is required; choose one of {}",
                    keys.join(", ")
                )));
            }
        }
    }
    let issue = store::create_issue(&app.db, &body, Some(user.0.id)).await?;
    // The local row is committed. Push to Forgejo in the background: a slow or
    // failing remote must not turn a created card into a client-visible error
    // (BB-132). A failed writeback is retried by the reconcile loop.
    let pending = sync::writeback_needed(&app, &issue).await;
    if pending {
        sync::spawn_writeback_new_issue(&app, issue.clone());
    }
    let mut headers = HeaderMap::new();
    headers.insert(
        "x-breadboard-writeback",
        HeaderValue::from_static(if pending { "pending" } else { "none" }),
    );
    app.bus.publish(BoardEvent::CardCreated {
        id: issue.id,
        key: issue.key.clone(),
    });
    if let Some(assignee_id) = issue.assignee_id {
        app.bus.publish(BoardEvent::CardAssigned {
            id: issue.id,
            key: issue.key.clone(),
            assignee_id: Some(assignee_id),
        });
        notify::assigned(&app, &issue, assignee_id, Some(user.0.id)).await;
    }
    notify::emit_bread(
        &app,
        &BoardEvent::CardCreated {
            id: issue.id,
            key: issue.key.clone(),
        },
    );
    if !issue.body.is_empty() {
        notify::mentions(
            &app,
            &issue,
            &issue.body,
            Some(user.0.id),
            "the description",
        )
        .await;
    }
    Ok((StatusCode::CREATED, headers, Json(issue)))
}

pub async fn get_issue(
    State(app): State<AppState>,
    user: AuthUser,
    Path(key): Path<String>,
) -> AppResult<Json<IssueDetail>> {
    let mut issue = access::require_issue_read(&app.db, user.0.id, &key).await?;
    let comments = store::list_comments(&app.db, issue.id).await?;
    let mut sessions = store::list_issue_sessions(&app.db, issue.id).await?;
    if !auth::is_instance_owner(&app, user.0.id).await? {
        let owned = store::owned_agent_names(&app.db, user.0.id).await?;
        sessions.retain(|session| owned.contains(&session.agent_name.to_lowercase()));
        if issue
            .last_handoff
            .as_ref()
            .is_some_and(|handoff| !owned.contains(&handoff.agent_name.to_lowercase()))
        {
            issue.last_handoff = None;
        }
    }
    let pr_ci = store::get_pr_ci_state(&app.db, issue.id).await?;
    Ok(Json(IssueDetail {
        issue,
        comments,
        sessions,
        pr_ci,
    }))
}

/// Read-only PR CI snapshot for one card (BB-366 §4). `404` when the card
/// has no provider PR state recorded.
pub async fn get_issue_pr_ci(
    State(app): State<AppState>,
    user: AuthUser,
    Path(key): Path<String>,
) -> AppResult<Json<breadboard_core::PrCiState>> {
    let issue = access::require_issue_read(&app.db, user.0.id, &key).await?;
    let ci = store::get_pr_ci_state(&app.db, issue.id)
        .await?
        .ok_or(AppError::NotFound)?;
    Ok(Json(ci))
}

/// Sessions that touched one issue.
pub async fn get_issue_sessions(
    State(app): State<AppState>,
    user: AuthUser,
    Path(key): Path<String>,
) -> AppResult<Json<Vec<breadboard_core::IssueSession>>> {
    let issue = access::require_issue_read(&app.db, user.0.id, &key).await?;
    let mut sessions = store::list_issue_sessions(&app.db, issue.id).await?;
    if !auth::is_instance_owner(&app, user.0.id).await? {
        let owned = store::owned_agent_names(&app.db, user.0.id).await?;
        sessions.retain(|session| owned.contains(&session.agent_name.to_lowercase()));
    }
    Ok(Json(sessions))
}

/// Handoff-note history for one issue, newest first.
pub async fn get_issue_handoffs(
    State(app): State<AppState>,
    user: AuthUser,
    Path(key): Path<String>,
) -> AppResult<Json<Vec<breadboard_core::HandoffNote>>> {
    let issue = access::require_issue_read(&app.db, user.0.id, &key).await?;
    let mut handoffs = store::list_issue_handoffs(&app.db, issue.id, 50).await?;
    if !auth::is_instance_owner(&app, user.0.id).await? {
        let owned = store::owned_agent_names(&app.db, user.0.id).await?;
        handoffs.retain(|handoff| owned.contains(&handoff.agent_name.to_lowercase()));
    }
    Ok(Json(handoffs))
}

/// Back-link: the issues one session touched.
pub async fn get_session_issues(
    State(app): State<AppState>,
    user: AuthUser,
    Path(session_id): Path<String>,
) -> AppResult<Json<Vec<breadboard_core::IssueSession>>> {
    let accessible = access::accessible_issue_ids(&app.db, user.0.id).await?;
    let mut rows = store::list_session_issues(&app.db, &session_id).await?;
    rows.retain(|row| accessible.contains(&row.issue_id));
    Ok(Json(rows))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewComment {
    body: String,
}

pub async fn add_comment(
    State(app): State<AppState>,
    user: AuthUser,
    Path(key): Path<String>,
    Json(body): Json<NewComment>,
) -> AppResult<(StatusCode, Json<Comment>)> {
    if body.body.trim().is_empty() {
        return Err(crate::error::AppError::bad_request("comment body is empty"));
    }
    access::require_issue_read(&app.db, user.0.id, &key).await?;
    let issue = store::get_issue_by_key(&app.db, &key).await?;
    let comment =
        store::create_comment(&app.db, issue.id, Some(user.0.id), body.body.trim()).await?;
    app.bus.publish(BoardEvent::CardUpdated {
        id: issue.id,
        key: issue.key.clone(),
    });
    notify::mentions(&app, &issue, &comment.body, Some(user.0.id), "a comment").await;
    sync::writeback_comment(&app, &issue, comment.id, &comment.body).await;
    // Re-read so the response carries the external_id if writeback set one.
    let stored = store::list_comments(&app.db, issue.id)
        .await?
        .into_iter()
        .find(|c| c.id == comment.id)
        .unwrap_or(comment);
    Ok((StatusCode::CREATED, Json(stored)))
}

#[derive(Debug, Default, Deserialize)]
pub struct ActivityQuery {
    pub limit: Option<u32>,
    pub offset: Option<u32>,
}

pub async fn issue_activity(
    State(app): State<AppState>,
    user: AuthUser,
    Path(key): Path<String>,
    Query(query): Query<ActivityQuery>,
) -> AppResult<Json<Vec<store::ActivityEntry>>> {
    let issue = access::require_issue_read(&app.db, user.0.id, &key).await?;
    let limit = query
        .limit
        .unwrap_or(store::DEFAULT_ACTIVITY_PAGE)
        .clamp(1, store::MAX_ACTIVITY_PAGE);
    let offset = query.offset.unwrap_or(0);
    Ok(Json(
        store::issue_activity(&app.db, issue.id, limit, offset).await?,
    ))
}

pub async fn patch_issue(
    State(app): State<AppState>,
    user: AuthUser,
    Path(key): Path<String>,
    Json(patch): Json<IssuePatch>,
) -> AppResult<(HeaderMap, Json<Issue>)> {
    access::require_issue_edit(&app.db, user.0.id, &key).await?;
    let before = store::get_issue_by_key(&app.db, &key).await?;
    let issue = store::update_issue(
        &app.db,
        &key,
        &patch,
        Some(user.0.id),
        SyncSource::Breadboard,
    )
    .await?;

    if issue.updated_at != before.updated_at {
        app.bus.publish(BoardEvent::CardUpdated {
            id: issue.id,
            key: issue.key.clone(),
        });
    }
    if issue.status != before.status {
        app.bus.publish(BoardEvent::CardMoved {
            id: issue.id,
            key: issue.key.clone(),
            from: before.status,
            to: issue.status,
        });
    }
    if issue.assignee_id != before.assignee_id {
        app.bus.publish(BoardEvent::CardAssigned {
            id: issue.id,
            key: issue.key.clone(),
            assignee_id: issue.assignee_id,
        });
        if let Some(a) = issue.assignee_id {
            notify::assigned(&app, &issue, a, Some(user.0.id)).await;
        }
    }
    if issue.updated_at != before.updated_at {
        notify::emit_bread(
            &app,
            &BoardEvent::CardUpdated {
                id: issue.id,
                key: issue.key.clone(),
            },
        );
    }
    if patch.body.is_some() && issue.body != before.body {
        notify::mentions(
            &app,
            &issue,
            &issue.body,
            Some(user.0.id),
            "the description",
        )
        .await;
    }

    // Push synced-field changes back to Forgejo off the request path. The
    // caller gets the local result; failures retry on the next reconcile pass.
    let pending = sync::writeback_needed(&app, &issue).await;
    if pending {
        sync::spawn_writeback(&app, before, issue.clone());
    }
    let mut headers = HeaderMap::new();
    headers.insert(
        "x-breadboard-writeback",
        HeaderValue::from_static(if pending { "pending" } else { "none" }),
    );

    Ok((headers, Json(issue)))
}

pub async fn move_issue_project(
    State(app): State<AppState>,
    user: AuthUser,
    Path(key): Path<String>,
    Json(body): Json<MoveProject>,
) -> AppResult<Json<Issue>> {
    let issue = access::require_issue_edit(&app.db, user.0.id, &key).await?;
    let project = store::find_project(&app.db, &body.project).await?;
    access::require_edit_project(&app.db, user.0.id, project.id).await?;
    let old_key = issue.key.clone();
    let mut lost = live::project_readers(&app.db, issue.project_id).await?;
    let issue = sync::move_project(&app, &issue.key, &project).await?;
    // Anyone who could read the old project but not the new one sees the card
    // leave their board.
    let kept = live::project_readers(&app.db, issue.project_id).await?;
    lost.retain(|id| !kept.contains(id));
    if !lost.is_empty() {
        app.bus.publish_to(
            BoardEvent::CardDeleted {
                id: issue.id,
                key: old_key,
            },
            lost,
        );
    }
    app.bus.publish(BoardEvent::CardUpdated {
        id: issue.id,
        key: issue.key.clone(),
    });
    Ok(Json(issue))
}

pub async fn delete_issue(
    State(app): State<AppState>,
    user: AuthUser,
    Path(key): Path<String>,
) -> AppResult<StatusCode> {
    let issue = access::require_issue_edit(&app.db, user.0.id, &key).await?;
    let paths = store::delete_issue(&app.db, &key).await?;
    crate::uploads::remove_stored(&app.config.uploads_dir(), &paths).await;
    app.bus.publish(BoardEvent::CardDeleted {
        id: issue.id,
        key: issue.key.clone(),
    });
    Ok(StatusCode::NO_CONTENT)
}

// --- synced repos ---------------------------------------------------------

#[derive(Serialize)]
pub struct RepoView {
    provider: breadboard_core::GitProvider,
    repo: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    role: Option<breadboard_core::RemoteRole>,
    project_key: Option<String>,
    enabled: bool,
    last_synced_at: Option<String>,
}

pub async fn list_repos(
    State(app): State<AppState>,
    user: AuthUser,
) -> AppResult<Json<Vec<RepoView>>> {
    let rows = store::list_repos_for(&app.db, user.0.id).await?;
    Ok(Json(
        rows.into_iter()
            .map(|r| RepoView {
                provider: r.provider,
                repo: r.repo,
                role: Some(r.role),
                project_key: r.project_key,
                enabled: r.enabled,
                last_synced_at: r.last_synced_at,
            })
            .collect(),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AddRepo {
    /// `owner/name` on the configured host.
    repo: String,
    /// Project key to file this repo's issues under (created if absent).
    key: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    provider: breadboard_core::GitProvider,
}

pub async fn add_repo(
    State(app): State<AppState>,
    user: AuthUser,
    Json(body): Json<AddRepo>,
) -> AppResult<(StatusCode, Json<RepoView>)> {
    let (prefix, repo) =
        crate::git::parse_repo_ref(&body.repo).map_err(|e| AppError::bad_request(e.to_string()))?;
    let provider = prefix.unwrap_or(body.provider);
    if provider == breadboard_core::GitProvider::Github {
        app.git_for(provider, &repo)
            .await
            .map_err(|e| AppError::bad_request(e.to_string()))?;
    }
    let name = body.name.clone().unwrap_or_else(|| {
        repo.split('/')
            .next_back()
            .unwrap_or(&repo)
            .to_string()
    });
    // Check access before touching the existing mapping: upsert would otherwise
    // attach a repo to someone else's project before the permission check.
    if let Ok(existing) = store::get_project_by_key(&app.db, &body.key).await {
        access::require_edit_project(&app.db, user.0.id, existing.id).await?;
    }
    let project = store::upsert_project_for_repo(
        &app.db,
        &body.key,
        &name,
        &repo,
        provider,
        Some(user.0.id),
    )
    .await?;
    access::require_edit_project(&app.db, user.0.id, project.id).await?;
    store::upsert_repo(&app.db, provider, &repo, true).await?;

    // Kick an initial import in the background.
    let state = app.clone();
    let repo_for_log = repo.clone();
    tokio::spawn(async move {
        if let Err(e) = sync::reconcile_once(&state).await {
            tracing::warn!(repo = %repo_for_log, error = %e, "initial repo import failed");
        }
    });

    Ok((
        StatusCode::CREATED,
        Json(RepoView {
            provider,
            repo,
            role: Some(breadboard_core::RemoteRole::Primary),
            project_key: Some(project.key),
            enabled: true,
            last_synced_at: None,
        }),
    ))
}

#[derive(Deserialize)]
pub struct RepoProviderQuery {
    #[serde(default)]
    provider: breadboard_core::GitProvider,
}

pub async fn remove_repo(
    State(app): State<AppState>,
    user: AuthUser,
    Path((owner, name)): Path<(String, String)>,
    Query(q): Query<RepoProviderQuery>,
) -> AppResult<StatusCode> {
    let repo = format!("{owner}/{name}");
    let project = store::get_project_by_repo(&app.db, q.provider, &repo).await?;
    access::require_edit_project(&app.db, user.0.id, project.id).await?;
    store::upsert_repo(&app.db, q.provider, &repo, false).await?;
    Ok(StatusCode::NO_CONTENT)
}

// --- project sharing ------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewShare {
    login: String,
    #[serde(default)]
    role: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SharePatch {
    role: String,
}

pub async fn list_shares(
    State(app): State<AppState>,
    user: AuthUser,
    Path(id): Path<i64>,
) -> AppResult<Json<Vec<store::ProjectShareView>>> {
    access::require_read_project(&app.db, user.0.id, id).await?;
    let project = store::get_project(&app.db, id).await?;
    let mut out = Vec::new();
    if let Some(owner_id) = project.owner_id {
        if let Ok(owner) = store::get_user(&app.db, owner_id).await {
            out.push(store::ProjectShareView {
                user_id: owner.id,
                login: owner.login,
                display_name: owner.display_name,
                avatar_url: owner.avatar_url,
                role: "owner".to_string(),
            });
        }
    }
    out.extend(store::list_project_shares(&app.db, id).await?);
    Ok(Json(out))
}

pub async fn add_share(
    State(app): State<AppState>,
    user: AuthUser,
    Path(id): Path<i64>,
    Json(body): Json<NewShare>,
) -> AppResult<(StatusCode, Json<store::ProjectShareView>)> {
    access::require_owner_project(&app.db, user.0.id, id).await?;
    let login = body.login.trim().trim_start_matches('@');
    if login.is_empty() {
        return Err(AppError::bad_request("login is required"));
    }
    let project = store::get_project(&app.db, id).await?;
    let target = store::find_user_for_share(&app.db, login)
        .await?
        .ok_or_else(|| AppError::NotFound)?;
    if target.id == user.0.id || project.owner_id == Some(target.id) {
        return Err(AppError::bad_request(
            "the project owner already has access",
        ));
    }
    let role = body.role.as_deref().unwrap_or("viewer");
    if !matches!(role, "editor" | "viewer") {
        return Err(AppError::bad_request("role must be `editor` or `viewer`"));
    }
    // Channel first, so a failure here cannot leave a share behind.
    store::ensure_project_channel(&app.db, id).await?;
    store::upsert_project_share(&app.db, id, target.id, role).await?;
    app.bus.publish_to(
        BoardEvent::AccessChanged { project_id: id },
        vec![target.id],
    );
    Ok((
        StatusCode::CREATED,
        Json(store::ProjectShareView {
            user_id: target.id,
            login: target.login,
            display_name: target.display_name,
            avatar_url: target.avatar_url,
            role: role.to_string(),
        }),
    ))
}

pub async fn update_share(
    State(app): State<AppState>,
    user: AuthUser,
    Path((id, target_id)): Path<(i64, i64)>,
    Json(body): Json<SharePatch>,
) -> AppResult<StatusCode> {
    access::require_owner_project(&app.db, user.0.id, id).await?;
    store::upsert_project_share(&app.db, id, target_id, &body.role).await?;
    app.bus.publish_to(
        BoardEvent::AccessChanged { project_id: id },
        vec![target_id],
    );
    Ok(StatusCode::NO_CONTENT)
}

pub async fn remove_share(
    State(app): State<AppState>,
    user: AuthUser,
    Path((id, target_id)): Path<(i64, i64)>,
) -> AppResult<StatusCode> {
    access::require_owner_project(&app.db, user.0.id, id).await?;
    store::remove_project_share(&app.db, id, target_id).await?;
    app.bus.publish_to(
        BoardEvent::AccessChanged { project_id: id },
        vec![target_id],
    );
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct UserQuery {
    #[serde(default)]
    q: String,
}

pub async fn search_users(
    State(app): State<AppState>,
    _user: AuthUser,
    Query(q): Query<UserQuery>,
) -> AppResult<Json<Vec<breadboard_core::User>>> {
    let query = q.q.trim();
    if query.len() < 2 {
        return Ok(Json(Vec::new()));
    }
    Ok(Json(store::search_users(&app.db, query, 20).await?))
}

#[derive(Serialize)]
pub struct GitHubRepoView {
    full_name: String,
    private: bool,
    installation: String,
}

pub async fn list_github_repos(
    State(app): State<AppState>,
    user: AuthUser,
) -> AppResult<Json<Vec<GitHubRepoView>>> {
    let installations = store::list_github_installations_for_user(&app.db, user.0.id).await?;
    let mut out = Vec::new();
    for (id, account, _) in installations {
        match app.github.installation_repos(id).await {
            Ok(repos) => {
                for repo in repos {
                    out.push(GitHubRepoView {
                        full_name: repo.full_name,
                        private: repo.private,
                        installation: account.clone(),
                    });
                }
            }
            Err(error) => {
                tracing::warn!(installation = id, %error, "listing GitHub installation repos failed");
            }
        }
    }
    out.sort_by(|a, b| a.full_name.cmp(&b.full_name));
    out.dedup_by(|a, b| a.full_name == b.full_name);
    Ok(Json(out))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectGithub {
    repos: Vec<GithubRepoChoice>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GithubRepoChoice {
    repo: String,
    #[serde(default)]
    key: Option<String>,
    #[serde(default)]
    name: Option<String>,
}

#[derive(Serialize)]
pub struct ConnectGithubResult {
    connected: Vec<RepoView>,
    errors: Vec<String>,
}

/// First-run helper: connect several installation repos in one request. Each
/// repo gets its own project unless one is already mapped, and keys are
/// derived from the repo name when the caller does not choose one.
pub async fn connect_github(
    State(app): State<AppState>,
    user: AuthUser,
    Json(body): Json<ConnectGithub>,
) -> AppResult<Json<ConnectGithubResult>> {
    if body.repos.is_empty() {
        return Err(AppError::bad_request("choose at least one repository"));
    }
    let mut connected = Vec::new();
    let mut errors = Vec::new();
    for choice in body.repos {
        match connect_one_github(&app, user.0.id, choice).await {
            Ok(view) => connected.push(view),
            Err(error) => errors.push(error.to_string()),
        }
    }
    if !connected.is_empty() {
        let state = app.clone();
        tokio::spawn(async move {
            if let Err(error) = sync::reconcile_once(&state).await {
                tracing::warn!(error = %error, "initial GitHub repo import failed");
            }
        });
    }
    Ok(Json(ConnectGithubResult { connected, errors }))
}

async fn connect_one_github(
    app: &AppState,
    user_id: i64,
    choice: GithubRepoChoice,
) -> AppResult<RepoView> {
    let (prefix, repo) =
        crate::git::parse_repo_ref(&choice.repo).map_err(|e| AppError::bad_request(e.to_string()))?;
    if prefix == Some(breadboard_core::GitProvider::Forgejo) {
        return Err(AppError::bad_request(
            "this endpoint connects GitHub repositories",
        ));
    }
    if let Ok(existing) = store::get_project_by_repo(
        &app.db,
        breadboard_core::GitProvider::Github,
        &repo,
    )
    .await
    {
        access::require_edit_project(&app.db, user_id, existing.id).await?;
        return Ok(RepoView {
            provider: breadboard_core::GitProvider::Github,
            repo,
            role: Some(breadboard_core::RemoteRole::Primary),
            project_key: Some(existing.key),
            enabled: true,
            last_synced_at: None,
        });
    }
    app.git_for(breadboard_core::GitProvider::Github, &repo)
        .await
        .map_err(|e| AppError::bad_request(e.to_string()))?;

    let repo_name = repo
        .split('/')
        .next_back()
        .unwrap_or(&repo)
        .to_string();
    let key = match choice.key.as_deref().map(str::trim).filter(|k| !k.is_empty()) {
        Some(key) => {
            let key = key.to_ascii_uppercase();
            if let Ok(existing) = store::get_project_by_key(&app.db, &key).await {
                if existing.forgejo_repo.as_deref() != Some(repo.as_str()) {
                    return Err(AppError::Conflict(format!(
                        "project key `{key}` is already used by {}",
                        existing.forgejo_repo.as_deref().unwrap_or(&existing.key)
                    )));
                }
                access::require_edit_project(&app.db, user_id, existing.id).await?;
            }
            key
        }
        None => unique_project_key(&app.db, &repo_name).await?,
    };
    let name = choice.name.unwrap_or(repo_name);
    let project = store::upsert_project_for_repo(
        &app.db,
        &key,
        &name,
        &repo,
        breadboard_core::GitProvider::Github,
        Some(user_id),
    )
    .await?;
    access::require_edit_project(&app.db, user_id, project.id).await?;
    store::upsert_repo(&app.db, breadboard_core::GitProvider::Github, &repo, true).await?;
    Ok(RepoView {
        provider: breadboard_core::GitProvider::Github,
        repo,
        role: Some(breadboard_core::RemoteRole::Primary),
        project_key: Some(project.key),
        enabled: true,
        last_synced_at: None,
    })
}

/// `owner/name` to an uppercase project key, uniquified against every existing
/// project key. Max 8 characters so it fits the same field as manual keys.
async fn unique_project_key(db: &sqlx::SqlitePool, repo_name: &str) -> AppResult<String> {
    let all: String = repo_name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .collect();
    let base = if all.is_empty() {
        "REPO".to_string()
    } else {
        all.chars().take(8).collect()
    };
    let existing: Vec<String> = sqlx::query_scalar("SELECT key FROM projects")
        .fetch_all(db)
        .await?;
    let used: std::collections::HashSet<&str> = existing.iter().map(String::as_str).collect();
    if !used.contains(base.as_str()) {
        return Ok(base);
    }
    for n in 2..10_000u32 {
        let suffix = n.to_string();
        let keep = 8usize.saturating_sub(suffix.len()).max(1);
        let candidate = format!("{}{suffix}", base.chars().take(keep).collect::<String>());
        if !used.contains(candidate.as_str()) {
            return Ok(candidate);
        }
    }
    Err(AppError::Conflict("could not derive a project key".into()))
}

#[derive(Serialize)]
pub struct ReconcileResponse {
    ok: bool,
}
pub async fn reconcile_now(
    State(app): State<AppState>,
    user: AuthUser,
) -> AppResult<(StatusCode, Json<ReconcileResponse>)> {
    if !auth::is_instance_owner(&app, user.0.id).await? {
        return Err(AppError::Forbidden);
    }
    tokio::spawn(async move {
        if let Err(e) = sync::reconcile_once(&app).await {
            tracing::warn!(error = %e, "manual reconcile failed");
        }
    });
    Ok((StatusCode::ACCEPTED, Json(ReconcileResponse { ok: true })))
}

// --- notifications ------------------------------------------------------

#[derive(Deserialize)]
pub struct NotifQuery {
    #[serde(default)]
    unread: bool,
}

#[derive(Serialize)]
pub struct Inbox {
    unread: i64,
    notifications: Vec<breadboard_core::Notification>,
}

pub async fn list_notifications(
    State(app): State<AppState>,
    user: AuthUser,
    Query(q): Query<NotifQuery>,
) -> AppResult<Json<Inbox>> {
    Ok(Json(Inbox {
        unread: store::unread_count(&app.db, user.0.id).await?,
        notifications: store::list_notifications(&app.db, user.0.id, q.unread).await?,
    }))
}

pub async fn mark_notification_read(
    State(app): State<AppState>,
    user: AuthUser,
    Path(id): Path<i64>,
) -> AppResult<StatusCode> {
    store::mark_notification_read(&app.db, user.0.id, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn mark_all_notifications_read(
    State(app): State<AppState>,
    user: AuthUser,
) -> AppResult<StatusCode> {
    store::mark_all_read(&app.db, user.0.id).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn import_markdown(
    State(app): State<AppState>,
    user: AuthUser,
    Json(req): Json<crate::import::ImportRequest>,
) -> AppResult<Json<crate::import::ImportResult>> {
    Ok(Json(crate::import::run(&app, user.0.id, &req).await?))
}

pub async fn get_notification_prefs(
    State(app): State<AppState>,
    user: AuthUser,
) -> AppResult<Json<store::NotificationPrefs>> {
    Ok(Json(store::get_prefs(&app.db, user.0.id).await?))
}

pub async fn set_notification_prefs(
    State(app): State<AppState>,
    user: AuthUser,
    Json(prefs): Json<store::NotificationPrefs>,
) -> AppResult<Json<store::NotificationPrefs>> {
    Ok(Json(store::set_prefs(&app.db, user.0.id, prefs).await?))
}

// --- agent claims -----------------------------------------------------------
use breadboard_core::{AgentState, ClaimMode};

/// Stale threshold for the live signal: 5 minutes without a heartbeat.
pub const CLAIM_STALE_SECS: i64 = 300;

fn claim_is_stale(claim: &breadboard_core::AgentClaim) -> bool {
    (chrono::Utc::now() - claim.last_heartbeat).num_seconds() >= CLAIM_STALE_SECS
}

/// Counts for exclusive claims only: an intent is a reservation, not work.
fn exclusive(claims: &[breadboard_core::AgentClaim]) -> Vec<&breadboard_core::AgentClaim> {
    claims
        .iter()
        .filter(|c| c.mode == ClaimMode::Exclusive)
        .collect()
}

fn agent_line(claims: &[breadboard_core::AgentClaim]) -> String {
    let work = exclusive(claims);
    let queued = claims.len() - work.len();
    let mut done = 0i64;
    let mut active = 0i64;
    let mut review = 0i64;
    let mut verifying = 0i64;
    let mut blocked = 0i64;
    for c in &work {
        // Completion follows the issue's board status: a card in Done is done,
        // even if the agent has not heartbeated its lifecycle state yet. This
        // keeps the Agents tiles and the x/y done count saying the same thing.
        if c.board_status == breadboard_core::Status::Done {
            done += 1;
            continue;
        }
        match c.state {
            AgentState::Done => done += 1,
            AgentState::Implementing | AgentState::Reworking | AgentState::Planned => active += 1,
            AgentState::AwaitingReview | AgentState::AwaitingCi | AgentState::AwaitingMerge => {
                review += 1
            }
            AgentState::Verifying => verifying += 1,
            AgentState::Blocked | AgentState::NeedsUser => blocked += 1,
        }
    }
    let total = work.len() as i64;
    let mut parts = vec![format!("BB {done}/{total} done")];
    if active > 0 {
        parts.push(format!("{active} active"));
    }
    if review > 0 {
        parts.push(format!("{review} review/CI/merge"));
    }
    if verifying > 0 {
        parts.push(format!("{verifying} verifying"));
    }
    if blocked > 0 {
        parts.push(format!("{blocked} blocked"));
    }
    if queued > 0 {
        parts.push(format!("{queued} queued"));
    }
    parts.push(format!("{} remaining", total - done));
    parts.join(", ")
}

/// Set or clear the signed-in agent's one-liner. The name is normalised the
/// same way claims are, so it lands on the same profile the Agents tab groups.

// --- chat -------------------------------------------------------------------

#[derive(Deserialize)]
pub struct ChatQuery {
    /// Act as this agent (must belong to the caller) instead of the human.
    #[serde(default)]
    pub agent: Option<String>,
    /// Return only messages with id greater than this.
    #[serde(default)]
    pub after: Option<i64>,
    #[serde(default)]
    pub limit: Option<i64>,
}

/// Resolve who is speaking: an owned agent, or the signed-in human. The
/// speaking identity is an assertion (BB-277): an agent credential must
/// present its bound name here, so it cannot post as the human account holder
/// by omitting `agent_name`, nor as another agent by presenting its name.
async fn chat_author(
    app: &AppState,
    auth: &AuthContext,
    agent_name: Option<&str>,
    session_id: Option<&str>,
) -> AppResult<(String, String, breadboard_core::ChatAuthorKind)> {
    auth.require_presented_agent_name(agent_name)?;
    let user = &auth.user;
    match agent_name.map(str::trim).filter(|s| !s.is_empty()) {
        Some(name) => {
            // Unknown names auto-register so a fresh session is listed from
            // its first write. A live name held by a different session is a
            // 409 here too, so chat cannot merge two sessions into one author.
            store::ensure_agent_writable(&app.db, user.id, name, session_id).await?;
            if !store::user_has_agent(&app.db, user.id, name).await? {
                return Err(crate::error::AppError::forbidden());
            }
            Ok((
                store::agent_member(name),
                name.trim().to_lowercase(),
                breadboard_core::ChatAuthorKind::Agent,
            ))
        }
        None => Ok((
            store::human_member(&user.login),
            user.login.clone(),
            breadboard_core::ChatAuthorKind::Human,
        )),
    }
}

async fn chat_peer(app: &AppState, user: &breadboard_core::User, with: &str) -> AppResult<String> {
    let with = with.trim();
    if with.is_empty() {
        return Err(crate::error::AppError::bad_request("recipient is required"));
    }
    if let Some(peer_id) = store::find_user_by_login(&app.db, with).await? {
        if peer_id == user.id {
            return Err(crate::error::AppError::bad_request(
                "cannot open a DM with yourself",
            ));
        }
        let peer = store::get_user(&app.db, peer_id).await?;
        return Ok(store::human_member(&peer.login));
    }
    if !auth::is_instance_owner(app, user.id).await?
        && !store::user_has_agent(&app.db, user.id, with).await?
    {
        return Err(crate::error::AppError::forbidden());
    }
    Ok(store::agent_member(with))
}

fn agent_key(name: &str) -> String {
    name.trim().replace('-', " ").to_lowercase()
}

pub(crate) async fn require_chat_room_access(
    app: &AppState,
    user: &breadboard_core::User,
    room: &breadboard_core::ChatRoom,
) -> AppResult<()> {
    // A project's channel belongs to the project's people, so the instance
    // owner has no way in to a project that is not shared with them. A merged
    // channel belongs to the people of every project it serves.
    if room.project_id.is_some() || !room.project_ids.is_empty() {
        return if store::room_allows_user(&app.db, room.id, user.id).await? {
            Ok(())
        } else {
            Err(AppError::Forbidden)
        };
    }
    if auth::is_instance_owner(app, user.id).await? {
        return Ok(());
    }
    if room.kind != breadboard_core::ChatRoomKind::Dm {
        return Err(crate::error::AppError::forbidden());
    }
    if !store::chat_is_member(&app.db, room.id, &store::human_member(&user.login)).await? {
        return Err(crate::error::AppError::forbidden());
    }
    let owned: std::collections::HashSet<String> = store::owned_agent_names(&app.db, user.id)
        .await?
        .into_iter()
        .map(|name| agent_key(&name))
        .collect();
    for member in &room.members {
        if let Some(name) = member.strip_prefix("agent:") {
            if !owned.contains(&agent_key(name)) {
                return Err(crate::error::AppError::forbidden());
            }
        }
    }
    Ok(())
}

/// Uploads inherit the visibility of the room their message belongs to; an
/// unattached upload is visible only to its uploader. Missing access is a 404
/// so sequential ids cannot be enumerated as proof an upload exists.
async fn require_chat_upload_access(
    app: &AppState,
    user: &breadboard_core::User,
    stored: &store::StoredUpload,
) -> AppResult<()> {
    if let Some(message_id) = stored.message_id {
        let message = store::get_chat_message(&app.db, message_id)
            .await?
            .ok_or(AppError::NotFound)?;
        let room = store::get_chat_room(&app.db, message.room_id).await?;
        return match require_chat_room_access(app, user, &room).await {
            Ok(()) => Ok(()),
            Err(AppError::Forbidden) => Err(AppError::NotFound),
            Err(other) => Err(other),
        };
    }
    if stored.uploader_user_id == Some(user.id) || auth::is_instance_owner(app, user.id).await? {
        return Ok(());
    }
    Err(AppError::NotFound)
}

async fn resolve_chat_room(
    app: &AppState,
    room: Option<&str>,
) -> AppResult<breadboard_core::ChatRoom> {
    match room.map(str::trim).filter(|s| !s.is_empty()) {
        None => store::chat_room_by_name(&app.db, "lobby")
            .await?
            .ok_or(crate::error::AppError::NotFound),
        Some(id) if id.parse::<i64>().is_ok() => {
            store::get_chat_room(&app.db, id.parse().unwrap()).await
        }
        Some(name) => store::chat_room_by_name(&app.db, name)
            .await?
            .ok_or(crate::error::AppError::NotFound),
    }
}

#[derive(Deserialize)]
pub struct PushQuery {
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub after: Option<i64>,
    #[serde(default)]
    pub limit: Option<i64>,
}

async fn chat_member_for(
    app: &AppState,
    auth: &AuthContext,
    agent_name: Option<&str>,
) -> AppResult<(String, i64)> {
    // A presented push identity must match the token binding (BB-277).
    // Omitting it resolves to the human member for reads; the write callers
    // (ack and subscribe) additionally require presentation, so an agent
    // credential cannot ack or subscribe as the human by omitting the name.
    auth.enforce_presented_agent_name(agent_name)?;
    let user = &auth.user;
    match agent_name.map(str::trim).filter(|s| !s.is_empty()) {
        Some(name) => {
            if !store::user_has_agent(&app.db, user.id, name).await? {
                return Err(crate::error::AppError::forbidden());
            }
            Ok((store::agent_member(name), user.id))
        }
        None => Ok((store::human_member(&user.login), user.id)),
    }
}

pub async fn list_chat_pushes(
    State(app): State<AppState>,
    user: AuthContext,
    Query(q): Query<PushQuery>,
) -> AppResult<Json<Vec<breadboard_core::ChatPush>>> {
    let (member, user_id) = chat_member_for(&app, &user, q.agent.as_deref()).await?;
    Ok(Json(
        store::list_chat_pushes(
            &app.db,
            user_id,
            &member,
            q.after.unwrap_or(0),
            q.limit.unwrap_or(100).clamp(1, 500),
        )
        .await?,
    ))
}

pub async fn ack_chat_pushes(
    State(app): State<AppState>,
    user: AuthContext,
    Json(body): Json<breadboard_core::dto::AckChatPushes>,
) -> AppResult<StatusCode> {
    user.require_presented_agent_name(body.agent_name.as_deref())?;
    let (member, _) = chat_member_for(&app, &user, body.agent_name.as_deref()).await?;
    store::ack_chat_pushes(&app.db, &member, body.up_to).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn get_chat_push_subs(
    State(app): State<AppState>,
    user: AuthContext,
    Query(q): Query<PushQuery>,
) -> AppResult<Json<Vec<i64>>> {
    let (member, _) = chat_member_for(&app, &user, q.agent.as_deref()).await?;
    Ok(Json(
        store::chat_push_subs(&app.db, user.user.id, &member).await?,
    ))
}

pub async fn set_chat_push_sub(
    State(app): State<AppState>,
    user: AuthContext,
    Json(body): Json<breadboard_core::dto::ChatPushSub>,
) -> AppResult<StatusCode> {
    user.require_presented_agent_name(body.agent_name.as_deref())?;
    let (member, _) = chat_member_for(&app, &user, body.agent_name.as_deref()).await?;
    let room = resolve_chat_room(&app, Some(&body.room)).await?;
    require_chat_room_access(&app, &user.user, &room).await?;
    if room.kind == breadboard_core::ChatRoomKind::Dm {
        return Err(crate::error::AppError::bad_request(
            "DMs always push; subscriptions are for shared rooms",
        ));
    }
    store::set_chat_push_sub(&app.db, user.user.id, &member, room.id, body.enabled).await?;
    Ok(StatusCode::NO_CONTENT)
}
pub async fn list_chat_rooms(
    State(app): State<AppState>,
    auth: AuthContext,
    Query(q): Query<ChatQuery>,
) -> AppResult<Json<Vec<breadboard_core::ChatRoom>>> {
    // The room list is filtered by the presented identity, so a mismatched
    // presentation is refused (BB-277). Omitting it keeps the account view
    // with its existing ownership filtering, as before.
    auth.enforce_presented_agent_name(q.agent.as_deref())?;
    let user = &auth.user;
    let owner = auth::is_instance_owner(&app, user.id).await?;
    let (viewer, reader) = match q.agent.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(name) => {
            if !store::user_has_agent(&app.db, user.id, name).await? {
                return Err(crate::error::AppError::forbidden());
            }
            let member = store::agent_member(name);
            (Some(member.clone()), Some(member))
        }
        None => {
            let human = store::human_member(&user.login);
            // The owner keeps the old admin view of every DM. Everyone else
            // only sees DMs they are a member of.
            (if owner { None } else { Some(human.clone()) }, Some(human))
        }
    };
    let mut rooms = store::chat_rooms(&app.db, viewer.as_deref(), reader.as_deref()).await?;
    if !owner {
        let owned: std::collections::HashSet<String> = store::owned_agent_names(&app.db, user.id)
            .await?
            .into_iter()
            .map(|name| agent_key(&name))
            .collect();
        rooms.retain(|room| {
            if room.project_id.is_some() || !room.project_ids.is_empty() {
                return true;
            }
            room.kind == breadboard_core::ChatRoomKind::Dm
                && room.members.iter().all(|member| {
                    member
                        .strip_prefix("agent:")
                        .is_none_or(|name| owned.contains(&agent_key(name)))
                })
        });
    }
    let mut visible = Vec::with_capacity(rooms.len());
    for room in rooms {
        if (room.project_id.is_some() || !room.project_ids.is_empty())
            && !store::room_allows_user(&app.db, room.id, user.id).await?
        {
            continue;
        }
        visible.push(room);
    }
    Ok(Json(visible))
}

pub async fn create_chat_room(
    State(app): State<AppState>,
    user: AuthUser,
    Json(body): Json<breadboard_core::dto::NewChatRoom>,
) -> AppResult<(StatusCode, Json<breadboard_core::ChatRoom>)> {
    if !auth::is_instance_owner(&app, user.0.id).await? {
        return Err(AppError::Forbidden);
    }
    let name = breadboard_core::dto::normalize_room_name(&body.name)
        .map_err(crate::error::AppError::BadRequest)?;
    let description = body
        .description
        .as_deref()
        .map(str::trim)
        .filter(|d| !d.is_empty());
    if let Some(d) = description {
        if d.chars().count() > 160 {
            return Err(crate::error::AppError::bad_request(
                "description must be 160 characters or fewer",
            ));
        }
    }
    let room = store::create_chat_room(&app.db, &name, description).await?;
    Ok((StatusCode::CREATED, Json(room)))
}

/// Fold other project channels into this shared room: move their messages,
/// reads and push subscriptions, relink their projects, and delete the source
/// rooms. Instance-owner only, like creating and deleting shared rooms.
pub async fn merge_chat_rooms(
    State(app): State<AppState>,
    user: AuthUser,
    Path(id): Path<i64>,
    Json(body): Json<breadboard_core::dto::MergeChatRooms>,
) -> AppResult<Json<breadboard_core::ChatRoom>> {
    if !auth::is_instance_owner(&app, user.0.id).await? {
        return Err(AppError::Forbidden);
    }
    let name = match body
        .name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        Some(raw) => Some(
            breadboard_core::dto::normalize_room_name(raw)
                .map_err(crate::error::AppError::BadRequest)?,
        ),
        None => None,
    };
    let description = body
        .description
        .as_deref()
        .map(str::trim)
        .filter(|d| !d.is_empty());
    if let Some(d) = description {
        if d.chars().count() > 160 {
            return Err(crate::error::AppError::bad_request(
                "description must be 160 characters or fewer",
            ));
        }
    }
    let room = store::merge_project_channels(
        &app.db,
        id,
        &body.source_room_ids,
        name.as_deref(),
        description,
    )
    .await?;
    let mut affected = std::collections::BTreeSet::new();
    for project_id in store::room_project_ids(&app.db, room.id).await? {
        for (user_id, _) in store::project_people(&app.db, project_id).await? {
            affected.insert(user_id);
        }
    }
    if !affected.is_empty() {
        app.bus.publish_to(
            BoardEvent::AccessChanged {
                project_id: room.project_id.unwrap_or_default(),
            },
            affected.into_iter().collect(),
        );
    }
    Ok(Json(room))
}

#[derive(serde::Serialize)]
pub struct ChatMention {
    pub name: String,
    pub slug: String,
    pub kind: String,
}

#[derive(Deserialize)]
pub struct MentionQuery {
    /// Limit the list to people and agents who take part in this room.
    #[serde(default)]
    pub room: Option<i64>,
}

pub async fn list_chat_mentions(
    State(app): State<AppState>,
    user: AuthUser,
    Query(q): Query<MentionQuery>,
) -> AppResult<Json<Vec<ChatMention>>> {
    if let Some(id) = q.room {
        let room = store::get_chat_room(&app.db, id).await?;
        require_chat_room_access(&app, &user.0, &room).await?;
        if room.project_id.is_some() || !room.project_ids.is_empty() {
            let mut agents: std::collections::BTreeSet<String> =
                store::project_channel_agents(&app.db, room.id)
                    .await?
                    .into_iter()
                    .collect();
            agents.extend(store::owned_agent_names(&app.db, user.0.id).await?);
            let people = store::room_people(&app.db, room.id).await?;
            return Ok(Json(mention_list(
                agents.into_iter().collect(),
                people.into_iter().map(|(_, login)| login).collect(),
            )));
        }
    }
    let mut agents: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT lower(agent_name) FROM (
            SELECT agent_name FROM agent_profiles
            UNION
            SELECT agent_name FROM agent_claims
            UNION
            SELECT agent_name FROM agent_sessions
         ) ORDER BY 1",
    )
    .fetch_all(&app.db)
    .await?;
    if !auth::is_instance_owner(&app, user.0.id).await? {
        let owned = store::owned_agent_names(&app.db, user.0.id).await?;
        agents.retain(|name| owned.contains(name));
    }
    let humans: Vec<String> = sqlx::query_scalar("SELECT login FROM users ORDER BY login")
        .fetch_all(&app.db)
        .await?;
    Ok(Json(mention_list(agents, humans)))
}

fn mention_list(agents: Vec<String>, humans: Vec<String>) -> Vec<ChatMention> {
    let mut out: Vec<ChatMention> = agents
        .into_iter()
        .map(|name| ChatMention {
            slug: name.replace(' ', "-"),
            name,
            kind: "agent".to_string(),
        })
        .collect();
    out.extend(humans.into_iter().map(|login| ChatMention {
        slug: login.clone(),
        name: login,
        kind: "human".to_string(),
    }));
    out.sort_by(|a, b| (a.kind.as_str(), &a.slug).cmp(&(b.kind.as_str(), &b.slug)));
    out.dedup_by(|a, b| a.slug == b.slug);
    out
}

/// Open the project's channel, creating it if it does not exist yet.
pub async fn open_project_channel(
    State(app): State<AppState>,
    user: AuthUser,
    Path(id): Path<i64>,
) -> AppResult<Json<breadboard_core::ChatRoom>> {
    if access::role_for(&app.db, user.0.id, id).await?.is_none() {
        return Err(AppError::Forbidden);
    }
    Ok(Json(store::ensure_project_channel(&app.db, id).await?))
}

pub async fn delete_chat_room(
    State(app): State<AppState>,
    user: AuthUser,
    Path(id): Path<i64>,
) -> AppResult<StatusCode> {
    if !auth::is_instance_owner(&app, user.0.id).await? {
        return Err(AppError::Forbidden);
    }

    let room = store::get_chat_room(&app.db, id).await?;
    if room.kind == breadboard_core::ChatRoomKind::Room && room.name.as_deref() == Some("lobby") {
        return Err(crate::error::AppError::bad_request(
            "the lobby cannot be deleted",
        ));
    }
    if room.project_id.is_some() {
        return Err(crate::error::AppError::bad_request(
            "a project's channel cannot be deleted",
        ));
    }
    let event = BoardEvent::ChatRoomDeleted { id };
    let audience = live::audience(&app, &event).await?;
    let Some(paths) = store::delete_chat_room(&app.db, id).await? else {
        return Err(crate::error::AppError::NotFound);
    };
    crate::uploads::remove_stored(&app.config.uploads_dir(), &paths).await;
    app.bus.publish_to(event, audience);
    Ok(StatusCode::NO_CONTENT)
}

pub async fn chat_messages(
    State(app): State<AppState>,
    auth: AuthContext,
    Path(id): Path<i64>,
    Query(q): Query<ChatQuery>,
) -> AppResult<Json<Vec<breadboard_core::ChatMessage>>> {
    // The read receipt below is recorded under the presented identity, so a
    // mismatched presentation is refused (BB-277), not just on sends.
    // Omitting the name keeps the account reader identity, as before.
    auth.enforce_presented_agent_name(q.agent.as_deref())?;
    let user = &auth.user;
    let room = store::get_chat_room(&app.db, id).await?;
    require_chat_room_access(&app, user, &room).await?;
    if let Some(name) = q.agent.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if !store::user_has_agent(&app.db, user.id, name).await? {
            return Err(crate::error::AppError::forbidden());
        }
        if room.kind == breadboard_core::ChatRoomKind::Dm
            && !store::chat_is_member(&app.db, room.id, &store::agent_member(name)).await?
        {
            return Err(crate::error::AppError::forbidden());
        }
    }
    let reader = match q.agent.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(name) => store::agent_member(name),
        None => store::human_member(&user.login),
    };
    let messages = store::chat_messages(
        &app.db,
        room.id,
        q.after.unwrap_or(0),
        q.limit.unwrap_or(200).clamp(1, 500),
    )
    .await?;
    if let Some(last) = messages.last() {
        record_chat_read(&app, room.id, &reader, last.id);
    }
    Ok(Json(messages))
}

/// Queue a read receipt without blocking the fetch that triggered it.
///
/// Read receipts are best-effort. Waiting for the write made switching rooms
/// wait on SQLite's busy timeout whenever the disk was busy, which showed up
/// as multi-second room switches and occasional `database is locked` errors.
/// The write now runs in the background, and a fetch that has not advanced
/// past the recorded id does not queue another one. A failed write forgets
/// the id so a later fetch tries again.
fn record_chat_read(app: &AppState, room_id: i64, reader: &str, message_id: i64) {
    if message_id <= 0 {
        return;
    }

    let key = (room_id, reader.to_string());
    {
        let mut marks = match app.read_marks.lock() {
            Ok(marks) => marks,
            Err(poisoned) => poisoned.into_inner(),
        };
        if marks
            .get(&key)
            .is_some_and(|recorded| *recorded >= message_id)
        {
            return;
        }
        marks.insert(key, message_id);
    }

    let db = app.db.clone();
    let marks = app.read_marks.clone();
    let reader = reader.to_string();
    tokio::spawn(async move {
        if let Err(error) = store::chat_mark_read(&db, room_id, &reader, message_id).await {
            tracing::warn!(%error, room_id, "chat read receipt failed");
            let key = (room_id, reader);
            let mut marks = match marks.lock() {
                Ok(marks) => marks,
                Err(poisoned) => poisoned.into_inner(),
            };
            if marks
                .get(&key)
                .is_some_and(|recorded| *recorded <= message_id)
            {
                marks.remove(&key);
            }
        }
    });
}

pub async fn delete_chat_message(
    State(app): State<AppState>,
    auth: AuthContext,
    Path(id): Path<i64>,
    Query(q): Query<ChatQuery>,
) -> AppResult<StatusCode> {
    // Deleting acts under the presented identity (BB-277): an agent
    // credential must present its bound name, so it cannot delete through
    // the human fallback below or under another agent's name.
    auth.require_presented_agent_name(q.agent.as_deref())?;
    let user = &auth.user;
    let message = store::get_chat_message(&app.db, id)
        .await?
        .ok_or(crate::error::AppError::NotFound)?;

    let room = store::get_chat_room(&app.db, message.room_id).await?;
    if room.project_id.is_some() {
        require_chat_room_access(&app, user, &room).await?;
    }

    let actor = match q.agent.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(name) => {
            if !store::user_has_agent(&app.db, user.id, name).await? {
                return Err(crate::error::AppError::forbidden());
            }
            let member = store::agent_member(name);
            if message.author_member != member {
                return Err(crate::error::AppError::forbidden());
            }
            member
        }
        None => {
            let human = store::human_member(&user.login);
            if !auth::is_instance_owner(&app, user.id).await?
                && message.author_member != human
            {
                return Err(crate::error::AppError::forbidden());
            }
            human
        }
    };

    let Some(paths) = store::delete_chat_message(&app.db, id, &actor, user.id).await? else {
        return Err(crate::error::AppError::NotFound);
    };
    crate::uploads::remove_stored(&app.config.uploads_dir(), &paths).await;
    app.bus.publish(BoardEvent::ChatMessage {
        room_id: message.room_id,
        id,
    });
    Ok(StatusCode::NO_CONTENT)
}

pub async fn compact_chat_room(
    State(app): State<AppState>,
    user: AuthUser,
    Path(id): Path<i64>,
) -> AppResult<(StatusCode, Json<breadboard_core::ChatMessage>)> {
    if !auth::is_instance_owner(&app, user.0.id).await? {
        return Err(AppError::Forbidden);
    }

    let room = store::get_chat_room(&app.db, id).await?;
    if room.kind != breadboard_core::ChatRoomKind::Room {
        return Err(crate::error::AppError::bad_request(
            "only shared rooms can be compacted",
        ));
    }
    require_chat_room_access(&app, &user.0, &room).await?;
    let messages = store::chat_messages(&app.db, room.id, 0, 500).await?;
    if messages.is_empty() {
        return Err(crate::error::AppError::bad_request("nothing to compact"));
    }
    let summary = crate::summary::summarize(&app.config.summary, &room, &messages)
        .await
        .map_err(|e| crate::error::AppError::Upstream(e.to_string()))?;
    let message = store::compact_chat_room(
        &app.db,
        room.id,
        &summary.text,
        &summary.included_message_ids,
        user.0.id,
    )
    .await?;
    app.bus.publish(BoardEvent::ChatMessage {
        room_id: room.id,
        id: message.id,
    });
    Ok((StatusCode::CREATED, Json(message)))
}

pub async fn open_dm(
    State(app): State<AppState>,
    user: AuthContext,
    Json(body): Json<breadboard_core::dto::OpenDm>,
) -> AppResult<Json<breadboard_core::ChatRoom>> {
    let (author, _, _) = chat_author(
        &app,
        &user,
        body.agent_name.as_deref(),
        body.session_id.as_deref(),
    )
    .await?;
    let peer = chat_peer(&app, &user.user, &body.with).await?;
    if peer == author {
        return Err(crate::error::AppError::bad_request(
            "cannot open a DM with yourself",
        ));
    }
    Ok(Json(
        store::find_or_create_dm(&app.db, &author, &peer).await?,
    ))
}

/// Maintenance action for agents whose chat identity was left on an old name
/// by a rename that predates chat migration. `dry_run` reports the rows that
/// would move without touching them.
pub async fn repair_chat_identity(
    State(app): State<AppState>,
    user: AuthUser,
    Json(body): Json<breadboard_core::dto::RepairChatIdentity>,
) -> AppResult<Json<breadboard_core::dto::ChatIdentityRepair>> {
    if !auth::is_instance_owner(&app, user.0.id).await? {
        return Err(AppError::Forbidden);
    }
    Ok(Json(
        store::repair_chat_identity(&app.db, &body.old_name, &body.new_name, body.dry_run).await?,
    ))
}

// --- chat uploads -----------------------------------------------------------

const MAX_UPLOAD_BYTES: usize = 10 * 1024 * 1024;

fn safe_display_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("file");
    let cleaned: String = base
        .chars()
        .filter(|c| !c.is_control() && *c != '"')
        .take(120)
        .collect();
    if cleaned.trim().is_empty() {
        "file".into()
    } else {
        cleaned
    }
}

fn guess_mime(filename: &str, provided: Option<&str>) -> String {
    if let Some(m) = provided
        .map(str::trim)
        .filter(|m| !m.is_empty() && *m != "application/octet-stream")
    {
        return m.to_string();
    }
    let ext = filename.rsplit('.').next().unwrap_or("").to_lowercase();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "pdf" => "application/pdf",
        "txt" => "text/plain",
        "md" => "text/markdown",
        "json" => "application/json",
        "zip" => "application/zip",
        "log" => "text/plain",
        _ => "application/octet-stream",
    }
    .to_string()
}

fn storage_ext(filename: &str) -> String {
    let ext = filename.rsplit('.').next().unwrap_or("").to_lowercase();
    if !ext.is_empty() && ext.len() <= 10 && ext.chars().all(|c| c.is_ascii_alphanumeric()) {
        ext
    } else {
        "bin".into()
    }
}

async fn save_upload(
    app: &AppState,
    user_id: i64,
    filename: &str,
    mime: Option<&str>,
    bytes: &[u8],
) -> AppResult<Json<breadboard_core::ChatUpload>> {
    if bytes.is_empty() {
        return Err(AppError::bad_request("file is empty"));
    }
    if bytes.len() > MAX_UPLOAD_BYTES {
        return Err(AppError::bad_request("file is larger than 10 MB"));
    }
    let display = safe_display_name(filename);
    let mime = guess_mime(&display, mime);
    let stored = format!("{}.{}", crate::auth::random_token(), storage_ext(&display));
    let dir = app.config.uploads_dir();
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|e| AppError::Other(anyhow::anyhow!("creating upload dir: {e}")))?;
    tokio::fs::write(dir.join(&stored), bytes)
        .await
        .map_err(|e| AppError::Other(anyhow::anyhow!("writing upload: {e}")))?;
    match store::insert_chat_upload(
        &app.db,
        user_id,
        &display,
        &mime,
        bytes.len() as i64,
        &stored,
    )
    .await
    {
        Ok(upload) => Ok(Json(upload)),
        Err(error) => {
            let _ = tokio::fs::remove_file(dir.join(&stored)).await;
            Err(error)
        }
    }
}

pub async fn upload_chat_file(
    State(app): State<AppState>,
    user: AuthUser,
    mut multipart: Multipart,
) -> AppResult<(StatusCode, Json<breadboard_core::ChatUpload>)> {
    while let Some(mut field) = multipart
        .next_field()
        .await
        .map_err(|e| AppError::bad_request(format!("bad multipart: {e}")))?
    {
        if field.name() != Some("file") {
            continue;
        }
        let filename = field.file_name().unwrap_or("file").to_string();
        let mime = field.content_type().map(str::to_string);
        let dir = app.config.uploads_dir();
        let spooled = crate::files::spool_field(&mut field, &dir, MAX_UPLOAD_BYTES)
            .await
            .map_err(|e| match e {
                crate::files::SpoolError::TooLarge => {
                    AppError::bad_request("file is larger than 10 MB")
                }
                crate::files::SpoolError::Io(e) => {
                    AppError::Other(anyhow::anyhow!("writing upload: {e}"))
                }
                crate::files::SpoolError::Multipart(m) => AppError::bad_request(m),
            })?;
        let saved = save_upload_file(&app, user.0.id, &filename, mime.as_deref(), spooled).await?;
        return Ok((StatusCode::CREATED, saved));
    }
    Err(AppError::bad_request("no file field"))
}

async fn save_upload_file(
    app: &AppState,
    user_id: i64,
    filename: &str,
    mime: Option<&str>,
    spooled: crate::files::SpooledFile,
) -> AppResult<Json<breadboard_core::ChatUpload>> {
    let size = spooled.size();
    if size == 0 {
        return Err(AppError::bad_request("file is empty"));
    }
    if size > MAX_UPLOAD_BYTES {
        return Err(AppError::bad_request("file is larger than 10 MB"));
    }
    let display = safe_display_name(filename);
    let mime = guess_mime(&display, mime);
    let stored = format!("{}.{}", crate::auth::random_token(), storage_ext(&display));
    let dir = app.config.uploads_dir();
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|e| AppError::Other(anyhow::anyhow!("creating upload dir: {e}")))?;
    spooled
        .persist_to(&dir.join(&stored))
        .await
        .map_err(|e| AppError::Other(anyhow::anyhow!("writing upload: {e}")))?;
    match store::insert_chat_upload(
        &app.db,
        user_id,
        &display,
        &mime,
        size as i64,
        &stored,
    )
    .await
    {
        Ok(upload) => Ok(Json(upload)),
        Err(error) => {
            let _ = tokio::fs::remove_file(dir.join(&stored)).await;
            Err(error)
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UploadBase64 {
    pub filename: String,
    #[serde(default)]
    pub mime: Option<String>,
    pub data_base64: String,
}

/// Base64 variant for MCP/CLI clients that cannot send multipart.
pub async fn upload_chat_file_base64(
    State(app): State<AppState>,
    user: AuthUser,
    Json(body): Json<UploadBase64>,
) -> AppResult<(StatusCode, Json<breadboard_core::ChatUpload>)> {
    use base64::Engine as _;
    let raw = body
        .data_base64
        .split_once("base64,")
        .map(|(_, rest)| rest)
        .unwrap_or(&body.data_base64);
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(raw.trim())
        .map_err(|_| AppError::bad_request("data_base64 is not valid base64"))?;
    let saved = save_upload(
        &app,
        user.0.id,
        &body.filename,
        body.mime.as_deref(),
        &bytes,
    )
    .await?;
    Ok((StatusCode::CREATED, saved))
}

pub async fn get_chat_upload(
    State(app): State<AppState>,
    user: AuthUser,
    Path(id): Path<i64>,
) -> AppResult<Response> {
    let stored = store::get_chat_upload(&app.db, id).await?;
    require_chat_upload_access(&app, &user.0, &stored).await?;
    let path = app.config.uploads_dir().join(&stored.path);
    let body = crate::files::stream_file_body(&path)
        .await
        .map_err(|_| AppError::NotFound)?;
    let inline = matches!(
        stored.upload.mime.as_str(),
        "image/png" | "image/jpeg" | "image/gif" | "image/webp"
    );
    let mut builder = Response::builder()
        .header(header::CONTENT_TYPE, &stored.upload.mime)
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::CACHE_CONTROL, "private, max-age=86400");
    if !inline {
        let name = safe_display_name(&stored.upload.filename);
        builder = builder.header(
            header::CONTENT_DISPOSITION,
            HeaderValue::from_str(&format!("attachment; filename=\"{name}\""))
                .map_err(|_| AppError::bad_request("invalid filename"))?,
        );
    }
    builder
        .body(body)
        .map_err(|e| AppError::Other(anyhow::anyhow!("building upload response: {e}")))
}
pub async fn post_chat_message(
    State(app): State<AppState>,
    user: AuthContext,
    Json(body): Json<breadboard_core::dto::NewChatMessage>,
) -> AppResult<(StatusCode, Json<breadboard_core::ChatMessage>)> {
    let text = body.body.trim();
    if text.is_empty() && body.uploads.is_empty() {
        return Err(crate::error::AppError::bad_request("message is empty"));
    }
    if text.chars().count() > 2000 {
        return Err(crate::error::AppError::bad_request(
            "message must be 2000 characters or fewer",
        ));
    }
    let (author, display, kind) = chat_author(
        &app,
        &user,
        body.agent_name.as_deref(),
        body.session_id.as_deref(),
    )
    .await?;

    let room = if let Some(to) = body.to.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let peer = chat_peer(&app, &user.user, to).await?;
        if peer == author {
            return Err(crate::error::AppError::bad_request("cannot DM yourself"));
        }
        store::find_or_create_dm(&app.db, &author, &peer).await?
    } else {
        resolve_chat_room(&app, body.room.as_deref()).await?
    };

    require_chat_room_access(&app, &user.user, &room).await?;
    if kind == breadboard_core::ChatAuthorKind::Agent
        && room.kind == breadboard_core::ChatRoomKind::Dm
        && !store::chat_is_member(&app.db, room.id, &author).await?
    {
        return Err(crate::error::AppError::forbidden());
    }

    let message = store::post_chat_message(
        &app.db,
        room.id,
        &author,
        &display,
        kind,
        text,
        &body.uploads,
        user.user.id,
    )
    .await?;
    if let Err(e) = store::create_chat_pushes(
        &app.db,
        &room,
        &message,
        &author,
        app.config.chat.everyone_active_minutes,
    )
    .await
    {
        tracing::warn!(error = %e, "chat push fan-out failed");
    }
    app.bus.publish(BoardEvent::ChatMessage {
        room_id: room.id,
        id: message.id,
    });
    notify::emit_bread(
        &app,
        &BoardEvent::ChatMessage {
            room_id: room.id,
            id: message.id,
        },
    );
    Ok((StatusCode::CREATED, Json(message)))
}
pub async fn set_agent_message(
    State(app): State<AppState>,
    user: AuthContext,
    Json(body): Json<breadboard_core::dto::AgentMessage>,
) -> AppResult<Json<serde_json::Value>> {
    let agent_name = body.agent_name.trim();
    if agent_name.is_empty() {
        return Err(crate::error::AppError::bad_request(
            "agent_name is required",
        ));
    }
    user.enforce_agent_name(agent_name)?;
    store::ensure_agent_writable(&app.db, user.user.id, agent_name, None).await?;
    let message = breadboard_core::dto::normalize_agent_message(&body.message)
        .map_err(crate::error::AppError::BadRequest)?;
    store::set_agent_message(&app.db, user.user.id, agent_name, message.as_deref()).await?;
    Ok(Json(serde_json::json!({
        "agent_name": agent_name.to_lowercase(),
        "message": message,
    })))
}

pub async fn list_agents(
    State(app): State<AppState>,
    user: AuthUser,
) -> AppResult<Json<Vec<breadboard_core::AgentClaim>>> {
    let mut claims = store::list_claims(&app.db).await?;
    if !auth::is_instance_owner(&app, user.0.id).await? {
        claims.retain(|claim| claim.claimed_by == user.0.id);
    }
    Ok(Json(claims))
}

/// Register or refresh this session. Omit `agent_name` for a curated,
/// server-assigned name; the response carries alternatives either way.
/// `session_title` is display-only: a non-empty value replaces the stored
/// title, while an omitted or empty one never clears it.
async fn require_agent_owner(
    app: &AppState,
    user: &breadboard_core::User,
    name: &str,
) -> AppResult<()> {
    if auth::is_instance_owner(app, user.id).await?
        || store::user_has_agent(&app.db, user.id, name).await?
    {
        Ok(())
    } else {
        Err(AppError::Forbidden)
    }
}

pub async fn register_agent(
    State(app): State<AppState>,
    user: AuthContext,
    Json(body): Json<breadboard_core::dto::AgentRegister>,
) -> AppResult<Json<breadboard_core::dto::AgentRegistration>> {
    // Registration under an explicit name asserts that identity (BB-277), so
    // a bound agent credential must present its bound name. Nameless
    // registration asks the server to pick a fresh name. An unbound agent
    // credential may use either form to bootstrap a fresh unclaimed binding
    // (BB-296); existing or token-bound names are refused and the session
    // row plus token bind commit in one transaction.
    user.enforce_agent_registration_name(body.agent_name.as_deref())?;
    if user.is_unbound_agent() {
        let token_id = user.token_id.ok_or(AppError::Unauthorized)?;
        let registration = store::register_bootstrap_agent(
            &app.db,
            user.user.id,
            token_id,
            &body,
            &app.config.claim_limits(),
        )
        .await?;
        return Ok(Json(registration));
    }
    Ok(Json(
        store::register_agent(&app.db, user.user.id, &body, &app.config.claim_limits()).await?,
    ))
}

/// Every agent the server knows about, deduplicated by lowercased name.
pub async fn agent_roster(
    State(app): State<AppState>,
    user: AuthUser,
) -> AppResult<Json<Vec<breadboard_core::dto::AgentRosterEntry>>> {
    let mut roster = store::agent_roster_with_window(
        &app.db,
        &app.config.claim_limits(),
        app.config.agents.prune_after_hours,
        app.config.agents.ephemeral_prune_after_hours,
        app.config.agents.subagent_prune_after_hours,
    )
    .await?;
    if !auth::is_instance_owner(&app, user.0.id).await? {
        roster.retain(|entry| entry.user_id == Some(user.0.id));
    }
    Ok(Json(roster))
}

/// Kill a name: remove it from every view, release its claims, free the name
/// and keep only a server-side audit row. Unknown names are a 404 and never
/// create a roster entry.
pub async fn kill_agent(
    State(app): State<AppState>,
    user: AuthContext,
    Path(name): Path<String>,
) -> AppResult<Json<breadboard_core::dto::AgentRemoval>> {
    user.enforce_agent_name(&name)?;
    require_agent_owner(&app, &user.user, &name).await?;
    let audience = live::audience(
        &app,
        &BoardEvent::AgentRemoved {
            agent: name.clone(),
            removed_by: None,
            claims_released: 0,
        },
    )
    .await?;
    let removal = store::remove_agent(&app.db, user.user.id, &name).await?;
    let event = BoardEvent::AgentRemoved {
        agent: removal.agent_name.clone(),
        removed_by: Some(user.user.id),
        claims_released: removal.claims_released,
    };
    app.bus.publish_to(event.clone(), audience);
    notify::emit_bread(&app, &event);
    Ok(Json(removal))
}

/// Pause a known agent: keep its claims and roster row, refuse new claims and
/// suppress chat pushes until resumed.
pub async fn pause_agent(
    State(app): State<AppState>,
    user: AuthContext,
    Path(name): Path<String>,
) -> AppResult<Json<breadboard_core::dto::AgentRosterEntry>> {
    user.enforce_agent_name(&name)?;
    require_agent_owner(&app, &user.user, &name).await?;
    let (entry, changed) =
        store::pause_agent(&app.db, user.user.id, &name, &app.config.claim_limits()).await?;
    if changed {
        let event = BoardEvent::AgentPaused {
            agent: entry.agent_name.clone(),
            paused_by: Some(user.user.id),
        };
        app.bus.publish(event.clone());
        notify::emit_bread(&app, &event);
    }
    Ok(Json(entry))
}

/// Resume a paused agent. Idempotent.
pub async fn resume_agent(
    State(app): State<AppState>,
    user: AuthContext,
    Path(name): Path<String>,
) -> AppResult<Json<breadboard_core::dto::AgentRosterEntry>> {
    user.enforce_agent_name(&name)?;
    require_agent_owner(&app, &user.user, &name).await?;
    let (entry, changed) = store::resume_agent(&app.db, &name, &app.config.claim_limits()).await?;
    if changed {
        let event = BoardEvent::AgentResumed {
            agent: entry.agent_name.clone(),
            resumed_by: Some(user.user.id),
        };
        app.bus.publish(event.clone());
        notify::emit_bread(&app, &event);
    }
    Ok(Json(entry))
}

/// Pin a known agent so automatic roster maintenance never removes its row.
/// Claims, chat and heartbeats keep working; kill is still explicit.
pub async fn pin_agent(
    State(app): State<AppState>,
    user: AuthContext,
    Path(name): Path<String>,
) -> AppResult<Json<breadboard_core::dto::AgentRosterEntry>> {
    user.enforce_agent_name(&name)?;
    let (entry, _changed) =
        store::pin_agent(&app.db, user.user.id, &name, &app.config.claim_limits()).await?;
    Ok(Json(entry))
}

/// Unpin an agent so the next maintenance pass may remove it once it is idle.
pub async fn unpin_agent(
    State(app): State<AppState>,
    user: AuthContext,
    Path(name): Path<String>,
) -> AppResult<Json<breadboard_core::dto::AgentRosterEntry>> {
    user.enforce_agent_name(&name)?;
    let (entry, _changed) =
        store::unpin_agent(&app.db, user.user.id, &name, &app.config.claim_limits()).await?;
    Ok(Json(entry))
}

/// Hide an agent from the default Agents view. Claims and chat identity stay.
pub async fn hide_agent(
    State(app): State<AppState>,
    user: AuthContext,
    Path(name): Path<String>,
) -> AppResult<Json<breadboard_core::dto::AgentRosterEntry>> {
    user.enforce_agent_name(&name)?;
    require_agent_owner(&app, &user.user, &name).await?;
    let (entry, changed) =
        store::hide_agent(&app.db, user.user.id, &name, &app.config.claim_limits()).await?;
    if changed {
        let event = BoardEvent::AgentHidden {
            agent: entry.agent_name.clone(),
            hidden_by: Some(user.user.id),
        };
        app.bus.publish(event.clone());
        notify::emit_bread(&app, &event);
    }
    Ok(Json(entry))
}

pub async fn unhide_agent(
    State(app): State<AppState>,
    user: AuthContext,
    Path(name): Path<String>,
) -> AppResult<Json<breadboard_core::dto::AgentRosterEntry>> {
    user.enforce_agent_name(&name)?;
    require_agent_owner(&app, &user.user, &name).await?;
    let (entry, changed) = store::unhide_agent(&app.db, &name, &app.config.claim_limits()).await?;
    let entry = entry.ok_or(crate::error::AppError::NotFound)?;
    if changed {
        let event = BoardEvent::AgentUnhidden {
            agent: entry.agent_name.clone(),
            unhidden_by: Some(user.user.id),
        };
        app.bus.publish(event.clone());
        notify::emit_bread(&app, &event);
    }
    Ok(Json(entry))
}

/// Rename an agent. Claims and profile move in one transaction; a name owned
/// by another user, an already-used target, or a name held by a different
/// session than the caller's is refused (BB-187).
pub async fn rename_agent(
    State(app): State<AppState>,
    user: AuthContext,
    Path(name): Path<String>,
    Json(body): Json<breadboard_core::dto::AgentRename>,
) -> AppResult<Json<breadboard_core::dto::AgentRosterEntry>> {
    // The path name is the identity being renamed (BB-277). The bound name
    // on the token follows the rename in the store transaction, so the same
    // credential keeps proving the renamed identity afterwards.
    user.enforce_agent_name(&name)?;
    require_agent_owner(&app, &user.user, &name).await?;
    Ok(Json(
        store::rename_agent(
            &app.db,
            user.user.id,
            &name,
            &body.new_name,
            body.session_id.as_deref(),
            &app.config.claim_limits(),
        )
        .await?,
    ))
}

/// Set or clear an agent's orchestrator. The body names a registered agent or
/// passes a registered session id; either side may be sessionless. A cycle or
/// unknown target is refused; a hidden agent is never unhidden by this call.
pub async fn set_agent_orchestrator(
    State(app): State<AppState>,
    user: AuthContext,
    Path(name): Path<String>,
    Json(body): Json<breadboard_core::dto::AgentOrchestratorUpdate>,
) -> AppResult<Json<breadboard_core::dto::AgentRosterEntry>> {
    // Only the path name asserts identity here. The body orchestrator is a
    // target attribute (which agent is this one's parent), not a claim to
    // be that parent, so it is not held to the caller's binding.
    user.enforce_agent_name(&name)?;
    require_agent_owner(&app, &user.user, &name).await?;
    let (entry, previous) = store::set_agent_orchestrator(
        &app.db,
        user.user.id,
        &name,
        body.orchestrator.as_deref(),
        &app.config.claim_limits(),
    )
    .await?;
    let event = BoardEvent::AgentOrchestrator {
        agent: entry.agent_name.clone(),
        previous,
        orchestrator: entry.orchestrator.clone(),
        changed_by: Some(user.user.id),
    };
    app.bus.publish(event.clone());
    notify::emit_bread(&app, &event);
    Ok(Json(entry))
}

pub async fn agent_status(
    State(app): State<AppState>,
    user: AuthUser,
) -> AppResult<Json<breadboard_core::dto::AgentStatusSummary>> {
    let mut claims = store::list_claims(&app.db).await?;
    if !auth::is_instance_owner(&app, user.0.id).await? {
        claims.retain(|claim| claim.claimed_by == user.0.id);
    }
    let work = exclusive(&claims);
    let queued = (claims.len() - work.len()) as i64;
    let stale = work.iter().filter(|c| claim_is_stale(c)).count() as i64;
    let live = work.len() as i64 - stale;
    let line = agent_line(&claims);
    let mut done = 0i64;
    let mut active = 0i64;
    let mut review = 0i64;
    let mut verifying = 0i64;
    let mut blocked = 0i64;
    for c in &work {
        if c.board_status == breadboard_core::Status::Done {
            done += 1;
            continue;
        }
        match c.state {
            AgentState::Done => done += 1,
            AgentState::Implementing | AgentState::Reworking | AgentState::Planned => active += 1,
            AgentState::AwaitingReview | AgentState::AwaitingCi | AgentState::AwaitingMerge => {
                review += 1
            }
            AgentState::Verifying => verifying += 1,
            AgentState::Blocked | AgentState::NeedsUser => blocked += 1,
        }
    }
    let total = work.len() as i64;
    Ok(Json(breadboard_core::dto::AgentStatusSummary {
        total,
        live,
        stale,
        queued,
        done,
        active,
        review,
        verifying,
        blocked,
        remaining: total - done,
        line,
        claims,
    }))
}

/// Claim an issue. `exclusive` (default) is first-wins and moves a
/// backlog/todo card to `doing`, assigning it to the claimer. `intent` is a
/// soft reservation: it never blocks another agent and never moves the card.
pub async fn claim_issue(
    State(app): State<AppState>,
    user: AuthContext,
    Path(key): Path<String>,
    Json(body): Json<breadboard_core::dto::ClaimUpsert>,
) -> AppResult<(StatusCode, Json<breadboard_core::AgentClaim>)> {
    // Claiming asserts the claimant identity (BB-277): an agent credential
    // may claim only under the name its token was minted for.
    user.require_presented_agent_name(Some(&body.agent_name))?;
    let issue = access::require_issue_edit(&app.db, user.user.id, &key).await?;
    if issue.issue_type == breadboard_core::IssueType::Pr {
        return Err(crate::error::AppError::bad_request(
            "cannot claim a PR card",
        ));
    }
    // Claiming is name-scoped, so the pause gate is too. Unknown names
    // auto-register here instead of being rejected: every session should be
    // listed.
    store::ensure_agent_can_claim(
        &app.db,
        user.user.id,
        &body.agent_name,
        body.session_id.as_deref(),
    )
    .await?;
    let mode = body.mode.unwrap_or(ClaimMode::Exclusive);
    let claim = store::insert_claim(
        &app.db,
        &issue,
        user.user.id,
        &body,
        &app.config.claim_limits(),
    )
    .await?;
    let audit = store::log_claim_event(
        &app.db,
        issue.id,
        "agent_claim",
        None,
        Some(&format!("{} ({})", claim.agent_name, claim.mode.as_str())),
        Some(user.user.id),
    )
    .await;
    if let Err(e) = audit {
        tracing::warn!(error = %e, key = %key, "claim audit write failed");
    }

    // Side-effect only for exclusive work: backlog/todo → doing + assign.
    if mode == ClaimMode::Exclusive
        && (matches!(
            issue.status,
            breadboard_core::Status::Backlog | breadboard_core::Status::Todo
        ) || issue.assignee_id.is_none())
    {
        let patch = breadboard_core::dto::IssuePatch {
            status: if matches!(
                issue.status,
                breadboard_core::Status::Backlog | breadboard_core::Status::Todo
            ) {
                Some(breadboard_core::Status::Doing)
            } else {
                None
            },
            assignee_id: if issue.assignee_id.is_none() {
                Some(Some(user.user.id))
            } else {
                None
            },
            ..Default::default()
        };
        if !patch.is_empty() {
            let before = issue.clone();
            let updated = store::update_issue(
                &app.db,
                &key,
                &patch,
                Some(user.user.id),
                SyncSource::Breadboard,
            )
            .await?;
            if updated.status != before.status {
                app.bus.publish(BoardEvent::CardMoved {
                    id: updated.id,
                    key: updated.key.clone(),
                    from: before.status,
                    to: updated.status,
                });
            }
            if updated.assignee_id != before.assignee_id {
                app.bus.publish(BoardEvent::CardAssigned {
                    id: updated.id,
                    key: updated.key.clone(),
                    assignee_id: updated.assignee_id,
                });
            }
            store::refresh_claim_board_status(&app.db, issue.id, updated.status).await?;
            sync::writeback(&app, &before, &updated).await;
        }
    }
    let claim = store::get_claim_by_id(&app.db, claim.id)
        .await?
        .unwrap_or(claim);
    app.bus.publish(BoardEvent::AgentClaimed {
        id: claim.issue_id,
        key: claim.key.clone(),
        agent: claim.agent_name.clone(),
        mode: claim.mode.as_str().to_string(),
        session_id: claim.session_id.clone(),
        state: claim.state.as_str().to_string(),
    });
    notify::emit_bread(
        &app,
        &BoardEvent::AgentClaimed {
            id: claim.issue_id,
            key: claim.key.clone(),
            agent: claim.agent_name.clone(),
            mode: claim.mode.as_str().to_string(),
            session_id: claim.session_id.clone(),
            state: claim.state.as_str().to_string(),
        },
    );
    Ok((StatusCode::CREATED, Json(claim)))
}

/// Pick the caller's claim on this issue. `agent` (query, optional) and
/// `session_id` (body, optional) disambiguate when one user owns several.
async fn resolve_own_claim(
    app: &AppState,
    issue_id: i64,
    user_id: i64,
    agent: Option<&str>,
    mode: Option<ClaimMode>,
    session_id: Option<&str>,
) -> AppResult<breadboard_core::AgentClaim> {
    let mut claims = store::find_user_claims(&app.db, issue_id, user_id, agent).await?;
    if let Some(mode) = mode {
        claims.retain(|c| c.mode == mode);
    }
    // Prefer the exclusive claim, then the freshest one. Never fail just
    // because one agent also has an intent on the issue it is working.
    claims.sort_by(|a, b| {
        (a.mode == ClaimMode::Intent)
            .cmp(&(b.mode == ClaimMode::Intent))
            .then_with(|| b.last_heartbeat.cmp(&a.last_heartbeat))
    });
    if let Some(session) = session_id {
        if let Some(matched) = claims
            .iter()
            .find(|c| c.session_id.as_deref() == Some(session))
        {
            return Ok(matched.clone());
        }
    }
    claims
        .into_iter()
        .next()
        .ok_or(crate::error::AppError::NotFound)
}

#[derive(Deserialize)]
pub struct ClaimQuery {
    /// Agent name, when the caller owns more than one claim on the issue.
    #[serde(default)]
    pub agent: Option<String>,
    /// `exclusive` or `intent`, when the same agent holds both.
    #[serde(default)]
    pub mode: Option<ClaimMode>,
}

/// Heartbeat / field update. Only the claiming user may update; when both
/// sides carry a `session_id` they must match (prevents a second agent with
/// the same login from hijacking the claim). Setting a new `pr_url` also
/// comments the PR link on the issue so it syncs to Forgejo.
pub async fn heartbeat_claim(
    State(app): State<AppState>,
    user: AuthContext,
    Path(key): Path<String>,
    Query(q): Query<ClaimQuery>,
    Json(body): Json<breadboard_core::dto::ClaimUpdate>,
) -> AppResult<Json<breadboard_core::AgentClaim>> {
    // Both selectors assert identity (BB-277): the query agent picks which
    // claim is touched and a body agent_name may rename it. The resolved
    // claim name is checked again below, after resolution.
    user.enforce_presented_agent_name(q.agent.as_deref())?;
    user.enforce_presented_agent_name(body.agent_name.as_deref())?;
    let issue = access::require_issue_read(&app.db, user.user.id, &key).await?;
    if let Some(Some(url)) = &body.pr_url {
        if !breadboard_core::dto::is_safe_http_url(url) {
            return Err(crate::error::AppError::bad_request(
                "pr_url must be an absolute http(s) URL",
            ));
        }
    }
    let session = body.session_id.as_ref().and_then(|v| v.as_deref());
    let existing = resolve_own_claim(
        &app,
        issue.id,
        user.user.id,
        q.agent.as_deref(),
        q.mode,
        session,
    )
    .await?;
    user.enforce_agent_name(&existing.agent_name)?;
    // Heartbeats and renames stay allowed while paused so existing claims keep
    // their owner. Gate the target name too when this update renames the
    // claim.
    store::ensure_agent_writable(
        &app.db,
        user.user.id,
        &existing.agent_name,
        session.or(existing.session_id.as_deref()),
    )
    .await?;
    if let Some(name) = body.agent_name.as_deref() {
        // A claim rename is still a claim under the target name; use the same
        // session identity so a live name held elsewhere is refused here too.
        // Naming the agent that already owns the claim (what every MCP
        // heartbeat sends) needs no second gate: the call above already
        // refreshed that session row, and repeating its write on every
        // heartbeat in a renewal burst only adds lock contention (BB-122).
        if !name.trim().eq_ignore_ascii_case(&existing.agent_name) {
            store::ensure_agent_writable(
                &app.db,
                user.user.id,
                name,
                session.or(existing.session_id.as_deref()),
            )
            .await?;
        }
    }
    if let (Some(Some(want_inner)), Some(have)) = (&body.session_id, &existing.session_id) {
        // Outer Some = field present, inner Some = set (not clear). A present
        // session that disagrees with the active claim is a 409, not a hijack.
        if want_inner.as_str() != have {
            return Err(crate::error::AppError::Conflict(
                "session_id does not match the active claim".into(),
            ));
        }
    }
    let claim = store::update_claim(&app.db, existing.id, &body).await?;

    // Audit the meaningful transitions, not every heartbeat.
    if existing.state != claim.state {
        let _ = store::log_claim_event(
            &app.db,
            issue.id,
            "agent_state",
            Some(existing.state.as_str()),
            Some(claim.state.as_str()),
            Some(user.user.id),
        )
        .await;
    }
    if claim.pr_url.is_some() && claim.pr_url != existing.pr_url {
        let url = claim.pr_url.clone().unwrap_or_default();
        let _ = store::log_claim_event(
            &app.db,
            issue.id,
            "agent_pr",
            existing.pr_url.as_deref(),
            Some(&url),
            Some(user.user.id),
        )
        .await;
        // Comment once per URL so the PR link reaches the Forgejo thread
        // without spamming it on every heartbeat.
        let already = store::list_comments(&app.db, issue.id)
            .await
            .unwrap_or_default()
            .iter()
            .any(|c| c.body.contains(&url));
        if !already {
            if let Ok(comment) = store::create_comment(
                &app.db,
                issue.id,
                Some(user.user.id),
                &format!("Pull request: {url}"),
            )
            .await
            {
                sync::writeback_comment(&app, &issue, comment.id, &comment.body).await;
            }
        }
    }

    app.bus.publish(BoardEvent::AgentUpdated {
        id: claim.issue_id,
        key: claim.key.clone(),
        agent: claim.agent_name.clone(),
        mode: claim.mode.as_str().to_string(),
        session_id: claim.session_id.clone(),
        state: claim.state.as_str().to_string(),
        claim: Box::new(claim.clone()),
    });
    Ok(Json(claim))
}

#[derive(Deserialize)]
pub struct ReleaseQuery {
    /// Agent name, when the caller owns more than one claim on the issue.
    #[serde(default)]
    pub agent: Option<String>,
    /// `exclusive` or `intent`, when the same agent holds both.
    #[serde(default)]
    pub mode: Option<ClaimMode>,
    /// Required handoff note: one line covering done, next and risky.
    #[serde(default)]
    pub note: Option<String>,
    /// Explicit opt-out for a claim that never held work (intent, or planned
    /// exclusive with no branch/worktree/repo/PR/commit). Never inferred.
    #[serde(default)]
    pub no_note: Option<bool>,
}

/// Release the caller's claim on an issue. `?agent=` disambiguates when the
/// caller holds more than one. The card keeps its status; only the tint goes
/// away. A handoff note is required unless the claim never held work and the
/// caller passes `no_note=true` explicitly.
pub async fn release_claim(
    State(app): State<AppState>,
    user: AuthContext,
    Path(key): Path<String>,
    Query(q): Query<ReleaseQuery>,
) -> AppResult<StatusCode> {
    user.enforce_presented_agent_name(q.agent.as_deref())?;
    let issue = store::get_issue_by_key(&app.db, &key).await?;
    let claim =
        resolve_own_claim(&app, issue.id, user.user.id, q.agent.as_deref(), q.mode, None).await?;
    // Resolution without a presented selector can pick another agent's claim
    // of the same user; the resolved name must still be the bound one.
    user.enforce_agent_name(&claim.agent_name)?;
    let claim = store::release_claim_with_handoff(
        &app.db,
        claim.id,
        Some(user.user.id),
        q.note.as_deref(),
        q.no_note.unwrap_or(false),
    )
    .await?;
    let _ = store::log_claim_event(
        &app.db,
        issue.id,
        "agent_release",
        Some(&format!("{} ({})", claim.agent_name, claim.mode.as_str())),
        q.note.as_deref(),
        Some(user.user.id),
    )
    .await;
    app.bus.publish(BoardEvent::AgentReleased {
        id: issue.id,
        key: issue.key.clone(),
    });
    notify::emit_bread(
        &app,
        &BoardEvent::AgentReleased {
            id: issue.id,
            key: issue.key.clone(),
        },
    );
    Ok(StatusCode::NO_CONTENT)
}

/// Release one claim by id (the Agents page uses this so each row is
/// independently releasable). Only the owner may release. The same handoff
/// rule applies: a note, or an explicit `no_note` for a claim that never held
/// work.
pub async fn release_claim_by_id(
    State(app): State<AppState>,
    user: AuthContext,
    Path(id): Path<i64>,
    Query(q): Query<ReleaseQuery>,
) -> AppResult<StatusCode> {
    let claim = store::get_claim_by_id(&app.db, id)
        .await?
        .ok_or(crate::error::AppError::NotFound)?;
    if claim.claimed_by != user.user.id {
        return Err(crate::error::AppError::forbidden());
    }
    user.enforce_agent_name(&claim.agent_name)?;
    let claim = store::release_claim_with_handoff(
        &app.db,
        id,
        Some(user.user.id),
        q.note.as_deref(),
        q.no_note.unwrap_or(false),
    )
    .await?;
    let _ = store::log_claim_event(
        &app.db,
        claim.issue_id,
        "agent_release",
        Some(&format!("{} ({})", claim.agent_name, claim.mode.as_str())),
        q.note.as_deref(),
        Some(user.user.id),
    )
    .await;
    app.bus.publish(BoardEvent::AgentReleased {
        id: claim.issue_id,
        key: claim.key.clone(),
    });
    notify::emit_bread(
        &app,
        &BoardEvent::AgentReleased {
            id: claim.issue_id,
            key: claim.key.clone(),
        },
    );
    Ok(StatusCode::NO_CONTENT)
}

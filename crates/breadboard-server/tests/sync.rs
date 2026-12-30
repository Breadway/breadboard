//! Forgejo sync engine: inbound apply (LWW + drift + echo absorption) and
//! webhook HMAC verification.

mod common;

use breadboard_core::{BoardEvent, IssueType, LinkKind, Status, SyncSource};
use breadboard_server::forgejo::{RemoteComment, RemoteIssue, RemoteMilestone, RemoteUser};
use breadboard_server::{store, sync};
use chrono::{Duration, Utc};
use serde_json::json;

fn fg_issue(number: i64, title: &str, updated: chrono::DateTime<Utc>) -> RemoteIssue {
    RemoteIssue {
        number,
        title: title.into(),
        body: String::new(),
        state: "open".into(),
        labels: vec![],
        assignees: None,
        milestone: None,
        user: None,
        pull_request: None,
        head_sha: None,
        html_url: None,
        created_at: "2026-09-01T00:00:00Z".into(),
        updated_at: updated.to_rfc3339(),
    }
}

async fn sync_log_count(db: &sqlx::SqlitePool, field: &str) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM sync_log WHERE field = ?1")
        .bind(field)
        .fetch_one(db)
        .await
        .unwrap()
}

#[tokio::test]
async fn inbound_import_update_drift_and_echo() {
    let app = common::spawn().await;
    let repo = "Breadway/bread";

    // Map the repo to a project + enable sync.
    store::upsert_project_for_repo(
        &app.db,
        "BREAD",
        "bread",
        repo,
        breadboard_core::GitProvider::Forgejo,
        Some(1),
    )
    .await
    .unwrap();
    store::upsert_repo(&app.db, breadboard_core::GitProvider::Forgejo, repo, true)
        .await
        .unwrap();
    let project = store::get_project_by_repo(&app.db, breadboard_core::GitProvider::Forgejo, repo)
        .await
        .unwrap();

    // 1. First webhook: imports the issue.
    let mut fg = fg_issue(7, "OSD on wrong monitor", Utc::now());
    fg.assignees = Some(vec![user("riley", 42)]);
    fg.labels = vec![label("bug"), label("ui")];

    sync::apply_issue(
        &app.state,
        breadboard_core::GitProvider::Forgejo,
        repo,
        &fg,
        SyncSource::ForgejoWebhook,
    )
    .await
    .unwrap();

    let imported =
        store::find_issue_by_forgejo(&app.db, breadboard_core::GitProvider::Forgejo, repo, 7)
            .await
            .unwrap()
            .expect("issue imported");
    assert_eq!(imported.key, "BREAD-1");
    assert_eq!(imported.title, "OSD on wrong monitor");
    assert_eq!(imported.labels, vec!["bug", "ui"]);
    assert!(imported.assignee_id.is_some());
    assert_eq!(imported.forgejo_ref.unwrap().number, 7);

    // 2. Echo (identical values, newer ts): no-op, no new sync_log rows.
    let before_logs = sync_log_count(&app.db, "title").await;
    let mut echo = fg.clone();
    echo.updated_at = (Utc::now() + Duration::seconds(1)).to_rfc3339();
    sync::apply_issue(
        &app.state,
        breadboard_core::GitProvider::Forgejo,
        repo,
        &echo,
        SyncSource::ForgejoWebhook,
    )
    .await
    .unwrap();
    assert_eq!(sync_log_count(&app.db, "title").await, before_logs);

    // 3. Real inbound change, Forgejo newer: applied + logged.
    let mut changed = fg.clone();
    changed.title = "OSD renders on the wrong monitor".into();
    changed.state = "closed".into();
    changed.updated_at = (Utc::now() + Duration::seconds(60)).to_rfc3339();
    sync::apply_issue(
        &app.state,
        breadboard_core::GitProvider::Forgejo,
        repo,
        &changed,
        SyncSource::ForgejoWebhook,
    )
    .await
    .unwrap();
    let updated = store::get_issue_by_key(&app.db, "BREAD-1").await.unwrap();
    assert_eq!(updated.title, "OSD renders on the wrong monitor");
    assert_eq!(updated.status, Status::Done); // closed -> done
    assert_eq!(sync_log_count(&app.db, "title").await, before_logs + 1);
    assert!(sync_log_count(&app.db, "status").await >= 1);

    // 4. Stale inbound change (Forgejo OLDER than our last write): drift, no apply.
    let logs_before_drift = sync_log_count(&app.db, "title").await;
    let mut stale = fg.clone();
    stale.title = "a stale title from the past".into();
    stale.updated_at = (Utc::now() - Duration::days(5)).to_rfc3339();
    sync::apply_issue(
        &app.state,
        breadboard_core::GitProvider::Forgejo,
        repo,
        &stale,
        SyncSource::ForgejoReconcile,
    )
    .await
    .unwrap();
    let still = store::get_issue_by_key(&app.db, "BREAD-1").await.unwrap();
    assert_eq!(still.title, "OSD renders on the wrong monitor"); // unchanged
    assert_eq!(sync_log_count(&app.db, "title").await, logs_before_drift); // not logged as a change

    _ = project;
}

#[tokio::test]
async fn unmapped_repo_is_skipped() {
    let app = common::spawn().await;
    let repo = "Breadway/unmapped";
    store::upsert_repo(&app.db, breadboard_core::GitProvider::Forgejo, repo, true)
        .await
        .unwrap();
    let fg = fg_issue(1, "nope", Utc::now());
    sync::apply_issue(
        &app.state,
        breadboard_core::GitProvider::Forgejo,
        repo,
        &fg,
        SyncSource::ForgejoWebhook,
    )
    .await
    .unwrap();
    assert!(
        store::find_issue_by_forgejo(&app.db, breadboard_core::GitProvider::Forgejo, repo, 1)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn webhook_hmac_gate() {
    let app = common::spawn().await;
    let base = format!("http://{}", app.addr);
    let c = reqwest::Client::new();

    store::upsert_project_for_repo(
        &app.db,
        "BREAD",
        "bread",
        "Breadway/bread",
        breadboard_core::GitProvider::Forgejo,
        Some(1),
    )
    .await
    .unwrap();
    store::upsert_repo(
        &app.db,
        breadboard_core::GitProvider::Forgejo,
        "Breadway/bread",
        true,
    )
    .await
    .unwrap();
    let project = store::get_project_by_repo(
        &app.db,
        breadboard_core::GitProvider::Forgejo,
        "Breadway/bread",
    )
    .await
    .unwrap();
    let cycle = store::create_cycle(
        &app.db,
        &breadboard_core::dto::NewCycle {
            name: "Webhook default".into(),
            starts_on: chrono::NaiveDate::from_ymd_opt(2026, 10, 1).unwrap(),
            ends_on: chrono::NaiveDate::from_ymd_opt(2026, 10, 31).unwrap(),
            project_ids: vec![],
        },
    )
    .await
    .unwrap();
    store::update_cycle_projects(&app.db, cycle.id, &[project.id])
        .await
        .unwrap();

    let payload = json!({
        "action": "opened",
        "issue": {
            "number": 99,
            "title": "from a webhook",
            "body": "",
            "state": "open",
            "created_at": Utc::now().to_rfc3339(),
            "updated_at": Utc::now().to_rfc3339(),
        },
        "repository": { "full_name": "Breadway/bread" }
    });
    let body = serde_json::to_vec(&payload).unwrap();

    // Bad signature -> 401.
    let bad = c
        .post(format!("{base}/webhooks/forgejo"))
        .header("x-forgejo-event", "issues")
        .header("x-forgejo-signature", "deadbeef")
        .body(body.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), 401);

    // Good signature -> 200 and the issue lands.
    let ok = c
        .post(format!("{base}/webhooks/forgejo"))
        .header("x-forgejo-event", "issues")
        .header("x-forgejo-signature", common::sign(&body))
        .body(body)
        .send()
        .await
        .unwrap();
    assert_eq!(ok.status(), 200);

    let imported = store::find_issue_by_forgejo(
        &app.db,
        breadboard_core::GitProvider::Forgejo,
        "Breadway/bread",
        99,
    )
    .await
    .unwrap();
    assert_eq!(
        imported.unwrap().cycle_id,
        Some(cycle.id),
        "signed webhook import inherits its project's unique default"
    );
}

#[tokio::test]
async fn new_webhook_issues_inherit_unique_cycle_default_but_history_and_prs_do_not() {
    let app = common::spawn().await;
    let repo = "Breadway/bread";
    store::upsert_project_for_repo(
        &app.db,
        "BREAD",
        "bread",
        repo,
        breadboard_core::GitProvider::Forgejo,
        Some(1),
    )
    .await
    .unwrap();
    store::upsert_repo(&app.db, breadboard_core::GitProvider::Forgejo, repo, true)
        .await
        .unwrap();
    let project = store::get_project_by_repo(&app.db, breadboard_core::GitProvider::Forgejo, repo)
        .await
        .unwrap();
    let cycle = store::create_cycle(
        &app.db,
        &breadboard_core::dto::NewCycle {
            name: "Current".into(),
            starts_on: chrono::NaiveDate::from_ymd_opt(2026, 10, 1).unwrap(),
            ends_on: chrono::NaiveDate::from_ymd_opt(2026, 10, 31).unwrap(),
            project_ids: vec![project.id],
        },
    )
    .await
    .unwrap();
    store::update_cycle_projects(&app.db, cycle.id, &[project.id])
        .await
        .unwrap();

    let mut recent = fg_issue(301, "new external issue", Utc::now());
    recent.created_at = Utc::now().to_rfc3339();
    sync::apply_issue(
        &app.state,
        breadboard_core::GitProvider::Forgejo,
        repo,
        &recent,
        SyncSource::ForgejoWebhook,
    )
    .await
    .unwrap();
    let imported =
        store::find_issue_by_forgejo(&app.db, breadboard_core::GitProvider::Forgejo, repo, 301)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(imported.cycle_id, Some(cycle.id));

    let mut historical = fg_issue(302, "old backlog issue", Utc::now());
    historical.created_at = "2020-01-01T00:00:00Z".into();
    sync::apply_issue(
        &app.state,
        breadboard_core::GitProvider::Forgejo,
        repo,
        &historical,
        SyncSource::ForgejoReconcile,
    )
    .await
    .unwrap();
    let historical =
        store::find_issue_by_forgejo(&app.db, breadboard_core::GitProvider::Forgejo, repo, 302)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(historical.cycle_id, None);

    let mut pr = fg_issue(303, "pull request", Utc::now());
    pr.created_at = Utc::now().to_rfc3339();
    pr.pull_request = Some(breadboard_server::forgejo::RemotePullRequestStub { merged: false });
    sync::apply_issue(
        &app.state,
        breadboard_core::GitProvider::Forgejo,
        repo,
        &pr,
        SyncSource::ForgejoWebhook,
    )
    .await
    .unwrap();
    let pr =
        store::find_issue_by_forgejo(&app.db, breadboard_core::GitProvider::Forgejo, repo, 303)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(pr.cycle_id, None);

    let second = store::create_cycle(
        &app.db,
        &breadboard_core::dto::NewCycle {
            name: "Also current".into(),
            starts_on: chrono::NaiveDate::from_ymd_opt(2026, 11, 1).unwrap(),
            ends_on: chrono::NaiveDate::from_ymd_opt(2026, 11, 30).unwrap(),
            project_ids: vec![project.id],
        },
    )
    .await
    .unwrap();
    store::update_cycle_projects(&app.db, second.id, &[project.id])
        .await
        .unwrap();
    let second_id = second.id;
    let mut conflict = fg_issue(304, "ambiguous defaults", Utc::now());
    conflict.created_at = Utc::now().to_rfc3339();
    sync::apply_issue(
        &app.state,
        breadboard_core::GitProvider::Forgejo,
        repo,
        &conflict,
        SyncSource::ForgejoWebhook,
    )
    .await
    .unwrap();
    let imported =
        store::find_issue_by_forgejo(&app.db, breadboard_core::GitProvider::Forgejo, repo, 304)
            .await
            .unwrap()
            .unwrap();
    assert_ne!(imported.cycle_id, Some(second_id));
    assert_eq!(imported.cycle_id, None);
}

#[tokio::test]
async fn reconcile_new_external_issues_inherit_project_cycle_default() {
    let app = common::spawn().await;
    let repo = "Breadway/bread";
    store::upsert_project_for_repo(
        &app.db,
        "BREAD",
        "bread",
        repo,
        breadboard_core::GitProvider::Forgejo,
        Some(1),
    )
    .await
    .unwrap();
    store::upsert_repo(&app.db, breadboard_core::GitProvider::Forgejo, repo, true)
        .await
        .unwrap();
    let project = store::get_project_by_repo(&app.db, breadboard_core::GitProvider::Forgejo, repo)
        .await
        .unwrap();
    let cycle = store::create_cycle(
        &app.db,
        &breadboard_core::dto::NewCycle {
            name: "Reconcile default".into(),
            starts_on: chrono::NaiveDate::from_ymd_opt(2026, 10, 1).unwrap(),
            ends_on: chrono::NaiveDate::from_ymd_opt(2026, 10, 31).unwrap(),
            project_ids: vec![],
        },
    )
    .await
    .unwrap();
    store::update_cycle_projects(&app.db, cycle.id, &[project.id])
        .await
        .unwrap();

    let mut external = fg_issue(401, "reconcile import", Utc::now());
    external.created_at = Utc::now().to_rfc3339();
    sync::apply_issue(
        &app.state,
        breadboard_core::GitProvider::Forgejo,
        repo,
        &external,
        SyncSource::ForgejoReconcile,
    )
    .await
    .unwrap();
    let imported =
        store::find_issue_by_forgejo(&app.db, breadboard_core::GitProvider::Forgejo, repo, 401)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(imported.cycle_id, Some(cycle.id));
}

#[tokio::test]
async fn pr_import_and_milestone_sync() {
    let app = common::spawn().await;
    let repo = "Breadway/bread";
    store::upsert_project_for_repo(
        &app.db,
        "BREAD",
        "bread",
        repo,
        breadboard_core::GitProvider::Forgejo,
        Some(1),
    )
    .await
    .unwrap();
    store::upsert_repo(&app.db, breadboard_core::GitProvider::Forgejo, repo, true)
        .await
        .unwrap();

    // A PR (is_pr via pull_request field) with a milestone.
    let mut pr = fg_issue(12, "add the sync engine", Utc::now());
    pr.pull_request = Some(breadboard_server::forgejo::RemotePullRequestStub { merged: false });
    pr.milestone = Some(RemoteMilestone {
        title: "v1.0".into(),
    });
    sync::apply_issue(
        &app.state,
        breadboard_core::GitProvider::Forgejo,
        repo,
        &pr,
        SyncSource::ForgejoWebhook,
    )
    .await
    .unwrap();

    let imported =
        store::find_issue_by_forgejo(&app.db, breadboard_core::GitProvider::Forgejo, repo, 12)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(imported.issue_type, IssueType::Pr);
    assert_eq!(imported.milestone.as_deref(), Some("v1.0"));

    // Milestone change flows in.
    let mut pr2 = pr.clone();
    pr2.milestone = Some(RemoteMilestone {
        title: "v1.1".into(),
    });
    pr2.updated_at = (Utc::now() + Duration::seconds(30)).to_rfc3339();
    sync::apply_issue(
        &app.state,
        breadboard_core::GitProvider::Forgejo,
        repo,
        &pr2,
        SyncSource::ForgejoReconcile,
    )
    .await
    .unwrap();
    let again = store::get_issue_by_key(&app.db, "BREAD-1").await.unwrap();
    assert_eq!(again.milestone.as_deref(), Some("v1.1"));
    assert!(sync_log_count(&app.db, "milestone").await >= 1);
}

#[tokio::test]
async fn breadboard_comment_absorbs_its_own_echo() {
    let app = common::spawn().await;
    let repo = "Breadway/bread";
    store::upsert_project_for_repo(
        &app.db,
        "BREAD",
        "bread",
        repo,
        breadboard_core::GitProvider::Forgejo,
        Some(1),
    )
    .await
    .unwrap();
    store::upsert_repo(&app.db, breadboard_core::GitProvider::Forgejo, repo, true)
        .await
        .unwrap();
    let fg = fg_issue(3, "issue with comments", Utc::now());
    sync::apply_issue(
        &app.state,
        breadboard_core::GitProvider::Forgejo,
        repo,
        &fg,
        SyncSource::ForgejoWebhook,
    )
    .await
    .unwrap();
    let issue = store::get_issue_by_key(&app.db, "BREAD-1").await.unwrap();

    // breadboard-authored comment (no external_id; Forgejo not configured in tests).
    let local = store::create_comment(&app.db, issue.id, None, "looks good to me")
        .await
        .unwrap();
    assert!(local.external_id.is_none());

    // The webhook echo of that same comment arrives.
    let echo = RemoteComment {
        id: 555,
        body: "looks good to me".into(),
        user: None,
        created_at: Utc::now().to_rfc3339(),
        updated_at: Utc::now().to_rfc3339(),
    };
    sync::apply_comment(
        &app.state,
        breadboard_core::GitProvider::Forgejo,
        repo,
        3,
        &echo,
    )
    .await
    .unwrap();

    let comments = store::list_comments(&app.db, issue.id).await.unwrap();
    assert_eq!(comments.len(), 1, "echo claimed the local comment, no dup");
    assert_eq!(comments[0].external_id, Some(555));
}

/// The non-race half of direction 1: writeback has already recorded the
/// external_id by the time Forgejo echoes the comment back. The echo must
/// update in place (no duplicate) and must not re-attribute the comment to
/// the webhook's author.
#[tokio::test]
async fn breadboard_comment_echo_after_writeback_recorded() {
    let app = common::spawn().await;
    let repo = "Breadway/bread";
    store::upsert_project_for_repo(
        &app.db,
        "BREAD",
        "bread",
        repo,
        breadboard_core::GitProvider::Forgejo,
        Some(1),
    )
    .await
    .unwrap();
    store::upsert_repo(&app.db, breadboard_core::GitProvider::Forgejo, repo, true)
        .await
        .unwrap();
    sync::apply_issue(
        &app.state,
        breadboard_core::GitProvider::Forgejo,
        repo,
        &fg_issue(3, "issue with comments", Utc::now()),
        SyncSource::ForgejoWebhook,
    )
    .await
    .unwrap();
    let issue = store::get_issue_by_key(&app.db, "BREAD-1").await.unwrap();

    // Local comment by breadboard user 1, then writeback records its Forgejo id.
    let local = store::create_comment(&app.db, issue.id, Some(1), "ship it")
        .await
        .unwrap();
    store::set_comment_external_id(&app.db, local.id, 900)
        .await
        .unwrap();

    // Forgejo echoes it back, attributed to the service account (user 7).
    let echo = RemoteComment {
        id: 900,
        body: "ship it".into(),
        user: Some(user("breadboard-bot", 7)),
        created_at: Utc::now().to_rfc3339(),
        updated_at: (Utc::now() + Duration::seconds(1)).to_rfc3339(),
    };
    sync::apply_comment(
        &app.state,
        breadboard_core::GitProvider::Forgejo,
        repo,
        3,
        &echo,
    )
    .await
    .unwrap();

    let comments = store::list_comments(&app.db, issue.id).await.unwrap();
    assert_eq!(comments.len(), 1, "echo updated in place, no dup");
    assert_eq!(comments[0].external_id, Some(900));
    assert_eq!(
        comments[0].author_id,
        Some(1),
        "author stays the breadboard user"
    );
}

/// Direction 2: a comment that originates in Forgejo is imported exactly once
/// and repeated webhooks for the same comment id are idempotent.
#[tokio::test]
async fn forgejo_origin_comment_imported_once() {
    let app = common::spawn().await;
    let repo = "Breadway/bread";
    store::upsert_project_for_repo(
        &app.db,
        "BREAD",
        "bread",
        repo,
        breadboard_core::GitProvider::Forgejo,
        Some(1),
    )
    .await
    .unwrap();
    store::upsert_repo(&app.db, breadboard_core::GitProvider::Forgejo, repo, true)
        .await
        .unwrap();
    sync::apply_issue(
        &app.state,
        breadboard_core::GitProvider::Forgejo,
        repo,
        &fg_issue(4, "forgejo side chat", Utc::now()),
        SyncSource::ForgejoWebhook,
    )
    .await
    .unwrap();
    let issue = store::get_issue_by_key(&app.db, "BREAD-1").await.unwrap();

    let fg_comment = RemoteComment {
        id: 1234,
        body: "found it in the logs".into(),
        user: Some(user("otherdev", 88)),
        created_at: Utc::now().to_rfc3339(),
        updated_at: Utc::now().to_rfc3339(),
    };
    sync::apply_comment(
        &app.state,
        breadboard_core::GitProvider::Forgejo,
        repo,
        4,
        &fg_comment,
    )
    .await
    .unwrap();
    // Redelivery (Forgejo retry, or a reconcile-style re-apply): still one row.
    sync::apply_comment(
        &app.state,
        breadboard_core::GitProvider::Forgejo,
        repo,
        4,
        &fg_comment,
    )
    .await
    .unwrap();

    let comments = store::list_comments(&app.db, issue.id).await.unwrap();
    assert_eq!(comments.len(), 1);
    assert_eq!(comments[0].external_id, Some(1234));
    assert!(
        comments[0].author_id.is_some(),
        "attributed to the Forgejo author"
    );
}

/// The edit case: an edited Forgejo comment (same id, new body) updates the
/// existing row rather than creating a second one.
#[tokio::test]
async fn forgejo_comment_edit_updates_in_place() {
    let app = common::spawn().await;
    let repo = "Breadway/bread";
    store::upsert_project_for_repo(
        &app.db,
        "BREAD",
        "bread",
        repo,
        breadboard_core::GitProvider::Forgejo,
        Some(1),
    )
    .await
    .unwrap();
    store::upsert_repo(&app.db, breadboard_core::GitProvider::Forgejo, repo, true)
        .await
        .unwrap();
    sync::apply_issue(
        &app.state,
        breadboard_core::GitProvider::Forgejo,
        repo,
        &fg_issue(5, "edited comment", Utc::now()),
        SyncSource::ForgejoWebhook,
    )
    .await
    .unwrap();
    let issue = store::get_issue_by_key(&app.db, "BREAD-1").await.unwrap();

    let mut c = RemoteComment {
        id: 42,
        body: "frist".into(),
        user: Some(user("typo", 5)),
        created_at: Utc::now().to_rfc3339(),
        updated_at: Utc::now().to_rfc3339(),
    };
    sync::apply_comment(
        &app.state,
        breadboard_core::GitProvider::Forgejo,
        repo,
        5,
        &c,
    )
    .await
    .unwrap();

    c.body = "first".into();
    c.updated_at = (Utc::now() + Duration::seconds(30)).to_rfc3339();
    sync::apply_comment(
        &app.state,
        breadboard_core::GitProvider::Forgejo,
        repo,
        5,
        &c,
    )
    .await
    .unwrap();

    let comments = store::list_comments(&app.db, issue.id).await.unwrap();
    assert_eq!(comments.len(), 1, "edit updates in place");
    assert_eq!(comments[0].body, "first");
    assert_eq!(comments[0].external_id, Some(42));
}

#[test]
fn status_boundary_mapping() {
    // open keeps a fine-grained status; closed forces done; reopen -> todo.
    assert_eq!(sync::map_status(false, Status::Doing), Status::Doing);
    assert_eq!(sync::map_status(true, Status::Doing), Status::Done);
    assert_eq!(sync::map_status(false, Status::Done), Status::Todo);
    assert_eq!(sync::map_status(true, Status::Done), Status::Done);
}

/// Every `SyncDrift` sitting in the broadcast channel, as
/// `(field, winner, breadboard_value, forgejo_value)`.
fn drain_drift(
    rx: &mut tokio::sync::broadcast::Receiver<breadboard_server::bus::Published>,
) -> Vec<(String, String, String, String)> {
    let mut out = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        if let BoardEvent::SyncDrift {
            field,
            winner,
            breadboard_value,
            forgejo_value,
            ..
        } = ev.event
        {
            out.push((field, winner, breadboard_value, forgejo_value));
        }
    }
    out
}

#[tokio::test]
async fn reconcile_drift_signals_a_missed_webhook() {
    let app = common::spawn().await;
    let repo = "Breadway/bread";
    store::upsert_project_for_repo(
        &app.db,
        "BREAD",
        "bread",
        repo,
        breadboard_core::GitProvider::Forgejo,
        Some(1),
    )
    .await
    .unwrap();
    store::upsert_repo(&app.db, breadboard_core::GitProvider::Forgejo, repo, true)
        .await
        .unwrap();

    // Import via the webhook fast path.
    let fg = fg_issue(7, "OSD on wrong monitor", Utc::now());
    sync::apply_issue(
        &app.state,
        breadboard_core::GitProvider::Forgejo,
        repo,
        &fg,
        SyncSource::ForgejoWebhook,
    )
    .await
    .unwrap();

    let mut rx = app.state.bus.subscribe();

    // 1. A webhook was missed: Forgejo changed the title and is the newer side.
    //    Reconcile applies it AND emits drift (winner: forgejo).
    let mut changed = fg.clone();
    changed.title = "OSD renders on the wrong monitor".into();
    changed.updated_at = (Utc::now() + Duration::seconds(60)).to_rfc3339();
    sync::apply_issue(
        &app.state,
        breadboard_core::GitProvider::Forgejo,
        repo,
        &changed,
        SyncSource::ForgejoReconcile,
    )
    .await
    .unwrap();

    assert_eq!(
        drain_drift(&mut rx),
        vec![(
            "title".to_string(),
            "forgejo".to_string(),
            "OSD on wrong monitor".to_string(),
            "OSD renders on the wrong monitor".to_string(),
        )],
        "reconcile applies the missed change and emits one drift event"
    );
    assert_eq!(
        store::get_issue_by_key(&app.db, "BREAD-1")
            .await
            .unwrap()
            .title,
        "OSD renders on the wrong monitor"
    );

    // 2. Drift the other way: a stale Forgejo value seen during reconcile.
    //    breadboard wins (no apply), but the divergence is still signalled.
    let mut stale = fg.clone();
    stale.title = "a title from the past".into();
    stale.updated_at = (Utc::now() - Duration::days(5)).to_rfc3339();
    sync::apply_issue(
        &app.state,
        breadboard_core::GitProvider::Forgejo,
        repo,
        &stale,
        SyncSource::ForgejoReconcile,
    )
    .await
    .unwrap();

    let drift = drain_drift(&mut rx);
    assert_eq!(drift.len(), 1);
    assert_eq!(drift[0].0, "title");
    assert_eq!(drift[0].1, "breadboard");
    assert_eq!(
        store::get_issue_by_key(&app.db, "BREAD-1")
            .await
            .unwrap()
            .title,
        "OSD renders on the wrong monitor",
        "breadboard's value is kept"
    );

    // 3. The webhook fast path now also signals divergence: an out-of-order
    //    (stale) webhook is still visible as drift with breadboard winning.
    let mut ooo = fg.clone();
    ooo.title = "another stale title".into();
    ooo.updated_at = (Utc::now() - Duration::days(3)).to_rfc3339();
    sync::apply_issue(
        &app.state,
        breadboard_core::GitProvider::Forgejo,
        repo,
        &ooo,
        SyncSource::ForgejoWebhook,
    )
    .await
    .unwrap();
    let drift = drain_drift(&mut rx);
    assert_eq!(drift.len(), 1);
    assert_eq!(drift[0].0, "title");
    assert_eq!(drift[0].1, "breadboard");
    assert_eq!(drift[0].3, "another stale title");
    assert_eq!(
        store::get_issue_by_key(&app.db, "BREAD-1")
            .await
            .unwrap()
            .title,
        "OSD renders on the wrong monitor",
        "stale webhook does not overwrite the newer local title"
    );
}

#[tokio::test]
async fn webhook_conflict_emits_drift_for_both_winners() {
    let app = common::spawn().await;
    let repo = "Breadway/bread";
    store::upsert_project_for_repo(
        &app.db,
        "BREAD",
        "bread",
        repo,
        breadboard_core::GitProvider::Forgejo,
        Some(1),
    )
    .await
    .unwrap();
    store::upsert_repo(&app.db, breadboard_core::GitProvider::Forgejo, repo, true)
        .await
        .unwrap();

    let mut fg = fg_issue(12, "local title", Utc::now());
    sync::apply_issue(
        &app.state,
        breadboard_core::GitProvider::Forgejo,
        repo,
        &fg,
        SyncSource::ForgejoWebhook,
    )
    .await
    .unwrap();
    let mut rx = app.state.bus.subscribe();

    // Local side is newer: the stale webhook is dropped but the differing
    // value is visible as drift instead of silently ignored.
    let mut stale = fg.clone();
    stale.title = "stale title".into();
    stale.updated_at = (Utc::now() - Duration::days(1)).to_rfc3339();
    sync::apply_issue(
        &app.state,
        breadboard_core::GitProvider::Forgejo,
        repo,
        &stale,
        SyncSource::ForgejoWebhook,
    )
    .await
    .unwrap();
    assert_eq!(
        drain_drift(&mut rx),
        vec![(
            "title".to_string(),
            "breadboard".to_string(),
            "local title".to_string(),
            "stale title".to_string(),
        )]
    );
    assert_eq!(
        store::get_issue_by_key(&app.db, "BREAD-1")
            .await
            .unwrap()
            .title,
        "local title"
    );

    // Forgejo side is newer: drift records the overwritten local value before
    // applying the new title, so a concurrent local edit remains recoverable.
    fg.title = "remote title".into();
    fg.updated_at = (Utc::now() + Duration::seconds(60)).to_rfc3339();
    sync::apply_issue(
        &app.state,
        breadboard_core::GitProvider::Forgejo,
        repo,
        &fg,
        SyncSource::ForgejoWebhook,
    )
    .await
    .unwrap();
    assert_eq!(
        drain_drift(&mut rx),
        vec![(
            "title".to_string(),
            "forgejo".to_string(),
            "local title".to_string(),
            "remote title".to_string(),
        )]
    );
    assert_eq!(
        store::get_issue_by_key(&app.db, "BREAD-1")
            .await
            .unwrap()
            .title,
        "remote title"
    );
}

// --- PR close/merge target cascade regression tests ---

fn pr_issue(
    number: i64,
    title: &str,
    closed: bool,
    merged: bool,
    body: &str,
    updated: chrono::DateTime<Utc>,
) -> RemoteIssue {
    RemoteIssue {
        number,
        title: title.into(),
        body: body.into(),
        state: if closed {
            "closed".into()
        } else {
            "open".into()
        },
        labels: vec![],
        assignees: None,
        milestone: None,
        user: None,
        pull_request: Some(breadboard_server::forgejo::RemotePullRequestStub { merged }),
        head_sha: None,
        html_url: None,
        created_at: "2026-09-01T00:00:00Z".into(),
        updated_at: updated.to_rfc3339(),
    }
}

async fn ensure_repo_and_project(app: &common::TestApp, repo: &str, key: &str) {
    store::upsert_project_for_repo(
        &app.db,
        key,
        "test",
        repo,
        breadboard_core::GitProvider::Forgejo,
        Some(1),
    )
    .await
    .unwrap();
    store::upsert_repo(&app.db, breadboard_core::GitProvider::Forgejo, repo, true)
        .await
        .unwrap();
}

/// Import a non-PR issue via the sync path to allocate a deterministic breadboard key
/// (first issue in a fresh project is KEY-1).
async fn import_target_issue(
    app: &common::TestApp,
    repo: &str,
    number: i64,
    title: &str,
    labels: &[&str],
) -> breadboard_core::Issue {
    let mut fg = fg_issue(number, title, Utc::now());
    fg.labels = labels.iter().map(|n| label(n)).collect();
    sync::apply_issue(
        &app.state,
        breadboard_core::GitProvider::Forgejo,
        repo,
        &fg,
        SyncSource::ForgejoWebhook,
    )
    .await
    .unwrap();
    // The first issue for this project will be <KEY>-1.
    // We don't know the project key here; caller passes it or we fetch.
    // For these tests we always use a fresh project per test so first target is KEY-1.
    // Return by looking up the just-imported number.
    store::find_issue_by_forgejo(&app.db, breadboard_core::GitProvider::Forgejo, repo, number)
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn closed_unmerged_pr_does_not_mark_targets_done() {
    let app = common::spawn().await;
    let repo = "Breadway/test";
    ensure_repo_and_project(&app, repo, "TST").await;

    // Create target first so it gets TST-1.
    let target = import_target_issue(&app, repo, 100, "needs verification", &[]).await;
    assert_eq!(target.key, "TST-1");

    // Closed-unmerged PR referencing it.
    let pr = pr_issue(
        10,
        "reject the thing",
        true,
        false,
        "Closes TST-1",
        Utc::now(),
    );
    sync::apply_issue(
        &app.state,
        breadboard_core::GitProvider::Forgejo,
        repo,
        &pr,
        SyncSource::ForgejoWebhook,
    )
    .await
    .unwrap();

    let t = store::get_issue_by_key(&app.db, "TST-1").await.unwrap();
    assert_ne!(
        t.status,
        Status::Done,
        "closed-unmerged must not cascade done"
    );
}

#[tokio::test]
async fn merged_pr_marks_targets_done() {
    let app = common::spawn().await;
    let repo = "Breadway/test";
    ensure_repo_and_project(&app, repo, "TST").await;

    let target = import_target_issue(&app, repo, 101, "landed work", &[]).await;
    assert_eq!(target.key, "TST-1");

    let pr = pr_issue(11, "land it", true, true, "Closes TST-1", Utc::now());
    sync::apply_issue(
        &app.state,
        breadboard_core::GitProvider::Forgejo,
        repo,
        &pr,
        SyncSource::ForgejoWebhook,
    )
    .await
    .unwrap();

    let t = store::get_issue_by_key(&app.db, "TST-1").await.unwrap();
    assert_eq!(t.status, Status::Done, "merged PR should cascade done");
}

#[tokio::test]
async fn merged_pr_with_verify_before_done_label_goes_to_review() {
    let app = common::spawn().await;
    let repo = "Breadway/test";
    ensure_repo_and_project(&app, repo, "TST").await;

    let target = import_target_issue(
        &app,
        repo,
        102,
        "needs live verify",
        &["verify-before-done"],
    )
    .await;
    assert_eq!(target.key, "TST-1");

    let pr = pr_issue(
        12,
        "land verified later",
        true,
        true,
        "Closes TST-1",
        Utc::now(),
    );
    sync::apply_issue(
        &app.state,
        breadboard_core::GitProvider::Forgejo,
        repo,
        &pr,
        SyncSource::ForgejoWebhook,
    )
    .await
    .unwrap();

    let t = store::get_issue_by_key(&app.db, "TST-1").await.unwrap();
    assert_eq!(
        t.status,
        Status::Review,
        "verify-before-done forces review on merge"
    );

    // Verification passed later: an explicit move to done must stick even
    // though the merged PR and the label are unchanged and keep syncing.
    store::update_issue(
        &app.db,
        "TST-1",
        &breadboard_core::dto::IssuePatch {
            status: Some(Status::Done),
            ..Default::default()
        },
        None,
        SyncSource::Breadboard,
    )
    .await
    .unwrap();
    sync::apply_issue(
        &app.state,
        breadboard_core::GitProvider::Forgejo,
        repo,
        &pr,
        SyncSource::ForgejoWebhook,
    )
    .await
    .unwrap();

    let t = store::get_issue_by_key(&app.db, "TST-1").await.unwrap();
    assert_eq!(
        t.status,
        Status::Done,
        "a verified done is not dragged back to review by later syncs"
    );
}

#[tokio::test]
async fn merged_pr_with_outstanding_review_is_held_in_review() {
    let app = common::spawn().await;
    let repo = "Breadway/test";
    ensure_repo_and_project(&app, repo, "TST").await;

    let target = import_target_issue(&app, repo, 104, "review gate", &[]).await;
    assert_eq!(target.key, "TST-1");

    // A reviewer is still on the hook when the PR merges.
    let now = Utc::now().to_rfc3339();
    sqlx::query(
        "INSERT INTO review_requests
            (issue_id, pr_number, pr_repo, requested_by, reviewer, reviewer_kind,
             state, requested_at, updated_at)
         VALUES (?1, 104, 'Breadway/test', (SELECT id FROM users WHERE login = 'tester'),
             'tester', 'human', 'requested', ?2, ?2)",
    )
    .bind(target.id)
    .bind(&now)
    .execute(&app.db)
    .await
    .unwrap();

    let pr = pr_issue(
        14,
        "land with review open",
        true,
        true,
        "Closes TST-1",
        Utc::now(),
    );
    sync::apply_issue(
        &app.state,
        breadboard_core::GitProvider::Forgejo,
        repo,
        &pr,
        SyncSource::ForgejoWebhook,
    )
    .await
    .unwrap();

    let t = store::get_issue_by_key(&app.db, "TST-1").await.unwrap();
    assert_eq!(
        t.status,
        Status::Review,
        "an outstanding review keeps a merged PR in review"
    );

    // Approving clears the gate; the explicit completion then sticks.
    sqlx::query("UPDATE review_requests SET state = 'approved' WHERE issue_id = ?1")
        .bind(target.id)
        .execute(&app.db)
        .await
        .unwrap();
    store::update_issue(
        &app.db,
        "TST-1",
        &breadboard_core::dto::IssuePatch {
            status: Some(Status::Done),
            ..Default::default()
        },
        None,
        SyncSource::Breadboard,
    )
    .await
    .unwrap();
    let t = store::get_issue_by_key(&app.db, "TST-1").await.unwrap();
    assert_eq!(t.status, Status::Done);
}

#[tokio::test]
async fn reopen_pr_does_not_cascade_done() {
    let app = common::spawn().await;
    let repo = "Breadway/test";
    ensure_repo_and_project(&app, repo, "TST").await;

    let target = import_target_issue(&app, repo, 103, "reopen test", &[]).await;
    assert_eq!(target.key, "TST-1");

    // Merge first.
    let pr_done = pr_issue(13, "temp merge", true, true, "Closes TST-1", Utc::now());
    sync::apply_issue(
        &app.state,
        breadboard_core::GitProvider::Forgejo,
        repo,
        &pr_done,
        SyncSource::ForgejoWebhook,
    )
    .await
    .unwrap();
    let t = store::get_issue_by_key(&app.db, "TST-1").await.unwrap();
    assert_eq!(t.status, Status::Done);

    // Reopen the PR (still references the target).
    let pr_open = pr_issue(
        13,
        "temp merge",
        false,
        false,
        "Closes TST-1",
        Utc::now() + Duration::seconds(2),
    );
    sync::apply_issue(
        &app.state,
        breadboard_core::GitProvider::Forgejo,
        repo,
        &pr_open,
        SyncSource::ForgejoWebhook,
    )
    .await
    .unwrap();

    let t2 = store::get_issue_by_key(&app.db, "TST-1").await.unwrap();
    // Reopen of PR must not touch the target status (remains done until explicit move).
    assert_eq!(t2.status, Status::Done);
}

/// A new plain issue imported by reconcile used to fail with SQLITE_BUSY
/// ("database is locked") under a concurrent writer: `import_issue` read the
/// cycle defaults before its first write, and a deferred WAL transaction cannot
/// upgrade its snapshot. Holding the write lock while the import runs proves it
/// now waits for the writer instead of failing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reconcile_import_waits_for_a_busy_writer() {
    let app = common::spawn().await;
    let repo = "Breadway/test";
    ensure_repo_and_project(&app, repo, "TST").await;

    let mut fg = fg_issue(500, "imported under contention", Utc::now());
    fg.created_at = Utc::now().to_rfc3339();

    let holder = app.db.begin_with("BEGIN IMMEDIATE").await.unwrap();
    let state = app.state.clone();
    let import = tokio::spawn(async move {
        sync::apply_issue(
            &state,
            breadboard_core::GitProvider::Forgejo,
            repo,
            &fg,
            SyncSource::ForgejoReconcile,
        )
        .await
    });
    // Let the import reach its first write while the lock is held.
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    drop(holder);

    let result = tokio::time::timeout(std::time::Duration::from_secs(10), import)
        .await
        .expect("import waited out the busy writer")
        .expect("import task did not panic");
    assert!(
        result.is_ok(),
        "reconcile import failed under contention: {result:?}"
    );
    let imported =
        store::find_issue_by_forgejo(&app.db, breadboard_core::GitProvider::Forgejo, repo, 500)
            .await
            .unwrap()
            .expect("issue imported despite the busy writer");
    assert_eq!(imported.title, "imported under contention");
}

/// A PR can arrive before the issue it closes. Unchanged reconcile passes used
/// to skip `sync_pr_closes` entirely, so the reverse `closed-by` link and the
/// closing cascade stayed missing until some field changed on the PR. The heal
/// pass must restore both without touching unrelated fields.
#[tokio::test]
async fn reconcile_heals_closing_links_when_target_arrives_after_pr() {
    let app = common::spawn().await;
    let repo = "Breadway/test";
    ensure_repo_and_project(&app, repo, "TST").await;

    // Arrival order 1: merged PR referencing a target breadboard has not seen.
    let pr = pr_issue(600, "land it", true, true, "Closes #501", Utc::now());
    sync::apply_issue(
        &app.state,
        breadboard_core::GitProvider::Forgejo,
        repo,
        &pr,
        SyncSource::ForgejoWebhook,
    )
    .await
    .unwrap();
    let pr_card =
        store::find_issue_by_forgejo(&app.db, breadboard_core::GitProvider::Forgejo, repo, 600)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(pr_card.issue_type, IssueType::Pr);

    // Arrival order 2: the missing target is imported afterwards.
    let target_fg = fg_issue(501, "the missing target", Utc::now());
    sync::apply_issue(
        &app.state,
        breadboard_core::GitProvider::Forgejo,
        repo,
        &target_fg,
        SyncSource::ForgejoWebhook,
    )
    .await
    .unwrap();
    let target =
        store::find_issue_by_forgejo(&app.db, breadboard_core::GitProvider::Forgejo, repo, 501)
            .await
            .unwrap()
            .unwrap();
    assert!(
        target.links.is_empty(),
        "no closing link exists while the target is the newer arrival"
    );

    // Nothing changed on the PR; a reconcile pass must still heal the links
    // and the merged closing cascade idempotently.
    sync::apply_issue(
        &app.state,
        breadboard_core::GitProvider::Forgejo,
        repo,
        &pr,
        SyncSource::ForgejoReconcile,
    )
    .await
    .unwrap();
    sync::apply_issue(
        &app.state,
        breadboard_core::GitProvider::Forgejo,
        repo,
        &pr,
        SyncSource::ForgejoReconcile,
    )
    .await
    .unwrap();

    let target =
        store::find_issue_by_forgejo(&app.db, breadboard_core::GitProvider::Forgejo, repo, 501)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(
        target.status,
        Status::Done,
        "merged PR completes the target"
    );
    assert!(target
        .links
        .iter()
        .any(|l| l.kind == LinkKind::ClosedBy && l.target_id == pr_card.id));
    let pr_card = store::get_issue_by_key(&app.db, &pr_card.key)
        .await
        .unwrap();
    assert!(pr_card
        .links
        .iter()
        .any(|l| l.kind == LinkKind::Closes && l.target_id == target.id));
}

/// Under a busy writer, the closing transition must apply its two links and
/// the status move together rather than leaving a linked but unclosed card.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn contended_closing_transition_links_and_status_land_together() {
    let app = common::spawn().await;
    let repo = "Breadway/test";
    ensure_repo_and_project(&app, repo, "TST").await;

    let target = import_target_issue(&app, repo, 700, "close atomically", &[]).await;
    let pr = pr_issue(701, "closing pr", true, true, "no refs", Utc::now());
    sync::apply_issue(
        &app.state,
        breadboard_core::GitProvider::Forgejo,
        repo,
        &pr,
        SyncSource::ForgejoWebhook,
    )
    .await
    .unwrap();
    let pr_card =
        store::find_issue_by_forgejo(&app.db, breadboard_core::GitProvider::Forgejo, repo, 701)
            .await
            .unwrap()
            .unwrap();
    assert_ne!(target.status, Status::Done);

    let holder = app.db.begin_with("BEGIN IMMEDIATE").await.unwrap();
    let db = app.db.clone();
    let (pr_id, target_id) = (pr_card.id, target.id);
    let task = tokio::spawn(async move {
        store::sync_pr_close_target(
            &db,
            pr_id,
            target_id,
            Some(Status::Done),
            SyncSource::ForgejoReconcile,
        )
        .await
    });
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    drop(holder);

    let updated = tokio::time::timeout(std::time::Duration::from_secs(10), task)
        .await
        .expect("closing transition waited out the busy writer")
        .expect("task did not panic")
        .expect("closing transition succeeded")
        .expect("a status change was applied");
    assert_eq!(updated.status, Status::Done);

    let target = store::get_issue_by_key(&app.db, &target.key).await.unwrap();
    assert_eq!(target.status, Status::Done);
    assert!(
        target
            .links
            .iter()
            .any(|l| l.kind == LinkKind::ClosedBy && l.target_id == pr_id),
        "the closed-by link is present with the status change"
    );
    let pr_card = store::get_issue_by_key(&app.db, &pr_card.key)
        .await
        .unwrap();
    assert!(
        pr_card
            .links
            .iter()
            .any(|l| l.kind == LinkKind::Closes && l.target_id == target_id),
        "the closes link is present with the status change"
    );
}

/// A merged PR completes the target; a later abandoned (closed-unmerged) PR
/// that also references it must not revert the accepted completion to review.
#[tokio::test]
async fn abandoned_pr_does_not_revert_done_completed_by_merged_pr() {
    let app = common::spawn().await;
    let repo = "Breadway/test";
    ensure_repo_and_project(&app, repo, "TST").await;

    let target = import_target_issue(&app, repo, 900, "completed by a merged PR", &[]).await;
    assert_eq!(target.key, "TST-1");

    // PR A is merged and completes TST-1.
    let merged = pr_issue(
        910,
        "the accepted fix",
        true,
        true,
        "Closes TST-1",
        Utc::now(),
    );
    sync::apply_issue(
        &app.state,
        breadboard_core::GitProvider::Forgejo,
        repo,
        &merged,
        SyncSource::ForgejoWebhook,
    )
    .await
    .unwrap();
    assert_eq!(
        store::get_issue_by_key(&app.db, "TST-1")
            .await
            .unwrap()
            .status,
        Status::Done
    );

    // PR B is abandoned and closed unmerged later, also referencing TST-1.
    let abandoned = pr_issue(
        911,
        "the rejected attempt",
        true,
        false,
        "Closes TST-1",
        Utc::now() + Duration::seconds(5),
    );
    sync::apply_issue(
        &app.state,
        breadboard_core::GitProvider::Forgejo,
        repo,
        &abandoned,
        SyncSource::ForgejoWebhook,
    )
    .await
    .unwrap();

    let after = store::get_issue_by_key(&app.db, "TST-1").await.unwrap();
    assert_eq!(
        after.status,
        Status::Done,
        "an abandoned PR must not revert work completed by a merged PR"
    );
    let pr_b =
        store::find_issue_by_forgejo(&app.db, breadboard_core::GitProvider::Forgejo, repo, 911)
            .await
            .unwrap()
            .unwrap();
    assert!(
        after
            .links
            .iter()
            .any(|l| l.kind == LinkKind::ClosedBy && l.target_id == pr_b.id),
        "the abandoned PR still records its closing link"
    );

    // A later title change on the abandoned PR must not revert it either.
    let mut retitled = abandoned.clone();
    retitled.title = "rejected attempt (retitled)".into();
    retitled.updated_at = (Utc::now() + Duration::seconds(10)).to_rfc3339();
    sync::apply_issue(
        &app.state,
        breadboard_core::GitProvider::Forgejo,
        repo,
        &retitled,
        SyncSource::ForgejoReconcile,
    )
    .await
    .unwrap();
    assert_eq!(
        store::get_issue_by_key(&app.db, "TST-1")
            .await
            .unwrap()
            .status,
        Status::Done
    );
}

/// The same rule without a merged PR: an abandoned PR never changes a target
/// that a human moved to done.
#[tokio::test]
async fn abandoned_pr_does_not_revert_a_manually_done_target() {
    let app = common::spawn().await;
    let repo = "Breadway/test";
    ensure_repo_and_project(&app, repo, "TST").await;

    let target = import_target_issue(&app, repo, 920, "manually completed", &[]).await;
    store::update_issue(
        &app.db,
        &target.key,
        &breadboard_core::dto::IssuePatch {
            status: Some(Status::Done),
            ..Default::default()
        },
        None,
        SyncSource::Breadboard,
    )
    .await
    .unwrap();

    let abandoned = pr_issue(
        921,
        "abandoned attempt",
        true,
        false,
        "Closes TST-1",
        Utc::now(),
    );
    sync::apply_issue(
        &app.state,
        breadboard_core::GitProvider::Forgejo,
        repo,
        &abandoned,
        SyncSource::ForgejoWebhook,
    )
    .await
    .unwrap();

    assert_eq!(
        store::get_issue_by_key(&app.db, "TST-1")
            .await
            .unwrap()
            .status,
        Status::Done,
        "only a merged PR's closing transition or an explicit reopen changes done"
    );
}

// --- helpers ---

fn user(login: &str, id: i64) -> RemoteUser {
    RemoteUser {
        id,
        login: login.to_string(),
        full_name: String::new(),
        avatar_url: None,
    }
}

fn label(name: &str) -> breadboard_server::forgejo::RemoteLabel {
    breadboard_server::forgejo::RemoteLabel {
        id: 0,
        name: name.to_string(),
    }
}

/// The scheduled loop and the manual endpoint share one single-flight guard: a
/// second pass triggered while one is running must not walk the same repos.
#[tokio::test]
async fn reconcile_passes_do_not_overlap() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    #[derive(Clone)]
    struct Fake {
        lists: Arc<AtomicUsize>,
    }

    async fn list_issues(
        axum::extract::State(fake): axum::extract::State<Fake>,
    ) -> axum::Json<Vec<serde_json::Value>> {
        fake.lists.fetch_add(1, Ordering::SeqCst);
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        axum::Json(Vec::new())
    }

    let fake = Fake {
        lists: Arc::new(AtomicUsize::new(0)),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = axum::Router::new()
        .route(
            "/api/v1/repos/Breadway/test/issues",
            axum::routing::get(list_issues),
        )
        .with_state(fake.clone());
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });

    let app =
        common::spawn_with_forgejo(Some((format!("http://{addr}"), "fake-token".into()))).await;
    store::upsert_repo(
        &app.db,
        breadboard_core::GitProvider::Forgejo,
        "Breadway/test",
        true,
    )
    .await
    .unwrap();

    let (a, b) = tokio::join!(
        sync::reconcile_once(&app.state),
        sync::reconcile_once(&app.state)
    );
    assert!(a.is_ok());
    assert!(b.is_ok());
    assert_eq!(
        fake.lists.load(Ordering::SeqCst),
        1,
        "the second pass is skipped while the first holds the lock"
    );
}

#[tokio::test]
async fn local_delete_tombstone_blocks_reimport() {
    let app = common::spawn().await;
    let repo = "Breadway/bread";
    store::upsert_project_for_repo(
        &app.db,
        "BREAD",
        "bread",
        repo,
        breadboard_core::GitProvider::Forgejo,
        Some(1),
    )
    .await
    .unwrap();
    store::upsert_repo(&app.db, breadboard_core::GitProvider::Forgejo, repo, true)
        .await
        .unwrap();

    let fg = fg_issue(60, "delete me", Utc::now());
    sync::apply_issue(
        &app.state,
        breadboard_core::GitProvider::Forgejo,
        repo,
        &fg,
        SyncSource::ForgejoWebhook,
    )
    .await
    .unwrap();
    let issue =
        store::find_issue_by_forgejo(&app.db, breadboard_core::GitProvider::Forgejo, repo, 60)
            .await
            .unwrap()
            .expect("imported");
    assert_eq!(issue.key, "BREAD-1");

    store::delete_issue(&app.db, "BREAD-1").await.unwrap();

    let mut changed = fg.clone();
    changed.title = "resurrected".into();
    changed.updated_at = (Utc::now() + Duration::seconds(60)).to_rfc3339();
    sync::apply_issue(
        &app.state,
        breadboard_core::GitProvider::Forgejo,
        repo,
        &changed,
        SyncSource::ForgejoReconcile,
    )
    .await
    .unwrap();
    assert!(
        store::find_issue_by_forgejo(&app.db, breadboard_core::GitProvider::Forgejo, repo, 60,)
            .await
            .unwrap()
            .is_none(),
        "locally deleted synced ref must not be resurrected by sync"
    );

    // Tombstones are per ref: a different remote issue still imports.
    let other = fg_issue(61, "still imports", Utc::now());
    sync::apply_issue(
        &app.state,
        breadboard_core::GitProvider::Forgejo,
        repo,
        &other,
        SyncSource::ForgejoReconcile,
    )
    .await
    .unwrap();
    let imported =
        store::find_issue_by_forgejo(&app.db, breadboard_core::GitProvider::Forgejo, repo, 61)
            .await
            .unwrap()
            .expect("unrelated issue still imports");
    assert_eq!(imported.key, "BREAD-2");
}

#[tokio::test]
async fn reconcile_removes_vanished_remote_issue() {
    use std::sync::{Arc, Mutex};

    #[derive(Clone)]
    struct Fake {
        issues: Arc<Mutex<Vec<serde_json::Value>>>,
    }

    async fn list_issues(
        axum::extract::State(fake): axum::extract::State<Fake>,
    ) -> axum::Json<Vec<serde_json::Value>> {
        axum::Json(fake.issues.lock().unwrap().clone())
    }

    let fake = Fake {
        issues: Arc::new(Mutex::new(Vec::new())),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = axum::Router::new()
        .route(
            "/api/v1/repos/Breadway/test/issues",
            axum::routing::get(list_issues),
        )
        .route(
            "/api/v1/repos/Breadway/test",
            axum::routing::get(|| async {
                axum::Json(json!({
                    "full_name": "Breadway/test", "has_issues": true, "external_tracker": null
                }))
            }),
        )
        .with_state(fake.clone());
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });

    let app =
        common::spawn_with_forgejo(Some((format!("http://{addr}"), "fake-token".into()))).await;
    let repo = "Breadway/test";
    store::upsert_project_for_repo(
        &app.db,
        "BREAD",
        "bread",
        repo,
        breadboard_core::GitProvider::Forgejo,
        Some(1),
    )
    .await
    .unwrap();
    store::upsert_repo(&app.db, breadboard_core::GitProvider::Forgejo, repo, true)
        .await
        .unwrap();

    let gone = fg_issue(7, "gone soon", Utc::now());
    let stays = fg_issue(8, "stays", Utc::now());
    for fg in [&gone, &stays] {
        sync::apply_issue(
            &app.state,
            breadboard_core::GitProvider::Forgejo,
            repo,
            fg,
            SyncSource::ForgejoWebhook,
        )
        .await
        .unwrap();
    }
    assert_eq!(
        store::get_issue_by_key(&app.db, "BREAD-1")
            .await
            .unwrap()
            .forgejo_ref
            .unwrap()
            .number,
        7
    );
    assert_eq!(
        store::get_issue_by_key(&app.db, "BREAD-2")
            .await
            .unwrap()
            .forgejo_ref
            .unwrap()
            .number,
        8
    );

    // The remote snapshot now lists only issue 8; issue 7 vanished.
    *fake.issues.lock().unwrap() = vec![json!({
        "number": 8,
        "title": "stays",
        "body": "",
        "state": "open",
        "created_at": stays.created_at,
        "updated_at": stays.updated_at
    })];
    let mut rx = app.state.bus.subscribe();
    sync::reconcile_once(&app.state).await.unwrap();

    assert!(
        store::find_issue_by_forgejo(&app.db, breadboard_core::GitProvider::Forgejo, repo, 7,)
            .await
            .unwrap()
            .is_none(),
        "vanished remote issue is removed locally"
    );
    assert!(
        store::find_issue_by_forgejo(&app.db, breadboard_core::GitProvider::Forgejo, repo, 8,)
            .await
            .unwrap()
            .is_some(),
        "present remote issue stays"
    );
    let mut deleted_key = None;
    while let Ok(event) = rx.try_recv() {
        if let BoardEvent::CardDeleted { key, .. } = event.event {
            deleted_key = Some(key);
        }
    }
    assert_eq!(deleted_key.as_deref(), Some("BREAD-1"));
}

#[tokio::test]
async fn deleted_comment_webhook_removes_synced_comment() {
    let app = common::spawn().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let repo = "Breadway/bread";
    store::upsert_project_for_repo(
        &app.db,
        "BREAD",
        "bread",
        repo,
        breadboard_core::GitProvider::Forgejo,
        Some(1),
    )
    .await
    .unwrap();
    store::upsert_repo(&app.db, breadboard_core::GitProvider::Forgejo, repo, true)
        .await
        .unwrap();

    let fg = fg_issue(7, "issue with comment", Utc::now());
    sync::apply_issue(
        &app.state,
        breadboard_core::GitProvider::Forgejo,
        repo,
        &fg,
        SyncSource::ForgejoWebhook,
    )
    .await
    .unwrap();
    let comment = RemoteComment {
        id: 777,
        body: "delete me".into(),
        user: None,
        created_at: "2026-12-01T00:00:00Z".into(),
        updated_at: "2026-12-01T00:00:00Z".into(),
    };
    sync::apply_comment(
        &app.state,
        breadboard_core::GitProvider::Forgejo,
        repo,
        7,
        &comment,
    )
    .await
    .unwrap();
    let issue = store::get_issue_by_key(&app.db, "BREAD-1").await.unwrap();
    assert_eq!(
        store::list_comments(&app.db, issue.id).await.unwrap().len(),
        1
    );

    let payload = json!({
        "action": "deleted",
        "issue": {
            "number": 7,
            "title": fg.title,
            "body": fg.body,
            "state": fg.state,
            "created_at": fg.created_at,
            "updated_at": fg.updated_at
        },
        "comment": {
            "id": comment.id,
            "body": comment.body,
            "created_at": comment.created_at,
            "updated_at": comment.updated_at
        },
        "repository": { "full_name": repo }
    });
    let body = serde_json::to_vec(&payload).unwrap();
    let resp = c
        .post(format!("{base}/webhooks/forgejo"))
        .header("x-forgejo-event", "issue_comment")
        .header("x-forgejo-signature", common::sign(&body))
        .body(body)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    assert!(
        store::list_comments(&app.db, issue.id)
            .await
            .unwrap()
            .is_empty(),
        "deleted comment webhook removes the synced row"
    );
}

/// Reconcile fetches comments for changed issues; a transient comments fetch
/// failure leaves the cursor unadvanced so the next pass retries and imports
/// the comment a webhook never delivered.
#[tokio::test]
async fn reconcile_imports_comments_for_changed_issues() {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;

    #[derive(Clone)]
    struct Fake {
        issues: Arc<Vec<serde_json::Value>>,
        fail_comments: Arc<AtomicBool>,
        comment_calls: Arc<AtomicUsize>,
    }

    async fn list_issues(
        axum::extract::State(fake): axum::extract::State<Fake>,
        axum::extract::Query(query): axum::extract::Query<HashMap<String, String>>,
    ) -> axum::Json<Vec<serde_json::Value>> {
        let since = query
            .get("since")
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
            .map(|d| d.with_timezone(&Utc));
        let out = fake
            .issues
            .iter()
            .filter(|issue| {
                let Some(since) = since else { return true };
                issue["updated_at"]
                    .as_str()
                    .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                    .is_some_and(|updated| updated.with_timezone(&Utc) >= since)
            })
            .cloned()
            .collect();
        axum::Json(out)
    }

    async fn issue_comments(
        axum::extract::State(fake): axum::extract::State<Fake>,
    ) -> (axum::http::StatusCode, axum::Json<serde_json::Value>) {
        fake.comment_calls.fetch_add(1, Ordering::SeqCst);
        if fake.fail_comments.load(Ordering::SeqCst) {
            return (
                axum::http::StatusCode::SERVICE_UNAVAILABLE,
                axum::Json(json!({ "message": "try again" })),
            );
        }
        let created = "2026-12-18T00:00:00Z";
        (
            axum::http::StatusCode::OK,
            axum::Json(json!([{
                "id": 77,
                "body": "recovered comment",
                "user": {
                    "id": 88,
                    "login": "remote-dev",
                    "full_name": "Remote Dev",
                    "avatar_url": null
                },
                "created_at": created,
                "updated_at": created
            }])),
        )
    }

    let stamp = (Utc::now() - Duration::seconds(60)).to_rfc3339();
    let fake = Fake {
        issues: Arc::new(vec![json!({
            "number": 700,
            "title": "comment recovery",
            "body": "",
            "state": "open",
            "created_at": stamp,
            "updated_at": stamp
        })]),
        fail_comments: Arc::new(AtomicBool::new(true)),
        comment_calls: Arc::new(AtomicUsize::new(0)),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = axum::Router::new()
        .route(
            "/api/v1/repos/Breadway/test/issues",
            axum::routing::get(list_issues),
        )
        .route(
            "/api/v1/repos/Breadway/test/issues/{number}/comments",
            axum::routing::get(issue_comments),
        )
        .with_state(fake.clone());
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });

    let app =
        common::spawn_with_forgejo(Some((format!("http://{addr}"), "fake-token".into()))).await;
    let repo = "Breadway/test";
    ensure_repo_and_project(&app, repo, "TST").await;

    sync::reconcile_once(&app.state).await.unwrap();
    assert_eq!(fake.comment_calls.load(Ordering::SeqCst), 1);
    let last_synced: Option<String> = sqlx::query_scalar(
        "SELECT last_synced_at FROM repo_sync_state
         WHERE provider = 'forgejo' AND forgejo_repo = ?1",
    )
    .bind(repo)
    .fetch_one(&app.db)
    .await
    .unwrap();
    assert!(
        last_synced.is_none(),
        "a failed comments fetch must leave the cursor unadvanced, got {last_synced:?}"
    );
    let issue =
        store::find_issue_by_forgejo(&app.db, breadboard_core::GitProvider::Forgejo, repo, 700)
            .await
            .unwrap()
            .expect("issue imported on the first pass");
    assert!(store::list_comments(&app.db, issue.id)
        .await
        .unwrap()
        .is_empty());

    fake.fail_comments.store(false, Ordering::SeqCst);
    sync::reconcile_once(&app.state).await.unwrap();
    let comments = store::list_comments(&app.db, issue.id).await.unwrap();
    assert_eq!(comments.len(), 1);
    assert_eq!(comments[0].external_id, Some(77));
    assert_eq!(comments[0].body, "recovered comment");
    assert_eq!(comments[0].author_login.as_deref(), Some("remote-dev"));
    assert!(comments[0].author_id.is_some());
}

/// Reconcile comments per changed issue are capped at 100 and process only
/// whole updated_at tie groups. A boundary tie group that would overflow is
/// deferred whole; the cursor moves to its timestamp and the next pass picks
/// up the remaining tied issues.
#[tokio::test]
async fn reconcile_comment_cap_defers_tied_remainder_to_next_pass() {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    #[derive(Clone)]
    struct Fake {
        issues: Arc<Vec<serde_json::Value>>,
        comment_calls: Arc<AtomicUsize>,
        called_numbers: Arc<std::sync::Mutex<Vec<i64>>>,
    }

    async fn list_issues(
        axum::extract::State(fake): axum::extract::State<Fake>,
        axum::extract::Query(query): axum::extract::Query<HashMap<String, String>>,
    ) -> axum::Json<Vec<serde_json::Value>> {
        let since = query
            .get("since")
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
            .map(|d| d.with_timezone(&Utc));
        let page: usize = query.get("page").and_then(|p| p.parse().ok()).unwrap_or(1);
        let limit: usize = query
            .get("limit")
            .and_then(|p| p.parse().ok())
            .unwrap_or(50);
        let filtered: Vec<serde_json::Value> = fake
            .issues
            .iter()
            .filter(|issue| {
                let Some(since) = since else { return true };
                issue["updated_at"]
                    .as_str()
                    .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                    .is_some_and(|updated| updated.with_timezone(&Utc) >= since)
            })
            .cloned()
            .collect();
        let start = page.saturating_sub(1).saturating_mul(limit);
        let out = filtered.into_iter().skip(start).take(limit).collect();
        axum::Json(out)
    }

    async fn issue_comments(
        axum::extract::State(fake): axum::extract::State<Fake>,
        axum::extract::Path(number): axum::extract::Path<i64>,
    ) -> axum::Json<Vec<serde_json::Value>> {
        fake.comment_calls.fetch_add(1, Ordering::SeqCst);
        fake.called_numbers.lock().unwrap().push(number);
        axum::Json(vec![json!({
            "id": number,
            "body": format!("comment {number}"),
            "created_at": "2026-12-18T00:00:00Z",
            "updated_at": "2026-12-18T00:00:00Z"
        })])
    }

    let base = Utc::now() - Duration::seconds(180);
    let t1 = base.to_rfc3339();
    let t2 = (base + Duration::seconds(30)).to_rfc3339();
    let mut issues = Vec::new();
    for number in 1..=98 {
        issues.push(json!({
            "number": number,
            "title": format!("early {number}"),
            "body": "",
            "state": "open",
            "created_at": t1,
            "updated_at": t1
        }));
    }
    for number in 99..=101 {
        issues.push(json!({
            "number": number,
            "title": format!("tied {number}"),
            "body": "",
            "state": "open",
            "created_at": t2,
            "updated_at": t2
        }));
    }
    let fake = Fake {
        issues: Arc::new(issues),
        comment_calls: Arc::new(AtomicUsize::new(0)),
        called_numbers: Arc::new(std::sync::Mutex::new(Vec::new())),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = axum::Router::new()
        .route(
            "/api/v1/repos/Breadway/test/issues",
            axum::routing::get(list_issues),
        )
        .route(
            "/api/v1/repos/Breadway/test/issues/{number}/comments",
            axum::routing::get(issue_comments),
        )
        .with_state(fake.clone());
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });

    let app =
        common::spawn_with_forgejo(Some((format!("http://{addr}"), "fake-token".into()))).await;
    let repo = "Breadway/test";
    ensure_repo_and_project(&app, repo, "TST").await;

    sync::reconcile_once(&app.state).await.unwrap();
    assert_eq!(
        fake.comment_calls.load(Ordering::SeqCst),
        98,
        "first pass processes only the non-overflowing prefix under the 100 cap"
    );
    {
        let called = fake.called_numbers.lock().unwrap();
        assert!(called.iter().all(|n| *n <= 98));
    }
    let cursor: Option<String> = sqlx::query_scalar(
        "SELECT last_synced_at FROM repo_sync_state
         WHERE provider = 'forgejo' AND forgejo_repo = ?1",
    )
    .bind(repo)
    .fetch_one(&app.db)
    .await
    .unwrap();
    assert_eq!(
        cursor.as_deref(),
        Some(t2.as_str()),
        "cursor points at the deferred tie group timestamp"
    );

    sync::reconcile_once(&app.state).await.unwrap();
    assert_eq!(
        fake.comment_calls.load(Ordering::SeqCst),
        101,
        "second pass processes the deferred tied remainder and stays under the cap"
    );
    {
        let called = fake.called_numbers.lock().unwrap();
        assert_eq!(&called[98..], &[99, 100, 101]);
    }
    let last =
        store::find_issue_by_forgejo(&app.db, breadboard_core::GitProvider::Forgejo, repo, 101)
            .await
            .unwrap()
            .expect("tied issue imported");
    let comments = store::list_comments(&app.db, last.id).await.unwrap();
    assert_eq!(comments.len(), 1);
    assert_eq!(comments[0].body, "comment 101");
}

/// A failed issue apply keeps the cursor unchanged even when comment
/// reconciliation succeeds, so the failed issue and its comments retry.
#[tokio::test]
async fn reconcile_keeps_cursor_when_an_issue_apply_fails() {
    use std::collections::HashMap;

    let stamp = (Utc::now() - Duration::seconds(60)).to_rfc3339();
    let issues = vec![
        json!({
            "number": 1,
            "title": "good issue",
            "state": "open",
            "created_at": stamp,
            "updated_at": stamp
        }),
        json!({
            "number": 2,
            "title": "bad issue",
            "state": "open",
            "created_at": stamp,
            "updated_at": stamp
        }),
    ];
    async fn list_issues(
        axum::extract::State(issues): axum::extract::State<Vec<serde_json::Value>>,
        axum::extract::Query(query): axum::extract::Query<HashMap<String, String>>,
    ) -> axum::Json<Vec<serde_json::Value>> {
        let since = query
            .get("since")
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
            .map(|d| d.with_timezone(&Utc));
        let out = issues
            .into_iter()
            .filter(|issue| {
                let Some(since) = since else { return true };
                issue["updated_at"]
                    .as_str()
                    .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                    .is_some_and(|updated| updated.with_timezone(&Utc) >= since)
            })
            .collect();
        axum::Json(out)
    }
    async fn issue_comments() -> axum::Json<Vec<serde_json::Value>> {
        axum::Json(Vec::new())
    }

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = axum::Router::new()
        .route(
            "/api/v1/repos/Breadway/test/issues",
            axum::routing::get(list_issues),
        )
        .route(
            "/api/v1/repos/Breadway/test/issues/{number}/comments",
            axum::routing::get(issue_comments),
        )
        .with_state(issues);
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });

    let app =
        common::spawn_with_forgejo(Some((format!("http://{addr}"), "fake-token".into()))).await;
    let repo = "Breadway/test";
    ensure_repo_and_project(&app, repo, "TST").await;
    sqlx::query(
        "CREATE TRIGGER forced_apply_failure BEFORE INSERT ON issues
         WHEN NEW.title = 'bad issue'
         BEGIN SELECT RAISE(ABORT, 'forced apply failure'); END",
    )
    .execute(&app.db)
    .await
    .unwrap();

    sync::reconcile_once(&app.state).await.unwrap();
    assert!(
        store::find_issue_by_forgejo(&app.db, breadboard_core::GitProvider::Forgejo, repo, 1)
            .await
            .unwrap()
            .is_some(),
        "the good issue applies"
    );
    assert!(
        store::find_issue_by_forgejo(&app.db, breadboard_core::GitProvider::Forgejo, repo, 2)
            .await
            .unwrap()
            .is_none(),
        "the bad issue failed to apply"
    );
    let last_synced: Option<String> = sqlx::query_scalar(
        "SELECT last_synced_at FROM repo_sync_state
         WHERE provider = 'forgejo' AND forgejo_repo = ?1",
    )
    .bind(repo)
    .fetch_one(&app.db)
    .await
    .unwrap();
    assert!(
        last_synced.is_none(),
        "a failed apply must leave the cursor unadvanced, got {last_synced:?}"
    );

    sqlx::query("DROP TRIGGER forced_apply_failure")
        .execute(&app.db)
        .await
        .unwrap();
    sync::reconcile_once(&app.state).await.unwrap();
    let bad = store::find_issue_by_forgejo(&app.db, breadboard_core::GitProvider::Forgejo, repo, 2)
        .await
        .unwrap()
        .expect("the failed issue is retried on the next pass");
    assert_eq!(bad.title, "bad issue");
}

/// Forgejo issue comments are fetched to exhaustion with explicit limit/page
/// parameters instead of stopping at the default first page.
#[tokio::test]
async fn forgejo_issue_comments_paginate_all_pages() {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    type Queries = Arc<Mutex<Vec<(String, String)>>>;
    async fn comments(
        axum::extract::Query(query): axum::extract::Query<HashMap<String, String>>,
    ) -> axum::Json<Vec<serde_json::Value>> {
        queries_hook(&query);
        let page: usize = query.get("page").and_then(|p| p.parse().ok()).unwrap_or(1);
        let count = match page {
            1 => 50,
            2 => 2,
            _ => 0,
        };
        let start = if page == 1 { 1 } else { 51 };
        let out = (start..start + count)
            .map(|id| {
                json!({
                    "id": id,
                    "body": format!("comment {id}"),
                    "created_at": "2026-12-18T00:00:00Z",
                    "updated_at": "2026-12-18T00:00:00Z"
                })
            })
            .collect();
        axum::Json(out)
    }
    // The handler cannot capture a local without State; use a tiny static.
    static QUERIES: std::sync::OnceLock<Queries> = std::sync::OnceLock::new();
    fn queries_hook(query: &HashMap<String, String>) {
        let q = QUERIES.get_or_init(|| Arc::new(Mutex::new(Vec::new())));
        q.lock().unwrap().push((
            query.get("limit").cloned().unwrap_or_default(),
            query.get("page").cloned().unwrap_or_default(),
        ));
    }
    QUERIES.get_or_init(|| Arc::new(Mutex::new(Vec::new())));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = axum::Router::new().route(
        "/api/v1/repos/Breadway/test/issues/7/comments",
        axum::routing::get(comments),
    );
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let client = breadboard_server::forgejo::Forgejo::new(
        reqwest::Client::new(),
        &breadboard_server::config::ForgejoConfig {
            base_url: format!("http://{addr}"),
            api_token: "fake-token".into(),
            ..Default::default()
        },
    );
    let got = client.issue_comments("Breadway", "test", 7).await.unwrap();
    assert_eq!(got.len(), 52);
    assert_eq!(got.first().unwrap().id, 1);
    assert_eq!(got[49].id, 50);
    assert_eq!(got[50].id, 51);
    assert_eq!(got.last().unwrap().id, 52);
    let seen = QUERIES.get().unwrap().lock().unwrap().clone();
    assert_eq!(
        seen,
        vec![
            ("50".to_string(), "1".to_string()),
            ("50".to_string(), "2".to_string())
        ]
    );
}

/// GitHub issue comments use per_page=100 and follow page increments until a
/// short page instead of importing only the first page.
#[tokio::test]
async fn github_issue_comments_paginate_all_pages() {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    const TEST_KEY: &str = r#"-----BEGIN PRIVATE KEY-----
MIIEvwIBADANBgkqhkiG9w0BAQEFAASCBKkwggSlAgEAAoIBAQCxMHz5A3gzphvN
npdaEjrcmGnSi+GuNia/ImPP9J46mzTeOUsB4xDyitTVAYEPb5GbNaTOgGgMslAl
qs/ezlRYmRNfNNtOYhHeb932YDbqNDwErCzKDODBAb/cmgvSKMS6Jz1qterY6wrN
nDDdxHtelbJBAH3stLBQO2ypbtxP/uqU89MzWKPQlJDLFg/j9Im3mB1Aggd2FsfX
OdZ4TDQtvvVmeHXvOyOI6SUmvQhEJwlROb5sh40a9ARKas7N32GLVsrK3LU9gVhF
i78M+MWez3AP4CRAkPllr85szXuYOAvQBto9MV3nLsAnnES/a9wKzm/4AGwpjGOa
Tby7zfiLAgMBAAECggEAVVxzMHGr9FHnXhEzgAh9Q+3HOU/7Sra6xuTV6gbCPaCt
AQvf50pRTU91xiJB30JUBs56laNFvSwgMW1PVFrZRo+ERh8MMgBL9Hm3GGz0t7Kv
YV7i+vnmQwVJPYkW/cl3MOkbjO+T8qmVHEXNQuFXv9LlO6x1fdX0hMqECEIor/5k
ZOV9VPcZfLi67OuKWgaqKvN5vC5pp+RIvA77HWNYq4QRVMPQMlIGu7DzQBlkVNut
0DVEyQ3EknGtnhov81C4G6dnLdSRaaJkEpVncN/KtGDhu7P1VsSXe0LRryAxQ3im
Oj7SoziWUj3E0BlpBTUaUYJ83GPThDB/fPPxvVCENQKBgQDoCWxG5yY80pDaQ0+7
nUWoA5p5RSIJpY3DiaXeBcZv4D/TUJrQciVThXhP1w8iNbC9whCU3fO7UN3WSsMu
S7+FjKDhlJvJnlVI1338NOXFHsSFzsHzckEaeWX3eYxz3NrRqxzHYe6iK8wMr5de
1Scr1bBfvHW1e6ewHnU076qyXQKBgQDDfQMxrOOhXptwVNOMMMhMtz22BIMIa/8f
IXV5Q+yf3Gl3A2oFpviS0XOTB4Sj2JDkoxxTsHD/TcJ8Lk21lfr4nk1z7FP5FYCj
+5B+1U6x3UFVSZ87+B+E0xPFDjs9492ufcoNAH4FYqOk62UKpAuRq67VoXQuazXd
LVqP4y34BwKBgQCMoWlmb6HVKylvn2wroV4ePlDZPvUqM5R/9mT48zcZhygnwqqR
uxy0Siho+0bIzRGZcIzsLLkTxictQZKZ9H7XSiwXjCH/SF8YDsLkoIrBtawWDQGv
soeSrBEItDpT3n8gpDyE+u3OjAzXg3SSnU1oW9LRsz8EBzXSoCMZOkiSYQKBgQCi
Ru1W2EEh3MpFxnTR5FDxtg8pQLeRTy06J2lAIA2War61yATD6mZgYjSBsfT+mjE1
St2h707t8BvpP/rMKVNr/OUovN68X4gpGBRL5UBtT9EDPplLi96GQT4hD35IExcb
2VnXzzfNuqNDrRB0c9cStqTsvBkYy3CsSRDrbtfjEwKBgQDlHIm17FXEVo+PpU8o
CQlUTCb65MOQFIg8DX7gfo4asfke2dav8pyR+nrzrkxv/kEviUiNmAgSdLAagg+Z
I3vr/dXU6JaiT6fxvEqQNx88UE2AQ8+DH649i+glLl86EabbxNXZYObExHgRKqDT
Zv0CpuG1TDY7olmTiKznUjLVCQ==
-----END PRIVATE KEY-----
"#;
    type Queries = Arc<Mutex<Vec<(String, String)>>>;
    static QUERIES: std::sync::OnceLock<Queries> = std::sync::OnceLock::new();
    QUERIES.get_or_init(|| Arc::new(Mutex::new(Vec::new())));

    async fn access_token() -> axum::Json<serde_json::Value> {
        axum::Json(json!({ "token": "install-token", "expires_in": 3600 }))
    }
    async fn comments(
        axum::extract::Query(query): axum::extract::Query<HashMap<String, String>>,
    ) -> axum::Json<Vec<serde_json::Value>> {
        QUERIES.get().unwrap().lock().unwrap().push((
            query.get("per_page").cloned().unwrap_or_default(),
            query.get("page").cloned().unwrap_or_default(),
        ));
        let page: usize = query.get("page").and_then(|p| p.parse().ok()).unwrap_or(1);
        let count = match page {
            1 => 100,
            2 => 3,
            _ => 0,
        };
        let start = if page == 1 { 1 } else { 101 };
        let out = (start..start + count)
            .map(|id| {
                json!({
                    "id": id,
                    "body": format!("gh comment {id}"),
                    "user": { "id": 77, "login": "octocat" },
                    "created_at": "2026-12-18T00:00:00Z",
                    "updated_at": "2026-12-18T00:00:00Z"
                })
            })
            .collect();
        axum::Json(out)
    }

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = axum::Router::new()
        .route(
            "/app/installations/99/access_tokens",
            axum::routing::post(access_token),
        )
        .route(
            "/repos/acme/rocket/issues/7/comments",
            axum::routing::get(comments),
        );
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let app = breadboard_server::github::GitHubApp::new(
        reqwest::Client::new(),
        &breadboard_server::config::GitHubConfig {
            app_id: "123".into(),
            client_id: "cid".into(),
            client_secret: "csec".into(),
            app_slug: "breadboard".into(),
            private_key: TEST_KEY.into(),
            private_key_path: None,
            webhook_secret: String::new(),
            api_url: format!("http://{addr}"),
            web_url: "https://github.com".into(),
        },
    )
    .unwrap();
    let got = app.issue_comments(99, "acme", "rocket", 7).await.unwrap();
    assert_eq!(got.len(), 103);
    assert_eq!(got.first().unwrap().id, 1);
    assert_eq!(got[99].id, 100);
    assert_eq!(got[100].id, 101);
    assert_eq!(got.last().unwrap().id, 103);
    let seen = QUERIES.get().unwrap().lock().unwrap().clone();
    assert_eq!(
        seen,
        vec![
            ("100".to_string(), "1".to_string()),
            ("100".to_string(), "2".to_string())
        ]
    );
}

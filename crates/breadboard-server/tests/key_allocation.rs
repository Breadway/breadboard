//! BB-312: key allocation uses the project counter inside the write
//! transaction, not a project snapshot fetched by the caller.

mod common;

use breadboard_core::{
    dto::{NewIssue, NewProject},
    GitProvider, Status, SyncSource,
};
use breadboard_server::store;

#[tokio::test]
async fn concurrent_imports_with_stale_project_snapshot_allocate_distinct_keys() {
    let app = common::spawn().await;
    store::create_project(
        &app.db,
        &NewProject {
            key: "IMP".into(),
            name: "Import".into(),
            forgejo_repo: None,
            provider: GitProvider::Forgejo,
            visibility: None,
        },
        None,
    )
    .await
    .unwrap();

    // Both callers resolved the project before either import ran, so both
    // snapshots still carry next_number = 1.
    let first_snapshot = store::get_project_by_key(&app.db, "IMP").await.unwrap();
    let second_snapshot = store::get_project_by_key(&app.db, "IMP").await.unwrap();
    assert_eq!(first_snapshot.next_number, 1);
    assert_eq!(second_snapshot.next_number, 1);
    let created = "2026-12-01T00:00:00Z";

    let (a, b) = tokio::join!(
        store::import_issue(
            &app.db,
            &first_snapshot,
            GitProvider::Forgejo,
            "Breadway/test",
            11,
            "first remote issue",
            "",
            Status::Backlog,
            false,
            &[],
            None,
            None,
            created,
            created,
            SyncSource::ForgejoWebhook,
        ),
        store::import_issue(
            &app.db,
            &second_snapshot,
            GitProvider::Forgejo,
            "Breadway/test",
            12,
            "second remote issue",
            "",
            Status::Backlog,
            false,
            &[],
            None,
            None,
            created,
            created,
            SyncSource::ForgejoWebhook,
        )
    );

    let a = a.expect("first import succeeds");
    let b = b.expect("second import succeeds");
    let mut keys = [a.key, b.key];
    keys.sort();
    assert_eq!(keys, ["IMP-1", "IMP-2"]);
    assert_eq!(
        store::get_project_by_key(&app.db, "IMP")
            .await
            .unwrap()
            .next_number,
        3
    );
}

#[tokio::test]
async fn concurrent_moves_with_stale_project_snapshot_allocate_distinct_keys() {
    let app = common::spawn().await;
    for (key, name) in [("ORG", "Original"), ("DST", "Destination")] {
        store::create_project(
            &app.db,
            &NewProject {
                key: key.into(),
                name: name.into(),
                forgejo_repo: None,
                provider: GitProvider::Forgejo,
                visibility: None,
            },
            None,
        )
        .await
        .unwrap();
    }
    let one = store::create_issue(
        &app.db,
        &NewIssue {
            project: Some("ORG".into()),
            title: "one".into(),
            ..Default::default()
        },
        None,
    )
    .await
    .unwrap();
    let two = store::create_issue(
        &app.db,
        &NewIssue {
            project: Some("ORG".into()),
            title: "two".into(),
            ..Default::default()
        },
        None,
    )
    .await
    .unwrap();

    // Two movers resolved the destination before either transaction ran.
    let first_snapshot = store::get_project_by_key(&app.db, "DST").await.unwrap();
    let second_snapshot = store::get_project_by_key(&app.db, "DST").await.unwrap();
    assert_eq!(first_snapshot.next_number, 1);
    assert_eq!(second_snapshot.next_number, 1);

    let (a, b) = tokio::join!(
        store::move_issue_project(&app.db, &one.key, &first_snapshot),
        store::move_issue_project(&app.db, &two.key, &second_snapshot)
    );

    let (a, _, _) = a.expect("first move succeeds");
    let (b, _, _) = b.expect("second move succeeds");
    let mut keys = [a.key, b.key];
    keys.sort();
    assert_eq!(keys, ["DST-1", "DST-2"]);
    assert_eq!(
        store::get_project_by_key(&app.db, "DST")
            .await
            .unwrap()
            .next_number,
        3
    );
}

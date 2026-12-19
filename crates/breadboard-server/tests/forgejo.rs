//! Forgejo client boundary: validate and encode repo path segments, and page
//! through lists instead of silently truncating at a cap.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use axum::{
    extract::{Path, Query, State},
    routing::{get, put},
    Json, Router,
};
use breadboard_server::{config::ForgejoConfig, forgejo::Forgejo};
use serde_json::{json, Value};

#[derive(Clone, Default)]
struct Fake {
    paths: Arc<Mutex<Vec<String>>>,
    label_posts: Arc<Mutex<Vec<Value>>>,
    put_labels: Arc<Mutex<Vec<Value>>>,
    endless: Arc<AtomicBool>,
}

fn record(fake: &Fake, uri: &axum::http::Uri) {
    let path = match uri.query() {
        Some(q) => format!("{}?{q}", uri.path()),
        None => uri.path().to_string(),
    };
    fake.paths.lock().unwrap().push(path);
}

fn page_of(q: &HashMap<String, String>) -> u32 {
    q.get("page").and_then(|p| p.parse().ok()).unwrap_or(1)
}

/// Forgejo clamps `limit` to max_response_items (50) and returns full pages
/// until the list is exhausted.
fn limit_of(q: &HashMap<String, String>) -> usize {
    q.get("limit")
        .and_then(|l| l.parse::<usize>().ok())
        .unwrap_or(50)
        .clamp(1, 50)
}

fn remote_issue(number: i64, body: &str) -> Value {
    json!({
        "number": number,
        "title": format!("Issue {number}"),
        "body": body,
        "state": "open",
        "labels": [],
        "assignees": [],
        "milestone": null,
        "user": null,
        "pull_request": null,
        "created_at": "2026-01-01T00:00:00Z",
        "updated_at": "2026-01-01T00:00:00Z"
    })
}

async fn list_issues(
    State(fake): State<Fake>,
    uri: axum::http::Uri,
    Path((_owner, _repo)): Path<(String, String)>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<Vec<Value>> {
    record(&fake, &uri);
    let page = page_of(&q);
    let limit = limit_of(&q);
    if page == 1 || fake.endless.load(Ordering::SeqCst) {
        Json(
            (1..=limit as i64)
                .map(|n| remote_issue(n, "plain body"))
                .collect(),
        )
    } else {
        Json(vec![remote_issue(51, "contains IMPORT-MARKER here")])
    }
}

async fn list_comments(
    State(fake): State<Fake>,
    uri: axum::http::Uri,
    Path((_owner, _repo, _number)): Path<(String, String, i64)>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<Vec<Value>> {
    record(&fake, &uri);
    let page = page_of(&q);
    let limit = limit_of(&q);
    let mut out = Vec::new();
    if page == 1 || fake.endless.load(Ordering::SeqCst) {
        for id in 1..=limit as i64 {
            out.push(json!({
                "id": id,
                "body": format!("comment {id}"),
                "user": null,
                "created_at": "2026-01-01T00:00:00Z",
                "updated_at": "2026-01-01T00:00:00Z"
            }));
        }
    } else {
        out.push(json!({
            "id": 51,
            "body": "last comment",
            "user": null,
            "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-01T00:00:00Z"
        }));
    }
    Json(out)
}

async fn list_labels(
    State(fake): State<Fake>,
    uri: axum::http::Uri,
    Path((_owner, _repo)): Path<(String, String)>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<Vec<Value>> {
    record(&fake, &uri);
    let page = page_of(&q);
    let limit = limit_of(&q);
    if page == 1 || fake.endless.load(Ordering::SeqCst) {
        Json(
            (1..=limit as i64)
                .map(|id| json!({ "id": id, "name": format!("label-{id}") }))
                .collect(),
        )
    } else {
        Json(vec![json!({ "id": 101, "name": "target" })])
    }
}

async fn create_label(
    State(fake): State<Fake>,
    uri: axum::http::Uri,
    Json(payload): Json<Value>,
) -> Json<Value> {
    record(&fake, &uri);
    fake.label_posts.lock().unwrap().push(payload);
    Json(json!({ "id": 999, "name": "created" }))
}

async fn set_labels(
    State(fake): State<Fake>,
    uri: axum::http::Uri,
    Json(payload): Json<Value>,
) -> Json<Value> {
    record(&fake, &uri);
    fake.put_labels.lock().unwrap().push(payload);
    Json(json!({}))
}

async fn server() -> (std::net::SocketAddr, Fake) {
    let fake = Fake::default();
    let router = Router::new()
        .route("/api/v1/repos/{owner}/{repo}/issues", get(list_issues))
        .route(
            "/api/v1/repos/{owner}/{repo}/issues/{number}/comments",
            get(list_comments),
        )
        .route(
            "/api/v1/repos/{owner}/{repo}/issues/{number}/labels",
            put(set_labels),
        )
        .route(
            "/api/v1/repos/{owner}/{repo}/labels",
            get(list_labels).post(create_label),
        )
        .with_state(fake.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    (addr, fake)
}

fn client(addr: std::net::SocketAddr) -> Forgejo {
    Forgejo::new(
        reqwest::Client::new(),
        &ForgejoConfig {
            base_url: format!("http://{addr}"),
            api_token: "fake-token".into(),
            ..Default::default()
        },
    )
}

#[tokio::test]
async fn find_import_issue_scans_past_the_first_page() {
    let (addr, fake) = server().await;
    let fg = client(addr);
    let found = fg
        .find_import_issue("Breadway", "bread", "IMPORT-MARKER")
        .await
        .unwrap()
        .expect("marker lives on page 2");
    assert_eq!(found.number, 51);
    let paths = fake.paths.lock().unwrap().clone();
    assert_eq!(paths.len(), 2);
    assert!(paths[0].contains("page=1"), "{paths:?}");
    assert!(paths[1].contains("page=2"), "{paths:?}");
    assert!(paths[0].starts_with("/api/v1/repos/Breadway/bread/issues"));
}

#[tokio::test]
async fn issue_comments_are_paginated() {
    let (addr, fake) = server().await;
    let fg = client(addr);
    let comments = fg.issue_comments("Breadway", "bread", 7).await.unwrap();
    assert_eq!(comments.len(), 51);
    assert_eq!(comments[0].id, 1);
    assert_eq!(comments[50].id, 51);
    let paths = fake.paths.lock().unwrap().clone();
    assert_eq!(paths.len(), 2);
    assert!(paths[1].contains("page=2"), "{paths:?}");
}

#[tokio::test]
async fn replace_labels_reads_later_pages_before_creating() {
    let (addr, fake) = server().await;
    let fg = client(addr);
    fg.replace_labels("Breadway", "bread", 7, &["target".to_string()])
        .await
        .unwrap();
    assert!(
        fake.label_posts.lock().unwrap().is_empty(),
        "an existing label on page 2 must not be recreated"
    );
    let puts = fake.put_labels.lock().unwrap().clone();
    assert_eq!(puts.len(), 1);
    assert_eq!(puts[0], json!({ "labels": [101] }));
    let paths = fake.paths.lock().unwrap().clone();
    assert!(
        paths
            .iter()
            .any(|p| p.contains("/labels") && p.contains("page=2")),
        "{paths:?}"
    );
}

#[tokio::test]
async fn invalid_repo_refs_are_rejected_before_any_request() {
    let (addr, fake) = server().await;
    let fg = client(addr);
    for (owner, repo) in [
        ("owner", "repo?x=1"),
        ("owner", "repo#frag"),
        ("owner", "repo name"),
        ("owner", "repo%2Fx"),
        ("owner", "repo/extra"),
        ("own er", "repo"),
    ] {
        assert!(fg.issues_since(owner, repo, None).await.is_err());
        assert!(fg.find_import_issue(owner, repo, "x").await.is_err());
        assert!(fg.get_issue(owner, repo, 1).await.is_err());
        assert!(fg.issue_comments(owner, repo, 1).await.is_err());
    }
    assert!(
        fake.paths.lock().unwrap().is_empty(),
        "invalid stored refs must never reach the network: {:?}",
        fake.paths.lock().unwrap()
    );
    assert!(breadboard_server::forgejo::split_repo("owner/repo/extra").is_err());
    assert_eq!(
        breadboard_server::forgejo::split_repo("Owner_1/repo.name-2").unwrap(),
        ("Owner_1", "repo.name-2")
    );
}

#[tokio::test]
async fn pagination_cap_returns_error_for_every_list() {
    let (addr, fake) = server().await;
    fake.endless.store(true, Ordering::SeqCst);
    let fg = client(addr).with_max_pages(2);

    let err = fg
        .issues_since("Breadway", "bread", None)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("pagination exceeded 2 pages"), "{err}");

    let err = fg
        .find_import_issue("Breadway", "bread", "IMPORT-MARKER")
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("pagination exceeded 2 pages"), "{err}");

    let err = fg
        .issue_comments("Breadway", "bread", 7)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("pagination exceeded 2 pages"), "{err}");

    let err = fg
        .replace_labels("Breadway", "bread", 7, &["target".to_string()])
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("pagination exceeded 2 pages"), "{err}");

    assert!(
        fake.label_posts.lock().unwrap().is_empty(),
        "the cap error must fire before any label creation"
    );
    let paths = fake.paths.lock().unwrap().clone();
    assert_eq!(paths.len(), 8, "two pages per list walk: {paths:?}");
}

//! Request DTO hardening: unknown fields are rejected, issue estimate/label
//! shapes are bounded, and invalid foreign ids answer 400 rather than 500.

mod common;

use reqwest::StatusCode;
use serde_json::{json, Value};

async fn create_project(c: &reqwest::Client, base: &str, auth: &str) {
    let resp = c
        .post(format!("{base}/api/projects"))
        .header("authorization", auth)
        .json(&json!({ "key": "TST", "name": "Test" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
}

#[tokio::test]
async fn unknown_request_fields_are_rejected() {
    let app = common::spawn().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let auth = format!("Bearer {}", app.token);
    create_project(&c, &base, &auth).await;

    let created: Value = c
        .post(format!("{base}/api/issues"))
        .header("authorization", &auth)
        .json(&json!({ "title": "valid", "project": "TST" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let key = created["key"].as_str().unwrap().to_string();

    let cases = [
        (
            reqwest::Method::POST,
            "/api/projects",
            json!({ "key": "BAD", "name": "Bad", "bogus": true }),
        ),
        (
            reqwest::Method::POST,
            "/api/issues",
            json!({ "title": "typo", "project": "TST", "estmate": 3 }),
        ),
        (
            reqwest::Method::PATCH,
            "/api/issues/TST-1",
            json!({ "estimate": 3, "bogus": "ignored before" }),
        ),
        (
            reqwest::Method::POST,
            "/api/import",
            json!({ "project": "TST", "markdown": "# E\n- [ ] T", "bogus": 1 }),
        ),
        (
            reqwest::Method::POST,
            "/api/issues/TST-1/comments",
            json!({ "body": "hello", "bogus": 1 }),
        ),
        (
            reqwest::Method::POST,
            "/api/approvals",
            json!({ "agent_name": "a", "title": "t", "bogus": 1 }),
        ),
        (
            reqwest::Method::POST,
            "/api/commits",
            json!({ "repo": "a/b", "sha": "deadbeef", "issue": "TST-1", "bogus": 1 }),
        ),
    ];
    for (method, path, body) in cases {
        let resp = c
            .request(method.clone(), format!("{base}{path}"))
            .header("authorization", &auth)
            .json(&body)
            .send()
            .await
            .unwrap();
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        assert_eq!(
            status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{method} {path} accepted an unknown field or failed for another reason: {status} {text}"
        );
    }

    // A nested request object with an unknown field is rejected too.
    let nested = c
        .post(format!("{base}/api/issues/{key}/claim"))
        .header("authorization", &auth)
        .json(&json!({ "agent_name": "bot", "unknown": 1 }))
        .send()
        .await
        .unwrap();
    assert!(nested.status().is_client_error());
}

#[tokio::test]
async fn issue_estimate_and_label_shapes_are_bounded() {
    let app = common::spawn().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let auth = format!("Bearer {}", app.token);
    create_project(&c, &base, &auth).await;

    let long_label = "x".repeat(51);
    let too_many = vec!["l"; 51];
    for (body, label) in [
        (
            json!({ "title": "neg", "project": "TST", "estimate": -1 }),
            "negative estimate",
        ),
        (
            json!({ "title": "huge", "project": "TST", "estimate": 1001 }),
            "over-max estimate",
        ),
        (
            json!({ "title": "max", "project": "TST", "estimate": i64::MAX }),
            "i64 max estimate",
        ),
        (
            json!({ "title": "many", "project": "TST", "labels": too_many }),
            "too many labels",
        ),
        (
            json!({ "title": "long", "project": "TST", "labels": [long_label] }),
            "long label",
        ),
        (
            json!({ "title": "empty", "project": "TST", "labels": ["  "] }),
            "blank label",
        ),
    ] {
        let resp = c
            .post(format!("{base}/api/issues"))
            .header("authorization", &auth)
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{label}");
    }
    let listed: Vec<Value> = c
        .get(format!("{base}/api/issues"))
        .header("authorization", &auth)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(listed.is_empty(), "invalid creates must write nothing");

    // Boundary values are accepted.
    let valid: Value = c
        .post(format!("{base}/api/issues"))
        .header("authorization", &auth)
        .json(&json!({
            "title": "boundary",
            "project": "TST",
            "estimate": 1000,
            "labels": ["x".repeat(50)]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(valid["estimate"], 1000);
    let key = valid["key"].as_str().unwrap().to_string();

    for (body, label) in [
        (json!({ "estimate": -1 }), "negative estimate patch"),
        (json!({ "estimate": 1001 }), "over-max estimate patch"),
        (json!({ "labels": vec!["l"; 51] }), "too many labels patch"),
        (json!({ "labels": ["x".repeat(51)] }), "long label patch"),
        (json!({ "labels": ["  "] }), "blank label patch"),
    ] {
        let resp = c
            .patch(format!("{base}/api/issues/{key}"))
            .header("authorization", &auth)
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{label}");
    }
    let unchanged: Value = c
        .get(format!("{base}/api/issues/{key}"))
        .header("authorization", &auth)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(unchanged["estimate"], 1000);
    assert_eq!(unchanged["labels"], json!(["x".repeat(50)]));
}

#[tokio::test]
async fn invalid_foreign_ids_answer_400_instead_of_500() {
    let app = common::spawn().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let auth = format!("Bearer {}", app.token);
    create_project(&c, &base, &auth).await;

    let created: Value = c
        .post(format!("{base}/api/issues"))
        .header("authorization", &auth)
        .json(&json!({ "title": "base", "project": "TST" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let key = created["key"].as_str().unwrap().to_string();

    for (body, column) in [
        (
            json!({ "title": "bad assignee", "project": "TST", "assignee_id": 999_999 }),
            "assignee_id",
        ),
        (
            json!({ "title": "bad epic", "project": "TST", "epic_id": 999_999 }),
            "epic_id",
        ),
        (
            json!({ "title": "bad cycle", "project": "TST", "cycle_id": 999_999 }),
            "cycle_id",
        ),
    ] {
        let resp = c
            .post(format!("{base}/api/issues"))
            .header("authorization", &auth)
            .json(&body)
            .send()
            .await
            .unwrap();
        let status = resp.status();
        let body: Value = resp.json().await.unwrap();
        assert_eq!(status, StatusCode::BAD_REQUEST, "{column}: {body}");
        assert!(
            body["error"].as_str().unwrap_or_default().contains(column),
            "error should name {column}: {body}"
        );
    }
    let listed: Vec<Value> = c
        .get(format!("{base}/api/issues"))
        .header("authorization", &auth)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(listed.len(), 1, "failed creates must write nothing");

    for (body, column) in [
        (json!({ "assignee_id": 999_999 }), "assignee_id"),
        (json!({ "epic_id": 999_999 }), "epic_id"),
        (json!({ "cycle_id": 999_999 }), "cycle_id"),
        (
            json!({ "links": [{ "kind": "blocks", "target_id": 999_999 }] }),
            "target_id",
        ),
    ] {
        let resp = c
            .patch(format!("{base}/api/issues/{key}"))
            .header("authorization", &auth)
            .json(&body)
            .send()
            .await
            .unwrap();
        let status = resp.status();
        let body: Value = resp.json().await.unwrap();
        assert_eq!(status, StatusCode::BAD_REQUEST, "{column}: {body}");
        assert!(
            body["error"].as_str().unwrap_or_default().contains(column),
            "error should name {column}: {body}"
        );
    }
    let unchanged: Value = c
        .get(format!("{base}/api/issues/{key}"))
        .header("authorization", &auth)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(unchanged["assignee_id"].is_null());
    assert!(unchanged["epic_id"].is_null());
    assert!(unchanged["cycle_id"].is_null());
    assert_eq!(unchanged["links"], json!([]));

    // Store-level epic creation with an invalid project id is a validation
    // error rather than an opaque FK failure. (The HTTP route checks access
    // first and answers 404 for a project the caller cannot see.)
    let epic_err = match breadboard_server::store::create_epic(
        &app.db,
        &breadboard_core::dto::NewEpic {
            key: "TST-EP1".into(),
            title: "Bad project".into(),
            description: None,
            project_id: Some(999_999),
        },
    )
    .await
    {
        Ok(_) => panic!("invalid project_id must be refused"),
        Err(error) => error,
    };
    assert!(
        matches!(epic_err, breadboard_server::error::AppError::BadRequest(_)),
        "{epic_err}"
    );
}

#[test]
fn nested_request_dtos_reject_unknown_fields() {
    use breadboard_core::dto::{
        ApprovalRevision, IssuePatch, NewApprovalAsk, NewIssue, NewMaintenanceProposal,
    };

    assert!(serde_json::from_value::<NewIssue>(json!({ "title": "t", "bogus": 1 })).is_err());
    assert!(serde_json::from_value::<IssuePatch>(json!({ "bogus": 1 })).is_err());
    assert!(serde_json::from_value::<NewApprovalAsk>(
        json!({ "agent_name": "a", "title": "t", "bogus": 1 })
    )
    .is_err());
    assert!(
        serde_json::from_value::<ApprovalRevision>(json!({ "agent_name": "a", "bogus": 1 }))
            .is_err()
    );
    assert!(serde_json::from_value::<NewMaintenanceProposal>(json!({
        "agent_name": "a",
        "starts_at": "2026-12-20T00:00:00Z",
        "ends_at": "2026-12-20T01:00:00Z",
        "bogus": 1
    }))
    .is_err());
    assert!(
        serde_json::from_value::<breadboard_server::approvals::WindowUpdate>(json!({
            "agent_name": "a",
            "bogus": 1
        }))
        .is_err()
    );
    // A valid nested object still deserializes.
    assert!(
        serde_json::from_value::<NewApprovalAsk>(json!({ "agent_name": "a", "title": "t" }))
            .is_ok()
    );
    // Nested link objects reject unknown fields while valid links deserialize.
    assert!(serde_json::from_value::<IssuePatch>(json!({
        "links": [{ "kind": "blocks", "target_id": 1, "bogus": 2 }]
    }))
    .is_err());
    assert!(serde_json::from_value::<IssuePatch>(json!({
        "links": [{ "kind": "blocks", "target_id": 1 }]
    }))
    .is_ok());
    // A valid flattened WindowUpdate still deserializes.
    assert!(
        serde_json::from_value::<breadboard_server::approvals::WindowUpdate>(json!({
            "agent_name": "a",
            "title": "revised window"
        }))
        .is_ok()
    );
}

#[tokio::test]
async fn nested_link_objects_reject_unknown_fields() {
    let app = common::spawn().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let auth = format!("Bearer {}", app.token);
    create_project(&c, &base, &auth).await;

    for title in ["source", "target"] {
        let resp = c
            .post(format!("{base}/api/issues"))
            .header("authorization", &auth)
            .json(&json!({ "title": title, "project": "TST" }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);
    }
    let target: Value = c
        .get(format!("{base}/api/issues/TST-2"))
        .header("authorization", &auth)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let target_id = target["id"].as_i64().unwrap();

    let bad = c
        .patch(format!("{base}/api/issues/TST-1"))
        .header("authorization", &auth)
        .json(&json!({
            "links": [{ "kind": "blocks", "target_id": target_id, "bogus": 2 }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), StatusCode::UNPROCESSABLE_ENTITY);

    let valid = c
        .patch(format!("{base}/api/issues/TST-1"))
        .header("authorization", &auth)
        .json(&json!({
            "links": [{ "kind": "blocks", "target_id": target_id }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(valid.status(), StatusCode::OK);
    let body: Value = valid.json().await.unwrap();
    assert_eq!(
        body["links"],
        json!([{ "kind": "blocks", "target_id": target_id }])
    );
}

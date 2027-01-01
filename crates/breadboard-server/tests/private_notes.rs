//! Private notes are for the people of a project, and never part of the issue.

mod common;
use common as tu;
use reqwest::{Client, Method, StatusCode};
use serde_json::{json, Value};

const SECRET: &str = "the words of a person";

async fn user(app: &tu::TestApp, id: i64, login: &str) -> String {
    let user: i64 = sqlx::query_scalar(
        "INSERT INTO users (forgejo_id, login, display_name) VALUES (?1, ?2, ?2) RETURNING id",
    )
    .bind(id)
    .bind(login)
    .fetch_one(&app.db)
    .await
    .unwrap();
    sqlx::query("INSERT INTO api_tokens (user_id, name, token_hash, created_at) VALUES (?1, 'test', ?2, '2026-01-01T00:00:00Z')")
        .bind(user)
        .bind(breadboard_server::auth::sha256_hex(login))
        .execute(&app.db)
        .await
        .unwrap();
    login.to_string()
}

async fn call(
    app: &tu::TestApp,
    token: &str,
    m: Method,
    path: &str,
    body: Value,
) -> (StatusCode, String) {
    let mut request = Client::new()
        .request(m.clone(), format!("http://{}/api{path}", app.addr))
        .bearer_auth(token);
    if m != Method::GET && m != Method::DELETE {
        request = request.json(&body);
    }
    let reply = request.send().await.unwrap();
    (reply.status(), reply.text().await.unwrap())
}

#[tokio::test]
async fn only_the_people_of_a_project_reach_its_private_notes() {
    let app = tu::spawn().await;
    let owner = app.token.clone();
    let (_, project) = call(
        &app,
        &owner,
        Method::POST,
        "/projects",
        json!({"key": "PRIV", "name": "p"}),
    )
    .await;
    let id = serde_json::from_str::<Value>(&project).unwrap()["id"]
        .as_i64()
        .unwrap();
    let (_, issue) = call(
        &app,
        &owner,
        Method::POST,
        "/issues",
        json!({"title": "crash", "project": "PRIV"}),
    )
    .await;
    let key = serde_json::from_str::<Value>(&issue).unwrap()["key"]
        .as_str()
        .unwrap()
        .to_string();
    let path = format!("/issues/{key}/private");

    assert_eq!(
        call(&app, &owner, Method::GET, &path, json!(null)).await.0,
        404
    );
    assert_eq!(
        call(&app, &owner, Method::PUT, &path, json!({"body": " "}))
            .await
            .0,
        400
    );
    assert_eq!(
        call(&app, &owner, Method::PUT, &path, json!({"body": "old"}))
            .await
            .0,
        204
    );
    assert_eq!(
        call(&app, &owner, Method::PUT, &path, json!({"body": SECRET}))
            .await
            .0,
        204
    );
    let (status, note) = call(&app, &owner, Method::GET, &path, json!(null)).await;
    assert_eq!(status, 200);
    assert!(note.contains(SECRET) && !note.contains("old"));

    // Everything else that tells about the issue does not have it.
    for place in ["", "/activity"] {
        let (status, text) = call(
            &app,
            &owner,
            Method::GET,
            &format!("/issues/{key}{place}"),
            json!(null),
        )
        .await;
        assert_eq!(status, 200);
        assert!(!text.contains(SECRET), "{place}: {text}");
    }
    let (_, all) = call(
        &app,
        &owner,
        Method::GET,
        "/issues?project=PRIV",
        json!(null),
    )
    .await;
    assert!(all.contains(&key) && !all.contains(SECRET));

    // A public project can be read by all, but not this.
    sqlx::query("UPDATE projects SET visibility = 'public' WHERE id = ?1")
        .bind(id)
        .execute(&app.db)
        .await
        .unwrap();
    let stranger = user(&app, 2, "stranger").await;
    let viewer = user(&app, 3, "viewer").await;
    let editor = user(&app, 4, "editor").await;
    for who in ["viewer", "editor"] {
        let share = json!({"login": who, "role": who});
        assert_eq!(
            call(
                &app,
                &owner,
                Method::POST,
                &format!("/projects/{id}/shares"),
                share
            )
            .await
            .0,
            201
        );
    }
    for who in [&stranger, &viewer] {
        assert_eq!(
            call(
                &app,
                who,
                Method::GET,
                &format!("/issues/{key}"),
                json!(null)
            )
            .await
            .0,
            200
        );
        for m in [Method::GET, Method::PUT, Method::DELETE] {
            let (status, text) = call(&app, who, m, &path, json!({"body": "x"})).await;
            assert_eq!(status, 403);
            assert!(!text.contains(SECRET));
        }
    }
    assert_eq!(
        call(&app, &editor, Method::GET, &path, json!(null)).await.0,
        200
    );
    // Without an owner, anyone may edit a public project. Still not this.
    sqlx::query("UPDATE projects SET owner_id = NULL WHERE id = ?1")
        .bind(id)
        .execute(&app.db)
        .await
        .unwrap();
    assert_eq!(
        call(&app, &stranger, Method::GET, &path, json!(null))
            .await
            .0,
        403
    );

    assert_eq!(
        call(&app, &editor, Method::DELETE, &path, json!(null))
            .await
            .0,
        204
    );
    assert_eq!(
        call(&app, &editor, Method::GET, &path, json!(null)).await.0,
        404
    );
}

#[tokio::test]
async fn a_note_goes_with_its_issue() {
    let app = tu::spawn().await;
    let owner = app.token.clone();
    call(
        &app,
        &owner,
        Method::POST,
        "/projects",
        json!({"key": "PRIV", "name": "p"}),
    )
    .await;
    let (_, issue) = call(
        &app,
        &owner,
        Method::POST,
        "/issues",
        json!({"title": "crash", "project": "PRIV"}),
    )
    .await;
    let key = serde_json::from_str::<Value>(&issue).unwrap()["key"]
        .as_str()
        .unwrap()
        .to_string();
    call(
        &app,
        &owner,
        Method::PUT,
        &format!("/issues/{key}/private"),
        json!({"body": SECRET}),
    )
    .await;
    assert_eq!(
        call(
            &app,
            &owner,
            Method::DELETE,
            &format!("/issues/{key}"),
            json!(null)
        )
        .await
        .0,
        204
    );
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM issue_private_notes")
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert_eq!(left, 0);
}

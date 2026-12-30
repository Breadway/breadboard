//! Invite links (BB-390): one person, one role, one week.

mod common;
use common as tu;
use reqwest::{Method, StatusCode};
use serde_json::{json, Value};

struct World {
    app: tu::TestApp,
    base: String,
    http: reqwest::Client,
    owner: String,
    project: i64,
}

impl World {
    async fn new() -> Self {
        let app = tu::spawn().await;
        let mut w = Self {
            base: format!("http://{}", app.addr),
            http: reqwest::Client::new(),
            owner: format!("Bearer {}", app.token),
            app,
            project: 0,
        };
        let body = json!({ "key": "BOS", "name": "Bread OS" });
        let (_, project) = w
            .call(&w.owner, Method::POST, "/api/projects", body)
            .await;
        w.project = project["id"].as_i64().unwrap();
        w
    }

    /// Returns (user id, authorization header).
    async fn user(&self, forgejo_id: i64, login: &str, kind: &str) -> (i64, String) {
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO users (forgejo_id, login, display_name) VALUES (?1, ?2, ?2)
             ON CONFLICT(forgejo_id) DO UPDATE SET login = excluded.login RETURNING id",
        )
        .bind(forgejo_id)
        .bind(login)
        .fetch_one(&self.app.db)
        .await
        .unwrap();
        let token = format!("{login}-{kind}-token");
        sqlx::query(
            "INSERT INTO api_tokens (user_id, name, token_hash, created_at, principal_kind)
             VALUES (?1, 'test', ?2, '2026-01-01T00:00:00Z', ?3)",
        )
        .bind(id)
        .bind(breadboard_server::auth::sha256_hex(&token))
        .bind(kind)
        .execute(&self.app.db)
        .await
        .unwrap();
        (id, format!("Bearer {token}"))
    }

    async fn call(&self, who: &str, method: Method, path: &str, body: Value) -> (StatusCode, Value) {
        let mut req = self
            .http
            .request(method, format!("{}{path}", self.base))
            .json(&body);
        if !who.is_empty() {
            req = req.header("authorization", who);
        }
        let res = req.send().await.unwrap();
        let status = res.status();
        let text = res.text().await.unwrap();
        (status, serde_json::from_str(&text).unwrap_or(Value::Null))
    }

    /// Returns (invite id, secret).
    async fn invite(&self, role: &str) -> (i64, String) {
        let path = format!("/api/projects/{}/invites", self.project);
        let (status, made) = self
            .call(&self.owner, Method::POST, &path, json!({ "role": role }))
            .await;
        assert_eq!(status, StatusCode::CREATED, "{made}");
        let (page, secret) = made["url"].as_str().unwrap().split_once('#').unwrap();
        assert!(page.ends_with("/invite"), "{page}");
        (made["id"].as_i64().unwrap(), secret.to_string())
    }

    async fn accept(&self, who: &str, token: &str) -> (StatusCode, Value) {
        self.call(who, Method::POST, "/api/invites/accept", json!({ "token": token }))
            .await
    }

    /// The reason a link is refused, which preview and accept must agree on.
    async fn refused(&self, who: &str, token: &str) -> String {
        let body = json!({ "token": token });
        let (status, seen) = self
            .call(who, Method::POST, "/api/invites/preview", body)
            .await;
        assert_eq!(status, StatusCode::GONE, "{seen}");
        let (status, tried) = self.accept(who, token).await;
        assert_eq!(status, StatusCode::GONE, "{tried}");
        assert_eq!(seen["error"], tried["error"]);
        seen["error"].as_str().unwrap().to_string()
    }

    async fn role(&self, user: i64) -> Option<String> {
        sqlx::query_scalar("SELECT role FROM project_shares WHERE project_id = ?1 AND user_id = ?2")
            .bind(self.project)
            .bind(user)
            .fetch_optional(&self.app.db)
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn a_link_shows_who_invited_you_and_adds_one_person() {
    let w = World::new().await;
    let (sam, sam_auth) = w.user(2, "sam", "human").await;
    let (kim, kim_auth) = w.user(3, "kim", "human").await;
    let (_, secret) = w.invite("editor").await;

    let body = json!({ "token": secret });
    let (status, seen) = w
        .call("", Method::POST, "/api/invites/preview", body)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        seen,
        json!({ "project_name": "Bread OS", "invited_by": "tester", "role": "editor", "joined": false })
    );
    assert_eq!(w.role(sam).await, None, "looking does not join");

    let mut events = tu::EventStream::connect_with_auth(&w.base, &w.owner).await;
    let (status, joined) = w.accept(&sam_auth, &secret).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(joined["project_id"], w.project);
    assert_eq!(w.role(sam).await.as_deref(), Some("editor"));
    assert_eq!(events.next_type().await, "access.changed", "the owner reloads");
    let (_, rooms) = w
        .call(&sam_auth, Method::GET, "/api/chat/rooms", json!({}))
        .await;
    assert_eq!(rooms[0]["name"], "bos");

    assert!(w.refused(&kim_auth, &secret).await.contains("already been used"));
    assert_eq!(w.role(kim).await, None);
    // The person who used it can open it again, and the page says so.
    let body = json!({ "token": secret });
    let (status, seen) = w
        .call(&sam_auth, Method::POST, "/api/invites/preview", body)
        .await;
    assert_eq!((status, &seen["joined"]), (StatusCode::OK, &json!(true)));
    assert_eq!(w.accept(&sam_auth, &secret).await.0, StatusCode::OK);
    // But not after being removed.
    let path = format!("/api/projects/{}/shares/{sam}", w.project);
    w.call(&w.owner, Method::DELETE, &path, json!({})).await;
    assert!(w.refused(&sam_auth, &secret).await.contains("already been used"));
    assert_eq!(w.role(sam).await, None);
}

#[tokio::test]
async fn two_people_racing_for_one_link_add_one() {
    let w = World::new().await;
    let mut people = Vec::new();
    for n in 0..8 {
        people.push(w.user(10 + n, &format!("racer{n}"), "human").await);
    }
    let (_, secret) = w.invite("viewer").await;
    let tries = people.iter().map(|(_, auth)| w.accept(auth, &secret));
    let results = futures::future::join_all(tries).await;
    let joined = results.iter().filter(|(s, _)| *s == StatusCode::OK).count();
    assert_eq!(joined, 1);
    let shares: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM project_shares")
        .fetch_one(&w.app.db)
        .await
        .unwrap();
    assert_eq!(shares, 1);
}

#[tokio::test]
async fn cancelled_expired_and_wrong_links_say_why() {
    let w = World::new().await;
    let (sam, auth) = w.user(2, "sam", "human").await;
    let list = format!("/api/projects/{}/invites", w.project);

    let (id, cancelled) = w.invite("editor").await;
    let path = format!("{list}/{id}");
    let (status, _) = w.call(&w.owner, Method::DELETE, &path, json!({})).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(w.refused(&auth, &cancelled).await.contains("cancelled"));
    let (status, _) = w.call(&w.owner, Method::DELETE, &path, json!({})).await;
    assert_eq!(status, StatusCode::CONFLICT);

    let (id, expired) = w.invite("editor").await;
    let (_, open) = w.call(&w.owner, Method::GET, &list, json!({})).await;
    assert_eq!(open.as_array().unwrap().len(), 1);
    sqlx::query("UPDATE project_invites SET expires_at = '2026-01-01T00:00:00.000000000Z' WHERE id = ?1")
        .bind(id)
        .execute(&w.app.db)
        .await
        .unwrap();
    assert!(w.refused(&auth, &expired).await.contains("expired"));
    let (_, open) = w.call(&w.owner, Method::GET, &list, json!({})).await;
    assert_eq!(open, json!([]));

    assert!(w.refused(&auth, "nonsense").await.contains("isn't valid"));

    // The project changed hands after the link was made.
    let (_, stale) = w.invite("editor").await;
    sqlx::query("UPDATE projects SET owner_id = (SELECT id FROM users WHERE login = 'sam')")
        .execute(&w.app.db)
        .await
        .unwrap();
    let (_, kim) = w.user(3, "kim", "human").await;
    assert!(w.refused(&kim, &stale).await.contains("cancelled"));
    assert_eq!(w.role(sam).await, None);
}

#[tokio::test]
async fn links_expire_after_seven_days_and_only_a_hash_is_stored() {
    let w = World::new().await;
    let (_, secret) = w.invite("editor").await;
    let row: (String, String, String) =
        sqlx::query_as("SELECT token_hash, created_at, expires_at FROM project_invites")
            .fetch_one(&w.app.db)
            .await
            .unwrap();
    assert_eq!(row.0, breadboard_server::auth::sha256_hex(&secret));
    let at = |s: &str| chrono::DateTime::parse_from_rfc3339(s).unwrap();
    assert_eq!(at(&row.2) - at(&row.1), chrono::Duration::days(7));
    let path = format!("/api/projects/{}/invites", w.project);
    let (_, list) = w.call(&w.owner, Method::GET, &path, json!({})).await;
    assert!(!list.to_string().contains(&secret));
    assert!(!list.to_string().contains(&row.0));
}

#[tokio::test]
async fn only_the_owner_in_person_manages_links() {
    let w = World::new().await;
    let (_, sam) = w.user(2, "sam", "human").await;
    let (_, secret) = w.invite("editor").await;
    w.accept(&sam, &secret).await;
    let (id, unused) = w.invite("editor").await;
    let list = format!("/api/projects/{}/invites", w.project);
    let one = format!("{list}/{id}");
    // An editor cannot, and neither can an agent holding the owner's account.
    let (_, agent) = w.user(1, "tester", "agent").await;
    for (who, method, path) in [
        (&sam, Method::GET, &list),
        (&sam, Method::POST, &list),
        (&sam, Method::DELETE, &one),
        (&agent, Method::GET, &list),
        (&agent, Method::POST, &list),
        (&agent, Method::DELETE, &one),
    ] {
        let (status, _) = w
            .call(who, method.clone(), path, json!({ "role": "viewer" }))
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}");
    }
    assert_eq!(w.accept(&agent, &unused).await.0, StatusCode::FORBIDDEN);
    assert_eq!(w.accept("", &unused).await.0, StatusCode::UNAUTHORIZED);
    let (status, _) = w
        .call(&w.owner, Method::POST, &list, json!({ "role": "owner" }))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn a_link_can_raise_a_role_but_never_lowers_or_wastes_one() {
    let w = World::new().await;
    let (sam, sam_auth) = w.user(2, "sam", "human").await;
    let (kim, kim_auth) = w.user(3, "kim", "human").await;
    let (_, viewer) = w.invite("viewer").await;
    let (_, editor) = w.invite("editor").await;

    // The owner opening their own link leaves it for the right person.
    assert_eq!(w.accept(&w.owner, &viewer).await.0, StatusCode::OK);
    assert_eq!(w.accept(&sam_auth, &viewer).await.0, StatusCode::OK);
    assert_eq!(w.role(sam).await.as_deref(), Some("viewer"));
    assert_eq!(w.accept(&sam_auth, &editor).await.0, StatusCode::OK);
    assert_eq!(w.role(sam).await.as_deref(), Some("editor"));

    let (_, spare) = w.invite("viewer").await;
    assert_eq!(w.accept(&sam_auth, &spare).await.0, StatusCode::OK);
    assert_eq!(w.role(sam).await.as_deref(), Some("editor"));
    assert_eq!(w.accept(&kim_auth, &spare).await.0, StatusCode::OK);
    assert_eq!(w.role(kim).await.as_deref(), Some("viewer"));
}

// Test-only RSA key (same fixture as tests/multi_remote.rs).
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

/// Someone who has never signed in comes back from GitHub to the invite, not to
/// the GitHub App installation page. Without an invite they still go there.
#[tokio::test]
async fn signing_in_from_an_invite_skips_the_app_install_page() {
    let router = axum::Router::new()
        .route(
            "/login/oauth/access_token",
            axum::routing::post(|| async { axum::Json(json!({ "access_token": "gho_test" })) }),
        )
        .route(
            "/user",
            axum::routing::get(|| async { axum::Json(json!({ "id": 4242, "login": "newdev" })) }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let github = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let app = tu::spawn_configured(move |config| {
        config.github.app_id = "123".into();
        config.github.client_id = "cid".into();
        config.github.client_secret = "csec".into();
        config.github.private_key = TEST_KEY.into();
        config.github.api_url = github.clone();
        config.github.web_url = github;
    })
    .await;
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    for (next, lands_on) in [("/invite", "/invite"), ("/", "/auth/github/install")] {
        let url = format!("http://{}/auth/github/login?next={next}", app.addr);
        let res = http.get(url).send().await.unwrap();
        let cookies: Vec<String> = res
            .headers()
            .get_all("set-cookie")
            .iter()
            .map(|c| c.to_str().unwrap().split(';').next().unwrap().to_string())
            .collect();
        let to = res.headers()["location"].to_str().unwrap().to_string();
        let state = to
            .split_once("state=")
            .unwrap()
            .1
            .split('&')
            .next()
            .unwrap()
            .to_string();
        let url = format!(
            "http://{}/auth/github/callback?code=abc&state={state}",
            app.addr
        );
        let res = http
            .get(url)
            .header("cookie", cookies.join("; "))
            .send()
            .await
            .unwrap();
        let to = res.headers()["location"].to_str().unwrap();
        assert!(to.starts_with(lands_on), "next={next} landed on {to}");
    }
}

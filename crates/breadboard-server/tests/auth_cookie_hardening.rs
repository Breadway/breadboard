//! Cookie-authenticated API hardening (BB-327): no permissive wildcard CORS
//! and OAuth state/next cookies carry Secure when the public URL is HTTPS.

mod common;
use common as tu;
use reqwest::redirect::Policy;

#[tokio::test]
async fn api_does_not_advertise_wildcard_cors() {
    let app = tu::spawn().await;
    let client = reqwest::Client::new();
    let base = format!("http://{}", app.addr);

    let health = client
        .get(format!("{base}/healthz"))
        .header("origin", "https://evil.example")
        .send()
        .await
        .unwrap();
    assert!(
        health
            .headers()
            .get("access-control-allow-origin")
            .is_none(),
        "public endpoint must not allow arbitrary origins"
    );

    let preflight = client
        .request(reqwest::Method::OPTIONS, format!("{base}/api/me"))
        .header("origin", "https://evil.example")
        .header("access-control-request-method", "GET")
        .send()
        .await
        .unwrap();
    assert!(
        preflight
            .headers()
            .get("access-control-allow-origin")
            .is_none(),
        "authenticated API must not allow arbitrary origins"
    );
}

#[tokio::test]
async fn oauth_cookies_are_secure_when_public_url_is_https() {
    let app = tu::spawn_with_config(|config| {
        config.public_url = "https://breadboard.example".into();
        config.forgejo.oauth_client_id = "client-id".into();
    })
    .await;
    let client = reqwest::Client::builder()
        .redirect(Policy::none())
        .build()
        .unwrap();
    let response = client
        .get(format!("http://{}/auth/login?next=/settings", app.addr))
        .send()
        .await
        .unwrap();
    assert!(response.status().is_redirection());

    let cookies: Vec<String> = response
        .headers()
        .get_all("set-cookie")
        .iter()
        .map(|value| value.to_str().unwrap().to_ascii_lowercase())
        .collect();
    for name in ["bb_oauth_state=", "bb_oauth_next="] {
        let cookie = cookies
            .iter()
            .find(|cookie| cookie.starts_with(name))
            .unwrap_or_else(|| panic!("missing {name} cookie in {cookies:?}"));
        assert!(
            cookie.contains("; secure"),
            "{name} cookie is not Secure: {cookie}"
        );
    }
}

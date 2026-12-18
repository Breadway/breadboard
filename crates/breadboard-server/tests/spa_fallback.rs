//! SPA fallback scoping (BB-261): client side deep links serve index.html
//! with 200, while unknown /api and /auth paths stay 404 instead of
//! receiving the index page.

mod common;
use common as tu;

#[tokio::test]
async fn spa_deep_links_serve_index_and_unknown_api_paths_404() {
    let web = tempfile::tempdir().unwrap();
    std::fs::write(
        web.path().join("index.html"),
        "<html>spa-index-fixture</html>",
    )
    .unwrap();
    let web_dir = web.path().to_path_buf();
    let app = tu::spawn_with_config(move |config| {
        config.web_dir = Some(web_dir);
    })
    .await;
    let base = format!("http://{}", app.addr);
    let client = reqwest::Client::new();

    // Deep link: no route matches /settings, so the SPA fallback serves the
    // index file with 200 and the exact index body.
    let deep = client
        .get(format!("{base}/settings"))
        .send()
        .await
        .unwrap();
    assert_eq!(deep.status(), 200);
    assert_eq!(deep.text().await.unwrap(), "<html>spa-index-fixture</html>");

    // Unknown API and auth paths: still 404, never the index page.
    let unknown_api = client
        .get(format!("{base}/api/definitely-not-a-route"))
        .send()
        .await
        .unwrap();
    assert_eq!(unknown_api.status(), 404);

    let unknown_auth = client
        .get(format!("{base}/auth/not-a-route"))
        .send()
        .await
        .unwrap();
    assert_eq!(unknown_auth.status(), 404);
}

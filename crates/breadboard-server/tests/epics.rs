//! BB-331: list_epics computes progress for all epics in one grouped query.

mod common;
use common as tu;
use serde_json::{json, Value};

#[tokio::test]
async fn list_epics_uses_grouped_progress_and_matches_single_views() {
    let app = tu::spawn().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", app.addr);
    let auth = format!("Bearer {}", app.token);

    let project: Value = c
        .post(format!("{base}/api/projects"))
        .header("authorization", &auth)
        .json(&json!({ "key": "EPIC", "name": "Epics" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let project_id = project["id"].as_i64().unwrap();

    let mut epic_ids = Vec::new();
    for (key, title) in [
        ("ROAD-1", "first"),
        ("ROAD-2", "second"),
        ("ROAD-3", "empty"),
    ] {
        let epic: Value = c
            .post(format!("{base}/api/epics"))
            .header("authorization", &auth)
            .json(&json!({ "key": key, "title": title, "project_id": project_id }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        epic_ids.push(epic["id"].as_i64().unwrap());
    }

    for (epic_idx, status) in [
        (0, "backlog"),
        (0, "doing"),
        (0, "doing"),
        (0, "done"),
        (1, "review"),
        (1, "review"),
    ] {
        let created: Value = c
            .post(format!("{base}/api/issues"))
            .header("authorization", &auth)
            .json(&json!({
                "title": format!("child {epic_idx} {status}"),
                "project": "EPIC",
                "epic_id": epic_ids[epic_idx]
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let key = created["key"].as_str().unwrap();
        c.patch(format!("{base}/api/issues/{key}"))
            .header("authorization", &auth)
            .json(&json!({ "status": status }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
    }

    let listed: Vec<Value> = c
        .get(format!("{base}/api/epics"))
        .header("authorization", &auth)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    for (idx, key) in ["ROAD-1", "ROAD-2", "ROAD-3"].iter().enumerate() {
        let from_list = listed.iter().find(|e| e["key"] == *key).unwrap();
        let single: Value = c
            .get(format!("{base}/api/epics/{}", epic_ids[idx]))
            .header("authorization", &auth)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(from_list["progress"], single["progress"], "{key}");
        assert_eq!(from_list["total"], single["total"], "{key}");
    }

    let road1 = listed.iter().find(|e| e["key"] == "ROAD-1").unwrap();
    assert_eq!(road1["progress"]["backlog"], 1);
    assert_eq!(road1["progress"]["doing"], 2);
    assert_eq!(road1["progress"]["done"], 1);
    assert_eq!(road1["total"], 4);
    let road2 = listed.iter().find(|e| e["key"] == "ROAD-2").unwrap();
    assert_eq!(road2["progress"]["review"], 2);
    assert_eq!(road2["total"], 2);
    let road3 = listed.iter().find(|e| e["key"] == "ROAD-3").unwrap();
    assert_eq!(road3["total"], 0);

    let grouped = breadboard_server::store::epic_progress_for(&app.db, &epic_ids)
        .await
        .unwrap();
    assert_eq!(grouped.len(), 3);
    for id in &epic_ids {
        let one = breadboard_server::store::epic_progress(&app.db, *id)
            .await
            .unwrap();
        assert_eq!(grouped[id], one);
    }
}

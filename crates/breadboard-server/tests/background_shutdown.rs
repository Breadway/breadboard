//! Background loops subscribe to the shared shutdown signal and drain.

mod common;
use common as tu;

use std::time::Duration;

use breadboard_server::{
    agent_events, agent_prune, approvals, artifacts, automation, db, device, notify, reviews, sync,
    uploads,
};

#[tokio::test]
async fn background_loops_stop_when_shutdown_is_signalled() {
    let app = tu::spawn().await;
    let state = app.state.clone();
    let handles = vec![
        db::spawn_wal_maintenance(
            state.db.clone(),
            state.config.database_path.clone(),
            state.shutdown.subscribe(),
        ),
        artifacts::spawn_expiry_sweep(state.clone()),
        uploads::spawn_sweep(state.clone()),
        sync::spawn_reconcile(state.clone()),
        agent_events::spawn_pruner(state.clone()),
        agent_prune::spawn_pruner(state.clone()),
        notify::spawn_daily_digest(state.clone()),
        reviews::spawn_escalation(state.clone()),
        approvals::spawn_expiry_sweep(state.clone()),
        device::spawn_expiry_sweep(state.clone()),
        automation::spawn_sweep_scheduler(state.clone()),
    ];

    // Let each loop enter its wait before signalling shutdown.
    tokio::time::sleep(Duration::from_millis(50)).await;
    app.state.shutdown.send_replace(true);

    let joined = tokio::time::timeout(Duration::from_secs(5), async {
        for handle in handles {
            let _ = handle.await;
        }
    })
    .await;
    assert!(joined.is_ok(), "background loops must stop after shutdown");
}

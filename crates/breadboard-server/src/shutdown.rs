//! Shared shutdown signal helpers for background loops.
//!
//! The HTTP server flips `AppState::shutdown` to `true` when SIGTERM/SIGINT
//! arrives. Background loops subscribe to that watch channel and stop between
//! units of work, so `main` can drain them instead of dropping in-flight work
//! when the runtime exits.

use tokio::sync::watch;

/// Resolve once shutdown has been requested, or when the sender is dropped.
/// Returns immediately if the channel is already `true`.
pub async fn cancelled(rx: &mut watch::Receiver<bool>) {
    if *rx.borrow() {
        return;
    }
    while rx.changed().await.is_ok() {
        if *rx.borrow() {
            return;
        }
    }
}

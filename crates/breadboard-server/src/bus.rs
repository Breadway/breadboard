//! In-process fan-out of [`BoardEvent`]s to every connected SSE client.
//!
//! Milestone 7 adds a second subscriber here that forwards events to
//! `bread-emit` (`bread.board.*`) and breadbar.

use std::sync::Arc;

use breadboard_core::BoardEvent;
use tokio::sync::broadcast;

/// One event on the bus. `audience` is set when access cannot be read from the
/// database at delivery time, for example after the row was deleted.
#[derive(Debug, Clone)]
pub struct Published {
    pub event: BoardEvent,
    pub audience: Option<Arc<[i64]>>,
}

#[derive(Clone)]
pub struct Bus {
    tx: broadcast::Sender<Published>,
}

impl Bus {
    pub fn new() -> Self {
        let (tx, _rx) = broadcast::channel(256);
        Self { tx }
    }

    /// Publish an event. It is not an error if there are no subscribers.
    pub fn publish(&self, event: BoardEvent) {
        let _ = self.tx.send(Published {
            event,
            audience: None,
        });
    }

    /// Publish an event to exactly these users.
    pub fn publish_to(&self, event: BoardEvent, users: Vec<i64>) {
        let _ = self.tx.send(Published {
            event,
            audience: Some(users.into()),
        });
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Published> {
        self.tx.subscribe()
    }
}

impl Default for Bus {
    fn default() -> Self {
        Self::new()
    }
}

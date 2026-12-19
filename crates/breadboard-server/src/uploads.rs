//! Upload file lifecycle: deletion helpers, unattached chat upload expiry and
//! periodic reconciliation of database rows against the uploads directory.

use std::collections::HashSet;
use std::path::{Component, Path as FsPath, PathBuf};
use std::time::{Duration as StdDuration, SystemTime};

use chrono::{Duration, Utc};

use crate::error::{AppError, AppResult};
use crate::AppState;

/// Unattached chat uploads are abandoned drafts and expire like the shortest
/// artifact retention window.
pub const CHAT_UNATTACHED_RETENTION_DAYS: i64 = 30;

/// An unreferenced file younger than this may belong to an upload still in
/// flight before its database row is inserted.
pub const ORPHAN_FILE_GRACE_HOURS: i64 = 24;

fn safe_join(base: &FsPath, stored: &str) -> Option<PathBuf> {
    let relative = FsPath::new(stored);
    if relative
        .components()
        .any(|c| !matches!(c, Component::Normal(_)))
    {
        return None;
    }
    Some(base.join(relative))
}

/// Best-effort removal of stored upload files after their database rows are
/// gone. Missing files are fine; other failures are logged and left for the
/// orphan sweep.
pub async fn remove_stored(base: &FsPath, paths: &[String]) {
    for stored in paths {
        let Some(path) = safe_join(base, stored) else {
            tracing::warn!(stored = %stored, "upload delete: invalid stored path");
            continue;
        };
        match tokio::fs::remove_file(&path).await {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                tracing::warn!(path = %path.display(), %error, "upload delete: could not remove file");
            }
        }
    }
}

/// Delete abandoned chat upload rows (never attached to a message) older than
/// the retention window, then remove their files.
pub async fn purge_unattached_chat_uploads(state: &AppState) -> AppResult<usize> {
    let cutoff = (Utc::now() - Duration::days(CHAT_UNATTACHED_RETENTION_DAYS)).to_rfc3339();
    let mut tx = crate::db::begin_write(&state.db).await?;
    let rows: Vec<(i64, String)> = sqlx::query_as(
        "SELECT id, path FROM chat_uploads
          WHERE message_id IS NULL AND created_at <= ?1",
    )
    .bind(&cutoff)
    .fetch_all(&mut *tx)
    .await?;
    for (id, _) in &rows {
        sqlx::query("DELETE FROM chat_uploads WHERE id = ?1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    let count = rows.len();
    let paths: Vec<String> = rows.into_iter().map(|(_, path)| path).collect();
    remove_stored(&state.config.uploads_dir(), &paths).await;
    Ok(count)
}

fn collect_files(
    dir: &FsPath,
    base: &FsPath,
    out: &mut Vec<(String, PathBuf, SystemTime)>,
) -> std::io::Result<()> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            collect_files(&path, base, out)?;
        } else if file_type.is_file() {
            let modified = entry.metadata()?.modified()?;
            if let Ok(relative) = path.strip_prefix(base) {
                out.push((
                    relative.to_string_lossy().replace('\\', "/"),
                    path,
                    modified,
                ));
            }
        }
    }
    Ok(())
}

/// Reconcile the uploads directory against artifact and chat upload rows.
/// Unreferenced files older than the grace window are removed.
pub async fn purge_orphan_files(state: &AppState) -> AppResult<usize> {
    let referenced: Vec<String> = sqlx::query_scalar(
        "SELECT path FROM issue_artifacts
         UNION
         SELECT path FROM chat_uploads",
    )
    .fetch_all(&state.db)
    .await?;
    let referenced: HashSet<String> = referenced.into_iter().collect();
    let base = state.config.uploads_dir();
    let mut files = Vec::new();
    if let Err(error) = collect_files(&base, &base, &mut files) {
        return Err(AppError::Other(anyhow::anyhow!(
            "scanning upload dir: {error}"
        )));
    }
    let cutoff = SystemTime::now()
        .checked_sub(StdDuration::from_secs(
            ORPHAN_FILE_GRACE_HOURS as u64 * 60 * 60,
        ))
        .unwrap_or(SystemTime::UNIX_EPOCH);
    let mut removed = 0usize;
    for (stored, path, modified) in files {
        if referenced.contains(&stored) || modified > cutoff {
            continue;
        }
        match tokio::fs::remove_file(&path).await {
            Ok(()) => removed += 1,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                tracing::warn!(path = %path.display(), %error, "upload orphan sweep: could not remove file");
            }
        }
    }
    Ok(removed)
}

/// One pass of unattached-upload expiry plus orphan-file reconciliation.
pub async fn sweep(state: &AppState) -> AppResult<(usize, usize)> {
    let expired = purge_unattached_chat_uploads(state).await?;
    let orphans = purge_orphan_files(state).await?;
    Ok((expired, orphans))
}

pub fn spawn_sweep(state: AppState) -> tokio::task::JoinHandle<()> {
    let mut shutdown = state.shutdown.subscribe();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(24 * 60 * 60));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            if *shutdown.borrow() {
                break;
            }
            tokio::select! {
                _ = crate::shutdown::cancelled(&mut shutdown) => break,
                _ = tick.tick() => {}
            }
            if *shutdown.borrow() {
                break;
            }
            if let Err(error) = sweep(&state).await {
                tracing::warn!(%error, "upload sweep failed");
            }
        }
    })
}

//! Streaming file transfer helpers for uploads and downloads.
//!
//! Downloads stream the stored file in fixed-size chunks instead of reading it
//! into memory, and multipart uploads spool to a temporary file while
//! enforcing the size cap, then move the file into place.

use std::fmt;
use std::path::{Path, PathBuf};

use axum::body::{Body, Bytes};
use axum::extract::multipart::Field;
use futures::stream;
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Chunk size for streamed download bodies.
pub const STREAM_CHUNK_BYTES: usize = 64 * 1024;

#[derive(Debug)]
pub enum SpoolError {
    TooLarge,
    Io(std::io::Error),
    Multipart(String),
}

impl fmt::Display for SpoolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SpoolError::TooLarge => write!(f, "file is larger than the allowed limit"),
            SpoolError::Io(error) => write!(f, "{error}"),
            SpoolError::Multipart(error) => write!(f, "reading file: {error}"),
        }
    }
}

impl std::error::Error for SpoolError {}

/// A streamed file body. The file is opened before the response is built so a
/// missing file maps to 404 instead of a broken stream.
pub async fn stream_file_body(path: &Path) -> std::io::Result<Body> {
    let file = File::open(path).await?;
    Ok(body_from_file(file))
}

fn body_from_file(file: File) -> Body {
    let frames = stream::unfold((file, false), |(mut file, finished)| async move {
        if finished {
            return None;
        }
        let mut buf = vec![0u8; STREAM_CHUNK_BYTES];
        match file.read(&mut buf).await {
            Ok(0) => None,
            Ok(n) => {
                buf.truncate(n);
                Some((Ok::<Bytes, std::io::Error>(Bytes::from(buf)), (file, false)))
            }
            Err(error) => Some((Err(error), (file, true))),
        }
    });
    Body::from_stream(frames)
}

/// A temporary file receiving one multipart field. Dropping it removes the
/// temporary file unless it has been persisted to its final path.
pub struct SpooledFile {
    path: Option<PathBuf>,
    size: usize,
}

impl SpooledFile {
    pub fn size(&self) -> usize {
        self.size
    }

    /// Move the spooled file to its final path.
    pub async fn persist_to(mut self, dest: &Path) -> std::io::Result<()> {
        let temp = self
            .path
            .take()
            .expect("a spooled file is only persisted once");
        match tokio::fs::rename(&temp, dest).await {
            Ok(()) => Ok(()),
            Err(error) => {
                let _ = tokio::fs::remove_file(&temp).await;
                Err(error)
            }
        }
    }
}

impl Drop for SpooledFile {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Stream one multipart field to a temporary file under `dir`, enforcing
/// `max_bytes` while reading instead of buffering the whole part in memory.
pub async fn spool_field(
    field: &mut Field<'_>,
    dir: &Path,
    max_bytes: usize,
) -> Result<SpooledFile, SpoolError> {
    tokio::fs::create_dir_all(dir)
        .await
        .map_err(SpoolError::Io)?;
    let path = dir.join(format!(".upload-{}.tmp", crate::auth::random_token()));
    let mut file = File::create(&path).await.map_err(SpoolError::Io)?;
    let mut spooled = SpooledFile {
        path: Some(path),
        size: 0,
    };
    loop {
        match field.chunk().await {
            Ok(Some(chunk)) => {
                let next = spooled
                    .size
                    .checked_add(chunk.len())
                    .ok_or(SpoolError::TooLarge)?;
                if next > max_bytes {
                    return Err(SpoolError::TooLarge);
                }
                file.write_all(&chunk).await.map_err(SpoolError::Io)?;
                spooled.size = next;
            }
            Ok(None) => break,
            Err(error) => return Err(SpoolError::Multipart(error.to_string())),
        }
    }
    file.flush().await.map_err(SpoolError::Io)?;
    drop(file);
    Ok(spooled)
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::StreamExt;

    #[tokio::test]
    async fn streams_a_large_file_in_multiple_chunks() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("large.bin");
        let data: Vec<u8> = (0..(STREAM_CHUNK_BYTES * 3 + 137))
            .map(|i| (i % 251) as u8)
            .collect();
        tokio::fs::write(&path, &data).await.unwrap();

        let body = stream_file_body(&path).await.unwrap();
        let mut frames = 0usize;
        let mut seen = Vec::new();
        let mut stream = body.into_data_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.unwrap();
            frames += 1;
            seen.extend_from_slice(&chunk);
        }
        assert!(
            frames >= 3,
            "expected chunked streaming, got {frames} frame(s)"
        );
        assert_eq!(seen, data);
    }

    #[tokio::test]
    async fn missing_file_fails_before_building_a_body() {
        let tmp = tempfile::tempdir().unwrap();
        let err = stream_file_body(&tmp.path().join("nope.bin"))
            .await
            .expect_err("missing file must fail");
        assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
    }

    #[tokio::test]
    async fn spooled_file_drop_removes_temp_and_persist_moves_it() {
        let tmp = tempfile::tempdir().unwrap();
        let temp_path = tmp.path().join("drop.tmp");
        tokio::fs::write(&temp_path, b"x").await.unwrap();
        let spooled = SpooledFile {
            path: Some(temp_path.clone()),
            size: 1,
        };
        drop(spooled);
        assert!(!temp_path.exists(), "drop must remove the temporary file");

        let temp_path = tmp.path().join("keep.tmp");
        tokio::fs::write(&temp_path, b"payload").await.unwrap();
        let spooled = SpooledFile {
            path: Some(temp_path.clone()),
            size: 7,
        };
        let dest = tmp.path().join("final.bin");
        spooled.persist_to(&dest).await.unwrap();
        assert!(!temp_path.exists());
        assert_eq!(tokio::fs::read(&dest).await.unwrap(), b"payload");
    }
}

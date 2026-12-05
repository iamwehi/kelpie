//! Sending a file to a bridge in chunks, resuming after a dropped connection.

use std::{io, time::Duration};

use kelpie_proto::{NewUpload, Uploaded};

use crate::{BridgeClient, ClientError};

/// Largest chunk this client sends, whatever the host allows.
pub const MAX_CHUNK: u64 = 1024 * 1024;
/// Tries per request before giving up.
const ATTEMPTS: u32 = 5;

/// Where a file's bytes come from. Called on a blocking thread; may block.
pub trait ChunkSource: Send + 'static {
    /// The next bytes, at most `max` (fewer only at the end); empty once everything was read.
    fn read(&mut self, max: usize) -> io::Result<Vec<u8>>;
}

/// Why an upload failed.
#[derive(Debug, thiserror::Error)]
pub enum UploadError {
    #[error(transparent)]
    Client(#[from] ClientError),
    #[error("cannot read the file: {0}")]
    Read(#[source] io::Error),
    #[error("the host lost track of the upload")]
    Lost,
}

/// Sends `source` as a file named `name` (`size` bytes, when known); `progress` hears the bytes
/// the host has after each chunk. Failed requests are retried, resuming where the host stopped.
/// On failure the partial upload is cancelled.
pub async fn send(
    client: &BridgeClient,
    name: &str,
    size: Option<u64>,
    source: Box<dyn ChunkSource>,
    progress: impl Fn(u64) + Send,
) -> Result<Uploaded, UploadError> {
    let request = NewUpload {
        name: name.to_owned(),
        size,
    };
    let started = retry(|| client.start_upload(&request)).await?;
    let id = started.upload_id;
    let result = send_chunks(client, &id, started.chunk_bytes, source, progress).await;
    if result.is_err() {
        let _ = client.cancel_upload(&id).await;
    }
    result
}

async fn send_chunks(
    client: &BridgeClient,
    id: &str,
    chunk_bytes: u64,
    mut source: Box<dyn ChunkSource>,
    progress: impl Fn(u64) + Send,
) -> Result<Uploaded, UploadError> {
    let max = usize::try_from(chunk_bytes.clamp(1, MAX_CHUNK)).unwrap_or(1);
    let mut offset = 0;
    loop {
        let (back, read) = tokio::task::spawn_blocking(move || {
            let read = source.read(max);
            (source, read)
        })
        .await
        .map_err(|e| UploadError::Read(io::Error::other(e)))?;
        source = back;
        let chunk = read.map_err(UploadError::Read)?;
        if chunk.is_empty() {
            break;
        }
        offset = send_chunk(client, id, offset, chunk).await?;
        progress(offset);
    }
    Ok(retry(|| client.finish_upload(id)).await?)
}

/// Sends one chunk at `offset`; returns the next offset. After a failure, asks the host how much
/// it has: the chunk may have arrived even though the answer did not.
async fn send_chunk(
    client: &BridgeClient,
    id: &str,
    offset: u64,
    chunk: Vec<u8>,
) -> Result<u64, UploadError> {
    let end = offset + chunk.len() as u64;
    let mut attempt = 0;
    loop {
        let error = match client.upload_chunk(id, offset, chunk.clone()).await {
            Ok(p) if p.received == end => return Ok(end),
            Ok(_) => return Err(UploadError::Lost),
            Err(e) if resumable(&e) && attempt + 1 < ATTEMPTS => e,
            Err(e) => return Err(e.into()),
        };
        attempt += 1;
        tracing::debug!(%error, attempt, "chunk failed; resuming");
        tokio::time::sleep(backoff(attempt)).await;
        match retry(|| client.upload_progress(id)).await?.received {
            r if r == end => return Ok(end),
            r if r == offset => continue,
            _ => return Err(UploadError::Lost),
        }
    }
}

/// Runs `request` until it succeeds, retrying transport failures.
async fn retry<T, F: Future<Output = Result<T, ClientError>>>(
    mut request: impl FnMut() -> F,
) -> Result<T, ClientError> {
    let mut attempt = 0;
    loop {
        match request().await {
            Err(e) if transient(&e) && attempt + 1 < ATTEMPTS => {
                attempt += 1;
                tracing::debug!(error = %e, attempt, "upload request failed; retrying");
                tokio::time::sleep(backoff(attempt)).await;
            }
            other => return other,
        }
    }
}

/// The connection failed; the request may or may not have arrived.
fn transient(e: &ClientError) -> bool {
    matches!(e, ClientError::Connect(_) | ClientError::Http(_))
}

/// A chunk worth retrying: the connection failed, or the host's position differs from ours (an
/// earlier attempt arrived, or is still being written).
fn resumable(e: &ClientError) -> bool {
    transient(e) || matches!(e, ClientError::Status { status: 409, .. })
}

fn backoff(attempt: u32) -> Duration {
    Duration::from_millis(250 << attempt.min(4))
}

/// A [`ChunkSource`] over any reader, filling each chunk as far as it can.
#[derive(Debug)]
pub struct ReadSource<R>(pub R);

impl<R: io::Read + Send + 'static> ChunkSource for ReadSource<R> {
    fn read(&mut self, max: usize) -> io::Result<Vec<u8>> {
        let mut buf = vec![0; max];
        let mut filled = 0;
        while filled < max {
            match self.0.read(&mut buf[filled..]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        buf.truncate(filled);
        Ok(buf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Hands out at most 3 bytes per `read`, like a slow stream.
    struct Trickle(io::Cursor<Vec<u8>>);

    impl io::Read for Trickle {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = buf.len().min(3);
            self.0.read(&mut buf[..n])
        }
    }

    #[test]
    fn read_source_fills_whole_chunks() {
        let mut source = ReadSource(Trickle(io::Cursor::new((0..10).collect())));
        assert_eq!(source.read(4).unwrap(), [0, 1, 2, 3]);
        assert_eq!(source.read(4).unwrap(), [4, 5, 6, 7]);
        assert_eq!(source.read(4).unwrap(), [8, 9]);
        assert!(source.read(4).unwrap().is_empty());
    }

    #[test]
    fn backoff_grows_and_stops_growing() {
        assert_eq!(backoff(1), Duration::from_millis(500));
        assert_eq!(backoff(4), Duration::from_secs(4));
        assert_eq!(backoff(9), Duration::from_secs(4));
    }
}

//! Byte-stream transports to a bridge. The HTTP client runs unchanged on top of any of them.

use std::{future::Future, io, pin::Pin};

use tokio::io::{AsyncRead, AsyncWrite};

/// A bidirectional byte stream to the bridge's HTTP endpoint.
pub trait Stream: AsyncRead + AsyncWrite + Send + Unpin + 'static {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin + 'static> Stream for T {}

/// A boxed [`Stream`].
pub type BoxStream = Box<dyn Stream>;

/// Future returned by [`Connector::connect`].
pub type ConnectFuture<'a> = Pin<Box<dyn Future<Output = io::Result<BoxStream>> + Send + 'a>>;

/// Opens new streams to one bridge.
pub trait Connector: Send + Sync + std::fmt::Debug {
    /// Opens a new stream (one HTTP connection).
    fn connect(&self) -> ConnectFuture<'_>;
}

/// Connects to a bridge's unix socket on this machine.
#[derive(Debug, Clone)]
pub struct UnixConnector {
    path: std::path::PathBuf,
}

impl UnixConnector {
    pub fn new(path: impl Into<std::path::PathBuf>) -> Self {
        Self { path: path.into() }
    }
}

impl Connector for UnixConnector {
    fn connect(&self) -> ConnectFuture<'_> {
        Box::pin(async move {
            let stream = tokio::net::UnixStream::connect(&self.path).await?;
            Ok(Box::new(stream) as BoxStream)
        })
    }
}

#[cfg(test)]
mod tests {
    use std::{
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
        time::Duration,
    };

    use tokio::{net::UnixListener, time::timeout};

    use super::*;

    const WAIT: Duration = Duration::from_secs(5);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> (Self, PathBuf) {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let pid = std::process::id();
            let dir = std::env::temp_dir().join(format!("kt{pid}-{n}"));
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("s");
            assert!(path.as_os_str().len() < 104, "{}", path.display());
            (Self(dir), path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[tokio::test]
    async fn connects_to_a_bound_socket() {
        let (_dir, path) = TempDir::new();
        let listener = UnixListener::bind(&path).unwrap();
        let accepted = tokio::spawn(async move {
            drop(listener.accept().await.unwrap());
        });
        let stream = timeout(WAIT, UnixConnector::new(&path).connect())
            .await
            .expect("timed out")
            .expect("connect");
        timeout(WAIT, accepted)
            .await
            .expect("accept timed out")
            .expect("accept panicked");
        drop(stream);
    }

    #[tokio::test]
    async fn errors_when_nothing_is_listening() {
        let (_dir, path) = TempDir::new();
        let Err(error) = timeout(WAIT, UnixConnector::new(path).connect())
            .await
            .expect("timed out")
        else {
            panic!("connected without a listener");
        };
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }
}

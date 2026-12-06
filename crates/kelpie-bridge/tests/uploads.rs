//! Files from the app in chunks: kelpie-core's uploader → HTTP → bridge → disk.

use std::{
    io,
    path::Path,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    task::{Context, Poll},
    time::Duration,
};

use kelpie_bridge::{BridgeOptions, uploads::UploadPolicy};
use kelpie_core::{
    BridgeClient, ClientError,
    transport::{BoxStream, ConnectFuture, Connector, UnixConnector},
    upload::{self, ReadSource, UploadError},
};
use kelpie_herdr::fake::FakeHerdr;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio_util::sync::CancellationToken;

const MIB: u64 = 1024 * 1024;

struct Env {
    dir: tempfile::TempDir,
    _herdr: FakeHerdr,
    socket: std::path::PathBuf,
    client: BridgeClient,
    shutdown: CancellationToken,
}

impl Drop for Env {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

impl Env {
    fn uploads(&self) -> std::path::PathBuf {
        self.dir.path().join("uploads")
    }

    fn files(&self) -> Vec<String> {
        std::fs::read_dir(self.uploads())
            .map(|d| {
                d.flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default()
    }
}

async fn start(uploads: impl FnOnce(&Path) -> UploadPolicy) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let herdr = FakeHerdr::start(dir.path().join("herdr.sock"));
    let socket = dir.path().join("bridge.sock");
    let shutdown = CancellationToken::new();
    tokio::spawn(kelpie_bridge::run(
        BridgeOptions {
            host_id: "host-1".into(),
            host_label: "testbox".into(),
            backend: kelpie_bridge::backend::BackendTarget::Herdr(herdr.path().to_owned()),
            api_socket: socket.clone(),
            event_buffer: 64,
            sessions: Default::default(),
            transcripts: Default::default(),
            terminal: Default::default(),
            revoked_file: None,
            push: Default::default(),
            uploads: uploads(&dir.path().join("uploads")),
        },
        shutdown.clone(),
    ));
    let client = BridgeClient::new(Arc::new(UnixConnector::new(&socket)), "test-device");
    for _ in 0..200 {
        if client.info().await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Env {
        dir,
        _herdr: herdr,
        socket,
        client,
        shutdown,
    }
}

fn data(len: u64) -> Vec<u8> {
    (0..len).map(|i| (i * 7 % 251) as u8).collect()
}

async fn send(
    client: &BridgeClient,
    name: &str,
    size: Option<u64>,
    bytes: Vec<u8>,
) -> (Result<kelpie_proto::Uploaded, UploadError>, Vec<u64>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let result = upload::send(
        client,
        name,
        size,
        Box::new(ReadSource(io::Cursor::new(bytes))),
        move |sent| log.lock().unwrap().push(sent),
    )
    .await;
    let seen = seen.lock().unwrap().clone();
    (result, seen)
}

fn status(e: UploadError) -> (u16, String) {
    match e {
        UploadError::Client(ClientError::Status { status, problem }) => {
            (status, problem.and_then(|p| p.detail).unwrap_or_default())
        }
        other => panic!("expected an HTTP status, got {other}"),
    }
}

#[tokio::test]
async fn a_file_arrives_in_chunks_and_its_path_is_returned() {
    let env = start(|dir| UploadPolicy::in_dir(dir, 10 * MIB)).await;
    let info = env.client.info().await.unwrap();
    assert!(info.capabilities.contains(&"uploads".to_owned()));
    assert_eq!(info.max_upload_bytes, Some(10 * MIB));

    let bytes = data(2 * MIB + 123);
    let (saved, progress) = send(
        &env.client,
        "Screen shot/../ü.png",
        Some(bytes.len() as u64),
        bytes.clone(),
    )
    .await;
    let saved = saved.unwrap();
    assert!(
        saved.path.starts_with(env.uploads().to_str().unwrap()),
        "{}",
        saved.path
    );
    assert!(saved.path.ends_with("-upload.png"), "{}", saved.path);
    assert_eq!(std::fs::read(&saved.path).unwrap(), bytes);
    assert_eq!(progress, [MIB, 2 * MIB, 2 * MIB + 123]);
}

#[tokio::test]
async fn dropped_replies_are_resumed_without_losing_or_repeating_bytes() {
    let env = start(|dir| UploadPolicy::in_dir(dir, 10 * MIB)).await;
    let flaky = BridgeClient::new(
        Arc::new(DropEverySecondPut {
            inner: UnixConnector::new(&env.socket),
            puts: Arc::new(AtomicUsize::new(0)),
        }),
        "test-device",
    );
    let bytes = data(3 * MIB + 1);
    let (saved, progress) = send(&flaky, "big.bin", None, bytes.clone()).await;
    let saved = saved.unwrap();
    assert_eq!(std::fs::read(&saved.path).unwrap(), bytes);
    assert_eq!(progress.last(), Some(&(3 * MIB + 1)));
    assert!(progress.is_sorted(), "{progress:?}");
}

#[tokio::test]
async fn too_large_files_are_refused_and_leave_nothing_behind() {
    let env = start(|dir| UploadPolicy::in_dir(dir, MIB + 10)).await;
    // Size announced: refused before anything is sent.
    let (result, progress) = send(&env.client, "a.bin", Some(MIB + 11), data(MIB + 11)).await;
    let (code, detail) = status(result.unwrap_err());
    assert_eq!(code, 413);
    assert!(detail.contains(&(MIB + 10).to_string()), "{detail}");
    assert!(progress.is_empty());
    // Size unknown: refused at the chunk that goes over, and the partial file is removed.
    let (result, progress) = send(&env.client, "b.bin", None, data(2 * MIB)).await;
    assert_eq!(status(result.unwrap_err()).0, 413);
    assert_eq!(progress, [MIB]);
    assert!(env.files().is_empty(), "{:?}", env.files());
}

#[tokio::test]
async fn empty_files_and_wrong_sizes_are_refused() {
    let env = start(|dir| UploadPolicy::in_dir(dir, MIB)).await;
    let (result, _) = send(&env.client, "e", None, Vec::new()).await;
    assert_eq!(status(result.unwrap_err()).0, 422);
    let (result, _) = send(&env.client, "short", Some(10), data(4)).await;
    assert_eq!(status(result.unwrap_err()).0, 422);
    assert!(env.files().is_empty(), "{:?}", env.files());
}

#[tokio::test]
async fn uploads_can_be_turned_off() {
    let env = start(|_| UploadPolicy::disabled()).await;
    let info = env.client.info().await.unwrap();
    assert!(!info.capabilities.contains(&"uploads".to_owned()));
    assert_eq!(info.max_upload_bytes, None);
    let (result, _) = send(&env.client, "a.txt", Some(1), vec![1]).await;
    assert_eq!(status(result.unwrap_err()).0, 403);
}

/// Connects normally, but hides the answer to every second `PUT` (a chunk) as if the connection
/// dropped after the request was sent.
#[derive(Debug)]
struct DropEverySecondPut {
    inner: UnixConnector,
    puts: Arc<AtomicUsize>,
}

impl Connector for DropEverySecondPut {
    fn connect(&self) -> ConnectFuture<'_> {
        Box::pin(async move {
            let inner = self.inner.connect().await?;
            Ok(Box::new(Flaky {
                inner,
                puts: self.puts.clone(),
                drop_reply: None,
            }) as BoxStream)
        })
    }
}

struct Flaky {
    inner: BoxStream,
    puts: Arc<AtomicUsize>,
    /// Decided by the first bytes of the request.
    drop_reply: Option<bool>,
}

impl AsyncRead for Flaky {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.drop_reply == Some(true) {
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for Flaky {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        if self.drop_reply.is_none() {
            let put = buf.starts_with(b"PUT ");
            self.drop_reply = Some(put && self.puts.fetch_add(1, Ordering::SeqCst) % 2 == 1);
        }
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

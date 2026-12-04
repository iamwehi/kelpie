//! `Client` against a peer that does not speak a well-formed herdr response.

use kelpie_herdr::{CallError, Client, wire::WireError};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::UnixListener,
};

fn peer(bytes: &'static [u8]) -> (tempfile::TempDir, Client) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("herdr.sock");
    let listener = UnixListener::bind(&path).unwrap();
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut reader = BufReader::new(read);
        let mut request = Vec::new();
        reader.read_until(b'\n', &mut request).await.unwrap();
        if !bytes.is_empty() {
            write.write_all(bytes).await.unwrap();
        }
        write.shutdown().await.unwrap();
    });
    (dir, Client::new(path))
}

#[tokio::test]
async fn event_on_a_request_is_a_shape_error() {
    let (_dir, client) = peer(b"{\"event\":\"x\",\"data\":{}}\n");
    let err = client.ping().await.unwrap_err();
    assert!(
        matches!(
            err,
            CallError::Wire(WireError::Shape("event on a request connection"))
        ),
        "{err:?}"
    );
}

#[tokio::test]
async fn eof_before_a_response_is_closed() {
    let (_dir, client) = peer(b"");
    let err = client.ping().await.unwrap_err();
    assert!(matches!(err, CallError::Closed), "{err:?}");
}

#[tokio::test]
async fn ok_result_for_ping_is_unexpected() {
    let (_dir, client) = peer(b"{\"id\":\"1\",\"result\":{\"type\":\"ok\"}}\n");
    let err = client.ping().await.unwrap_err();
    assert!(
        matches!(err, CallError::UnexpectedResult { method: "ping" }),
        "{err:?}"
    );
}

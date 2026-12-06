//! HTTP/1.1 client for the bridge API, over any [`Connector`].

use std::{collections::VecDeque, sync::Arc};

use bytes::Bytes;
use http::{Request, header};
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Incoming;
use hyper_util::rt::TokioIo;
use kelpie_proto::{
    AgentList, DEVICE_HEADER, Event, EventDecodeError, Info, NewSession, NewUpload, PaneInput,
    PaneOutput, Problem, PushSubscription, SessionOptions, SessionStarted, Transcript,
    UploadProgress, UploadStarted, Uploaded,
};
use serde::de::DeserializeOwned;

use crate::{
    sse::{SseEvent, SseParser, TooLarge},
    terminal::TerminalStream,
    transport::Connector,
};

const MAX_JSON_BODY: usize = 8 * 1024 * 1024;

/// Errors talking to a bridge.
#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    /// The transport could not open a stream.
    #[error("cannot connect to the bridge: {0}")]
    Connect(#[source] std::io::Error),
    /// HTTP protocol failure.
    #[error("HTTP error: {0}")]
    Http(#[from] hyper::Error),
    /// The bridge answered with an error status.
    #[error("bridge returned {status}{}", problem.as_ref().and_then(|p| p.detail.as_deref()).map(|d| format!(": {d}")).unwrap_or_default())]
    Status {
        status: u16,
        /// RFC 9457 details, if the body had them.
        problem: Option<Problem>,
    },
    /// The response body was too large.
    #[error("response body too large")]
    TooLarge,
    /// The response body was not the expected JSON.
    #[error("invalid response: {0}")]
    Decode(#[from] serde_json::Error),
    /// The event stream was malformed.
    #[error("invalid event stream: {0}")]
    Events(String),
    /// The bridge did not accept the WebSocket upgrade properly.
    #[error("WebSocket handshake failed: {0}")]
    Handshake(String),
    /// The WebSocket failed after it was established.
    #[error("WebSocket error: {0}")]
    WebSocket(#[from] tokio_tungstenite::tungstenite::Error),
}

impl From<TooLarge> for ClientError {
    fn from(_: TooLarge) -> Self {
        Self::TooLarge
    }
}

#[derive(Debug, Clone)]
pub struct BridgeClient {
    connector: Arc<dyn Connector>,
    device_id: String,
}

impl BridgeClient {
    /// A client identifying itself as `device_id` (sent as `X-Kelpie-Device`).
    pub fn new(connector: Arc<dyn Connector>, device_id: impl Into<String>) -> Self {
        Self {
            connector,
            device_id: device_id.into(),
        }
    }

    async fn send(
        &self,
        method: http::Method,
        path: &str,
        extra: &[(&str, &str)],
        body: Option<Vec<u8>>,
    ) -> Result<http::Response<Incoming>, ClientError> {
        let stream = self
            .connector
            .connect()
            .await
            .map_err(ClientError::Connect)?;
        let (mut sender, connection) =
            hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
        tokio::spawn(async move {
            if let Err(error) = connection.await {
                tracing::debug!(%error, "bridge connection ended");
            }
        });
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, "kelpie-bridge")
            .header(DEVICE_HEADER, &self.device_id);
        for (name, value) in extra {
            request = request.header(*name, *value);
        }
        let typed = extra
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case(header::CONTENT_TYPE.as_str()));
        if body.is_some() && !typed {
            request = request.header(header::CONTENT_TYPE, "application/json");
        }
        let request = request
            .body(Full::new(Bytes::from(body.unwrap_or_default())))
            .expect("valid request");
        let response = sender.send_request(request).await?;
        if response.status().is_success() {
            return Ok(response);
        }
        Err(status_error(response).await)
    }

    /// `GET /v1/panes/{id}/terminal`: attaches to the pane's live terminal at `cols` × `rows`.
    pub async fn terminal(
        &self,
        pane_id: &str,
        cols: u16,
        rows: u16,
    ) -> Result<TerminalStream, ClientError> {
        use tokio_tungstenite::tungstenite::{
            handshake::{client::generate_key, derive_accept_key},
            protocol::{Role, WebSocketConfig},
        };

        let stream = self
            .connector
            .connect()
            .await
            .map_err(ClientError::Connect)?;
        let (mut sender, connection) =
            hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
        tokio::spawn(async move {
            if let Err(error) = connection.with_upgrades().await {
                tracing::debug!(%error, "terminal connection ended");
            }
        });
        let key = generate_key();
        let request = Request::builder()
            .method(http::Method::GET)
            .uri(format!(
                "/v1/panes/{}/terminal?cols={cols}&rows={rows}",
                encode_segment(pane_id)
            ))
            .header(header::HOST, "kelpie-bridge")
            .header(DEVICE_HEADER, &self.device_id)
            .header(header::CONNECTION, "Upgrade")
            .header(header::UPGRADE, "websocket")
            .header(header::SEC_WEBSOCKET_VERSION, "13")
            .header(header::SEC_WEBSOCKET_KEY, &key)
            .body(Full::new(Bytes::new()))
            .expect("valid request");
        let response = sender.send_request(request).await?;
        if response.status() != http::StatusCode::SWITCHING_PROTOCOLS {
            return Err(status_error(response).await);
        }
        let accept = response.headers().get(header::SEC_WEBSOCKET_ACCEPT);
        if accept.and_then(|v| v.to_str().ok()) != Some(derive_accept_key(key.as_bytes()).as_str())
        {
            return Err(ClientError::Handshake(
                "missing or wrong Sec-WebSocket-Accept".into(),
            ));
        }
        let upgraded = hyper::upgrade::on(response).await?;
        let config = WebSocketConfig::default()
            .max_message_size(Some(crate::terminal::MAX_INCOMING))
            .max_frame_size(Some(crate::terminal::MAX_INCOMING));
        let socket = tokio_tungstenite::WebSocketStream::from_raw_socket(
            TokioIo::new(upgraded),
            Role::Client,
            Some(config),
        )
        .await;
        Ok(TerminalStream::new(socket))
    }

    async fn get_json<T: DeserializeOwned>(&self, path: &str) -> Result<T, ClientError> {
        self.json(http::Method::GET, path, None).await
    }

    async fn json<T: DeserializeOwned>(
        &self,
        method: http::Method,
        path: &str,
        body: Option<Vec<u8>>,
    ) -> Result<T, ClientError> {
        let response = self
            .send(
                method,
                path,
                &[(header::ACCEPT.as_str(), "application/json")],
                body,
            )
            .await?;
        read_json(response).await
    }

    /// `POST /v1/uploads`: starts sending a file in chunks. [`crate::upload::send`] runs the
    /// whole exchange.
    pub async fn start_upload(&self, upload: &NewUpload) -> Result<UploadStarted, ClientError> {
        let body = serde_json::to_vec(upload)?;
        self.json(http::Method::POST, "/v1/uploads", Some(body))
            .await
    }

    /// `PUT /v1/uploads/{id}?offset=`: one chunk.
    pub async fn upload_chunk(
        &self,
        upload_id: &str,
        offset: u64,
        data: Vec<u8>,
    ) -> Result<UploadProgress, ClientError> {
        let path = format!("/v1/uploads/{}?offset={offset}", encode_segment(upload_id));
        let headers = [
            (header::ACCEPT.as_str(), "application/json"),
            (header::CONTENT_TYPE.as_str(), "application/octet-stream"),
        ];
        let response = self
            .send(http::Method::PUT, &path, &headers, Some(data))
            .await?;
        read_json(response).await
    }

    /// `GET /v1/uploads/{id}`: how much has arrived.
    pub async fn upload_progress(&self, upload_id: &str) -> Result<UploadProgress, ClientError> {
        self.get_json(&format!("/v1/uploads/{}", encode_segment(upload_id)))
            .await
    }

    /// `POST /v1/uploads/{id}/finish`: the file is complete; returns where it was saved.
    pub async fn finish_upload(&self, upload_id: &str) -> Result<Uploaded, ClientError> {
        let path = format!("/v1/uploads/{}/finish", encode_segment(upload_id));
        self.json(http::Method::POST, &path, None).await
    }

    /// `DELETE /v1/uploads/{id}`.
    pub async fn cancel_upload(&self, upload_id: &str) -> Result<(), ClientError> {
        let path = format!("/v1/uploads/{}", encode_segment(upload_id));
        self.send(http::Method::DELETE, &path, &[], None)
            .await
            .map(drop)
    }

    /// `PUT /v1/push`: send this device's notifications to `subscription`.
    pub async fn set_push(&self, subscription: &PushSubscription) -> Result<(), ClientError> {
        let body = serde_json::to_vec(subscription)?;
        self.send(http::Method::PUT, "/v1/push", &[], Some(body))
            .await
            .map(drop)
    }

    /// `DELETE /v1/push`: stop notifying this device.
    pub async fn remove_push(&self) -> Result<(), ClientError> {
        self.send(http::Method::DELETE, "/v1/push", &[], None)
            .await
            .map(drop)
    }

    /// `POST /v1/push/test`: the bridge sends this device a test notification now.
    pub async fn test_push(&self) -> Result<(), ClientError> {
        self.send(http::Method::POST, "/v1/push/test", &[], None)
            .await
            .map(drop)
    }

    /// `GET /v1/info`.
    pub async fn info(&self) -> Result<Info, ClientError> {
        self.get_json("/v1/info").await
    }

    /// `GET /v1/agents`.
    pub async fn agents(&self) -> Result<AgentList, ClientError> {
        self.get_json("/v1/agents").await
    }

    /// `GET /v1/panes/{id}/output`: the visible screen, or `history_lines` of history.
    pub async fn output(
        &self,
        pane_id: &str,
        history_lines: Option<u32>,
    ) -> Result<PaneOutput, ClientError> {
        let mut path = format!("/v1/panes/{}/output", encode_segment(pane_id));
        if let Some(lines) = history_lines {
            path += &format!("?lines={lines}");
        }
        self.get_json(&path).await
    }

    /// `GET /v1/panes/{id}/transcript`: the conversation after the cursor `after`, or its recent
    /// part; of the branch continuing from `branch` instead of the agent's current one.
    pub async fn transcript(
        &self,
        pane_id: &str,
        after: Option<&str>,
        branch: Option<&str>,
    ) -> Result<Transcript, ClientError> {
        let mut path = format!("/v1/panes/{}/transcript", encode_segment(pane_id));
        let mut separator = '?';
        for (name, value) in [("after", after), ("branch", branch)] {
            if let Some(value) = value {
                path += &format!("{separator}{name}={}", encode_segment(value));
                separator = '&';
            }
        }
        self.get_json(&path).await
    }

    /// `POST /v1/panes/{id}/input`.
    pub async fn input(&self, pane_id: &str, input: &PaneInput) -> Result<(), ClientError> {
        let path = format!("/v1/panes/{}/input", encode_segment(pane_id));
        let body = serde_json::to_vec(input)?;
        self.send(http::Method::POST, &path, &[], Some(body))
            .await
            .map(drop)
    }

    /// `DELETE /v1/panes/{id}`: closes the agent in a pane, with its tab or workspace when
    /// nothing else is in it.
    pub async fn close(&self, pane_id: &str) -> Result<(), ClientError> {
        let path = format!("/v1/panes/{}", encode_segment(pane_id));
        self.send(http::Method::DELETE, &path, &[], None)
            .await
            .map(drop)
    }

    /// `GET /v1/sessions/options`.
    pub async fn session_options(&self) -> Result<SessionOptions, ClientError> {
        self.get_json("/v1/sessions/options").await
    }

    /// `POST /v1/sessions`: starts an agent. Takes as long as the agent needs to start (up to
    /// about 30 s).
    pub async fn start_session(&self, session: &NewSession) -> Result<SessionStarted, ClientError> {
        let body = serde_json::to_vec(session)?;
        self.json(http::Method::POST, "/v1/sessions", Some(body))
            .await
    }

    /// `GET /v1/events`, resuming after `cursor` (a list cursor or event id) if given.
    pub async fn events(&self, cursor: Option<&str>) -> Result<EventStream, ClientError> {
        let mut headers = vec![(header::ACCEPT.as_str(), "text/event-stream")];
        if let Some(cursor) = cursor {
            headers.push(("last-event-id", cursor));
        }
        let response = self
            .send(http::Method::GET, "/v1/events", &headers, None)
            .await?;
        Ok(EventStream {
            body: response.into_body(),
            parser: SseParser::default(),
            pending: VecDeque::new(),
        })
    }
}

/// The error for an unexpected status, with the problem details if the body has them.
async fn status_error(response: http::Response<Incoming>) -> ClientError {
    let status = response.status().as_u16();
    let body = Limited::new(response.into_body(), MAX_JSON_BODY)
        .collect()
        .await
        .ok()
        .map(|b| b.to_bytes());
    let problem = body.and_then(|b| serde_json::from_slice(&b).ok());
    ClientError::Status { status, problem }
}

/// Reads a JSON response body (at most [`MAX_JSON_BODY`]).
async fn read_json<T: DeserializeOwned>(
    response: http::Response<Incoming>,
) -> Result<T, ClientError> {
    let body = Limited::new(response.into_body(), MAX_JSON_BODY)
        .collect()
        .await
        .map_err(|e| match e.downcast::<hyper::Error>() {
            Ok(e) => ClientError::Http(*e),
            Err(_) => ClientError::TooLarge,
        })?
        .to_bytes();
    Ok(serde_json::from_slice(&body)?)
}

/// Percent-encodes everything but RFC 3986 unreserved characters and `:` / `@`.
fn encode_segment(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for b in segment.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~:@".contains(&b) {
            out.push(char::from(b));
        } else {
            out += &format!("%{b:02X}");
        }
    }
    out
}

/// A received event and its id (`None` for `resync`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceivedEvent {
    /// SSE id; pass the last one as the cursor when reconnecting.
    pub id: Option<String>,
    pub event: Event,
}

/// Events from `/v1/events`.
#[derive(Debug)]
pub struct EventStream {
    body: Incoming,
    parser: SseParser,
    pending: VecDeque<SseEvent>,
}

impl EventStream {
    /// Next event, or `None` when the bridge ends the stream. Unknown event names are skipped.
    pub async fn next(&mut self) -> Result<Option<ReceivedEvent>, ClientError> {
        loop {
            while let Some(sse) = self.pending.pop_front() {
                match Event::decode(&sse.event, &sse.data) {
                    Ok(event) => {
                        let id = if matches!(event, Event::Resync) {
                            None
                        } else {
                            sse.id
                        };
                        return Ok(Some(ReceivedEvent { id, event }));
                    }
                    Err(EventDecodeError::UnknownEvent(name)) => {
                        tracing::debug!(name, "skipping unknown event")
                    }
                    Err(EventDecodeError::Payload(e)) => {
                        return Err(ClientError::Events(format!("{}: {e}", sse.event)));
                    }
                }
            }
            let Some(frame) = self.body.frame().await else {
                return Ok(None);
            };
            if let Ok(data) = frame?.into_data() {
                self.pending.extend(self.parser.feed(&data)?);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
        time::Duration,
    };

    use kelpie_proto::HerdrStatus;
    use serde::Serialize;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{UnixListener, UnixStream},
        task::JoinHandle,
        time::timeout,
    };

    use super::*;
    use crate::transport::UnixConnector;

    const WAIT: Duration = Duration::from_secs(5);

    #[test]
    fn encodes_path_segments() {
        assert_eq!(super::encode_segment("w1:p1"), "w1:p1");
        assert_eq!(super::encode_segment("a/b c?é"), "a%2Fb%20c%3F%C3%A9");
    }

    #[tokio::test]
    async fn info_sends_bridge_headers_and_decodes_the_body() {
        let info = Info {
            api_version: 1,
            bridge_version: "0.1.0".into(),
            host_id: "h1".into(),
            host_label: "box".into(),
            herdr: HerdrStatus {
                connected: true,
                version: None,
                error: None,
                server: None,
            },
            capabilities: vec!["events".into()],
            max_upload_bytes: None,
            push_key: None,
        };
        let peer = serve("dev-1", vec![Reply::json("200 OK", &info)]);
        let got = timeout(WAIT, peer.client.info())
            .await
            .expect("timed out")
            .expect("info");
        assert_eq!(got, info);
        let captured = finish(peer).await;
        let head = &captured[0].head;
        assert_eq!(request_line(head), "GET /v1/info HTTP/1.1", "{head}");
        assert_eq!(header_value(head, "host"), Some("kelpie-bridge"), "{head}");
        assert_eq!(
            header_value(head, "x-kelpie-device"),
            Some("dev-1"),
            "{head}"
        );
        assert_eq!(
            header_value(head, "accept"),
            Some("application/json"),
            "{head}"
        );
    }

    #[tokio::test]
    async fn problem_response_becomes_a_status_error() {
        let problem = Problem {
            kind: "about:blank".into(),
            title: "Missing".into(),
            status: 422,
            detail: Some("no such pane".into()),
        };
        let peer = serve(
            "dev-1",
            vec![Reply::json("422 Unprocessable Content", &problem)],
        );
        let err = timeout(WAIT, peer.client.info())
            .await
            .expect("timed out")
            .expect_err("error status was accepted");
        match err {
            ClientError::Status {
                status,
                problem: got,
            } => {
                assert_eq!(status, 422);
                assert_eq!(got, Some(problem));
            }
            other => panic!("{other:?}"),
        }
        finish(peer).await;
    }

    #[tokio::test]
    async fn non_json_error_body_has_no_problem() {
        let peer = serve(
            "dev-1",
            vec![Reply::raw(
                "503 Service Unavailable",
                Some("text/plain"),
                "nope",
            )],
        );
        let err = timeout(WAIT, peer.client.info())
            .await
            .expect("timed out")
            .expect_err("error status was accepted");
        match err {
            ClientError::Status {
                status: 503,
                problem: None,
            } => {}
            other => panic!("{other:?}"),
        }
        finish(peer).await;
    }

    #[tokio::test]
    async fn invalid_json_is_a_decode_error() {
        let peer = serve(
            "dev-1",
            vec![Reply::raw("200 OK", Some("application/json"), "not-json")],
        );
        let err = timeout(WAIT, peer.client.info())
            .await
            .expect("timed out")
            .expect_err("invalid json was accepted");
        assert!(matches!(err, ClientError::Decode(_)), "{err:?}");
        finish(peer).await;
    }

    #[tokio::test]
    async fn output_percent_encodes_the_pane_and_requests_lines() {
        let output = PaneOutput {
            pane_id: "a/b c".into(),
            text: "hi".into(),
            truncated: false,
        };
        let peer = serve("dev-1", vec![Reply::json("200 OK", &output)]);
        let got = timeout(WAIT, peer.client.output("a/b c", Some(3)))
            .await
            .expect("timed out")
            .expect("output");
        assert_eq!(got, output);
        let captured = finish(peer).await;
        assert_eq!(
            request_line(&captured[0].head),
            "GET /v1/panes/a%2Fb%20c/output?lines=3 HTTP/1.1"
        );
    }

    #[tokio::test]
    async fn input_posts_json_and_accepts_an_empty_no_content() {
        let input = PaneInput {
            text: Some("hi".into()),
            keys: vec!["enter".into()],
        };
        let peer = serve("dev-1", vec![Reply::empty("204 No Content")]);
        timeout(WAIT, peer.client.input("p1", &input))
            .await
            .expect("timed out")
            .expect("input");
        let captured = finish(peer).await;
        let head = &captured[0].head;
        assert_eq!(
            request_line(head),
            "POST /v1/panes/p1/input HTTP/1.1",
            "{head}"
        );
        assert_eq!(
            header_value(head, "content-type"),
            Some("application/json"),
            "{head}"
        );
        assert_eq!(captured[0].body, serde_json::to_vec(&input).unwrap());
    }

    #[tokio::test]
    async fn events_skip_unknown_names_decode_and_finish() {
        let herdr = HerdrStatus {
            connected: false,
            version: None,
            error: Some("down".into()),
            server: None,
        };
        let herdr_json = serde_json::to_string(&herdr).unwrap();
        let good = format!(
            "event: mystery\ndata: {{}}\n\n\
             id: h1\nevent: herdr\ndata: {herdr_json}\n\n\
             id: r9\nevent: resync\ndata: {{}}\n\n"
        );
        let peer = serve(
            "dev-1",
            vec![
                Reply::raw("200 OK", Some("text/event-stream"), &good),
                Reply::raw(
                    "200 OK",
                    Some("text/event-stream"),
                    "event: herdr\ndata: [\n\n",
                ),
            ],
        );
        {
            let mut stream = timeout(WAIT, peer.client.events(Some("cursor-7")))
                .await
                .expect("timed out")
                .expect("events");
            let first = timeout(WAIT, stream.next())
                .await
                .expect("timed out")
                .expect("event")
                .expect("stream ended");
            assert_eq!(first.id.as_deref(), Some("h1"));
            assert_eq!(first.event, Event::Herdr(herdr));
            let second = timeout(WAIT, stream.next())
                .await
                .expect("timed out")
                .expect("event")
                .expect("stream ended");
            assert_eq!(second.id, None);
            assert_eq!(second.event, Event::Resync);
            let end = timeout(WAIT, stream.next())
                .await
                .expect("timed out")
                .expect("event");
            assert!(end.is_none());
        }
        let mut broken = timeout(WAIT, peer.client.events(Some("cursor-7")))
            .await
            .expect("timed out")
            .expect("events");
        let err = timeout(WAIT, broken.next())
            .await
            .expect("timed out")
            .expect_err("malformed payload was accepted");
        match err {
            ClientError::Events(message) => assert!(message.starts_with("herdr:"), "{message}"),
            other => panic!("{other:?}"),
        }
        let captured = finish(peer).await;
        assert_eq!(captured.len(), 2);
        for captured in &captured {
            let head = &captured.head;
            assert_eq!(request_line(head), "GET /v1/events HTTP/1.1", "{head}");
            assert_eq!(
                header_value(head, "last-event-id"),
                Some("cursor-7"),
                "{head}"
            );
            assert_eq!(
                header_value(head, "accept"),
                Some("text/event-stream"),
                "{head}"
            );
        }
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn fresh(prefix: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let pid = std::process::id();
            let dir = std::env::temp_dir().join(format!("{prefix}{pid}-{n}"));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn socket(&self) -> PathBuf {
            let path = self.0.join("s");
            assert!(path.as_os_str().len() < 104, "{}", path.display());
            path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    struct Reply {
        status: &'static str,
        content_type: Option<&'static str>,
        body: String,
    }

    impl Reply {
        fn json(status: &'static str, body: &impl Serialize) -> Self {
            Self {
                status,
                content_type: Some("application/json"),
                body: serde_json::to_string(body).unwrap(),
            }
        }

        fn raw(status: &'static str, content_type: Option<&'static str>, body: &str) -> Self {
            Self {
                status,
                content_type,
                body: body.to_owned(),
            }
        }

        fn empty(status: &'static str) -> Self {
            Self::raw(status, None, "")
        }
    }

    struct Captured {
        head: String,
        body: Vec<u8>,
    }

    struct Peer {
        client: BridgeClient,
        _dir: TempDir,
        server: JoinHandle<Vec<Captured>>,
    }

    fn serve(device: &str, replies: Vec<Reply>) -> Peer {
        let dir = TempDir::fresh("kc");
        let path = dir.socket();
        let listener = UnixListener::bind(&path).expect("bind");
        let client = BridgeClient::new(Arc::new(UnixConnector::new(path)), device);
        let server = tokio::spawn(async move {
            let mut captured = Vec::with_capacity(replies.len());
            for reply in replies {
                let (mut stream, _) = listener.accept().await.expect("accept");
                let (head, body) = read_request(&mut stream).await;
                write_response(&mut stream, &reply).await;
                captured.push(Captured { head, body });
            }
            captured
        });
        Peer {
            client,
            _dir: dir,
            server,
        }
    }

    async fn finish(peer: Peer) -> Vec<Captured> {
        timeout(WAIT, peer.server)
            .await
            .expect("peer hung")
            .expect("peer panicked")
    }

    async fn read_request(stream: &mut UnixStream) -> (String, Vec<u8>) {
        let mut buf = Vec::new();
        let mut tmp = [0u8; 2048];
        let split_at = loop {
            if let Some(end) = header_end(&buf) {
                break end;
            }
            let n = read_some(stream, &mut tmp).await;
            buf.extend_from_slice(&tmp[..n]);
            assert!(buf.len() < 1024 * 1024, "request too large");
        };
        let mut body = buf.split_off(split_at);
        let head = String::from_utf8(buf).expect("request headers are utf-8");
        if let Some(len) = content_length(&head) {
            while body.len() < len {
                let n = read_some(stream, &mut tmp).await;
                body.extend_from_slice(&tmp[..n]);
            }
            body.truncate(len);
        }
        (head, body)
    }

    async fn read_some(stream: &mut UnixStream, tmp: &mut [u8]) -> usize {
        let n = timeout(WAIT, stream.read(tmp))
            .await
            .expect("timed out reading the request")
            .expect("read request");
        assert!(n > 0, "connection closed before the request was finished");
        n
    }

    fn header_end(buf: &[u8]) -> Option<usize> {
        buf.windows(4).position(|w| w == b"\r\n\r\n").map(|i| i + 4)
    }

    fn content_length(head: &str) -> Option<usize> {
        header_value(head, "content-length")?.parse().ok()
    }

    fn header_value<'a>(head: &'a str, name: &str) -> Option<&'a str> {
        for line in head.split("\r\n").skip(1) {
            if line.is_empty() {
                break;
            }
            let Some((key, value)) = line.split_once(':') else {
                continue;
            };
            if key.eq_ignore_ascii_case(name) {
                return Some(value.trim());
            }
        }
        None
    }

    fn request_line(head: &str) -> &str {
        head.split("\r\n").next().unwrap_or(head)
    }

    async fn write_response(stream: &mut UnixStream, reply: &Reply) {
        let content_type = reply
            .content_type
            .map(|kind| format!("content-type: {kind}\r\n"))
            .unwrap_or_default();
        let head = format!(
            "HTTP/1.1 {status}\r\n{content_type}content-length: {len}\r\nconnection: close\r\n\r\n",
            status = reply.status,
            len = reply.body.len(),
        );
        stream.write_all(head.as_bytes()).await.expect("write head");
        stream
            .write_all(reply.body.as_bytes())
            .await
            .expect("write body");
        stream.shutdown().await.expect("close response");
    }
}

//! The v1 HTTP API (`build prompt` §5.2). The same router is served on every listener.

use std::{convert::Infallible, sync::Arc, time::Duration};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{
        DefaultBodyLimit, Path, Query, Request, State, WebSocketUpgrade,
        rejection::{BytesRejection, JsonRejection},
        ws::rejection::WebSocketUpgradeRejection,
    },
    http::{HeaderMap, StatusCode, header},
    middleware::{self, Next},
    response::{
        IntoResponse, Response,
        sse::{self, KeepAlive, Sse},
    },
    routing::{delete, get, post, put},
};
use futures_util::{Stream, StreamExt};
use kelpie_herdr::CallError;
use kelpie_herdr::launch::StartError;
use kelpie_proto::{
    AgentList, Info, MAX_INPUT_KEYS, MAX_INPUT_TEXT, MAX_OUTPUT_LINES, MAX_TERMINAL_MESSAGE,
    NewSession, NewUpload, PROBLEM_CONTENT_TYPE, PaneInput, PaneOutput, Problem, PushSubscription,
    SessionOptions, SessionStarted, Transcript, UploadProgress, UploadStarted, Uploaded,
    keys::is_valid_key,
};
use serde::Deserialize;

use tokio_util::sync::CancellationToken;

use crate::{
    backend::{Backend, BackendError},
    push::{Push, PushError},
    revocation::Revocations,
    sessions::{self, SessionError, SessionPolicy},
    state::Store,
    terminal::{self, TerminalError, TerminalPolicy},
    transcript::{self, TranscriptError, TranscriptPolicy},
    uploads::{CHUNK_BYTES, UploadError, Uploads},
};

/// Identity of this bridge, fixed for the process lifetime.
#[derive(Debug, Clone)]
pub(crate) struct Identity {
    pub(crate) host_id: String,
    pub(crate) host_label: String,
}

#[derive(Debug, Clone)]
pub(crate) struct AppState {
    pub(crate) store: Arc<Store>,
    pub(crate) identity: Arc<Identity>,
    pub(crate) herdr: Backend,
    pub(crate) sessions: Arc<SessionPolicy>,
    pub(crate) uploads: Arc<Uploads>,
    pub(crate) transcripts: Arc<TranscriptPolicy>,
    pub(crate) terminal: Arc<TerminalPolicy>,
    /// Push notifications; `None` when off.
    pub(crate) push: Option<Arc<Push>>,
    /// Devices whose requests are refused.
    pub(crate) revocations: Arc<Revocations>,
    /// Cancelled at shutdown; ends open event streams so graceful shutdown can complete.
    pub(crate) shutdown: CancellationToken,
}

pub(crate) fn router(state: AppState) -> Router {
    Router::new()
        .route("/v1/info", get(info))
        .route("/v1/agents", get(agents))
        .route("/v1/events", get(events))
        .route("/v1/panes/{id}", delete(close_pane))
        .route("/v1/panes/{id}/output", get(output))
        .route("/v1/panes/{id}/transcript", get(pane_transcript))
        .route("/v1/panes/{id}/terminal", get(pane_terminal))
        .route(
            "/v1/panes/{id}/input",
            post(input).layer(DefaultBodyLimit::max(MAX_INPUT_TEXT * 4 + 8 * 1024)),
        )
        .route("/v1/sessions/options", get(session_options))
        .route(
            "/v1/sessions",
            post(start_session).layer(DefaultBodyLimit::max(MAX_INPUT_TEXT * 4 + 8 * 1024)),
        )
        .route("/v1/uploads", post(start_upload))
        .route(
            "/v1/uploads/{id}",
            get(upload_progress)
                .put(upload_chunk)
                .delete(cancel_upload)
                // A little over a chunk, so an oversized one gets the bridge's own explanation.
                .layer(DefaultBodyLimit::max(CHUNK_BYTES as usize + 1)),
        )
        .route("/v1/uploads/{id}/finish", post(finish_upload))
        .route(
            "/v1/push",
            put(push_subscribe)
                .delete(push_unsubscribe)
                .layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route("/v1/push/test", post(push_test))
        .fallback(not_found)
        .layer(middleware::from_fn_with_state(
            state.clone(),
            refuse_revoked,
        ))
        .with_state(state)
}

/// Refuses every request from a revoked device (`kelpie-bridge devices revoke`).
async fn refuse_revoked(State(state): State<AppState>, request: Request, next: Next) -> Response {
    if state.revocations.is_revoked(device_of(request.headers())) {
        return ApiError::new(
            StatusCode::FORBIDDEN,
            "this device was removed from this host; pair it again to use it",
        )
        .into_response();
    }
    next.run(request).await
}

/// An RFC 9457 problem response.
#[derive(Debug)]
pub(crate) struct ApiError(Problem);

impl ApiError {
    pub(crate) fn new(status: StatusCode, detail: impl Into<String>) -> Self {
        Self(Problem {
            kind: "about:blank".into(),
            title: status.canonical_reason().unwrap_or("Error").into(),
            status: status.as_u16(),
            detail: Some(detail.into()),
        })
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status =
            StatusCode::from_u16(self.0.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let body = serde_json::to_string(&self.0).expect("problem serializes");
        (status, [(header::CONTENT_TYPE, PROBLEM_CONTENT_TYPE)], body).into_response()
    }
}

impl From<CallError> for ApiError {
    fn from(e: CallError) -> Self {
        Self::from_call(&e)
    }
}

impl ApiError {
    fn from_call(e: &CallError) -> Self {
        match e {
            CallError::Herdr(h) if h.code == "pane_not_found" => {
                Self::new(StatusCode::NOT_FOUND, "no such pane")
            }
            CallError::Herdr(h) if h.code == "invalid_key" => {
                Self::new(StatusCode::UNPROCESSABLE_ENTITY, h.message.clone())
            }
            CallError::Connect { .. } | CallError::Timeout(_) | CallError::Closed => Self::new(
                StatusCode::SERVICE_UNAVAILABLE,
                format!("herdr is not reachable: {e}"),
            ),
            _ => Self::new(StatusCode::BAD_GATEWAY, e.to_string()),
        }
    }
}

impl From<BackendError> for ApiError {
    fn from(e: BackendError) -> Self {
        Self::from_backend(&e)
    }
}

impl ApiError {
    fn from_backend(e: &BackendError) -> Self {
        let core = match e {
            BackendError::Herdr(call) => return Self::from_call(call),
            BackendError::Unsupported(message) => {
                return Self::new(StatusCode::UNPROCESSABLE_ENTITY, message.clone());
            }
            BackendError::Core(core) => core,
        };
        if core.is_unreachable() {
            return Self::new(
                StatusCode::SERVICE_UNAVAILABLE,
                format!("herdr-core is not reachable: {core}"),
            );
        }
        match core.kind() {
            Some("not_found") => Self::new(StatusCode::NOT_FOUND, "no such pane"),
            Some("invalid_params") => Self::new(StatusCode::UNPROCESSABLE_ENTITY, core.to_string()),
            Some("finished") => {
                Self::new(StatusCode::CONFLICT, "the agent's terminal has finished")
            }
            Some("blocked" | "status_mismatch" | "unavailable") => {
                Self::new(StatusCode::CONFLICT, core.to_string())
            }
            _ => Self::new(StatusCode::BAD_GATEWAY, core.to_string()),
        }
    }
}

impl From<SessionError> for ApiError {
    fn from(e: SessionError) -> Self {
        let status = match &e {
            SessionError::Backend(backend) => return Self::from_backend(backend),
            SessionError::Start(StartError::Call(call)) => return Self::from_call(call),
            SessionError::Disabled => StatusCode::FORBIDDEN,
            SessionError::AgentNotAllowed(_)
            | SessionError::BadDirectory(_)
            | SessionError::BadModel(_)
            | SessionError::BadProfile(_)
            | SessionError::Start(StartError::NotLaunched { .. }) => {
                StatusCode::UNPROCESSABLE_ENTITY
            }
            SessionError::NotInstalled(_) => StatusCode::UNPROCESSABLE_ENTITY,
            SessionError::PromptTooLong => StatusCode::PAYLOAD_TOO_LARGE,
            SessionError::NoWorkspace | SessionError::NoPane => StatusCode::NOT_FOUND,
            SessionError::NotAnAgent => StatusCode::FORBIDDEN,
            SessionError::Start(_) => StatusCode::BAD_GATEWAY,
        };
        Self::new(status, e.to_string())
    }
}

impl From<TranscriptError> for ApiError {
    fn from(e: TranscriptError) -> Self {
        let status = match &e {
            TranscriptError::Backend(backend) => return Self::from_backend(backend),
            TranscriptError::Disabled => StatusCode::FORBIDDEN,
            TranscriptError::NoAgent
            | TranscriptError::Unsupported(_)
            | TranscriptError::NotFound => StatusCode::NOT_FOUND,
            TranscriptError::Io(_) | TranscriptError::Database(_) => {
                StatusCode::INTERNAL_SERVER_ERROR
            }
        };
        Self::new(status, e.to_string())
    }
}

impl From<TerminalError> for ApiError {
    fn from(e: TerminalError) -> Self {
        let status = match &e {
            TerminalError::Backend(backend) => return Self::from_backend(backend),
            TerminalError::Disabled => StatusCode::FORBIDDEN,
            TerminalError::BadSize => StatusCode::BAD_REQUEST,
            TerminalError::TooMany => StatusCode::TOO_MANY_REQUESTS,
            TerminalError::Spawn { .. } => StatusCode::INTERNAL_SERVER_ERROR,
        };
        Self::new(status, e.to_string())
    }
}

impl From<UploadError> for ApiError {
    fn from(e: UploadError) -> Self {
        let status = match &e {
            UploadError::Disabled => StatusCode::FORBIDDEN,
            UploadError::Empty | UploadError::SizeMismatch { .. } => {
                StatusCode::UNPROCESSABLE_ENTITY
            }
            UploadError::TooLarge { .. } | UploadError::ChunkTooLarge => {
                StatusCode::PAYLOAD_TOO_LARGE
            }
            UploadError::TooMany => StatusCode::TOO_MANY_REQUESTS,
            UploadError::NotFound => StatusCode::NOT_FOUND,
            UploadError::Busy | UploadError::WrongOffset { .. } => StatusCode::CONFLICT,
            UploadError::UnsafeDir(_) | UploadError::Io(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        Self::new(status, e.to_string())
    }
}

impl From<PushError> for ApiError {
    fn from(e: PushError) -> Self {
        let status = match &e {
            PushError::Disabled => StatusCode::FORBIDDEN,
            PushError::NoDevice => StatusCode::BAD_REQUEST,
            PushError::NotRegistered => StatusCode::NOT_FOUND,
            PushError::BadEndpoint(_) | PushError::Keys(_) => StatusCode::UNPROCESSABLE_ENTITY,
            PushError::TooMany => StatusCode::CONFLICT,
            PushError::Delivery(_) => StatusCode::BAD_GATEWAY,
            PushError::State { .. } | PushError::Io(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        Self::new(status, e.to_string())
    }
}

async fn not_found() -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, "no such endpoint")
}

async fn info(State(state): State<AppState>) -> Json<Info> {
    let mut capabilities: Vec<String> = ["agents", "events", "output", "input", "close"]
        .map(String::from)
        .into();
    if state.sessions.enabled() {
        capabilities.push("sessions".into());
    }
    if state.transcripts.enabled() {
        capabilities.push("transcripts".into());
    }
    let uploads = state.uploads.policy().enabled();
    if uploads {
        capabilities.push("uploads".into());
    }
    if state.push.is_some() {
        capabilities.push("push".into());
    }
    if state.terminal.enabled() {
        capabilities.push("terminal".into());
    }
    Json(Info {
        api_version: kelpie_proto::API_VERSION,
        bridge_version: env!("CARGO_PKG_VERSION").into(),
        host_id: state.identity.host_id.clone(),
        host_label: state.identity.host_label.clone(),
        herdr: state.store.herdr(),
        capabilities,
        max_upload_bytes: uploads.then(|| state.uploads.policy().max_bytes()),
        push_key: state.push.as_ref().map(|p| p.public_key().to_owned()),
    })
}

async fn agents(State(state): State<AppState>) -> Json<AgentList> {
    Json(state.store.agents())
}

async fn events(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Sse<impl Stream<Item = Result<sse::Event, Infallible>>>, ApiError> {
    let last_event_id =
        match headers.get("last-event-id") {
            None => None,
            Some(v) => Some(v.to_str().map_err(|_| {
                ApiError::new(StatusCode::BAD_REQUEST, "Last-Event-ID is not ASCII")
            })?),
        };
    let subscription = state.store.subscribe(last_event_id);
    let stream = futures_util::stream::unfold(subscription, |mut sub| async move {
        let item = sub.next().await?;
        let mut event = sse::Event::default()
            .event(item.event.name())
            .data(item.event.data());
        if let Some(id) = item.id {
            event = event.id(id);
        }
        Some((Ok(event), sub))
    })
    .take_until(
        state
            .revocations
            .guard(device_of(&headers), &state.shutdown)
            .cancelled_owned(),
    );
    Ok(Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15))))
}

#[derive(Debug, Deserialize)]
struct OutputQuery {
    /// Lines of history; without it, the visible screen.
    lines: Option<u32>,
}

async fn output(
    State(state): State<AppState>,
    Path(pane_id): Path<String>,
    query: Result<Query<OutputQuery>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<PaneOutput>, ApiError> {
    let Query(query) = query.map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e.body_text()))?;
    let lines = match query.lines {
        Some(n @ 1..=MAX_OUTPUT_LINES) => Some(n),
        None => None,
        Some(_) => {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                format!("lines must be between 1 and {MAX_OUTPUT_LINES}"),
            ));
        }
    };
    Ok(Json(state.herdr.read(&pane_id, lines).await?))
}

#[derive(Debug, Deserialize)]
struct TranscriptQuery {
    /// Cursor of an earlier answer; without it, the recent conversation.
    after: Option<String>,
    /// A branch other than the agent's current one (a `TranscriptBranch` leaf).
    branch: Option<String>,
}

/// `GET /v1/panes/{id}/transcript`: see [`transcript::read`].
async fn pane_transcript(
    State(state): State<AppState>,
    Path(pane_id): Path<String>,
    query: Result<Query<TranscriptQuery>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<Transcript>, ApiError> {
    let Query(query) = query.map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e.body_text()))?;
    let transcript = transcript::read(
        &state.herdr,
        &state.transcripts,
        &pane_id,
        query.after.as_deref(),
        query.branch.as_deref(),
    )
    .await?;
    Ok(Json(transcript))
}

#[derive(Debug, Deserialize)]
struct TerminalQuery {
    /// Initial size in cells.
    cols: u16,
    rows: u16,
}

/// `GET /v1/panes/{id}/terminal?cols=&rows=`: a WebSocket carrying the pane's live terminal (see
/// [`terminal`]).
async fn pane_terminal(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(pane_id): Path<String>,
    query: Result<Query<TerminalQuery>, axum::extract::rejection::QueryRejection>,
    upgrade: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Result<Response, ApiError> {
    let Query(query) = query.map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e.body_text()))?;
    let upgrade = upgrade.map_err(|e| ApiError::new(e.status(), e.body_text()))?;
    let opened = terminal::open(
        &state.herdr,
        &state.terminal,
        &pane_id,
        query.cols,
        query.rows,
    )
    .await?;
    // Ends with the bridge, or when the device is revoked.
    let shutdown = state
        .revocations
        .guard(device_of(&headers), &state.shutdown);
    Ok(upgrade
        .max_message_size(MAX_TERMINAL_MESSAGE)
        .max_frame_size(MAX_TERMINAL_MESSAGE)
        .on_upgrade(move |socket| terminal::serve(socket, opened, shutdown)))
}

async fn input(
    State(state): State<AppState>,
    Path(pane_id): Path<String>,
    body: Result<Json<PaneInput>, JsonRejection>,
) -> Result<StatusCode, ApiError> {
    let Json(input) = body.map_err(|e| ApiError::new(e.status(), e.body_text()))?;
    let text = input.text.filter(|t| !t.is_empty());
    if text.is_none() && input.keys.is_empty() {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "give text, keys or both",
        ));
    }
    if text.as_ref().is_some_and(|t| t.len() > MAX_INPUT_TEXT) {
        return Err(ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!("text is limited to {MAX_INPUT_TEXT} bytes"),
        ));
    }
    if input.keys.len() > MAX_INPUT_KEYS {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("at most {MAX_INPUT_KEYS} keys per request"),
        ));
    }
    if let Some(bad) = input.keys.iter().find(|k| !is_valid_key(k)) {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("unsupported key {bad:?}"),
        ));
    }
    // Never log the input itself.
    tracing::info!(
        pane = %pane_id,
        text_bytes = text.as_ref().map_or(0, String::len),
        keys = input.keys.len(),
        "input"
    );
    state.herdr.send_input(&pane_id, text, input.keys).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn session_options(State(state): State<AppState>) -> Result<Json<SessionOptions>, ApiError> {
    Ok(Json(
        sessions::options(&state.herdr, &state.sessions).await?,
    ))
}

async fn start_session(
    State(state): State<AppState>,
    body: Result<Json<NewSession>, JsonRejection>,
) -> Result<(StatusCode, Json<SessionStarted>), ApiError> {
    let Json(request) = body.map_err(|e| ApiError::new(e.status(), e.body_text()))?;
    let started = sessions::start(&state.herdr, &state.sessions, &state.store, request).await?;
    Ok((StatusCode::CREATED, Json(started)))
}

/// `DELETE /v1/panes/{id}`: closes an agent (its pane, tab or workspace; see [`sessions::close`]).
async fn close_pane(
    State(state): State<AppState>,
    Path(pane_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    sessions::close(&state.herdr, &state.store, &pane_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /v1/uploads`: starts receiving a file in chunks (see [`NewUpload`]).
async fn start_upload(
    State(state): State<AppState>,
    body: Result<Json<NewUpload>, JsonRejection>,
) -> Result<(StatusCode, Json<UploadStarted>), ApiError> {
    let Json(request) = body.map_err(|e| ApiError::new(e.status(), e.body_text()))?;
    Ok((
        StatusCode::CREATED,
        Json(state.uploads.start(request).await?),
    ))
}

#[derive(Debug, Deserialize)]
struct ChunkQuery {
    /// Bytes received so far.
    offset: u64,
}

/// `PUT /v1/uploads/{id}?offset=`: one chunk, the raw body.
async fn upload_chunk(
    State(state): State<AppState>,
    Path(id): Path<String>,
    query: Result<Query<ChunkQuery>, axum::extract::rejection::QueryRejection>,
    body: Result<Bytes, BytesRejection>,
) -> Result<Json<UploadProgress>, ApiError> {
    let Query(query) = query.map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e.body_text()))?;
    let data = body.map_err(|e| match e.status() {
        StatusCode::PAYLOAD_TOO_LARGE => UploadError::ChunkTooLarge.into(),
        status => ApiError::new(status, e.body_text()),
    })?;
    Ok(Json(state.uploads.chunk(&id, query.offset, data).await?))
}

/// `GET /v1/uploads/{id}`: where to resume.
async fn upload_progress(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<UploadProgress>, ApiError> {
    Ok(Json(state.uploads.progress(&id).await?))
}

/// `POST /v1/uploads/{id}/finish`: the file is complete; returns its path.
async fn finish_upload(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<(StatusCode, Json<Uploaded>), ApiError> {
    Ok((StatusCode::CREATED, Json(state.uploads.finish(&id).await?)))
}

/// `DELETE /v1/uploads/{id}`: abandons an upload.
async fn cancel_upload(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    state.uploads.cancel(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}

fn push_of(state: &AppState) -> Result<&Push, ApiError> {
    state
        .push
        .as_deref()
        .ok_or_else(|| PushError::Disabled.into())
}

fn device_of(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(kelpie_proto::DEVICE_HEADER)
        .and_then(|v| v.to_str().ok())
}

/// `PUT /v1/push`: where to send this device's notifications.
async fn push_subscribe(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Json<PushSubscription>, JsonRejection>,
) -> Result<StatusCode, ApiError> {
    let push = push_of(&state)?;
    let Json(subscription) = body.map_err(|e| ApiError::new(e.status(), e.body_text()))?;
    push.subscribe(device_of(&headers), subscription).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `DELETE /v1/push`: stop notifying this device.
async fn push_unsubscribe(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<StatusCode, ApiError> {
    push_of(&state)?.unsubscribe(device_of(&headers)).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /v1/push/test`: send this device a test notification now.
async fn push_test(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<StatusCode, ApiError> {
    push_of(&state)?.test(device_of(&headers)).await?;
    Ok(StatusCode::NO_CONTENT)
}

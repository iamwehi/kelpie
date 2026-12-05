//! The v1 HTTP API (`build prompt` §5.2). The same router is served on every listener.

use std::{convert::Infallible, sync::Arc, time::Duration};

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, Query, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode, header},
    response::{
        IntoResponse, Response,
        sse::{self, KeepAlive, Sse},
    },
    routing::{delete, get, post},
};
use futures_util::{Stream, StreamExt};
use kelpie_herdr::launch::StartError;
use kelpie_herdr::{CallError, Client};
use kelpie_proto::{
    AgentList, Info, MAX_INPUT_KEYS, MAX_INPUT_TEXT, MAX_OUTPUT_LINES, NewSession,
    PROBLEM_CONTENT_TYPE, PaneInput, PaneOutput, Problem, SessionOptions, SessionStarted,
    keys::is_valid_key,
};
use serde::Deserialize;

use tokio_util::sync::CancellationToken;

use crate::{
    sessions::{self, SessionError, SessionPolicy},
    state::Store,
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
    pub(crate) herdr: Client,
    pub(crate) sessions: Arc<SessionPolicy>,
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
        .route(
            "/v1/panes/{id}/input",
            post(input).layer(DefaultBodyLimit::max(MAX_INPUT_TEXT * 4 + 8 * 1024)),
        )
        .route("/v1/sessions/options", get(session_options))
        .route(
            "/v1/sessions",
            post(start_session).layer(DefaultBodyLimit::max(MAX_INPUT_TEXT * 4 + 8 * 1024)),
        )
        .fallback(not_found)
        .with_state(state)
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

impl From<SessionError> for ApiError {
    fn from(e: SessionError) -> Self {
        let status = match &e {
            SessionError::Herdr(call) | SessionError::Start(StartError::Call(call)) => {
                return Self::from_call(call);
            }
            SessionError::Disabled => StatusCode::FORBIDDEN,
            SessionError::AgentNotAllowed(_)
            | SessionError::BadDirectory(_)
            | SessionError::Start(StartError::NotLaunched { .. }) => {
                StatusCode::UNPROCESSABLE_ENTITY
            }
            SessionError::PromptTooLong => StatusCode::PAYLOAD_TOO_LARGE,
            SessionError::NoWorkspace | SessionError::NoPane => StatusCode::NOT_FOUND,
            SessionError::NotAnAgent => StatusCode::FORBIDDEN,
            SessionError::Start(_) => StatusCode::BAD_GATEWAY,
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
    Json(Info {
        api_version: kelpie_proto::API_VERSION,
        bridge_version: env!("CARGO_PKG_VERSION").into(),
        host_id: state.identity.host_id.clone(),
        host_label: state.identity.host_label.clone(),
        herdr: state.store.herdr(),
        capabilities,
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
    .take_until(state.shutdown.cancelled_owned());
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
    let read = state.herdr.pane_read(&pane_id, lines).await?;
    Ok(Json(PaneOutput {
        pane_id: read.pane_id,
        text: read.text,
        truncated: read.truncated,
    }))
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
    state
        .herdr
        .pane_send_input(&pane_id, text, input.keys)
        .await?;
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
    let started = sessions::start(&state.herdr, &state.sessions, request).await?;
    Ok((StatusCode::CREATED, Json(started)))
}

/// `DELETE /v1/panes/{id}`: closes an agent (its pane, tab or workspace; see [`sessions::close`]).
async fn close_pane(
    State(state): State<AppState>,
    Path(pane_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    sessions::close(&state.herdr, &pane_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

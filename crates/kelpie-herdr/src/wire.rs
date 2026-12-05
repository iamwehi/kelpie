//! Parsing of single NDJSON lines received from herdr.
//!
//! A line is either a response to the connection's one request (`{"id", "result"|"error"}`) or, on
//! a subscription connection, an event (`{"event", "data"}`). See `docs/VERIFY.md` §1.1 and §1.4.

use serde::Deserialize;
use serde_json::Value;

use crate::generated::{event, subscription_event, success_response};

/// Event name of the per-pane status stream (the dotted, untagged family).
pub const AGENT_STATUS_CHANGED: &str = "pane.agent_status_changed";

#[derive(Debug)]
pub enum Inbound {
    /// Answer to the connection's request.
    Response {
        /// Echo of the request id (empty if herdr could not read it).
        id: String,
        /// The result, or herdr's error.
        outcome: Result<Box<success_response::ResponseResult>, HerdrError>,
    },
    /// Event on a subscription connection.
    Event(Event),
}

/// An event delivered on a subscription.
#[derive(Debug)]
pub enum Event {
    /// Workspace / tab / pane lifecycle event.
    Lifecycle(Box<event::EventData>),
    /// Per-pane agent status (or presentation) change.
    AgentStatusChanged(subscription_event::PaneAgentStatusChangedEvent),
    /// An event Kelpie does not interpret (unknown to this schema version, or not used).
    Other {
        /// The `event` field.
        kind: String,
    },
}

/// Error object returned by herdr.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, thiserror::Error)]
#[error("herdr error {code}: {message}")]
pub struct HerdrError {
    /// Machine-readable code, e.g. `pane_not_found` or `events_lost`.
    pub code: String,
    #[serde(default)]
    pub message: String,
}

impl HerdrError {
    /// Code herdr sends when a subscriber fell behind its event ring.
    pub const EVENTS_LOST: &str = "events_lost";
}

/// A line that could not be understood.
#[derive(Debug, thiserror::Error)]
pub enum WireError {
    /// Not a JSON object.
    #[error("invalid JSON from herdr: {0}")]
    Json(#[from] serde_json::Error),
    /// Valid JSON with an unexpected shape.
    #[error("unexpected message from herdr: {0}")]
    Shape(&'static str),
    /// A `result` whose `type` this schema version does not know.
    #[error("unrecognised result from herdr: {0}")]
    Result(serde_json::Error),
}

#[derive(Deserialize)]
struct RawLine {
    id: Option<String>,
    result: Option<Value>,
    error: Option<HerdrError>,
    event: Option<String>,
    data: Option<Value>,
}

/// Parses one line (without its trailing newline).
pub fn parse_line(line: &[u8]) -> Result<Inbound, WireError> {
    let raw: RawLine = serde_json::from_slice(line)?;
    match (raw.id, raw.result, raw.error, raw.event, raw.data) {
        (Some(id), Some(mut result), None, None, _) => {
            tolerate_unknown_status(&mut result);
            let result = serde_json::from_value(result).map_err(WireError::Result)?;
            Ok(Inbound::Response {
                id,
                outcome: Ok(Box::new(result)),
            })
        }
        (Some(id), None, Some(error), None, _) => Ok(Inbound::Response {
            id,
            outcome: Err(error),
        }),
        (None, None, None, Some(kind), Some(mut data)) => {
            tolerate_unknown_status(&mut data);
            Ok(Inbound::Event(parse_event(kind, data)))
        }
        _ => Err(WireError::Shape("neither a response nor an event")),
    }
}

/// Status names this schema snapshot does not list become `unknown`, so a newer herdr does not
/// fail a whole snapshot or event. The bridge then presents that as its own `Unknown`.
fn tolerate_unknown_status(value: &mut Value) {
    match value {
        Value::Array(items) => {
            for item in items {
                tolerate_unknown_status(item);
            }
        }
        Value::Object(map) => {
            for (key, child) in map.iter_mut() {
                if matches!(key.as_str(), "agent_status" | "final_status")
                    && let Value::String(status) = child
                    && !matches!(
                        status.as_str(),
                        "idle" | "working" | "blocked" | "done" | "unknown"
                    )
                {
                    tracing::debug!(%status, "unknown herdr agent status; treating it as unknown");
                    *child = Value::String("unknown".to_owned());
                } else {
                    tolerate_unknown_status(child);
                }
            }
        }
        _ => {}
    }
}

fn parse_event(kind: String, data: Value) -> Event {
    if kind == AGENT_STATUS_CHANGED {
        return match serde_json::from_value(data) {
            Ok(event) => Event::AgentStatusChanged(event),
            Err(error) => {
                tracing::warn!(%error, "malformed {AGENT_STATUS_CHANGED} event");
                Event::Other { kind }
            }
        };
    }
    // Lifecycle events carry their own `type` tag; anything unknown is passed through as Other.
    match serde_json::from_value(data) {
        Ok(data) => Event::Lifecycle(Box::new(data)),
        Err(_) => Event::Other { kind },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_success_response() {
        let line = br#"{"id":"1","result":{"type":"pong","version":"0.9.5","protocol":22}}"#;
        let Inbound::Response {
            id,
            outcome: Ok(result),
        } = parse_line(line).unwrap()
        else {
            panic!()
        };
        assert_eq!(id, "1");
        assert!(matches!(
            *result,
            success_response::ResponseResult::Pong { protocol: 22, .. }
        ));
    }

    #[test]
    fn parses_error_response() {
        let line = br#"{"id":"sub","error":{"code":"events_lost","message":"subscriber lagged"}}"#;
        let Inbound::Response {
            outcome: Err(e), ..
        } = parse_line(line).unwrap()
        else {
            panic!()
        };
        assert_eq!(e.code, HerdrError::EVENTS_LOST);
    }

    #[test]
    fn parses_lifecycle_event_captured_from_herdr_0_9_5() {
        let line = br#"{"data":{"agent":"omp","final_status":"idle","pane_id":"w1:p1","released":true,"type":"pane_agent_detected","workspace_id":"w1"},"event":"pane_agent_detected"}"#;
        let Inbound::Event(Event::Lifecycle(data)) = parse_line(line).unwrap() else {
            panic!()
        };
        let event::EventData::PaneAgentDetected {
            released, pane_id, ..
        } = *data
        else {
            panic!()
        };
        assert_eq!(released, Some(true));
        assert_eq!(pane_id, "w1:p1");
    }

    #[test]
    fn parses_status_event_captured_from_herdr_0_9_5() {
        let line = br#"{"data":{"agent":"kelpie-test","agent_status":"blocked","pane_id":"w1:p1","workspace_id":"w1"},"event":"pane.agent_status_changed"}"#;
        let Inbound::Event(Event::AgentStatusChanged(e)) = parse_line(line).unwrap() else {
            panic!()
        };
        assert_eq!(e.agent_status, subscription_event::AgentStatus::Blocked);
    }

    #[test]
    fn unknown_event_kinds_are_passed_through() {
        let line =
            br#"{"event":"pane_teleported","data":{"type":"pane_teleported","pane_id":"w1:p1"}}"#;
        let Inbound::Event(Event::Other { kind }) = parse_line(line).unwrap() else {
            panic!()
        };
        assert_eq!(kind, "pane_teleported");
    }

    #[test]
    fn rejects_garbage() {
        assert!(matches!(parse_line(b"not json"), Err(WireError::Json(_))));
        assert!(matches!(
            parse_line(br#"{"id":"1"}"#),
            Err(WireError::Shape(_))
        ));
        assert!(matches!(
            parse_line(br#"{"id":"1","result":{"type":"no_such"}}"#),
            Err(WireError::Result(_))
        ));
    }

    #[test]
    fn unknown_agent_status_names_become_unknown() {
        let pane = br#"{"id":"1","result":{"type":"pane_info","pane":{"pane_id":"w1:p1","terminal_id":"t","workspace_id":"w1","tab_id":"w1:t1","focused":false,"agent_status":"confused","revision":0}}}"#;
        let Inbound::Response {
            outcome: Ok(result),
            ..
        } = parse_line(pane).unwrap()
        else {
            panic!()
        };
        let success_response::ResponseResult::PaneInfo { pane } = *result else {
            panic!()
        };
        assert_eq!(pane.agent_status.to_string(), "unknown");

        let status = br#"{"event":"pane.agent_status_changed","data":{"pane_id":"w1:p1","workspace_id":"w1","agent_status":"brand-new"}}"#;
        let Inbound::Event(Event::AgentStatusChanged(event)) = parse_line(status).unwrap() else {
            panic!()
        };
        assert_eq!(event.agent_status.to_string(), "unknown");

        let released = br#"{"event":"pane_agent_detected","data":{"type":"pane_agent_detected","pane_id":"w1:p1","workspace_id":"w1","released":true,"final_status":"confused"}}"#;
        let Inbound::Event(Event::Lifecycle(data)) = parse_line(released).unwrap() else {
            panic!()
        };
        let event::EventData::PaneAgentDetected { final_status, .. } = *data else {
            panic!()
        };
        assert_eq!(final_status.unwrap().to_string(), "unknown");
    }

    #[test]
    fn malformed_agent_status_payload_is_other() {
        let line = br#"{"event":"pane.agent_status_changed","data":{"nope":true}}"#;
        match parse_line(line).unwrap() {
            Inbound::Event(Event::Other { kind }) => assert_eq!(kind, AGENT_STATUS_CHANGED),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn rejects_mixed_and_incomplete_shapes() {
        assert!(matches!(
            parse_line(br#"{"event":"pane_closed"}"#),
            Err(WireError::Shape(_))
        ));
        assert!(matches!(
            parse_line(br#"{"id":"1","result":{"type":"ok"},"error":{"code":"x","message":"y"}}"#),
            Err(WireError::Shape(_))
        ));
        assert!(matches!(
            parse_line(br#"{"id":"1","event":"pane_closed","data":{"type":"pane_closed"}}"#),
            Err(WireError::Shape(_))
        ));
    }
}

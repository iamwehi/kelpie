//! Incremental parser for `text/event-stream` (WHATWG HTML, "Server-sent events").

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseEvent {
    /// Event type (`message` if the server sent none).
    pub event: String,
    /// Data lines joined with `\n`.
    pub data: String,
    /// Last event id seen on the stream so far, if any.
    pub id: Option<String>,
}

/// A line or event exceeded the size limit.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("server-sent event larger than {0} bytes")]
pub struct TooLarge(pub usize);

/// Parser state; feed it bytes as they arrive.
#[derive(Debug)]
pub struct SseParser {
    line: Vec<u8>,
    skip_lf: bool,
    started: bool,
    event: String,
    data: String,
    has_data: bool,
    last_id: Option<String>,
    limit: usize,
}

impl Default for SseParser {
    fn default() -> Self {
        Self::new(Self::DEFAULT_LIMIT)
    }
}

impl SseParser {
    /// Default limit on one line and on one event's data (1 MiB).
    pub const DEFAULT_LIMIT: usize = 1024 * 1024;

    /// A parser rejecting lines or event data longer than `limit` bytes.
    pub fn new(limit: usize) -> Self {
        Self {
            line: Vec::new(),
            skip_lf: false,
            started: false,
            event: String::new(),
            data: String::new(),
            has_data: false,
            last_id: None,
            limit,
        }
    }

    pub fn feed(&mut self, mut chunk: &[u8]) -> Result<Vec<SseEvent>, TooLarge> {
        let mut out = Vec::new();
        if !self.started && !chunk.is_empty() {
            // A UTF-8 BOM may only appear at the very start of the stream.
            self.started = true;
            chunk = chunk.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(chunk);
        }
        for &byte in chunk {
            if self.skip_lf {
                self.skip_lf = false;
                if byte == b'\n' {
                    continue;
                }
            }
            match byte {
                b'\n' | b'\r' => {
                    self.skip_lf = byte == b'\r';
                    let line = std::mem::take(&mut self.line);
                    if let Some(event) = self.process_line(&line)? {
                        out.push(event);
                    }
                }
                _ => {
                    if self.line.len() >= self.limit {
                        return Err(TooLarge(self.limit));
                    }
                    self.line.push(byte);
                }
            }
        }
        Ok(out)
    }

    fn process_line(&mut self, line: &[u8]) -> Result<Option<SseEvent>, TooLarge> {
        if line.is_empty() {
            return Ok(self.dispatch());
        }
        if line[0] == b':' {
            return Ok(None);
        }
        let line = String::from_utf8_lossy(line);
        let (field, value) = match line.split_once(':') {
            Some((field, value)) => (field, value.strip_prefix(' ').unwrap_or(value)),
            None => (line.as_ref(), ""),
        };
        match field {
            "event" => self.event = value.to_owned(),
            "data" => {
                if self.data.len() + value.len() + 1 > self.limit {
                    return Err(TooLarge(self.limit));
                }
                self.data.push_str(value);
                self.data.push('\n');
                self.has_data = true;
            }
            "id" if !value.contains('\0') => self.last_id = Some(value.to_owned()),
            _ => {} // `retry` and unknown fields are ignored
        }
        Ok(None)
    }

    fn dispatch(&mut self) -> Option<SseEvent> {
        let event = std::mem::take(&mut self.event);
        let mut data = std::mem::take(&mut self.data);
        if !std::mem::take(&mut self.has_data) {
            return None;
        }
        data.pop();
        Some(SseEvent {
            event: if event.is_empty() {
                "message".to_owned()
            } else {
                event
            },
            data,
            id: self.last_id.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(input: &[u8]) -> Vec<SseEvent> {
        SseParser::default().feed(input).unwrap()
    }

    fn ev(event: &str, data: &str, id: Option<&str>) -> SseEvent {
        SseEvent {
            event: event.into(),
            data: data.into(),
            id: id.map(Into::into),
        }
    }

    #[test]
    fn parses_fields_comments_and_multiline_data() {
        let input =
            b": keep-alive\nevent: agent\nid: e-1\ndata: {\"a\":\ndata:1}\n\ndata: plain\n\n";
        assert_eq!(
            parse(input),
            [
                ev("agent", "{\"a\":\n1}", Some("e-1")),
                ev("message", "plain", Some("e-1"))
            ]
        );
    }

    #[test]
    fn handles_all_line_endings_across_chunks() {
        let mut p = SseParser::default();
        assert!(p.feed(b"data: a\r").unwrap().is_empty());
        assert_eq!(p.feed(b"\n\r").unwrap(), [ev("message", "a", None)]);
        assert_eq!(
            p.feed(b"data: b\r\rdata: c\n\n").unwrap(),
            [ev("message", "b", None), ev("message", "c", None)]
        );
    }

    #[test]
    fn events_without_data_are_not_dispatched_but_reset_type() {
        assert_eq!(
            parse(b"event: x\n\ndata: y\n\n"),
            [ev("message", "y", None)]
        );
    }

    #[test]
    fn strips_bom_and_ignores_ids_with_nul() {
        assert_eq!(
            parse(b"\xEF\xBB\xBFid: a\0b\ndata: z\n\n"),
            [ev("message", "z", None)]
        );
    }

    #[test]
    fn incomplete_trailing_event_is_held() {
        let mut p = SseParser::default();
        assert!(p.feed(b"data: partial").unwrap().is_empty());
        assert_eq!(p.feed(b"\n\n").unwrap(), [ev("message", "partial", None)]);
    }

    #[test]
    fn enforces_limits() {
        assert_eq!(SseParser::new(4).feed(b"data: 12345\n"), Err(TooLarge(4)));
        assert_eq!(
            SseParser::new(8).feed(b"data:1234\ndata:1234\n"),
            Err(TooLarge(8))
        );
    }
}

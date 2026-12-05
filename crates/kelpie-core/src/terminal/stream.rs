//! `GET /v1/panes/{id}/terminal`: binary frames are terminal bytes, text frames are
//! [`TerminalControl`] messages.

use bytes::Bytes;
use futures_util::{
    SinkExt, StreamExt,
    stream::{SplitSink, SplitStream},
};
use hyper::upgrade::Upgraded;
use hyper_util::rt::TokioIo;
use kelpie_proto::TerminalControl;
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{Message, protocol::CloseFrame},
};

use crate::ClientError;

type Socket = WebSocketStream<TokioIo<Upgraded>>;

/// Largest message accepted from the bridge (it sends at most 16 KiB at a time).
pub(crate) const MAX_INCOMING: usize = 1024 * 1024;

/// What the bridge sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalEvent {
    /// Bytes the terminal printed, to feed to a terminal emulator.
    Output(Bytes),
    /// The attached process ended; the stream closes next.
    Exit { code: Option<i32> },
}

/// An open terminal.
#[derive(Debug)]
pub struct TerminalStream {
    socket: Socket,
}

impl TerminalStream {
    pub(crate) fn new(socket: Socket) -> Self {
        Self { socket }
    }

    /// Separates sending from receiving, so each can run in its own task.
    pub fn split(self) -> (TerminalInput, TerminalOutput) {
        let (sink, stream) = self.socket.split();
        (TerminalInput { sink }, TerminalOutput { stream })
    }
}

/// The sending half: keystrokes and size changes.
#[derive(Debug)]
pub struct TerminalInput {
    sink: SplitSink<Socket, Message>,
}

impl TerminalInput {
    /// Sends bytes as if typed (already encoded: text, escape sequences, pastes).
    pub async fn write(&mut self, data: impl Into<Bytes>) -> Result<(), ClientError> {
        Ok(self.sink.send(Message::Binary(data.into())).await?)
    }

    /// Tells the bridge the terminal's new size in cells.
    pub async fn resize(&mut self, cols: u16, rows: u16) -> Result<(), ClientError> {
        let control = serde_json::to_string(&TerminalControl::Resize { cols, rows })?;
        Ok(self.sink.send(Message::Text(control.into())).await?)
    }

    /// Closes the terminal; the bridge detaches from the pane (the agent keeps running).
    pub async fn close(mut self) -> Result<(), ClientError> {
        self.sink
            .send(Message::Close(Some(CloseFrame {
                code: tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode::Normal,
                reason: "".into(),
            })))
            .await?;
        Ok(self.sink.close().await?)
    }
}

/// The receiving half.
#[derive(Debug)]
pub struct TerminalOutput {
    stream: SplitStream<Socket>,
}

impl TerminalOutput {
    /// The next output or exit, or `None` once the bridge has closed the terminal. Unknown control
    /// messages are skipped.
    pub async fn next(&mut self) -> Result<Option<TerminalEvent>, ClientError> {
        while let Some(message) = self.stream.next().await {
            match message? {
                Message::Binary(data) => return Ok(Some(TerminalEvent::Output(data))),
                Message::Text(text) => match serde_json::from_str(text.as_str()) {
                    Ok(TerminalControl::Exit { code }) => {
                        return Ok(Some(TerminalEvent::Exit { code }));
                    }
                    Ok(other) => tracing::debug!(?other, "ignored terminal control"),
                    Err(error) => tracing::debug!(%error, "bad terminal control"),
                },
                Message::Close(_) => return Ok(None),
                Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => {}
            }
        }
        Ok(None)
    }
}

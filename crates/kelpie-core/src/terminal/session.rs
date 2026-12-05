//! A live terminal for the app: the pane's byte stream from the bridge, emulated by
//! libghostty-vt here, delivered to Kotlin as screen updates (changed rows only, at most one per
//! frame). Keys and pastes are encoded for the program's current modes before they are sent.

use std::{sync::Arc, time::Duration};

use tokio::sync::mpsc;

use super::{
    TerminalEvent, TerminalInput, TerminalOutput,
    vt::{CellWidth, Key, ScreenUpdate, Vt},
};
use crate::ffi::{KelpieError, KelpieHosts};

/// Screen updates are sent at most this often.
const FRAME: Duration = Duration::from_millis(16);

/// Receives a terminal's screen (on a background thread).
#[uniffi::export(with_foreign)]
pub trait TerminalListener: Send + Sync {
    /// What changed. Apply `rows` over what was shown before, unless `full`.
    fn on_screen(&self, update: ScreenUpdateRecord);
    /// The terminal ended: the pane's program exited (`exit_code`), the connection failed
    /// (`error`), or it was closed from this side (neither).
    fn on_closed(&self, exit_code: Option<i32>, error: Option<String>);
}

/// How a cell spans columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum CellWidthRecord {
    Narrow,
    /// The first column of a two-column character; the next cell is a spacer.
    Wide,
    /// Draw nothing (the second half of a wide character, or padding before one).
    Spacer,
}

/// One cell; colors `0xRRGGBB`, `None` for the default. `flags`: bit 0 bold, 1 italic, 2 faint,
/// 3 blink, 4 inverse, 5 invisible, 6 strikethrough, 7 overline; bits 8–10 the underline kind
/// (0 none, 1 single, 2 double, 3 curly, 4 dotted, 5 dashed).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct TerminalCellRecord {
    pub text: String,
    pub fg: Option<u32>,
    pub bg: Option<u32>,
    pub flags: u16,
    pub width: CellWidthRecord,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct TerminalRowRecord {
    /// 0 is the top row shown.
    pub y: u16,
    pub cells: Vec<TerminalCellRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ScreenUpdateRecord {
    pub cols: u16,
    pub rows: u16,
    /// `rows_changed` has every row.
    pub full: bool,
    pub rows_changed: Vec<TerminalRowRecord>,
    /// Where to draw the cursor; `None` when it is off screen.
    pub cursor_x: Option<u16>,
    pub cursor_y: Option<u16>,
    pub cursor_visible: bool,
    pub cursor_blinking: bool,
    /// 0 bar, 1 block, 2 underline, 3 hollow block.
    pub cursor_style: i32,
    pub foreground: u32,
    pub background: u32,
    pub cursor_color: Option<u32>,
    /// A new window title.
    pub title: Option<String>,
    pub bell: bool,
    /// Scrolled back into history.
    pub scrolled_back: bool,
}

impl From<ScreenUpdate> for ScreenUpdateRecord {
    fn from(u: ScreenUpdate) -> Self {
        Self {
            cols: u.cols,
            rows: u.rows,
            full: u.full,
            rows_changed: u
                .rows_changed
                .into_iter()
                .map(|row| TerminalRowRecord {
                    y: row.y,
                    cells: row
                        .cells
                        .into_iter()
                        .map(|c| TerminalCellRecord {
                            text: c.text,
                            fg: c.fg,
                            bg: c.bg,
                            flags: c.flags,
                            width: match c.width {
                                CellWidth::Narrow => CellWidthRecord::Narrow,
                                CellWidth::Wide => CellWidthRecord::Wide,
                                CellWidth::SpacerTail | CellWidth::SpacerHead => {
                                    CellWidthRecord::Spacer
                                }
                            },
                        })
                        .collect(),
                })
                .collect(),
            cursor_x: u.cursor.position.map(|(x, _)| x),
            cursor_y: u.cursor.position.map(|(_, y)| y),
            cursor_visible: u.cursor.visible,
            cursor_blinking: u.cursor.blinking,
            cursor_style: u.cursor.style,
            foreground: u.foreground,
            background: u.background,
            cursor_color: u.cursor_color,
            title: u.title,
            bell: u.bell,
            scrolled_back: u.scrolled_back,
        }
    }
}

/// A key the app sends.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum TerminalKey {
    Enter,
    Tab,
    Backspace,
    Escape,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Insert,
    Delete,
    /// F1 to F12.
    Function {
        number: u8,
    },
    /// A character key as typed (its first character is used), e.g. with Ctrl held.
    Character {
        text: String,
    },
}

impl TerminalKey {
    fn key(&self) -> Option<Key> {
        Some(match self {
            Self::Enter => Key::Enter,
            Self::Tab => Key::Tab,
            Self::Backspace => Key::Backspace,
            Self::Escape => Key::Escape,
            Self::Up => Key::Up,
            Self::Down => Key::Down,
            Self::Left => Key::Left,
            Self::Right => Key::Right,
            Self::Home => Key::Home,
            Self::End => Key::End,
            Self::PageUp => Key::PageUp,
            Self::PageDown => Key::PageDown,
            Self::Insert => Key::Insert,
            Self::Delete => Key::Delete,
            Self::Function { number } => Key::Function(*number),
            Self::Character { text } => Key::Char(text.chars().next()?),
        })
    }
}

/// Modifier bits for [`TerminalSession::key`].
#[uniffi::export]
pub fn terminal_mods(shift: bool, ctrl: bool, alt: bool) -> u16 {
    use super::vt::mods;
    (if shift { mods::SHIFT } else { 0 })
        | (if ctrl { mods::CTRL } else { 0 })
        | (if alt { mods::ALT } else { 0 })
}

#[derive(Debug)]
enum Command {
    Text(String),
    Key(TerminalKey, u16),
    Paste(String),
    Resize {
        cols: u16,
        rows: u16,
        cell_width_px: u32,
        cell_height_px: u32,
    },
    Scroll(i32),
    ScrollToBottom,
    Redraw,
    Close,
}

/// An open terminal. Calls return at once; the work happens on the core's runtime.
#[derive(Debug, uniffi::Object)]
pub struct TerminalSession {
    commands: mpsc::UnboundedSender<Command>,
}

#[uniffi::export]
impl TerminalSession {
    /// Text as typed (from the keyboard or IME), sent as is.
    pub fn type_text(&self, text: String) {
        let _ = self.commands.send(Command::Text(text));
    }

    /// A key, with modifiers from [`terminal_mods`], encoded for the program's keyboard mode.
    pub fn key(&self, key: TerminalKey, mods: u16) {
        let _ = self.commands.send(Command::Key(key, mods));
    }

    /// Pastes text (bracketed when the program asked for that).
    pub fn paste(&self, text: String) {
        let _ = self.commands.send(Command::Paste(text));
    }

    /// The view's new size in cells, and the pixel size of a cell.
    pub fn resize(&self, cols: u16, rows: u16, cell_width_px: u32, cell_height_px: u32) {
        let _ = self.commands.send(Command::Resize {
            cols,
            rows,
            cell_width_px,
            cell_height_px,
        });
    }

    /// Scrolls `delta` rows into history (negative) or back (positive).
    pub fn scroll(&self, delta: i32) {
        let _ = self.commands.send(Command::Scroll(delta));
    }

    pub fn scroll_to_bottom(&self) {
        let _ = self.commands.send(Command::ScrollToBottom);
    }

    /// Sends the whole screen again (e.g. after the view was recreated).
    pub fn redraw(&self) {
        let _ = self.commands.send(Command::Redraw);
    }

    /// Detaches; the agent keeps running. `on_closed` follows. (Not `close`: Kotlin objects
    /// already have one, which frees the object.)
    pub fn detach(&self) {
        let _ = self.commands.send(Command::Close);
    }
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        let _ = self.commands.send(Command::Close);
    }
}

#[uniffi::export]
impl KelpieHosts {
    /// Attaches to a pane's live terminal at `cols` × `rows`; the screen arrives at `listener`.
    pub async fn open_terminal(
        &self,
        host_id: String,
        pane_id: String,
        cols: u16,
        rows: u16,
        listener: Arc<dyn TerminalListener>,
    ) -> Result<Arc<TerminalSession>, KelpieError> {
        let manager = self.manager.clone();
        let runtime = self.runtime().handle().clone();
        self.on_runtime(async move {
            let stream = manager.terminal(&host_id, &pane_id, cols, rows).await?;
            let vt = Vt::new(cols, rows).map_err(|e| KelpieError::Request(e.to_string()))?;
            let (commands, receiver) = mpsc::unbounded_channel();
            let (input, output) = stream.split();
            runtime.spawn(run(vt, input, output, receiver, listener));
            Ok(Arc::new(TerminalSession { commands }))
        })
        .await
    }
}

/// Owns the emulator and both halves of the socket until the terminal ends.
async fn run(
    mut vt: Vt,
    mut input: TerminalInput,
    mut output: TerminalOutput,
    mut commands: mpsc::UnboundedReceiver<Command>,
    listener: Arc<dyn TerminalListener>,
) {
    let mut frame = tokio::time::interval(FRAME);
    frame.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // The first update draws the whole (blank) screen.
    let mut pending = true;
    let mut force_full = true;
    let ended: Result<Option<i32>, String> = loop {
        tokio::select! {
            event = output.next() => match event {
                Ok(Some(TerminalEvent::Output(data))) => {
                    vt.feed(&data);
                    let replies = vt.take_replies();
                    if !replies.is_empty() && let Err(e) = input.write(replies).await {
                        break Err(e.to_string());
                    }
                    pending = true;
                }
                Ok(Some(TerminalEvent::Exit { code })) => break Ok(code),
                Ok(None) => break Ok(None),
                Err(e) => break Err(e.to_string()),
            },
            command = commands.recv() => {
                let Some(command) = command else { break Ok(None) };
                match apply(&mut vt, &mut input, command).await {
                    Ok(Applied::Continue { redraw, full }) => {
                        pending |= redraw;
                        force_full |= full;
                    }
                    Ok(Applied::Close) => {
                        let _ = input.close().await;
                        break Ok(None);
                    }
                    Err(e) => break Err(e),
                }
            }
            _ = frame.tick(), if pending => {
                pending = false;
                match vt.update(std::mem::take(&mut force_full)) {
                    Ok(update) => listener.on_screen(update.into()),
                    Err(e) => break Err(e.to_string()),
                }
            }
        }
    };
    // Show whatever arrived last before reporting the end.
    if let Ok(update) = vt.update(false)
        && (!update.rows_changed.is_empty() || update.title.is_some())
    {
        listener.on_screen(update.into());
    }
    match ended {
        Ok(code) => listener.on_closed(code, None),
        Err(error) => listener.on_closed(None, Some(error)),
    }
}

enum Applied {
    Continue { redraw: bool, full: bool },
    Close,
}

async fn apply(
    vt: &mut Vt,
    input: &mut TerminalInput,
    command: Command,
) -> Result<Applied, String> {
    let error = |e: &dyn std::fmt::Display| e.to_string();
    match command {
        Command::Text(text) => {
            if !text.is_empty() {
                vt.scroll_to_bottom().map_err(|e| error(&e))?;
                input
                    .write(text.into_bytes())
                    .await
                    .map_err(|e| error(&e))?;
            }
        }
        Command::Key(key, mods) => {
            if let Some(key) = key.key() {
                let bytes = vt.encode_key(key, mods).map_err(|e| error(&e))?;
                if !bytes.is_empty() {
                    vt.scroll_to_bottom().map_err(|e| error(&e))?;
                    input.write(bytes).await.map_err(|e| error(&e))?;
                }
            }
        }
        Command::Paste(text) => {
            let bytes = vt.encode_paste(&text).map_err(|e| error(&e))?;
            vt.scroll_to_bottom().map_err(|e| error(&e))?;
            input.write(bytes).await.map_err(|e| error(&e))?;
        }
        Command::Resize {
            cols,
            rows,
            cell_width_px,
            cell_height_px,
        } => {
            let cols = cols.clamp(
                *kelpie_proto::TERMINAL_COLS.start(),
                *kelpie_proto::TERMINAL_COLS.end(),
            );
            let rows = rows.clamp(
                *kelpie_proto::TERMINAL_ROWS.start(),
                *kelpie_proto::TERMINAL_ROWS.end(),
            );
            vt.resize(cols, rows, cell_width_px, cell_height_px)
                .map_err(|e| error(&e))?;
            input.resize(cols, rows).await.map_err(|e| error(&e))?;
            return Ok(Applied::Continue {
                redraw: true,
                full: true,
            });
        }
        Command::Scroll(delta) => match vt.encode_scroll(delta).map_err(|e| error(&e))? {
            // The program scrolls (herdr's attach client reports the mouse, for one).
            Some(bytes) => {
                if !bytes.is_empty() {
                    input.write(bytes).await.map_err(|e| error(&e))?;
                }
            }
            None => vt.scroll(delta).map_err(|e| error(&e))?,
        },
        Command::ScrollToBottom => vt.scroll_to_bottom().map_err(|e| error(&e))?,
        Command::Redraw => {
            return Ok(Applied::Continue {
                redraw: true,
                full: true,
            });
        }
        Command::Close => return Ok(Applied::Close),
    }
    Ok(Applied::Continue {
        redraw: true,
        full: false,
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use futures_util::{SinkExt, StreamExt};
    use kelpie_proto::TerminalControl;
    use tokio::net::UnixListener;
    use tokio_tungstenite::tungstenite::Message;

    use super::*;
    use crate::{BridgeClient, transport::UnixConnector};

    #[derive(Default)]
    struct Recorder {
        screens: Mutex<Vec<ScreenUpdateRecord>>,
        closed: Mutex<Option<(Option<i32>, Option<String>)>>,
    }

    impl TerminalListener for Recorder {
        fn on_screen(&self, update: ScreenUpdateRecord) {
            self.screens.lock().unwrap().push(update);
        }
        fn on_closed(&self, exit_code: Option<i32>, error: Option<String>) {
            *self.closed.lock().unwrap() = Some((exit_code, error));
        }
    }

    impl Recorder {
        /// The text of row `y` as last drawn.
        fn row(&self, y: u16) -> String {
            let screens = self.screens.lock().unwrap();
            let row = screens
                .iter()
                .rev()
                .flat_map(|s| s.rows_changed.iter())
                .find(|r| r.y == y);
            row.map(|r| {
                r.cells
                    .iter()
                    .filter(|c| c.width != CellWidthRecord::Spacer)
                    .map(|c| if c.text.is_empty() { " " } else { &c.text })
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .unwrap_or_default()
        }
    }

    async fn eventually(what: &str, mut ok: impl FnMut() -> bool) {
        for _ in 0..500 {
            if ok() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("timed out waiting for {what}");
    }

    /// A bridge stand-in: accepts one terminal, prints a greeting, asks for the cursor position,
    /// then reports what it receives.
    #[tokio::test]
    async fn screen_updates_keys_replies_resize_and_exit() {
        let dir = std::env::temp_dir().join(format!("kts{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let socket = dir.join("s");
        let _ = std::fs::remove_file(&socket);
        let listener = UnixListener::bind(&socket).unwrap();
        let (received_tx, mut received) = mpsc::unbounded_channel::<Message>();
        let bridge = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            ws.send(Message::binary(&b"hello\r\nworld\x1b[6n"[..]))
                .await
                .unwrap();
            while let Some(Ok(message)) = ws.next().await {
                let done = matches!(&message, Message::Binary(b) if b.as_ref() == b"q");
                received_tx.send(message).unwrap();
                if done {
                    let exit =
                        serde_json::to_string(&TerminalControl::Exit { code: Some(3) }).unwrap();
                    ws.send(Message::text(exit)).await.unwrap();
                    let _ = ws.close(None).await;
                    break;
                }
            }
        });

        let client = BridgeClient::new(Arc::new(UnixConnector::new(&socket)), "test");
        let (input, output) = client.terminal("w1:p1", 20, 4).await.unwrap().split();
        let recorder = Arc::new(Recorder::default());
        let (commands, receiver) = mpsc::unbounded_channel();
        let session = TerminalSession { commands };
        tokio::spawn(run(
            Vt::new(20, 4).unwrap(),
            input,
            output,
            receiver,
            recorder.clone(),
        ));

        eventually("the greeting", || recorder.row(1) == "world").await;
        assert_eq!(recorder.row(0), "hello");
        assert!(recorder.screens.lock().unwrap()[0].full);
        // The cursor position query is answered without the app's help.
        let reply = received.recv().await.unwrap();
        assert_eq!(reply, Message::binary(&b"\x1b[2;6R"[..]));

        session.key(TerminalKey::Up, 0);
        assert_eq!(
            received.recv().await.unwrap(),
            Message::binary(&b"\x1b[A"[..])
        );
        session.key(
            TerminalKey::Character { text: "c".into() },
            terminal_mods(false, true, false),
        );
        assert_eq!(
            received.recv().await.unwrap(),
            Message::binary(&b"\x03"[..])
        );
        session.resize(40, 10, 8, 16);
        let resize = received.recv().await.unwrap();
        assert_eq!(
            serde_json::from_str::<TerminalControl>(resize.to_text().unwrap()).unwrap(),
            TerminalControl::Resize { cols: 40, rows: 10 }
        );
        eventually("a full redraw at the new size", || {
            recorder
                .screens
                .lock()
                .unwrap()
                .last()
                .is_some_and(|s| s.full && s.cols == 40 && s.rows == 10)
        })
        .await;

        session.type_text("q".into());
        eventually("the exit", || recorder.closed.lock().unwrap().is_some()).await;
        assert_eq!(*recorder.closed.lock().unwrap(), Some((Some(3), None)));
        bridge.await.unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

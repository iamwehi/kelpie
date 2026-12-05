//! A terminal emulator (libghostty-vt) fed with a pane's output, read back as screen updates that
//! carry only the rows that changed.
#![allow(unsafe_code)]

use std::{
    ffi::{c_int, c_void},
    ptr,
};

use super::ffi;

/// History kept above the screen, in bytes (libghostty rounds up to whole pages).
const SCROLLBACK_BYTES: usize = 4 * 1024 * 1024;

/// Errors from libghostty-vt (its negative result codes).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("libghostty-vt returned {0}")]
pub struct VtError(pub i32);

fn check(result: ffi::GhosttyResult) -> Result<(), VtError> {
    if result == ffi::SUCCESS {
        Ok(())
    } else {
        Err(VtError(result))
    }
}

/// How a cell is laid out across columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CellWidth {
    #[default]
    Narrow,
    /// The first column of a two-column character.
    Wide,
    /// The second column of a wide character: draw nothing.
    SpacerTail,
    /// Padding at the end of a line before a wide character that wrapped: draw nothing.
    SpacerHead,
}

/// Style bits of a [`Cell`].
pub mod flags {
    pub const BOLD: u16 = super::ffi::STYLE_BOLD;
    pub const ITALIC: u16 = super::ffi::STYLE_ITALIC;
    pub const FAINT: u16 = super::ffi::STYLE_FAINT;
    pub const BLINK: u16 = super::ffi::STYLE_BLINK;
    /// Swap foreground and background.
    pub const INVERSE: u16 = super::ffi::STYLE_INVERSE;
    pub const INVISIBLE: u16 = super::ffi::STYLE_INVISIBLE;
    pub const STRIKETHROUGH: u16 = super::ffi::STYLE_STRIKETHROUGH;
    pub const OVERLINE: u16 = super::ffi::STYLE_OVERLINE;
    /// Underline kind (0 none, 1 single, 2 double, 3 curly, 4 dotted, 5 dashed) in these bits.
    pub const UNDERLINE_SHIFT: u16 = super::ffi::STYLE_UNDERLINE_SHIFT;
    pub const UNDERLINE_MASK: u16 = super::ffi::STYLE_UNDERLINE_MASK;
}

/// A key to send, with [`mods`] held.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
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
    Function(u8),
    /// A character key, as typed (with Shift already applied, e.g. `A`).
    Char(char),
}

/// Modifier bits for [`Vt::encode_key`].
pub mod mods {
    pub const SHIFT: u16 = super::ffi::MODS_SHIFT;
    pub const CTRL: u16 = super::ffi::MODS_CTRL;
    pub const ALT: u16 = super::ffi::MODS_ALT;
    pub const SUPER: u16 = super::ffi::MODS_SUPER;
}

impl Key {
    /// The physical key, and the character it types without Shift (for `Char`).
    fn ghostty(self) -> (c_int, Option<char>) {
        let named = match self {
            Self::Enter => ffi::KEY_ENTER,
            Self::Tab => ffi::KEY_TAB,
            Self::Backspace => ffi::KEY_BACKSPACE,
            Self::Escape => ffi::KEY_ESCAPE,
            Self::Up => ffi::KEY_ARROW_UP,
            Self::Down => ffi::KEY_ARROW_DOWN,
            Self::Left => ffi::KEY_ARROW_LEFT,
            Self::Right => ffi::KEY_ARROW_RIGHT,
            Self::Home => ffi::KEY_HOME,
            Self::End => ffi::KEY_END,
            Self::PageUp => ffi::KEY_PAGE_UP,
            Self::PageDown => ffi::KEY_PAGE_DOWN,
            Self::Insert => ffi::KEY_INSERT,
            Self::Delete => ffi::KEY_DELETE,
            Self::Function(n @ 1..=12) => ffi::KEY_F1 + c_int::from(n - 1),
            Self::Function(_) => ffi::KEY_UNIDENTIFIED,
            Self::Char(c) => {
                let lower = c.to_ascii_lowercase();
                let key = match lower {
                    'a'..='z' => ffi::KEY_A + (lower as c_int - 'a' as c_int),
                    '0'..='9' => ffi::KEY_DIGIT_0 + (lower as c_int - '0' as c_int),
                    ' ' => ffi::KEY_SPACE,
                    '`' => ffi::KEY_BACKQUOTE,
                    '\\' => ffi::KEY_BACKSLASH,
                    '[' => ffi::KEY_BRACKET_LEFT,
                    ']' => ffi::KEY_BRACKET_RIGHT,
                    ',' => ffi::KEY_COMMA,
                    '=' => ffi::KEY_EQUAL,
                    '-' => ffi::KEY_MINUS,
                    '.' => ffi::KEY_PERIOD,
                    '\'' => ffi::KEY_QUOTE,
                    ';' => ffi::KEY_SEMICOLON,
                    '/' => ffi::KEY_SLASH,
                    _ => ffi::KEY_UNIDENTIFIED,
                };
                return (key, Some(lower));
            }
        };
        (named, None)
    }
}

/// One cell. Colors are `0xRRGGBB`, already resolved through the palette; `None` means the
/// terminal's default.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Cell {
    /// The grapheme cluster shown, empty for a blank cell.
    pub text: String,
    pub fg: Option<u32>,
    pub bg: Option<u32>,
    /// See [`flags`].
    pub flags: u16,
    pub width: CellWidth,
}

/// A changed row of the visible screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// 0 is the top row of what is shown.
    pub y: u16,
    pub cells: Vec<Cell>,
}

/// Where and how to draw the cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cursor {
    /// `None` when the cursor is not on screen (scrolled away, or hidden).
    pub position: Option<(u16, u16)>,
    pub visible: bool,
    pub blinking: bool,
    /// 0 bar, 1 block, 2 underline, 3 hollow block (`GhosttyCursorStyle`).
    pub style: i32,
}

/// What changed since the last [`Vt::update`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenUpdate {
    pub cols: u16,
    pub rows: u16,
    /// `rows_changed` holds every row: redraw everything.
    pub full: bool,
    pub rows_changed: Vec<Row>,
    pub cursor: Cursor,
    /// Default colors, `0xRRGGBB`.
    pub foreground: u32,
    pub background: u32,
    pub cursor_color: Option<u32>,
    /// The new window title, when a program changed it.
    pub title: Option<String>,
    /// The program rang the bell.
    pub bell: bool,
    /// The view is scrolled back into history (not following new output).
    pub scrolled_back: bool,
}

/// State the callbacks write into while the terminal processes output.
#[derive(Debug, Default)]
struct Effects {
    /// Answers to queries (device status, mode reports), to send back to the program.
    replies: Vec<u8>,
    title_changed: bool,
    bell: bool,
}

unsafe extern "C" fn write_pty(
    _terminal: ffi::Terminal,
    userdata: *mut c_void,
    data: *const u8,
    len: usize,
) {
    // SAFETY: `userdata` is the `Effects` box owned by the `Vt` whose `vt_write` is running, and
    // nothing else touches it during that call. `data`/`len` are valid for this call.
    unsafe {
        let effects = &mut *userdata.cast::<Effects>();
        if !data.is_null() && len > 0 {
            effects
                .replies
                .extend_from_slice(std::slice::from_raw_parts(data, len));
        }
    }
}

unsafe extern "C" fn title_changed(_terminal: ffi::Terminal, userdata: *mut c_void) {
    // SAFETY: as in `write_pty`.
    unsafe { (*userdata.cast::<Effects>()).title_changed = true }
}

unsafe extern "C" fn bell(_terminal: ffi::Terminal, userdata: *mut c_void) {
    // SAFETY: as in `write_pty`.
    unsafe { (*userdata.cast::<Effects>()).bell = true }
}

/// A terminal emulator. Not shared between threads, but may move between them.
#[derive(Debug)]
pub struct Vt {
    terminal: ffi::Terminal,
    render: ffi::RenderState,
    row_iter: ffi::RowIterator,
    row_cells: ffi::RowCells,
    key_encoder: ffi::KeyEncoder,
    key_event: ffi::KeyEvent,
    /// Owned through `Box::into_raw`; freed in `Drop` after the terminal.
    effects: *mut Effects,
    text: Vec<u8>,
    /// Rows scrolled towards the next wheel event (see [`ROWS_PER_WHEEL_EVENT`]).
    wheel_rows: i32,
}

/// Rows a program scrolls for one wheel event; herdr, like most, moves three.
const ROWS_PER_WHEEL_EVENT: i32 = 3;

// SAFETY: every handle is owned by this value and only used through `&mut self`; libghostty-vt
// keeps no thread-local state, so moving the whole set to another thread is sound.
unsafe impl Send for Vt {}

impl Vt {
    /// A blank terminal of `cols` × `rows` cells.
    pub fn new(cols: u16, rows: u16) -> Result<Self, VtError> {
        let mut vt = Self {
            terminal: ptr::null_mut(),
            render: ptr::null_mut(),
            row_iter: ptr::null_mut(),
            row_cells: ptr::null_mut(),
            key_encoder: ptr::null_mut(),
            key_event: ptr::null_mut(),
            effects: Box::into_raw(Box::default()),
            text: Vec::with_capacity(64),
            wheel_rows: 0,
        };
        // SAFETY: each constructor writes a handle through the out pointer or fails; a
        // half-built `vt` frees only the handles that were made (see `Drop`). The callbacks
        // match the C signatures, and `effects` outlives the terminal.
        unsafe {
            check(ffi::ghostty_terminal_new(
                ptr::null(),
                &mut vt.terminal,
                cols,
                rows,
            ))?;
            check(ffi::ghostty_render_state_new(ptr::null(), &mut vt.render))?;
            check(ffi::ghostty_render_state_row_iterator_new(
                ptr::null(),
                &mut vt.row_iter,
            ))?;
            check(ffi::ghostty_render_state_row_cells_new(
                ptr::null(),
                &mut vt.row_cells,
            ))?;
            check(ffi::ghostty_key_encoder_new(
                ptr::null(),
                &mut vt.key_encoder,
            ))?;
            check(ffi::ghostty_key_event_new(ptr::null(), &mut vt.key_event))?;
            let set = |option: c_int, value: *const c_void| {
                check(ffi::ghostty_terminal_set(vt.terminal, option, value))
            };
            set(ffi::TERMINAL_OPT_USERDATA, vt.effects.cast())?;
            set(
                ffi::TERMINAL_OPT_WRITE_PTY,
                write_pty as ffi::WritePtyFn as *const c_void,
            )?;
            set(
                ffi::TERMINAL_OPT_TITLE_CHANGED,
                title_changed as ffi::NotifyFn as *const c_void,
            )?;
            set(
                ffi::TERMINAL_OPT_BELL,
                bell as ffi::NotifyFn as *const c_void,
            )?;
            let scrollback = SCROLLBACK_BYTES;
            set(
                ffi::TERMINAL_OPT_SCROLLBACK_MAX_BYTES,
                (&scrollback as *const usize).cast(),
            )?;
        }
        Ok(vt)
    }

    /// Processes output from the program.
    pub fn feed(&mut self, data: &[u8]) {
        // SAFETY: `terminal` is valid; `data` is valid for its length.
        unsafe { ffi::ghostty_terminal_vt_write(self.terminal, data.as_ptr(), data.len()) }
    }

    /// Replies the terminal owes the program (answers to queries), in order. Send them as input.
    pub fn take_replies(&mut self) -> Vec<u8> {
        // SAFETY: no libghostty call is running, so nothing else is using `effects`.
        unsafe { std::mem::take(&mut (*self.effects).replies) }
    }

    /// The bytes a key press sends, following the program's keyboard modes (application cursor
    /// keys, the Kitty keyboard protocol). Empty if the key sends nothing.
    pub fn encode_key(&mut self, key: Key, mods: u16) -> Result<Vec<u8>, VtError> {
        let (code, unshifted) = key.ghostty();
        let mut text = [0u8; 4];
        let utf8: &[u8] = match key {
            Key::Char(c) => c.encode_utf8(&mut text).as_bytes(),
            _ => &[],
        };
        // SAFETY: the encoder and event are valid; the event borrows `utf8`, which outlives the
        // encode call below.
        unsafe {
            check(ffi::ghostty_key_event_set_action(
                self.key_event,
                ffi::KEY_ACTION_PRESS,
            ))?;
            check(ffi::ghostty_key_event_set_key(self.key_event, code))?;
            check(ffi::ghostty_key_event_set_mods(self.key_event, mods))?;
            check(ffi::ghostty_key_event_set_utf8(
                self.key_event,
                ffi::GhosttyString {
                    ptr: if utf8.is_empty() {
                        ptr::null()
                    } else {
                        utf8.as_ptr()
                    },
                    len: utf8.len(),
                },
            ))?;
            check(ffi::ghostty_key_event_set_unshifted_codepoint(
                self.key_event,
                unshifted.map_or(0, u32::from),
            ))?;
            check(ffi::ghostty_key_encoder_set_from_terminal(
                self.key_encoder,
                self.terminal,
            ))?;
            // Alt is Alt (sends ESC first), also when this runs on macOS, where libghostty would
            // otherwise treat it as Option composing a character.
            let option_as_alt = ffi::OPTION_AS_ALT_TRUE;
            check(ffi::ghostty_key_encoder_set(
                self.key_encoder,
                ffi::KEY_ENCODER_OPT_MACOS_OPTION_AS_ALT,
                (&option_as_alt as *const c_int).cast(),
            ))?;
            let encoder = self.key_encoder;
            let event = self.key_event;
            encode_into(|buf, len, written| {
                ffi::ghostty_key_encoder_encode(encoder, event, buf, len, written)
            })
        }
    }

    /// Text to paste, encoded for the program: bracketed if it asked for that (mode 2004), with
    /// control characters made harmless otherwise.
    pub fn encode_paste(&mut self, text: &str) -> Result<Vec<u8>, VtError> {
        let bracketed = self.mode(ffi::MODE_BRACKETED_PASTE)?;
        // The encoder rewrites unsafe bytes in place, so it gets its own copy.
        let mut data = text.as_bytes().to_vec();
        let (ptr, len) = (data.as_mut_ptr(), data.len());
        // SAFETY: `data` is valid for `len` bytes and outlives the calls.
        unsafe {
            encode_into(|buf, buf_len, written| {
                ffi::ghostty_paste_encode(ptr, len, bracketed, buf, buf_len, written)
            })
        }
    }

    /// Whether DEC private mode `mode` is set.
    fn mode(&mut self, mode: u16) -> Result<bool, VtError> {
        let mut config = ffi::ModeConfig { mode, value: false };
        // SAFETY: `terminal` is valid; the data kind takes a `GhosttyTerminalModeConfig`.
        check(unsafe {
            ffi::ghostty_terminal_get(
                self.terminal,
                ffi::TERMINAL_DATA_MODE,
                (&mut config as *mut ffi::ModeConfig).cast(),
            )
        })?;
        Ok(config.value)
    }

    /// Reads a terminal value of type `T` (the type the header names for `data`).
    ///
    /// # Safety
    ///
    /// `T` must be the output type of `data`.
    unsafe fn get<T: Default>(&mut self, data: c_int) -> Result<T, VtError> {
        let mut value = T::default();
        // SAFETY: `terminal` is valid; the caller vouches for the type.
        check(unsafe {
            ffi::ghostty_terminal_get(self.terminal, data, (&mut value as *mut T).cast())
        })?;
        Ok(value)
    }

    /// What scrolling `delta` rows (negative: into history) sends to the program, as a terminal
    /// does for a mouse wheel: wheel events when it reports the mouse, arrow keys on the alternate
    /// screen (mode 1007), and nothing (`None`) when the view itself should scroll.
    pub fn encode_scroll(&mut self, delta: i32) -> Result<Option<Vec<u8>>, VtError> {
        if delta == 0 {
            return Ok(Some(Vec::new()));
        }
        let delta = delta.clamp(-600, 600);
        let steps = delta.unsigned_abs() as usize;
        // SAFETY: these data kinds output `bool`, `GhosttyTerminalScreen` (`int`) and `uint16_t`.
        let (tracking, screen, cols, rows) = unsafe {
            (
                self.get::<bool>(ffi::TERMINAL_DATA_MOUSE_TRACKING)?,
                self.get::<c_int>(ffi::TERMINAL_DATA_ACTIVE_SCREEN)?,
                self.get::<u16>(ffi::TERMINAL_DATA_COLS)?,
                self.get::<u16>(ffi::TERMINAL_DATA_ROWS)?,
            )
        };
        if tracking {
            // One event per few rows, the rest kept for the next scroll in that direction.
            if self.wheel_rows.signum() == -delta.signum() {
                self.wheel_rows = 0;
            }
            self.wheel_rows += delta;
            let events = (self.wheel_rows / ROWS_PER_WHEEL_EVENT).unsigned_abs() as usize;
            self.wheel_rows %= ROWS_PER_WHEEL_EVENT;
            // Buttons 4 and 5 (wheel up, down), reported at the middle of the screen.
            let button: u32 = if delta < 0 { 64 } else { 65 };
            let (x, y) = (u32::from(cols / 2 + 1), u32::from(rows / 2 + 1));
            let event = if self.mode(ffi::MODE_MOUSE_FORMAT_SGR)? {
                format!("\x1b[<{button};{x};{y}M").into_bytes()
            } else if self.mode(ffi::MODE_MOUSE_FORMAT_URXVT)? {
                format!("\x1b[{};{x};{y}M", button + 32).into_bytes()
            } else {
                let byte = |v: u32| u8::try_from(v + 32).unwrap_or(255);
                vec![0x1b, b'[', b'M', byte(button), byte(x), byte(y)]
            };
            return Ok(Some(event.repeat(events)));
        }
        if screen == ffi::TERMINAL_SCREEN_ALTERNATE
            && self.mode(ffi::MODE_MOUSE_ALTERNATE_SCROLL)?
        {
            let key = self.encode_key(if delta < 0 { Key::Up } else { Key::Down }, 0)?;
            return Ok(Some(key.repeat(steps)));
        }
        Ok(None)
    }

    /// Changes the size in cells (and pixels per cell, for programs that ask).
    pub fn resize(
        &mut self,
        cols: u16,
        rows: u16,
        cell_width_px: u32,
        cell_height_px: u32,
    ) -> Result<(), VtError> {
        // SAFETY: `terminal` is valid.
        check(unsafe {
            ffi::ghostty_terminal_resize(self.terminal, cols, rows, cell_width_px, cell_height_px)
        })
    }

    /// Scrolls the view `delta` rows into history (negative) or back towards the bottom.
    pub fn scroll(&mut self, delta: i32) -> Result<(), VtError> {
        let behavior = ffi::ScrollViewport {
            tag: ffi::SCROLL_VIEWPORT_DELTA,
            value: [isize::try_from(delta).unwrap_or(0) as u64, 0],
        };
        // SAFETY: `terminal` is valid; the union's first word holds the `intptr_t` delta.
        check(unsafe { ffi::ghostty_terminal_scroll_viewport(self.terminal, behavior) })
    }

    /// Follows new output again.
    pub fn scroll_to_bottom(&mut self) -> Result<(), VtError> {
        let behavior = ffi::ScrollViewport {
            tag: ffi::SCROLL_VIEWPORT_BOTTOM,
            value: [0; 2],
        };
        // SAFETY: `terminal` is valid.
        check(unsafe { ffi::ghostty_terminal_scroll_viewport(self.terminal, behavior) })
    }

    /// The current title (empty when none was set).
    pub fn title(&mut self) -> String {
        let mut title = ffi::GhosttyString {
            ptr: ptr::null(),
            len: 0,
        };
        // SAFETY: `terminal` is valid; the string is borrowed until the next mutating call, and
        // is copied before returning.
        unsafe {
            if ffi::ghostty_terminal_get(
                self.terminal,
                ffi::TERMINAL_DATA_TITLE,
                (&mut title as *mut ffi::GhosttyString).cast(),
            ) != ffi::SUCCESS
                || title.ptr.is_null()
            {
                return String::new();
            }
            String::from_utf8_lossy(std::slice::from_raw_parts(title.ptr, title.len)).into_owned()
        }
    }

    /// What changed since the last call; with `force_full`, every row.
    pub fn update(&mut self, force_full: bool) -> Result<ScreenUpdate, VtError> {
        let mut dirty: c_int = ffi::DIRTY_FALSE;
        let mut cols: u16 = 0;
        let mut rows: u16 = 0;
        let mut cursor = ffi::RenderCursor {
            size: size_of::<ffi::RenderCursor>(),
            viewport_has_value: false,
            viewport_x: 0,
            viewport_y: 0,
            wide_tail: false,
            visible: false,
            blinking: false,
            password_input: false,
            visual_style: 0,
        };
        let mut colors = ffi::RenderColors {
            size: size_of::<ffi::RenderColors>(),
            background: ffi::ColorRgb::default(),
            foreground: ffi::ColorRgb::default(),
            cursor: ffi::ColorRgb::default(),
            cursor_has_value: false,
            palette: [ffi::ColorRgb::default(); 256],
        };
        let mut viewport_active = true;
        // SAFETY: the handles are valid; each out pointer has the type the header names for
        // that data kind. Row and cell data are read before the next update.
        unsafe {
            check(ffi::ghostty_render_state_update(self.render, self.terminal))?;
            let get = |data: c_int, out: *mut c_void| {
                check(ffi::ghostty_render_state_get(self.render, data, out))
            };
            get(ffi::RENDER_DATA_DIRTY, (&mut dirty as *mut c_int).cast())?;
            get(ffi::RENDER_DATA_COLS, (&mut cols as *mut u16).cast())?;
            get(ffi::RENDER_DATA_ROWS, (&mut rows as *mut u16).cast())?;
            get(
                ffi::RENDER_DATA_CURSOR,
                (&mut cursor as *mut ffi::RenderCursor).cast(),
            )?;
            get(
                ffi::RENDER_DATA_COLORS,
                (&mut colors as *mut ffi::RenderColors).cast(),
            )?;
            let _ = ffi::ghostty_terminal_get(
                self.terminal,
                ffi::TERMINAL_DATA_VIEWPORT_ACTIVE,
                (&mut viewport_active as *mut bool).cast(),
            );
        }
        let full = force_full || dirty == ffi::DIRTY_FULL;
        let mut rows_changed = Vec::new();
        if full || dirty != ffi::DIRTY_FALSE {
            self.read_rows(full, &mut rows_changed)?;
        }
        let clean: c_int = ffi::DIRTY_FALSE;
        // SAFETY: `render` is valid; the option takes a pointer to a `GhosttyRenderStateDirty`.
        check(unsafe {
            ffi::ghostty_render_state_set(
                self.render,
                ffi::RENDER_OPT_DIRTY,
                (&clean as *const c_int).cast(),
            )
        })?;

        // SAFETY: no libghostty call is running.
        let (title_changed, bell) = unsafe {
            let effects = &mut *self.effects;
            (
                std::mem::take(&mut effects.title_changed),
                std::mem::take(&mut effects.bell),
            )
        };
        Ok(ScreenUpdate {
            cols,
            rows,
            full,
            rows_changed,
            cursor: Cursor {
                // On the right half of a wide character, the cursor covers the whole character.
                position: cursor.viewport_has_value.then(|| {
                    let x = if cursor.wide_tail {
                        cursor.viewport_x.saturating_sub(1)
                    } else {
                        cursor.viewport_x
                    };
                    (x, cursor.viewport_y)
                }),
                visible: cursor.visible,
                blinking: cursor.blinking,
                style: cursor.visual_style,
            },
            foreground: rgb(colors.foreground),
            background: rgb(colors.background),
            cursor_color: colors.cursor_has_value.then(|| rgb(colors.cursor)),
            title: title_changed.then(|| self.title()),
            bell,
            scrolled_back: !viewport_active,
        })
    }

    fn read_rows(&mut self, all: bool, out: &mut Vec<Row>) -> Result<(), VtError> {
        // SAFETY: the iterator and cells handles are valid and are populated from the render
        // state just updated; each out pointer has the documented type.
        unsafe {
            check(ffi::ghostty_render_state_get(
                self.render,
                ffi::RENDER_DATA_ROW_ITERATOR,
                (&mut self.row_iter as *mut ffi::RowIterator).cast(),
            ))?;
            let mut y: u16 = 0;
            while ffi::ghostty_render_state_row_iterator_next(self.row_iter) {
                let mut row_dirty = false;
                check(ffi::ghostty_render_state_row_get(
                    self.row_iter,
                    ffi::ROW_DATA_DIRTY,
                    (&mut row_dirty as *mut bool).cast(),
                ))?;
                if all || row_dirty {
                    check(ffi::ghostty_render_state_row_get(
                        self.row_iter,
                        ffi::ROW_DATA_CELLS,
                        (&mut self.row_cells as *mut ffi::RowCells).cast(),
                    ))?;
                    let mut cells = Vec::new();
                    while ffi::ghostty_render_state_row_cells_next(self.row_cells) {
                        cells.push(self.read_cell()?);
                    }
                    out.push(Row { y, cells });
                }
                let clean = false;
                check(ffi::ghostty_render_state_row_set(
                    self.row_iter,
                    ffi::ROW_OPT_DIRTY,
                    (&clean as *const bool).cast(),
                ))?;
                y = y.saturating_add(1);
            }
        }
        Ok(())
    }

    /// Reads the cell `row_cells` is on.
    ///
    /// # Safety
    /// `row_cells` must point at a cell of the current render state.
    unsafe fn read_cell(&mut self) -> Result<Cell, VtError> {
        let cells = self.row_cells;
        let get = |data: c_int, out: *mut c_void| {
            // SAFETY: guaranteed by the caller; `out` has the documented type for `data`.
            unsafe { ffi::ghostty_render_state_row_cells_get(cells, data, out) }
        };
        let mut raw: ffi::Cell = 0;
        check(get(ffi::CELLS_DATA_RAW, (&mut raw as *mut u64).cast()))?;
        let mut wide: c_int = ffi::CELL_WIDE_NARROW;
        // SAFETY: `raw` is a cell value just read; `wide` is a `GhosttyCellWide`.
        check(unsafe {
            ffi::ghostty_cell_get(raw, ffi::CELL_DATA_WIDE, (&mut wide as *mut c_int).cast())
        })?;
        let width = match wide {
            ffi::CELL_WIDE_WIDE => CellWidth::Wide,
            ffi::CELL_WIDE_SPACER_TAIL => CellWidth::SpacerTail,
            ffi::CELL_WIDE_SPACER_HEAD => CellWidth::SpacerHead,
            _ => CellWidth::Narrow,
        };

        self.text.clear();
        let mut buffer = ffi::Buffer {
            ptr: self.text.as_mut_ptr(),
            cap: self.text.capacity(),
            len: 0,
        };
        let mut result = get(
            ffi::CELLS_DATA_GRAPHEMES_UTF8,
            (&mut buffer as *mut ffi::Buffer).cast(),
        );
        if result == ffi::OUT_OF_SPACE {
            self.text.reserve(buffer.len);
            buffer = ffi::Buffer {
                ptr: self.text.as_mut_ptr(),
                cap: self.text.capacity(),
                len: 0,
            };
            result = get(
                ffi::CELLS_DATA_GRAPHEMES_UTF8,
                (&mut buffer as *mut ffi::Buffer).cast(),
            );
        }
        check(result)?;
        // SAFETY: libghostty wrote `buffer.len` (≤ capacity) initialized bytes into `text`.
        unsafe { self.text.set_len(buffer.len.min(self.text.capacity())) };
        let text = String::from_utf8_lossy(&self.text).into_owned();

        let color = |data: c_int| {
            let mut rgb_out = ffi::ColorRgb::default();
            (get(data, (&mut rgb_out as *mut ffi::ColorRgb).cast()) == ffi::SUCCESS)
                .then(|| rgb(rgb_out))
        };
        let fg = color(ffi::CELLS_DATA_FG_COLOR);
        let bg = color(ffi::CELLS_DATA_BG_COLOR);
        let mut style = ffi::Style::default();
        check(get(
            ffi::CELLS_DATA_STYLE,
            (&mut style as *mut ffi::Style).cast(),
        ))?;
        Ok(Cell {
            text,
            fg,
            bg,
            flags: style.flags,
            width,
        })
    }
}

/// Calls an encoder that writes into a buffer, retrying once with the size it asks for.
///
/// # Safety
/// `encode(buf, len, written)` must write at most `len` bytes to `buf` and set `written` to the
/// bytes written, or to the size needed when it returns `OUT_OF_SPACE`.
unsafe fn encode_into(
    mut encode: impl FnMut(*mut u8, usize, *mut usize) -> ffi::GhosttyResult,
) -> Result<Vec<u8>, VtError> {
    let mut out = vec![0u8; 64];
    let mut written = 0usize;
    let mut result = encode(out.as_mut_ptr(), out.len(), &mut written);
    if result == ffi::OUT_OF_SPACE {
        out.resize(written, 0);
        result = encode(out.as_mut_ptr(), out.len(), &mut written);
    }
    check(result)?;
    out.truncate(written);
    Ok(out)
}

fn rgb(c: ffi::ColorRgb) -> u32 {
    (u32::from(c.r) << 16) | (u32::from(c.g) << 8) | u32::from(c.b)
}

impl Drop for Vt {
    fn drop(&mut self) {
        // SAFETY: each handle was made by its constructor (or is still null) and is freed once,
        // the terminal before the `Effects` its callbacks point to.
        unsafe {
            if !self.key_event.is_null() {
                ffi::ghostty_key_event_free(self.key_event);
            }
            if !self.key_encoder.is_null() {
                ffi::ghostty_key_encoder_free(self.key_encoder);
            }
            if !self.row_cells.is_null() {
                ffi::ghostty_render_state_row_cells_free(self.row_cells);
            }
            if !self.row_iter.is_null() {
                ffi::ghostty_render_state_row_iterator_free(self.row_iter);
            }
            if !self.render.is_null() {
                ffi::ghostty_render_state_free(self.render);
            }
            if !self.terminal.is_null() {
                ffi::ghostty_terminal_free(self.terminal);
            }
            drop(Box::from_raw(self.effects));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_of(row: &Row) -> String {
        row.cells
            .iter()
            .filter(|c| !matches!(c.width, CellWidth::SpacerTail | CellWidth::SpacerHead))
            .map(|c| {
                if c.text.is_empty() {
                    " "
                } else {
                    c.text.as_str()
                }
            })
            .collect::<String>()
            .trim_end()
            .to_owned()
    }

    #[test]
    fn prints_text_and_reports_only_changed_rows() {
        let mut vt = Vt::new(20, 5).unwrap();
        let first = vt.update(false).unwrap();
        assert_eq!((first.cols, first.rows), (20, 5));
        assert!(first.full, "the first update draws everything");
        assert_eq!(first.rows_changed.len(), 5);

        vt.feed(b"hello\r\nworld");
        let update = vt.update(false).unwrap();
        let texts: Vec<_> = update
            .rows_changed
            .iter()
            .map(|r| (r.y, text_of(r)))
            .collect();
        assert!(texts.contains(&(0, "hello".into())), "{texts:?}");
        assert!(texts.contains(&(1, "world".into())), "{texts:?}");
        assert!(update.rows_changed.iter().all(|r| r.y <= 1), "{texts:?}");
        assert_eq!(update.cursor.position, Some((5, 1)));

        let idle = vt.update(false).unwrap();
        assert!(idle.rows_changed.is_empty(), "{:?}", idle.rows_changed);
        assert_eq!(vt.update(true).unwrap().rows_changed.len(), 5);
    }

    #[test]
    fn colors_styles_and_wide_characters() {
        let mut vt = Vt::new(20, 3).unwrap();
        vt.update(false).unwrap();
        vt.feed("\x1b[1;31mR\x1b[0m\x1b[48;2;1;2;3mB\x1b[0m\x1b[7mI\x1b[0m界x".as_bytes());
        let row = vt.update(false).unwrap().rows_changed.remove(0);
        let [r, b, i, wide, tail, x] = &row.cells[..6] else {
            panic!("{row:?}")
        };
        assert_eq!(r.text, "R");
        assert!(r.flags & flags::BOLD != 0);
        assert!(r.fg.is_some(), "red is resolved through the palette");
        assert_eq!(b.bg, Some(0x010203));
        assert_eq!(b.fg, None);
        assert!(i.flags & flags::INVERSE != 0);
        assert_eq!((wide.text.as_str(), wide.width), ("界", CellWidth::Wide));
        assert_eq!(tail.width, CellWidth::SpacerTail);
        assert_eq!(x.text, "x");
    }

    #[test]
    fn answers_queries_and_reports_title_and_bell() {
        let mut vt = Vt::new(20, 3).unwrap();
        vt.feed(b"\x1b[6n"); // cursor position report
        assert_eq!(vt.take_replies(), b"\x1b[1;1R");
        assert!(vt.take_replies().is_empty());

        vt.feed(b"\x1b]2;my title\x07\x07");
        let update = vt.update(false).unwrap();
        assert_eq!(update.title.as_deref(), Some("my title"));
        assert!(update.bell);
        let again = vt.update(false).unwrap();
        assert_eq!(again.title, None);
        assert!(!again.bell);
    }

    #[test]
    fn keys_follow_the_programs_modes() {
        let mut vt = Vt::new(20, 3).unwrap();
        assert_eq!(vt.encode_key(Key::Char('a'), 0).unwrap(), b"a");
        assert_eq!(vt.encode_key(Key::Char('c'), mods::CTRL).unwrap(), b"\x03");
        assert_eq!(vt.encode_key(Key::Enter, 0).unwrap(), b"\r");
        assert_eq!(vt.encode_key(Key::Backspace, 0).unwrap(), b"\x7f");
        assert_eq!(vt.encode_key(Key::Up, 0).unwrap(), b"\x1b[A");
        assert_eq!(vt.encode_key(Key::Char('x'), mods::ALT).unwrap(), b"\x1bx");
        // Application cursor keys (DECCKM), as vim and less ask for.
        vt.feed(b"\x1b[?1h");
        assert_eq!(vt.encode_key(Key::Up, 0).unwrap(), b"\x1bOA");
        assert_eq!(vt.encode_key(Key::Function(1), 0).unwrap(), b"\x1bOP");
    }

    #[test]
    fn pastes_are_bracketed_when_asked_for() {
        let mut vt = Vt::new(20, 3).unwrap();
        let plain = vt.encode_paste("ls\n").unwrap();
        assert!(!plain.starts_with(b"\x1b[200~"), "{plain:?}");
        vt.feed(b"\x1b[?2004h");
        assert_eq!(vt.encode_paste("ls\n").unwrap(), b"\x1b[200~ls\n\x1b[201~");
    }

    #[test]
    fn resizes_and_scrolls_back() {
        let mut vt = Vt::new(10, 3).unwrap();
        for i in 0..10 {
            vt.feed(format!("line{i}\r\n").as_bytes());
        }
        vt.update(false).unwrap();
        vt.scroll(-3).unwrap();
        let back = vt.update(false).unwrap();
        assert!(back.scrolled_back);
        let shown = vt.update(true).unwrap();
        assert_eq!(text_of(&shown.rows_changed[0]), "line5");
        vt.scroll_to_bottom().unwrap();
        assert!(!vt.update(false).unwrap().scrolled_back);

        vt.resize(30, 6, 10, 20).unwrap();
        let resized = vt.update(false).unwrap();
        assert_eq!((resized.cols, resized.rows), (30, 6));
        assert!(resized.full);
    }

    #[test]
    fn scrolling_goes_to_the_program_when_it_takes_the_mouse() {
        let mut vt = Vt::new(80, 24).unwrap();
        // A plain shell: the view scrolls through history.
        assert_eq!(vt.encode_scroll(-3).unwrap(), None);
        // Alternate screen with alternate scroll (less, man): arrow keys.
        vt.feed(b"\x1b[?1049h\x1b[?1007h");
        assert_eq!(vt.encode_scroll(-2).unwrap().unwrap(), b"\x1b[A\x1b[A");
        assert_eq!(vt.encode_scroll(1).unwrap().unwrap(), b"\x1b[B");
        // Mouse reporting, as `herdr terminal attach` asks for: wheel events mid-screen.
        // One event per three rows, as the program scrolls three for each.
        vt.feed(b"\x1b[?1000h");
        assert_eq!(vt.encode_scroll(3).unwrap().unwrap(), b"\x1b[M\x61\x49\x2d");
        vt.feed(b"\x1b[?1006h");
        assert_eq!(
            vt.encode_scroll(-7).unwrap().unwrap(),
            b"\x1b[<64;41;13M\x1b[<64;41;13M"
        );
        // The row left over counts towards the next event the same way...
        assert_eq!(vt.encode_scroll(-2).unwrap().unwrap(), b"\x1b[<64;41;13M");
        assert_eq!(vt.encode_scroll(-2).unwrap().unwrap(), b"");
        // ...and is dropped on a change of direction.
        assert_eq!(vt.encode_scroll(2).unwrap().unwrap(), b"");
        assert_eq!(vt.encode_scroll(1).unwrap().unwrap(), b"\x1b[<65;41;13M");
    }
}

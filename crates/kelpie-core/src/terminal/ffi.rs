//! Hand-written declarations for the part of libghostty-vt 1.0's stable C ABI that the terminal
//! uses (`include/ghostty/vt/*.h`, `docs/VERIFY.md` §3). C enums are `int`; struct layouts were
//! checked against the headers with a C compiler (sizes noted below).
#![allow(unsafe_code, dead_code, non_camel_case_types)]

use std::ffi::{c_int, c_void};

pub(crate) type GhosttyResult = c_int;
pub(crate) const SUCCESS: GhosttyResult = 0;
pub(crate) const OUT_OF_SPACE: GhosttyResult = -3;
pub(crate) const NO_VALUE: GhosttyResult = -4;

pub(crate) type Terminal = *mut c_void;
pub(crate) type RenderState = *mut c_void;
pub(crate) type RowIterator = *mut c_void;
pub(crate) type RowCells = *mut c_void;
/// Unused here: every call passes NULL for the default allocator.
pub(crate) type Allocator = c_void;
pub(crate) type KeyEncoder = *mut c_void;
pub(crate) type KeyEvent = *mut c_void;
pub(crate) type Cell = u64;

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ColorRgb {
    pub(crate) r: u8,
    pub(crate) g: u8,
    pub(crate) b: u8,
}

/// `GhosttyString` (16 bytes): borrowed bytes.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct GhosttyString {
    pub(crate) ptr: *const u8,
    pub(crate) len: usize,
}

/// `GhosttyBuffer` (24 bytes): caller-owned output bytes.
#[repr(C)]
#[derive(Debug)]
pub(crate) struct Buffer {
    pub(crate) ptr: *mut u8,
    pub(crate) cap: usize,
    pub(crate) len: usize,
}

/// `GhosttyStyleColor` (4 bytes): a tag, then a palette index or an RGB value.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct StyleColor {
    pub(crate) tag: u8,
    pub(crate) value: [u8; 3],
}

/// `GhosttyStyle` (16 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Style {
    pub(crate) fg_color: StyleColor,
    pub(crate) bg_color: StyleColor,
    pub(crate) underline_color: StyleColor,
    pub(crate) flags: u16,
    pub(crate) reserved: u16,
}

pub(crate) const STYLE_BOLD: u16 = 1 << 0;
pub(crate) const STYLE_ITALIC: u16 = 1 << 1;
pub(crate) const STYLE_FAINT: u16 = 1 << 2;
pub(crate) const STYLE_BLINK: u16 = 1 << 3;
pub(crate) const STYLE_INVERSE: u16 = 1 << 4;
pub(crate) const STYLE_INVISIBLE: u16 = 1 << 5;
pub(crate) const STYLE_STRIKETHROUGH: u16 = 1 << 6;
pub(crate) const STYLE_OVERLINE: u16 = 1 << 7;
pub(crate) const STYLE_UNDERLINE_SHIFT: u16 = 8;
pub(crate) const STYLE_UNDERLINE_MASK: u16 = 0x7 << STYLE_UNDERLINE_SHIFT;

/// `GhosttyRenderStateCursor` (24 bytes, a sized struct).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct RenderCursor {
    pub(crate) size: usize,
    pub(crate) viewport_has_value: bool,
    pub(crate) viewport_x: u16,
    pub(crate) viewport_y: u16,
    pub(crate) wide_tail: bool,
    pub(crate) visible: bool,
    pub(crate) blinking: bool,
    pub(crate) password_input: bool,
    pub(crate) visual_style: c_int,
}

/// `GhosttyRenderStateColors` (792 bytes, a sized struct).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct RenderColors {
    pub(crate) size: usize,
    pub(crate) background: ColorRgb,
    pub(crate) foreground: ColorRgb,
    pub(crate) cursor: ColorRgb,
    pub(crate) cursor_has_value: bool,
    pub(crate) palette: [ColorRgb; 256],
}

/// `GhosttyTerminalScrollViewport` (24 bytes): a tag, then a union whose first word is the value.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct ScrollViewport {
    pub(crate) tag: c_int,
    pub(crate) value: [u64; 2],
}

pub(crate) const SCROLL_VIEWPORT_BOTTOM: c_int = 1;
pub(crate) const SCROLL_VIEWPORT_DELTA: c_int = 2;

// Terminal options (`GhosttyTerminalOption`).
pub(crate) const TERMINAL_OPT_USERDATA: c_int = 1;
pub(crate) const TERMINAL_OPT_WRITE_PTY: c_int = 2;
pub(crate) const TERMINAL_OPT_BELL: c_int = 3;
pub(crate) const TERMINAL_OPT_TITLE_CHANGED: c_int = 6;
pub(crate) const TERMINAL_OPT_SCROLLBACK_MAX_BYTES: c_int = 28;

// Terminal data (`GhosttyTerminalData`).
pub(crate) const TERMINAL_DATA_COLS: c_int = 1;
pub(crate) const TERMINAL_DATA_ROWS: c_int = 2;
pub(crate) const TERMINAL_DATA_ACTIVE_SCREEN: c_int = 6;
pub(crate) const TERMINAL_DATA_TITLE: c_int = 12;
pub(crate) const TERMINAL_DATA_VIEWPORT_ACTIVE: c_int = 32;

// Render state data and options.
pub(crate) const RENDER_DATA_COLS: c_int = 1;
pub(crate) const RENDER_DATA_ROWS: c_int = 2;
pub(crate) const RENDER_DATA_DIRTY: c_int = 3;
pub(crate) const RENDER_DATA_ROW_ITERATOR: c_int = 4;
pub(crate) const RENDER_DATA_CURSOR: c_int = 18;
pub(crate) const RENDER_DATA_COLORS: c_int = 19;
pub(crate) const RENDER_OPT_DIRTY: c_int = 1;
pub(crate) const DIRTY_FALSE: c_int = 0;
pub(crate) const DIRTY_PARTIAL: c_int = 1;
pub(crate) const DIRTY_FULL: c_int = 2;

pub(crate) const ROW_DATA_DIRTY: c_int = 1;
pub(crate) const ROW_DATA_CELLS: c_int = 3;
pub(crate) const ROW_OPT_DIRTY: c_int = 1;

pub(crate) const CELLS_DATA_RAW: c_int = 1;
pub(crate) const CELLS_DATA_STYLE: c_int = 2;
pub(crate) const CELLS_DATA_BG_COLOR: c_int = 5;
pub(crate) const CELLS_DATA_FG_COLOR: c_int = 6;
pub(crate) const CELLS_DATA_GRAPHEMES_UTF8: c_int = 9;

pub(crate) const CELL_DATA_WIDE: c_int = 3;
pub(crate) const CELL_WIDE_NARROW: c_int = 0;
pub(crate) const CELL_WIDE_WIDE: c_int = 1;
pub(crate) const CELL_WIDE_SPACER_TAIL: c_int = 2;
pub(crate) const CELL_WIDE_SPACER_HEAD: c_int = 3;

pub(crate) const TERMINAL_DATA_MODE: c_int = 37;

/// `GhosttyTerminalModeConfig` (4 bytes): a mode (`value | ansi << 15`) and its state.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct ModeConfig {
    pub(crate) mode: u16,
    pub(crate) value: bool,
}

/// DEC private modes.
pub(crate) const MODE_MOUSE_FORMAT_SGR: u16 = 1006;
pub(crate) const MODE_MOUSE_ALTERNATE_SCROLL: u16 = 1007;
pub(crate) const MODE_MOUSE_FORMAT_URXVT: u16 = 1015;
pub(crate) const MODE_BRACKETED_PASTE: u16 = 2004;

pub(crate) const TERMINAL_DATA_MOUSE_TRACKING: c_int = 11;
/// `GhosttyTerminalScreen`, an `int`-sized enum.
pub(crate) const TERMINAL_SCREEN_ALTERNATE: c_int = 1;

pub(crate) const KEY_ACTION_PRESS: c_int = 1;
pub(crate) const KEY_ENCODER_OPT_MACOS_OPTION_AS_ALT: c_int = 7;
pub(crate) const OPTION_AS_ALT_TRUE: c_int = 1;
pub(crate) const MODS_SHIFT: u16 = 1 << 0;
pub(crate) const MODS_CTRL: u16 = 1 << 1;
pub(crate) const MODS_ALT: u16 = 1 << 2;
pub(crate) const MODS_SUPER: u16 = 1 << 3;

// `GhosttyKey` (physical keys, W3C codes).
pub(crate) const KEY_UNIDENTIFIED: c_int = 0;
pub(crate) const KEY_BACKQUOTE: c_int = 1;
pub(crate) const KEY_BACKSLASH: c_int = 2;
pub(crate) const KEY_BRACKET_LEFT: c_int = 3;
pub(crate) const KEY_BRACKET_RIGHT: c_int = 4;
pub(crate) const KEY_COMMA: c_int = 5;
pub(crate) const KEY_DIGIT_0: c_int = 6;
pub(crate) const KEY_EQUAL: c_int = 16;
pub(crate) const KEY_A: c_int = 20;
pub(crate) const KEY_MINUS: c_int = 46;
pub(crate) const KEY_PERIOD: c_int = 47;
pub(crate) const KEY_QUOTE: c_int = 48;
pub(crate) const KEY_SEMICOLON: c_int = 49;
pub(crate) const KEY_SLASH: c_int = 50;
pub(crate) const KEY_BACKSPACE: c_int = 53;
pub(crate) const KEY_ENTER: c_int = 58;
pub(crate) const KEY_SPACE: c_int = 63;
pub(crate) const KEY_TAB: c_int = 64;
pub(crate) const KEY_DELETE: c_int = 68;
pub(crate) const KEY_END: c_int = 69;
pub(crate) const KEY_HOME: c_int = 71;
pub(crate) const KEY_INSERT: c_int = 72;
pub(crate) const KEY_PAGE_DOWN: c_int = 73;
pub(crate) const KEY_PAGE_UP: c_int = 74;
pub(crate) const KEY_ARROW_DOWN: c_int = 75;
pub(crate) const KEY_ARROW_LEFT: c_int = 76;
pub(crate) const KEY_ARROW_RIGHT: c_int = 77;
pub(crate) const KEY_ARROW_UP: c_int = 78;
pub(crate) const KEY_ESCAPE: c_int = 120;
pub(crate) const KEY_F1: c_int = 121;

pub(crate) type WritePtyFn =
    unsafe extern "C" fn(terminal: Terminal, userdata: *mut c_void, data: *const u8, len: usize);
pub(crate) type NotifyFn = unsafe extern "C" fn(terminal: Terminal, userdata: *mut c_void);

unsafe extern "C" {
    pub(crate) fn ghostty_terminal_new(
        allocator: *const Allocator,
        terminal: *mut Terminal,
        cols: u16,
        rows: u16,
    ) -> GhosttyResult;
    pub(crate) fn ghostty_terminal_free(terminal: Terminal);
    pub(crate) fn ghostty_terminal_resize(
        terminal: Terminal,
        cols: u16,
        rows: u16,
        cell_width_px: u32,
        cell_height_px: u32,
    ) -> GhosttyResult;
    pub(crate) fn ghostty_terminal_set(
        terminal: Terminal,
        option: c_int,
        value: *const c_void,
    ) -> GhosttyResult;
    pub(crate) fn ghostty_terminal_vt_write(terminal: Terminal, data: *const u8, len: usize);
    pub(crate) fn ghostty_terminal_scroll_viewport(
        terminal: Terminal,
        behavior: ScrollViewport,
    ) -> GhosttyResult;
    pub(crate) fn ghostty_terminal_get(
        terminal: Terminal,
        data: c_int,
        out: *mut c_void,
    ) -> GhosttyResult;

    pub(crate) fn ghostty_render_state_new(
        allocator: *const Allocator,
        state: *mut RenderState,
    ) -> GhosttyResult;
    pub(crate) fn ghostty_render_state_free(state: RenderState);
    pub(crate) fn ghostty_render_state_update(
        state: RenderState,
        terminal: Terminal,
    ) -> GhosttyResult;
    pub(crate) fn ghostty_render_state_get(
        state: RenderState,
        data: c_int,
        out: *mut c_void,
    ) -> GhosttyResult;
    pub(crate) fn ghostty_render_state_set(
        state: RenderState,
        option: c_int,
        value: *const c_void,
    ) -> GhosttyResult;

    pub(crate) fn ghostty_render_state_row_iterator_new(
        allocator: *const Allocator,
        iterator: *mut RowIterator,
    ) -> GhosttyResult;
    pub(crate) fn ghostty_render_state_row_iterator_free(iterator: RowIterator);
    pub(crate) fn ghostty_render_state_row_iterator_next(iterator: RowIterator) -> bool;
    pub(crate) fn ghostty_render_state_row_get(
        iterator: RowIterator,
        data: c_int,
        out: *mut c_void,
    ) -> GhosttyResult;
    pub(crate) fn ghostty_render_state_row_set(
        iterator: RowIterator,
        option: c_int,
        value: *const c_void,
    ) -> GhosttyResult;

    pub(crate) fn ghostty_render_state_row_cells_new(
        allocator: *const Allocator,
        cells: *mut RowCells,
    ) -> GhosttyResult;
    pub(crate) fn ghostty_render_state_row_cells_next(cells: RowCells) -> bool;
    pub(crate) fn ghostty_render_state_row_cells_get(
        cells: RowCells,
        data: c_int,
        out: *mut c_void,
    ) -> GhosttyResult;
    pub(crate) fn ghostty_render_state_row_cells_free(cells: RowCells);

    pub(crate) fn ghostty_cell_get(cell: Cell, data: c_int, out: *mut c_void) -> GhosttyResult;

    pub(crate) fn ghostty_key_encoder_new(
        allocator: *const Allocator,
        encoder: *mut KeyEncoder,
    ) -> GhosttyResult;
    pub(crate) fn ghostty_key_encoder_free(encoder: KeyEncoder);
    pub(crate) fn ghostty_key_encoder_set(
        encoder: KeyEncoder,
        option: c_int,
        value: *const c_void,
    ) -> GhosttyResult;
    pub(crate) fn ghostty_key_encoder_set_from_terminal(
        encoder: KeyEncoder,
        terminal: Terminal,
    ) -> GhosttyResult;
    pub(crate) fn ghostty_key_encoder_encode(
        encoder: KeyEncoder,
        event: KeyEvent,
        buf: *mut u8,
        buf_len: usize,
        out_written: *mut usize,
    ) -> GhosttyResult;
    pub(crate) fn ghostty_key_event_new(
        allocator: *const Allocator,
        event: *mut KeyEvent,
    ) -> GhosttyResult;
    pub(crate) fn ghostty_key_event_free(event: KeyEvent);
    pub(crate) fn ghostty_key_event_set_action(event: KeyEvent, action: c_int) -> GhosttyResult;
    pub(crate) fn ghostty_key_event_set_key(event: KeyEvent, key: c_int) -> GhosttyResult;
    pub(crate) fn ghostty_key_event_set_mods(event: KeyEvent, mods: u16) -> GhosttyResult;
    pub(crate) fn ghostty_key_event_set_utf8(event: KeyEvent, utf8: GhosttyString)
    -> GhosttyResult;
    pub(crate) fn ghostty_key_event_set_unshifted_codepoint(
        event: KeyEvent,
        codepoint: u32,
    ) -> GhosttyResult;

    pub(crate) fn ghostty_paste_encode(
        data: *mut u8,
        data_len: usize,
        bracketed: bool,
        buf: *mut u8,
        buf_len: usize,
        out_written: *mut usize,
    ) -> GhosttyResult;
}

#[cfg(test)]
mod tests {
    use std::mem::{offset_of, size_of};

    use super::*;

    /// Sizes and offsets printed by a C program compiled against the 1.0.2 headers.
    #[test]
    fn layouts_match_the_c_headers() {
        assert_eq!(size_of::<Style>(), 16);
        assert_eq!(size_of::<StyleColor>(), 4);
        assert_eq!(size_of::<ColorRgb>(), 3);
        assert_eq!(size_of::<Buffer>(), 24);
        assert_eq!(size_of::<GhosttyString>(), 16);
        assert_eq!(size_of::<RenderCursor>(), 24);
        assert_eq!(offset_of!(RenderCursor, visual_style), 20);
        assert_eq!(size_of::<RenderColors>(), 792);
        assert_eq!(offset_of!(RenderColors, palette), 18);
        assert_eq!(size_of::<ScrollViewport>(), 24);
        assert_eq!(offset_of!(ScrollViewport, value), 8);
        assert_eq!(size_of::<ModeConfig>(), 4);
    }
}

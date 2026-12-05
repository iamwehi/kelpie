package io.github.iamwehi.kelpie.ui.agent

import android.content.ClipData
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.gestures.detectDragGesturesAfterLongPress
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.gestures.detectVerticalDragGestures
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.text.input.InputTransformation
import androidx.compose.foundation.text.input.rememberTextFieldState
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.drawscope.DrawScope
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.input.key.Key
import androidx.compose.ui.input.key.KeyEvent
import androidx.compose.ui.input.key.KeyEventType
import androidx.compose.ui.input.key.isAltPressed
import androidx.compose.ui.input.key.isCtrlPressed
import androidx.compose.ui.input.key.isShiftPressed
import androidx.compose.ui.input.key.key
import androidx.compose.ui.input.key.onPreviewKeyEvent
import androidx.compose.ui.input.key.type
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.ClipEntry
import androidx.compose.ui.platform.LocalClipboard
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.drawText
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardCapitalization
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.rememberTextMeasurer
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import io.github.iamwehi.kelpie.R
import io.github.iamwehi.kelpie.core.CellWidthRecord
import io.github.iamwehi.kelpie.core.TerminalCellRecord
import io.github.iamwehi.kelpie.core.TerminalKey
import kotlinx.coroutines.launch
import kotlin.math.floor

// Cell style bits (kelpie-core `TerminalCellRecord.flags`).
private const val BOLD = 1 shl 0
private const val ITALIC = 1 shl 1
private const val FAINT = 1 shl 2
private const val INVERSE = 1 shl 4
private const val INVISIBLE = 1 shl 5
private const val STRIKETHROUGH = 1 shl 6
private const val UNDERLINE_SHIFT = 8
private const val UNDERLINE_MASK = 0x7 shl UNDERLINE_SHIFT

/** What the hidden text field holds, so a Backspace on "nothing" can still be seen. */
private const val SENTINEL = " "

/**
 * A pane's live terminal, drawn from [vm]'s grid in the default colors [foreground] on
 * [background]. Tap to type (the soft keyboard, or a hardware one); drag to scroll through history.
 */
@Composable
fun LiveTerminal(
    vm: LiveTerminalViewModel,
    fontSize: Float,
    foreground: Color,
    background: Color,
    modifier: Modifier = Modifier,
) {
    val measurer = rememberTextMeasurer(cacheSize = 1024)
    val density = LocalDensity.current
    val base = remember(fontSize) { TextStyle(fontFamily = FontFamily.Monospace, fontSize = fontSize.sp) }
    val cell = remember(base, density) { measurer.measure("M", base).size }
    val cellWidth = cell.width.toFloat().coerceAtLeast(1f)
    val cellHeight = cell.height.toFloat().coerceAtLeast(1f)
    var viewSize by remember { mutableStateOf(IntSize.Zero) }
    val focus = remember { FocusRequester() }
    val keyboard = LocalSoftwareKeyboardController.current

    LaunchedEffect(viewSize, cellWidth, cellHeight) {
        if (viewSize.width > 0 && viewSize.height > 0) {
            vm.layout(
                TerminalSize(
                    cols = floor(viewSize.width / cellWidth).toInt().coerceAtLeast(2),
                    rows = floor(viewSize.height / cellHeight).toInt().coerceAtLeast(1),
                    cellWidthPx = cell.width,
                    cellHeightPx = cell.height,
                ),
            )
        }
    }

    var selection by remember { mutableStateOf<GridSelection?>(null) }
    val clipboard = LocalClipboard.current
    val scope = rememberCoroutineScope()
    fun cellAt(offset: Offset): GridPos {
        val rows = vm.grid.size.coerceAtLeast(1)
        val cols = (vm.grid.maxOfOrNull { it.size } ?: 1).coerceAtLeast(1)
        return GridPos(
            col = (offset.x / cellWidth).toInt().coerceIn(0, cols - 1),
            row = (offset.y / cellHeight).toInt().coerceIn(0, rows - 1),
        )
    }

    Box(modifier.onSizeChanged { viewSize = it }) {
        TerminalInput(vm, focus)
        Canvas(
            Modifier
                .fillMaxSize()
                .pointerInput(Unit) {
                    detectTapGestures {
                        if (selection != null) {
                            selection = null
                        } else {
                            focus.requestFocus()
                            keyboard?.show()
                        }
                    }
                }
                .pointerInput(cellHeight) {
                    var pending = 0f
                    detectVerticalDragGestures(onDragEnd = { pending = 0f }) { _, dy ->
                        pending += dy
                        val rows = (pending / cellHeight).toInt()
                        if (rows != 0) {
                            pending -= rows * cellHeight
                            // Dragging down shows older lines.
                            vm.scroll(-rows)
                        }
                    }
                }
                // Last, so it sees a held finger's moves before scrolling does.
                .pointerInput(cellWidth, cellHeight) {
                    detectDragGesturesAfterLongPress(
                        onDragStart = { offset ->
                            val (start, end) = wordAt(vm.grid, cellAt(offset))
                            selection = GridSelection(start, end)
                        },
                        onDrag = { change, _ ->
                            change.consume()
                            selection = selection?.copy(focus = cellAt(change.position))
                        },
                    )
                },
        ) {
            vm.frame // redraw on every update
            drawGrid(vm, measurer, base, cellWidth, cellHeight, foreground, background)
            selection?.let { drawSelection(it, vm.grid, cellWidth, cellHeight, foreground) }
        }
        selection?.let { sel ->
            SelectionBar(
                onCopy = {
                    val text = selectedText(vm.grid, sel)
                    selection = null
                    scope.launch { clipboard.setClipEntry(ClipEntry(ClipData.newPlainText("terminal", text))) }
                },
                onCancel = { selection = null },
                // Away from the selected text.
                modifier = Modifier.align(
                    if (sel.start.row < vm.grid.size / 2) Alignment.BottomCenter else Alignment.TopCenter,
                ),
            )
        }
        when (val phase = vm.phase) {
            is TerminalPhase.Connecting -> if (phase.again) {
                Surface(
                    shape = MaterialTheme.shapes.extraLarge,
                    color = MaterialTheme.colorScheme.surfaceContainerHigh,
                    modifier = Modifier.align(Alignment.TopCenter).padding(12.dp),
                ) {
                    Text(
                        stringResource(R.string.terminal_reconnecting),
                        style = MaterialTheme.typography.labelLarge,
                        modifier = Modifier.padding(horizontal = 16.dp, vertical = 8.dp),
                    )
                }
            } else {
                Text(
                    stringResource(R.string.terminal_connecting),
                    color = foreground,
                    modifier = Modifier.align(Alignment.Center),
                )
            }
            is TerminalPhase.Ended -> EndedNotice(phase, vm::reconnect, Modifier.align(Alignment.Center))
            TerminalPhase.Open -> Unit
        }
        if (vm.scrolledBack) {
            TextButton(onClick = vm::scrollToBottom, modifier = Modifier.align(Alignment.BottomEnd).padding(8.dp)) {
                Text(stringResource(R.string.terminal_scrolled_back))
            }
        }
    }
}

/** A cell of the grid. */
private data class GridPos(val col: Int, val row: Int) : Comparable<GridPos> {
    override fun compareTo(other: GridPos) = compareValuesBy(this, other, GridPos::row, GridPos::col)
}

/** Selected cells, from where the press began ([anchor]) to where the finger is ([focus]). */
private data class GridSelection(val anchor: GridPos, val focus: GridPos) {
    val start get() = minOf(anchor, focus)
    val end get() = maxOf(anchor, focus)

    /** Columns selected on [row] (end inclusive), or null; a row in the middle is selected whole. */
    fun columns(row: Int, width: Int): IntRange? = when {
        row < start.row || row > end.row -> null
        else -> (if (row == start.row) start.col else 0)..(if (row == end.row) end.col else width - 1)
    }
}

/** The run of non-blank cells around [pos] (just [pos] on a blank). */
private fun wordAt(grid: Array<List<TerminalCellRecord>>, pos: GridPos): Pair<GridPos, GridPos> {
    val cells = grid.getOrNull(pos.row) ?: return pos to pos
    fun blank(col: Int) = cells.getOrNull(col)?.text.let { it.isNullOrBlank() } &&
        cells.getOrNull(col)?.width != CellWidthRecord.SPACER
    if (blank(pos.col)) return pos to pos
    var from = pos.col
    while (from > 0 && !blank(from - 1)) from--
    var to = pos.col
    while (to < cells.size - 1 && !blank(to + 1)) to++
    return GridPos(from, pos.row) to GridPos(to, pos.row)
}

/** The selected text: rows joined by newlines, trailing blanks dropped from each. */
private fun selectedText(grid: Array<List<TerminalCellRecord>>, selection: GridSelection): String =
    (selection.start.row..selection.end.row).joinToString("\n") { row ->
        val cells = grid.getOrNull(row).orEmpty()
        val columns = selection.columns(row, cells.size) ?: IntRange.EMPTY
        buildString {
            for (col in columns) {
                val cell = cells.getOrNull(col) ?: break
                if (cell.width == CellWidthRecord.SPACER) continue
                append(cell.text.ifEmpty { " " })
            }
        }.trimEnd()
    }

private fun DrawScope.drawSelection(
    selection: GridSelection,
    grid: Array<List<TerminalCellRecord>>,
    cellWidth: Float,
    cellHeight: Float,
    foreground: Color,
) {
    val tint = foreground.copy(alpha = 0.35f)
    for (row in selection.start.row..selection.end.row) {
        val width = grid.getOrNull(row)?.size ?: continue
        val columns = selection.columns(row, width) ?: continue
        drawRect(
            tint,
            Offset(columns.first * cellWidth, row * cellHeight),
            Size((columns.last - columns.first + 1) * cellWidth, cellHeight),
        )
    }
}

@Composable
private fun SelectionBar(onCopy: () -> Unit, onCancel: () -> Unit, modifier: Modifier) {
    Surface(
        shape = MaterialTheme.shapes.extraLarge,
        color = MaterialTheme.colorScheme.surfaceContainerHigh,
        shadowElevation = 2.dp,
        modifier = modifier.padding(12.dp),
    ) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            TextButton(onClick = onCopy, modifier = Modifier.padding(start = 4.dp)) {
                Text(stringResource(R.string.terminal_copy))
            }
            TextButton(onClick = onCancel, modifier = Modifier.padding(end = 4.dp)) {
                Text(stringResource(R.string.terminal_cancel_selection))
            }
        }
    }
}

@Composable
private fun EndedNotice(phase: TerminalPhase.Ended, onReconnect: () -> Unit, modifier: Modifier) {
    Surface(shape = MaterialTheme.shapes.large, color = MaterialTheme.colorScheme.surfaceContainerHigh, modifier = modifier.padding(24.dp)) {
        Column(Modifier.padding(20.dp), horizontalAlignment = Alignment.CenterHorizontally) {
            Text(
                when {
                    phase.error != null -> stringResource(R.string.terminal_failed, phase.error)
                    phase.exitCode != null -> stringResource(R.string.terminal_ended_code, phase.exitCode)
                    else -> stringResource(R.string.terminal_ended)
                },
                style = MaterialTheme.typography.bodyMedium,
            )
            Button(onClick = onReconnect, modifier = Modifier.padding(top = 12.dp)) {
                Text(stringResource(R.string.terminal_reconnect))
            }
        }
    }
}

/**
 * An invisible text field that takes the soft keyboard's text (sent as typed) and a hardware
 * keyboard's special keys and Ctrl/Alt combinations (encoded by kelpie-core). Every edit is sent
 * and undone as it is made, so the field always holds just [SENTINEL] and fast typing cannot be
 * applied to stale text.
 */
@Composable
private fun TerminalInput(vm: LiveTerminalViewModel, focus: FocusRequester) {
    val state = rememberTextFieldState(SENTINEL, TextRange(SENTINEL.length))
    val forward = remember(vm) {
        InputTransformation {
            val text = asCharSequence().toString()
            if (text.startsWith(SENTINEL)) {
                sendTyped(vm, text.removePrefix(SENTINEL))
            } else {
                // Backspace from a soft keyboard deletes the sentinel.
                repeat((SENTINEL.length - text.length).coerceAtLeast(1)) { vm.key(TerminalKey.Backspace) }
            }
            revertAllChanges()
        }
    }
    BasicTextField(
        state = state,
        inputTransformation = forward,
        keyboardOptions = KeyboardOptions(
            capitalization = KeyboardCapitalization.None,
            autoCorrectEnabled = false,
            // Keeps keyboards from composing words and suggesting replacements.
            keyboardType = KeyboardType.Password,
        ),
        modifier = Modifier
            .size(1.dp)
            .alpha(0f)
            .focusRequester(focus)
            .onPreviewKeyEvent { event -> hardwareKey(vm, event) },
    )
}

/** Sends typed text; a newline is the Enter key. */
private fun sendTyped(vm: LiveTerminalViewModel, text: String) {
    text.split('\n').forEachIndexed { i, part ->
        if (i > 0) vm.key(TerminalKey.Enter)
        if (part.isNotEmpty()) vm.type(part)
    }
}

/** Handles keys a text field would get wrong; plain printable keys are left to it. */
private fun hardwareKey(vm: LiveTerminalViewModel, event: KeyEvent): Boolean {
    if (event.type != KeyEventType.KeyDown) return false
    val named = when (event.key) {
        Key.Enter, Key.NumPadEnter -> TerminalKey.Enter
        Key.Tab -> TerminalKey.Tab
        Key.Backspace -> TerminalKey.Backspace
        Key.Escape -> TerminalKey.Escape
        Key.DirectionUp -> TerminalKey.Up
        Key.DirectionDown -> TerminalKey.Down
        Key.DirectionLeft -> TerminalKey.Left
        Key.DirectionRight -> TerminalKey.Right
        Key.MoveHome -> TerminalKey.Home
        Key.MoveEnd -> TerminalKey.End
        Key.PageUp -> TerminalKey.PageUp
        Key.PageDown -> TerminalKey.PageDown
        Key.Insert -> TerminalKey.Insert
        Key.Delete -> TerminalKey.Delete
        Key.F1 -> TerminalKey.Function(1u)
        Key.F2 -> TerminalKey.Function(2u)
        Key.F3 -> TerminalKey.Function(3u)
        Key.F4 -> TerminalKey.Function(4u)
        Key.F5 -> TerminalKey.Function(5u)
        Key.F6 -> TerminalKey.Function(6u)
        Key.F7 -> TerminalKey.Function(7u)
        Key.F8 -> TerminalKey.Function(8u)
        Key.F9 -> TerminalKey.Function(9u)
        Key.F10 -> TerminalKey.Function(10u)
        Key.F11 -> TerminalKey.Function(11u)
        Key.F12 -> TerminalKey.Function(12u)
        else -> null
    }
    if (named != null) {
        vm.key(named, shift = event.isShiftPressed, ctrl = event.isCtrlPressed, alt = event.isAltPressed)
        return true
    }
    if (event.isCtrlPressed || event.isAltPressed) {
        // The character the key types without modifiers (Ctrl hides it from utf16CodePoint).
        val char = event.nativeKeyEvent.getUnicodeChar(if (event.isShiftPressed) android.view.KeyEvent.META_SHIFT_ON else 0)
        if (char > 0) {
            vm.key(
                TerminalKey.Character(String(Character.toChars(char))),
                shift = event.isShiftPressed,
                ctrl = event.isCtrlPressed,
                alt = event.isAltPressed,
            )
            return true
        }
    }
    return false
}

private fun argb(rgb: Int): Color = Color(0xFF000000.toInt() or rgb)

private fun DrawScope.drawGrid(
    vm: LiveTerminalViewModel,
    measurer: androidx.compose.ui.text.TextMeasurer,
    base: TextStyle,
    cellWidth: Float,
    cellHeight: Float,
    foreground: Color,
    background: Color,
) {
    val grid = vm.grid
    for (y in grid.indices) {
        val cells = grid[y]
        val top = y * cellHeight
        // Backgrounds: runs of one color.
        var x = 0
        while (x < cells.size) {
            val color = cellBackground(cells[x], foreground)
            var end = x + 1
            while (end < cells.size && cellBackground(cells[end], foreground) == color) end++
            if (color != null) {
                drawRect(color, Offset(x * cellWidth, top), Size((end - x) * cellWidth, cellHeight))
            }
            x = end
        }
        // Text: ASCII runs of one style together; anything else one cell at a time, so glyphs from
        // fallback fonts (box drawing, CJK, emoji) stay on the grid.
        x = 0
        val run = StringBuilder()
        while (x < cells.size) {
            val first = cells[x]
            if (first.width == CellWidthRecord.SPACER || first.text.isEmpty() || first.flags.toInt() and INVISIBLE != 0) {
                x++
                continue
            }
            if (!isAscii(first.text) || first.width == CellWidthRecord.WIDE) {
                drawCellText(measurer, first.text, styleOf(first, base, foreground, background), x * cellWidth, top)
                x++
                continue
            }
            run.setLength(0)
            var end = x
            while (end < cells.size) {
                val c = cells[end]
                val sameStyle = c.fg == first.fg && c.bg == first.bg && c.flags == first.flags
                val plain = c.width == CellWidthRecord.NARROW && (c.text.isEmpty() || isAscii(c.text))
                if (!sameStyle || !plain) break
                run.append(c.text.ifEmpty { " " })
                end++
            }
            drawCellText(measurer, run.toString().trimEnd(), styleOf(first, base, foreground, background), x * cellWidth, top)
            x = end
        }
    }
    drawCursor(vm.cursor, cellWidth, cellHeight, foreground)
}

private fun isAscii(text: String) = text.length == 1 && text[0].code in 0x20..0x7e

private fun DrawScope.drawCellText(
    measurer: androidx.compose.ui.text.TextMeasurer,
    text: String,
    style: TextStyle,
    left: Float,
    top: Float,
) {
    if (text.isEmpty()) return
    val layout = measurer.measure(text, style, softWrap = false, maxLines = 1)
    drawText(layout, topLeft = Offset(left, top))
}

/** A cell's own background (after inverse), or null for the terminal's. */
private fun cellBackground(cell: TerminalCellRecord, foreground: Color): Color? =
    if (cell.flags.toInt() and INVERSE != 0) {
        cell.fg?.let { argb(it.toInt()) } ?: foreground
    } else {
        cell.bg?.let { argb(it.toInt()) }
    }

private fun styleOf(cell: TerminalCellRecord, base: TextStyle, foreground: Color, background: Color): TextStyle {
    val flags = cell.flags.toInt()
    var color = if (flags and INVERSE != 0) {
        cell.bg?.let { argb(it.toInt()) } ?: background
    } else {
        cell.fg?.let { argb(it.toInt()) } ?: foreground
    }
    if (flags and FAINT != 0) color = color.copy(alpha = 0.6f)
    val decorations = buildList {
        if ((flags and UNDERLINE_MASK) shr UNDERLINE_SHIFT != 0) add(TextDecoration.Underline)
        if (flags and STRIKETHROUGH != 0) add(TextDecoration.LineThrough)
    }
    return base.copy(
        color = color,
        fontWeight = if (flags and BOLD != 0) FontWeight.Bold else null,
        fontStyle = if (flags and ITALIC != 0) FontStyle.Italic else null,
        textDecoration = if (decorations.isEmpty()) null else TextDecoration.combine(decorations),
    )
}

private fun DrawScope.drawCursor(cursor: TerminalCursor, cellWidth: Float, cellHeight: Float, foreground: Color) {
    val x = cursor.x ?: return
    val y = cursor.y ?: return
    if (!cursor.visible) return
    val color = cursor.color?.let(::argb) ?: foreground
    val left = x * cellWidth
    val top = y * cellHeight
    val thin = 2.dp.toPx()
    when (cursor.style) {
        0 -> drawRect(color, Offset(left, top), Size(thin, cellHeight))
        2 -> drawRect(color, Offset(left, top + cellHeight - thin), Size(cellWidth, thin))
        3 -> drawRect(color, Offset(left, top), Size(cellWidth, cellHeight), style = Stroke(thin / 2))
        else -> drawRect(color.copy(alpha = 0.55f), Offset(left, top), Size(cellWidth, cellHeight))
    }
}

/** Keys a phone keyboard lacks, for the live terminal. Ctrl applies to the next key typed. */
@Composable
fun TerminalKeyBar(vm: LiveTerminalViewModel) {
    val clipboard = LocalClipboard.current
    var pasting by remember { mutableStateOf(false) }
    LaunchedEffect(pasting) {
        if (pasting) {
            val text = clipboard.getClipEntry()?.clipData?.takeIf { it.itemCount > 0 }?.getItemAt(0)?.text
            if (!text.isNullOrEmpty()) vm.paste(text.toString())
            pasting = false
        }
    }
    val scheme = MaterialTheme.colorScheme
    Surface(color = scheme.surfaceContainer, modifier = Modifier.fillMaxWidth()) {
        Row(
            Modifier.horizontalScroll(rememberScrollState()).padding(horizontal = 12.dp, vertical = 6.dp),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            BarKey("esc") { vm.key(TerminalKey.Escape) }
            BarKey("tab") { vm.key(TerminalKey.Tab) }
            BarKey("ctrl", latched = vm.ctrlLatched) { vm.toggleCtrl() }
            BarKey("↑") { vm.key(TerminalKey.Up) }
            BarKey("↓") { vm.key(TerminalKey.Down) }
            BarKey("←") { vm.key(TerminalKey.Left) }
            BarKey("→") { vm.key(TerminalKey.Right) }
            listOf("/", "-", "|", "~").forEach { char -> BarKey(char) { vm.type(char) } }
            BarKey("paste") { pasting = true }
        }
    }
}

@Composable
private fun BarKey(label: String, latched: Boolean = false, onClick: () -> Unit) {
    val scheme = MaterialTheme.colorScheme
    Surface(
        onClick = onClick,
        shape = MaterialTheme.shapes.small,
        color = if (latched) scheme.primaryContainer else scheme.surfaceContainerHighest,
        contentColor = if (latched) scheme.onPrimaryContainer else scheme.onSurface,
        border = BorderStroke(1.dp, scheme.outlineVariant),
    ) {
        Text(
            label,
            fontFamily = FontFamily.Monospace,
            style = MaterialTheme.typography.labelLarge,
            modifier = Modifier.padding(horizontal = 14.dp, vertical = 9.dp),
        )
    }
}

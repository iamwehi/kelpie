package io.github.iamwehi.kelpie.ui.agent

import androidx.compose.foundation.border
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.layout.Layout
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.LinkAnnotation
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextLinkStyles
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.unit.Constraints
import androidx.compose.ui.unit.dp
import io.github.iamwehi.kelpie.ui.theme.Mono

/** A block of the Markdown agents write. Inline markup stays in the text, see [inlineMarkdown]. */
sealed interface MdBlock {
    data class Paragraph(val text: String) : MdBlock
    data class Heading(val level: Int, val text: String) : MdBlock

    /** A fenced code block, or pipe-led lines that are not a table (shown as written). */
    data class Code(val text: String) : MdBlock

    /** A table. [aligns] and every row have one entry per [header] cell; cells hold inline markup. */
    data class Table(val header: List<String>, val aligns: List<MdAlign>, val rows: List<List<String>>) : MdBlock

    /** A list item; [marker] is `•`, its number, or `☐`/`☑` for a task; [depth] its nesting. */
    data class Item(val depth: Int, val marker: String, val text: String) : MdBlock
    data class Quote(val text: String) : MdBlock
    data object Rule : MdBlock
}

/** How a table column lines up its cells. */
enum class MdAlign { Start, Center, End }

private val HEADING = Regex("^(#{1,6})\\s+(.*)$")
private val BULLET = Regex("^(\\s*)[-*+]\\s+(.*)$")
private val NUMBERED = Regex("^(\\s*)(\\d{1,9})[.)]\\s+(.*)$")
private val RULE = Regex("^\\s*([-*_])(\\s*\\1){2,}\\s*$")
private val FENCE = Regex("^\\s*(```|~~~)")
private val TASK = Regex("^\\[([ xX])]\\s+(.*)$")
private val DELIMITER = Regex("^:?-+:?$")

/**
 * Splits [source] into blocks. This covers what agents write (paragraphs, headings, lists, fenced
 * code, tables, quotes, rules), not all of Markdown; anything else stays a paragraph.
 */
fun parseMarkdown(source: String): List<MdBlock> {
    val blocks = mutableListOf<MdBlock>()
    val paragraph = mutableListOf<String>()
    fun flush() {
        if (paragraph.isNotEmpty()) {
            blocks += MdBlock.Paragraph(paragraph.joinToString("\n"))
            paragraph.clear()
        }
    }
    val lines = source.lines()
    var i = 0
    while (i < lines.size) {
        val line = lines[i]
        val fence = FENCE.find(line)?.groupValues?.get(1)
        when {
            fence != null -> {
                flush()
                val code = mutableListOf<String>()
                i++
                // An unclosed fence (the answer is still being written) runs to the end.
                while (i < lines.size && !lines[i].trimStart().startsWith(fence)) code += lines[i++]
                blocks += MdBlock.Code(code.joinToString("\n"))
            }
            line.isBlank() -> flush()
            line.trimStart().startsWith("|") -> {
                flush()
                val table = mutableListOf(line.trim())
                while (i + 1 < lines.size && lines[i + 1].trimStart().startsWith("|")) table += lines[++i].trim()
                blocks += parseTable(table) ?: MdBlock.Code(table.joinToString("\n"))
            }
            RULE.matches(line) -> {
                flush()
                blocks += MdBlock.Rule
            }
            HEADING.matches(line) -> {
                flush()
                val (hashes, text) = HEADING.find(line)!!.destructured
                blocks += MdBlock.Heading(hashes.length, text.trimEnd('#', ' '))
            }
            BULLET.matches(line) -> {
                flush()
                val (indent, text) = BULLET.find(line)!!.destructured
                val task = TASK.find(text)
                blocks += if (task == null) {
                    MdBlock.Item(indent.length / 2, "•", text)
                } else {
                    MdBlock.Item(indent.length / 2, if (task.groupValues[1] == " ") "☐" else "☑", task.groupValues[2])
                }
            }
            NUMBERED.matches(line) -> {
                flush()
                val (indent, number, text) = NUMBERED.find(line)!!.destructured
                blocks += MdBlock.Item(indent.length / 2, "$number.", text)
            }
            line.trimStart().startsWith(">") -> {
                flush()
                val quote = mutableListOf(line.trimStart().removePrefix(">").trim())
                while (i + 1 < lines.size && lines[i + 1].trimStart().startsWith(">")) {
                    quote += lines[++i].trimStart().removePrefix(">").trim()
                }
                blocks += MdBlock.Quote(quote.joinToString("\n"))
            }
            // A line continuing a list item.
            paragraph.isEmpty() && blocks.lastOrNull() is MdBlock.Item && line.startsWith(" ") -> {
                val item = blocks.removeAt(blocks.lastIndex) as MdBlock.Item
                blocks += item.copy(text = item.text + " " + line.trim())
            }
            else -> paragraph += line.trim()
        }
        i++
    }
    flush()
    return blocks
}

/** The table [lines] spell: a header row, a delimiter row with as many cells, then the body. */
private fun parseTable(lines: List<String>): MdBlock.Table? {
    if (lines.size < 2) return null
    val header = tableCells(lines[0])
    val delimiter = tableCells(lines[1])
    if (header.isEmpty() || delimiter.size != header.size || !delimiter.all(DELIMITER::matches)) return null
    val aligns = delimiter.map {
        when {
            it.endsWith(":") && it.startsWith(":") -> MdAlign.Center
            it.endsWith(":") -> MdAlign.End
            else -> MdAlign.Start
        }
    }
    // Short rows are padded and long ones cut, as GitHub does.
    val rows = lines.drop(2).map { line -> tableCells(line).let { cells -> List(header.size) { cells.getOrElse(it) { "" } } } }
    return MdBlock.Table(header, aligns, rows)
}

/** The cells of one table row. `\|` is a literal pipe; the outer pipes are optional. */
private fun tableCells(line: String): List<String> {
    val row = line.trim().removePrefix("|")
    val cells = mutableListOf<String>()
    val cell = StringBuilder()
    var i = 0
    while (i < row.length) {
        val c = row[i]
        when {
            c == '\\' && i + 1 < row.length && row[i + 1] == '|' -> {
                cell.append('|')
                i++
            }
            c == '|' -> {
                cells += cell.toString().trim()
                cell.clear()
            }
            else -> cell.append(c)
        }
        i++
    }
    if (cell.isNotBlank()) cells += cell.toString().trim()
    return cells
}

/**
 * Inline markup of [text]: `code`, **bold**, *italic*, ~~struck~~, [links](url), bare and
 * <bracketed> web addresses, and backslash escapes.
 * Underscores are left alone, as agents mostly write them in identifiers.
 */
fun inlineMarkdown(text: String, code: SpanStyle, link: SpanStyle): AnnotatedString = buildAnnotatedString {
    var bold = false
    var italic = false
    var struck = false
    var i = 0
    while (i < text.length) {
        val c = text[i]
        when {
            c == '\\' && i + 1 < text.length && text[i + 1] in "\\`*_[]()#~<" -> {
                append(text[i + 1])
                i += 2
            }
            c == '`' -> {
                val end = text.indexOf('`', i + 1)
                if (end < 0) {
                    append(c)
                    i++
                } else {
                    pushStyle(code)
                    append(text, i + 1, end)
                    pop()
                    i = end + 1
                }
            }
            text.startsWith("**", i) && (bold || text.indexOf("**", i + 2) > i + 2) -> {
                if (bold) pop() else pushStyle(SpanStyle(fontWeight = FontWeight.Bold))
                bold = !bold
                i += 2
            }
            c == '*' && italic && !text[i - 1].isWhitespace() -> {
                pop()
                italic = false
                i++
            }
            // Bold opened inside italic would close in the wrong order: not while bold.
            c == '*' && !italic && !bold && opensItalic(text, i) -> {
                pushStyle(SpanStyle(fontStyle = FontStyle.Italic))
                italic = true
                i++
            }
            text.startsWith("~~", i) && (struck || text.indexOf("~~", i + 2) > i + 2) -> {
                if (struck) pop() else pushStyle(SpanStyle(textDecoration = TextDecoration.LineThrough))
                struck = !struck
                i += 2
            }
            c == '<' && bareUrlEnd(text, i + 1).let { it > 0 && text.getOrNull(it) == '>' } -> {
                val end = text.indexOf('>', i)
                pushLink(LinkAnnotation.Url(text.substring(i + 1, end), TextLinkStyles(link)))
                append(text, i + 1, end)
                pop()
                i = end + 1
            }
            c == 'h' && (i == 0 || !text[i - 1].isLetterOrDigit()) && bareUrlEnd(text, i) > 0 -> {
                val end = bareUrlEnd(text, i)
                pushLink(LinkAnnotation.Url(text.substring(i, end), TextLinkStyles(link)))
                append(text, i, end)
                pop()
                i = end
            }
            c == '[' -> {
                val close = text.indexOf("](", i + 1)
                val end = if (close < 0) -1 else text.indexOf(')', close + 2)
                val url = if (end < 0) "" else text.substring(close + 2, end)
                if (url.startsWith("http://") || url.startsWith("https://")) {
                    pushLink(LinkAnnotation.Url(url, TextLinkStyles(link)))
                    append(text, i + 1, close)
                    pop()
                    i = end + 1
                } else {
                    append(c)
                    i++
                }
            }
            else -> {
                append(c)
                i++
            }
        }
    }
}

/**
 * Where the web address starting at [at] ends, or -1 when none starts there. Punctuation that
 * ends the sentence, or closes markup or a bracket around the address, is not part of it.
 */
private fun bareUrlEnd(text: String, at: Int): Int {
    val scheme = when {
        text.startsWith("https://", at) -> 8
        text.startsWith("http://", at) -> 7
        else -> return -1
    }
    var end = at + scheme
    while (end < text.length && !text[end].isWhitespace() && text[end] !in "<>`\"") end++
    while (end > at + scheme) {
        val last = text[end - 1]
        val url = text.subSequence(at, end)
        when {
            last in ".,;:!?'*~" -> end--
            last == ')' && url.count { it == ')' } > url.count { it == '(' } -> end--
            last == ']' && url.count { it == ']' } > url.count { it == '[' } -> end--
            else -> break
        }
    }
    return if (end > at + scheme) end else -1
}

/** A `*` at [at] starts italics when text follows it directly and another `*` ends it on a word. */
private fun opensItalic(text: String, at: Int): Boolean {
    if (at + 1 >= text.length || text[at + 1].isWhitespace() || text[at + 1] == '*') return false
    var end = text.indexOf('*', at + 2)
    while (end >= 0) {
        if (!text[end - 1].isWhitespace() && !text.startsWith("**", end)) return true
        end = text.indexOf('*', end + 2)
    }
    return false
}

/** [text] rendered as Markdown, in the current text style and content color. */
@Composable
fun MarkdownText(text: String, modifier: Modifier = Modifier) {
    val scheme = MaterialTheme.colorScheme
    val type = MaterialTheme.typography
    val blocks = remember(text) { parseMarkdown(text) }
    val code = SpanStyle(fontFamily = Mono, background = scheme.surfaceContainerHighest)
    val link = SpanStyle(color = scheme.primary, textDecoration = TextDecoration.Underline)
    @Composable
    fun inline(source: String) = remember(source, code, link) { inlineMarkdown(source, code, link) }
    Column(modifier, verticalArrangement = Arrangement.spacedBy(8.dp)) {
        blocks.forEach { block ->
            when (block) {
                is MdBlock.Paragraph -> Text(inline(block.text), style = type.bodyLarge)
                is MdBlock.Heading -> Text(
                    inline(block.text),
                    style = if (block.level <= 2) type.titleMedium else type.titleSmall,
                    fontWeight = FontWeight.Bold,
                    modifier = Modifier.padding(top = 4.dp),
                )
                is MdBlock.Code -> CodeBox(block.text)
                is MdBlock.Table -> TableBox(block) { inline(it) }
                is MdBlock.Item -> Row(Modifier.padding(start = (8 + 16 * block.depth).dp)) {
                    Text(block.marker, style = type.bodyLarge, color = scheme.onSurfaceVariant, modifier = Modifier.padding(end = 8.dp))
                    Text(inline(block.text), style = type.bodyLarge)
                }
                is MdBlock.Quote -> Text(
                    inline(block.text),
                    style = type.bodyLarge,
                    fontStyle = FontStyle.Italic,
                    color = scheme.onSurfaceVariant,
                    modifier = Modifier.padding(start = 12.dp),
                )
                MdBlock.Rule -> HorizontalDivider()
            }
        }
    }
}

/**
 * [table] as a grid: columns as wide as their widest cell (up to a limit, then the cell wraps),
 * scrolling sideways when the table is wider than the screen.
 */
@Composable
private fun TableBox(table: MdBlock.Table, inline: @Composable (String) -> AnnotatedString) {
    val scheme = MaterialTheme.colorScheme
    val shape = MaterialTheme.shapes.small
    val columns = table.header.size
    var rowHeights by remember { mutableStateOf(emptyList<Int>()) }
    Layout(
        content = {
            (listOf(table.header) + table.rows).forEachIndexed { row, cells ->
                cells.forEachIndexed { column, cell ->
                    Text(
                        inline(cell),
                        style = MaterialTheme.typography.bodyMedium,
                        fontWeight = if (row == 0) FontWeight.Bold else null,
                        textAlign = when (table.aligns[column]) {
                            MdAlign.Start -> TextAlign.Start
                            MdAlign.Center -> TextAlign.Center
                            MdAlign.End -> TextAlign.End
                        },
                        modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp),
                    )
                }
            }
        },
        modifier = Modifier
            .horizontalScroll(rememberScrollState())
            .clip(shape)
            .border(1.dp, scheme.outlineVariant, shape)
            .drawBehind {
                val header = rowHeights.firstOrNull() ?: return@drawBehind
                drawRect(scheme.surfaceContainerHighest, size = Size(size.width, header.toFloat()))
                var y = 0f
                rowHeights.dropLast(1).forEach {
                    y += it
                    drawLine(scheme.outlineVariant, Offset(0f, y), Offset(size.width, y), 1.dp.toPx())
                }
            },
    ) { measurables, _ ->
        val widest = 240.dp.roundToPx()
        val widths = IntArray(columns) { column ->
            measurables.filterIndexed { i, _ -> i % columns == column }
                .maxOf { it.maxIntrinsicWidth(Constraints.Infinity) }
                .coerceAtMost(widest)
        }
        val placeables = measurables.mapIndexed { i, cell -> cell.measure(Constraints.fixedWidth(widths[i % columns])) }
        val heights = placeables.chunked(columns).map { row -> row.maxOf { it.height } }
        rowHeights = heights
        layout(widths.sum(), heights.sum()) {
            var y = 0
            placeables.chunked(columns).forEachIndexed { row, cells ->
                var x = 0
                cells.forEachIndexed { column, cell ->
                    cell.place(x, y)
                    x += widths[column]
                }
                y += heights[row]
            }
        }
    }
}

/** Monospace text on a tinted box, scrolling sideways instead of wrapping. */
@Composable
fun CodeBox(text: String, modifier: Modifier = Modifier, color: Color = MaterialTheme.colorScheme.surfaceContainerHighest) {
    Surface(color = color, shape = MaterialTheme.shapes.small, modifier = modifier.fillMaxWidth()) {
        Text(
            text,
            fontFamily = Mono,
            style = MaterialTheme.typography.bodySmall,
            softWrap = false,
            modifier = Modifier.horizontalScroll(rememberScrollState()).padding(10.dp),
        )
    }
}

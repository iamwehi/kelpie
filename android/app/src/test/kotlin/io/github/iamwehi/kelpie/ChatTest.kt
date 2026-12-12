package io.github.iamwehi.kelpie

import androidx.compose.ui.text.LinkAnnotation
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextDecoration
import io.github.iamwehi.kelpie.core.TranscriptItemRecord
import io.github.iamwehi.kelpie.ui.agent.ChatItem
import io.github.iamwehi.kelpie.ui.agent.MdAlign
import io.github.iamwehi.kelpie.ui.agent.MdBlock
import io.github.iamwehi.kelpie.ui.agent.PromptOption
import io.github.iamwehi.kelpie.ui.agent.inlineMarkdown
import io.github.iamwehi.kelpie.ui.agent.mergeTranscript
import io.github.iamwehi.kelpie.ui.agent.parseMarkdown
import io.github.iamwehi.kelpie.ui.agent.readPrompt
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class ChatTest {
    @Test
    fun toolResultsJoinTheirCallsAndResetReplaces() {
        val first = mergeTranscript(
            emptyList(),
            listOf(
                TranscriptItemRecord.User("0:0", "hi"),
                TranscriptItemRecord.ToolCall("1:0", "t1", "Bash", "ls", "{}"),
                TranscriptItemRecord.ToolResult("2:0", "gone", "orphan", false),
            ),
            reset = true,
        )
        assertEquals(listOf(ChatItem.User("0:0", "hi"), ChatItem.Tool("1:0", "t1", "Bash", "ls", "{}")), first)

        val next = mergeTranscript(
            first,
            listOf(TranscriptItemRecord.ToolResult("2:0", "t1", "boom", true), TranscriptItemRecord.Assistant("3:0", "Done")),
            reset = false,
        )
        assertEquals(ChatItem.Tool("1:0", "t1", "Bash", "ls", "{}", result = "boom", failed = true), next[1])
        assertEquals(3, next.size)

        assertEquals(
            listOf(ChatItem.User("9:0", "new")),
            mergeTranscript(next, listOf(TranscriptItemRecord.User("9:0", "new")), reset = true),
        )
    }

    @Test
    fun itemsSentAgainReplaceTheOnesHeld() {
        val first = mergeTranscript(
            emptyList(),
            listOf(
                TranscriptItemRecord.Assistant("m:1", "Look"),
                TranscriptItemRecord.ToolCall("m:2", "c1", "shell", "ls", null),
                TranscriptItemRecord.ToolResult("m:2:result", "c1", "a", false),
            ),
            reset = true,
        )
        val next = mergeTranscript(
            first,
            listOf(
                TranscriptItemRecord.Assistant("m:1", "Looking."),
                TranscriptItemRecord.ToolCall("m:2", "c1", "shell", "ls -la", null),
                TranscriptItemRecord.User("u:2", "thanks"),
            ),
            reset = false,
        )
        assertEquals(
            listOf(
                ChatItem.Assistant("m:1", "Looking."),
                ChatItem.Tool("m:2", "c1", "shell", "ls -la", null, result = "a"),
                ChatItem.User("u:2", "thanks"),
            ),
            next,
        )
    }

    @Test
    fun markdownBlocks() {
        val blocks = parseMarkdown(
            """
            ## Plan
            First line
            second line.

            - one
              continued
              - nested
            2. two
            ```kotlin
            val x = 1 # not a heading
            ```
            | a | b |
            |---|---|
            > quoted
            ---
            ```
            unclosed
            """.trimIndent(),
        )
        assertEquals(
            listOf(
                MdBlock.Heading(2, "Plan"),
                MdBlock.Paragraph("First line\nsecond line."),
                MdBlock.Item(0, "•", "one continued"),
                MdBlock.Item(1, "•", "nested"),
                MdBlock.Item(0, "2.", "two"),
                MdBlock.Code("val x = 1 # not a heading"),
                MdBlock.Table(listOf("a", "b"), listOf(MdAlign.Start, MdAlign.Start), emptyList()),
                MdBlock.Quote("quoted"),
                MdBlock.Rule,
                MdBlock.Code("unclosed"),
            ),
            blocks,
        )
    }

    @Test
    fun markdownTables() {
        val blocks = parseMarkdown(
            """
            | Name | Size | Note |
            |:-----|-----:|:----:|
            | `a\|b` | 12 | **ok** |
            | short |
            | long | 1 | 2 | 3 |
            | open | 7

            | not | a table |
            | no | delimiter |

            | header only |
            """.trimIndent(),
        )
        assertEquals(
            listOf(
                MdBlock.Table(
                    listOf("Name", "Size", "Note"),
                    listOf(MdAlign.Start, MdAlign.End, MdAlign.Center),
                    listOf(
                        listOf("`a|b`", "12", "**ok**"),
                        listOf("short", "", ""),
                        listOf("long", "1", "2"),
                        listOf("open", "7", ""),
                    ),
                ),
                MdBlock.Code("| not | a table |\n| no | delimiter |"),
                MdBlock.Code("| header only |"),
            ),
            blocks,
        )
    }

    @Test
    fun taskListsAndStruckText() {
        assertEquals(
            listOf(
                MdBlock.Item(0, "☐", "open"),
                MdBlock.Item(1, "☑", "done"),
                MdBlock.Item(0, "☑", "also done"),
                MdBlock.Item(0, "•", "[link](https://x.y) is no task"),
                MdBlock.Item(0, "•", "[x]"),
            ),
            parseMarkdown("- [ ] open\n  - [x] done\n* [X] also done\n- [link](https://x.y) is no task\n- [x]"),
        )
        val text = inlineMarkdown("was ~~old **way**~~ new, ~~open and a\\~b ~ c", SpanStyle(), SpanStyle())
        assertEquals("was old way new, ~~open and a~b ~ c", text.text)
        assertEquals(
            listOf("old way"),
            text.spanStyles.filter { it.item.textDecoration == TextDecoration.LineThrough }.map { text.text.substring(it.start, it.end) },
        )
    }

    @Test
    fun bareWebAddressesAreLinks() {
        fun links(source: String) = inlineMarkdown(source, SpanStyle(), SpanStyle()).let { text ->
            text.text to text.getLinkAnnotations(0, text.length).map { (it.item as LinkAnnotation.Url).url }
        }
        assertEquals(
            "See https://a.b/c?d=1#e, (http://f.g/h_(i)) and https://j.k." to
                listOf("https://a.b/c?d=1#e", "http://f.g/h_(i)", "https://j.k"),
            links("See https://a.b/c?d=1#e, (http://f.g/h_(i)) and **https://j.k**."),
        )
        assertEquals("at https://a.b/c. Then" to listOf("https://a.b/c"), links("at <https://a.b/c>. Then"))
        // A link written out keeps its own text and address; code is not searched.
        assertEquals("https://a.b https://c.d" to listOf("https://e.f"), links("[https://a.b](https://e.f) `https://c.d`"))
        // Not an address: no host, or the scheme is the tail of a word.
        assertEquals("https:// xhttps://a.b a < b > c" to emptyList<String>(), links("https:// xhttps://a.b a < b > c"))
    }

    @Test
    fun inlineMarkup() {
        val code = SpanStyle(fontFamily = FontFamily.Monospace)
        val text = inlineMarkdown(
            "Use `a*b` and **bold** then *it* but 2 * 3 * 4, snake_case, \\*kept\\* and [docs](https://x.y) [no](file.md)",
            code,
            SpanStyle(),
        )
        assertEquals("Use a*b and bold then it but 2 * 3 * 4, snake_case, *kept* and docs [no](file.md)", text.text)
        fun styled(of: (SpanStyle) -> Boolean) = text.spanStyles.filter { of(it.item) }.map { text.text.substring(it.start, it.end) }
        assertEquals(listOf("a*b"), styled { it.fontFamily == FontFamily.Monospace })
        assertEquals(listOf("bold"), styled { it.fontWeight == FontWeight.Bold })
        assertEquals(listOf("it"), styled { it.fontStyle == FontStyle.Italic })
        assertEquals(listOf("docs"), text.getLinkAnnotations(0, text.length).map { text.text.substring(it.start, it.end) })
        // Unclosed markers stay as written.
        assertEquals("**open and `tick", inlineMarkdown("**open and `tick", code, SpanStyle()).text)
    }

    @Test
    fun promptOptionsAreReadFromTheEndOfTheScreen() {
        val permission = readPrompt(
            """
            1. an earlier list
            2. in the answer

            ╭──────────────────────────────────────╮
            │ Bash command                         │
            │   rm -rf build                       │
            │ Do you want to proceed?              │
            │ ❯ 1. Yes                             │
            │   2. Yes, and don't ask again        │
            │   3. No, and tell Claude what to do  │
            ╰──────────────────────────────────────╯
            """.trimIndent(),
        )
        assertEquals(
            listOf(PromptOption("1", "Yes"), PromptOption("2", "Yes, and don't ask again"), PromptOption("3", "No, and tell Claude what to do")),
            permission.options,
        )
        assertTrue(permission.text.endsWith("│ Do you want to proceed?              │"))

        val question = readPrompt("Which database?\n\n❯ 1. Postgres\n     Reliable\n  2. SQLite\n     Small\n  3. Type something.\n\nEnter to select")
        assertEquals(listOf("Postgres", "SQLite", "Type something."), question.options.map { it.label })
        assertEquals("Which database?", question.text)

        // No list counting up from 1 at the end: nothing to tap, the text is kept.
        for (screen in listOf("Proceed? (y/n)", "3. three\n4. four", "1. only one", "1. a\n3. c", "")) {
            val prompt = readPrompt(screen)
            assertEquals(screen, emptyList<PromptOption>(), prompt.options)
            assertEquals(screen, prompt.text)
        }
    }
}

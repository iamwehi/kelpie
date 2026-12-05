package io.github.iamwehi.kelpie.ui.agent

/** A choice an agent offers on its screen: [key] is the key that picks it. */
data class PromptOption(val key: String, val label: String)

/** What a blocked agent shows: the lines around its question, and the choices found in them. */
data class Prompt(val text: String, val options: List<PromptOption>)

// "❯ 1. Yes", "  2. Yes, and don't ask again", "│ 3) No │": an optional box edge and cursor, a number, a label.
private val OPTION = Regex("^[\\s│|]*(?:[❯>›▶→●◉○*]\\s*)?(\\d{1,2})[.)]\\s+(\\S.*?)[\\s│|]*$")
private const val PROMPT_LINES = 30

/**
 * Reads the question a blocked agent asks from its visible [screen]: the last lines, and the
 * numbered choices at their end (1, 2, ... in order), which agents let the user pick by typing
 * the number. This is the one place the terminal's text is interpreted, so it stays cautious:
 * without at least two choices counting up from 1 there are no options, and the text and the
 * quick keys are what is left.
 */
fun readPrompt(screen: String): Prompt {
    val lines = screen.lines().map { it.trimEnd() }.dropLastWhile { it.isBlank() }.takeLast(PROMPT_LINES)
    val found = ArrayDeque<PromptOption>()
    var first = -1
    for (i in lines.indices.reversed()) {
        val match = OPTION.find(lines[i]) ?: continue
        val number = match.groupValues[1].toInt()
        val expected = found.firstOrNull()?.key?.toInt()?.minus(1)
        // Going up, numbers count down to 1; anything else is not this list.
        if (expected != null && number != expected) break
        found.addFirst(PromptOption(number.toString(), match.groupValues[2]))
        if (number == 1) {
            first = i
            break
        }
    }
    val options = if (first >= 0 && found.size in 2..9) found.toList() else emptyList()
    val text = (if (options.isEmpty()) lines else lines.take(first))
        .dropLastWhile { it.isBlank() }
        .joinToString("\n")
        .trimIndent()
    return Prompt(text, options)
}

package io.github.iamwehi.kelpie.ui.agent

import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.contentOrNull

/** Claude Code's tool for asking the user questions; its input is drawn as a form. */
const val QUESTION_TOOL = "AskUserQuestion"

/** A choice of an [AskQuestion]; [preview] when it comes with a mockup to look at. */
data class AskOption(val label: String, val description: String, val preview: Boolean)

data class AskQuestion(
    val question: String,
    val header: String,
    val options: List<AskOption>,
    val multiSelect: Boolean,
) {
    /** Questions with previews are drawn side by side, where a digit only moves the focus. */
    val hasPreviews: Boolean get() = options.any { it.preview }

    /** An answer of one's own is typed into the picker's "Type something." row. */
    val takesText: Boolean get() = !multiSelect && !hasPreviews
}

/** What the user picked for one question. */
sealed interface AskAnswer {
    data class Choice(val index: Int) : AskAnswer
    data class Choices(val indexes: Set<Int>) : AskAnswer
    data class Text(val text: String) : AskAnswer
}

/** One thing to send the agent's terminal: keys, or text followed by Enter. */
sealed interface InputStep {
    data class Keys(val keys: List<String>) : InputStep
    data class Text(val text: String) : InputStep
}

private val json = Json { ignoreUnknownKeys = true }

/**
 * The questions in an [QUESTION_TOOL] call's [input] (JSON), or null when it is not one the form
 * can answer: unreadable (cut short), or with a question without choices or with more than the
 * picker numbers.
 */
fun parseQuestions(input: String?): List<AskQuestion>? {
    if (input.isNullOrBlank()) return null
    val root = runCatching { json.parseToJsonElement(input) }.getOrNull() as? JsonObject ?: return null
    val questions = (root["questions"] as? JsonArray)?.map { element ->
        val question = element as? JsonObject ?: return null
        val options = (question["options"] as? JsonArray)?.map { option ->
            val fields = option as? JsonObject ?: return null
            AskOption(
                label = fields.text("label") ?: return null,
                description = fields.text("description").orEmpty(),
                preview = !fields.text("preview").isNullOrEmpty(),
            )
        } ?: return null
        AskQuestion(
            question = question.text("question") ?: return null,
            header = question.text("header").orEmpty(),
            options = options,
            multiSelect = (question["multiSelect"] as? JsonPrimitive)?.booleanOrNull == true,
        )
    } ?: return null
    // Digits pick choices, and two more rows follow them ("Type something.", "Chat about this").
    if (questions.isEmpty() || questions.any { it.options.isEmpty() || it.options.size > 7 }) return null
    return questions
}

private fun JsonObject.text(key: String): String? = (this[key] as? JsonPrimitive)?.contentOrNull

/** Whether [answer] is a complete answer to [question]. */
fun isAnswered(question: AskQuestion, answer: AskAnswer?): Boolean = when (answer) {
    null -> false
    is AskAnswer.Choice -> answer.index in question.options.indices
    is AskAnswer.Choices -> answer.indexes.isNotEmpty() && answer.indexes.all { it in question.options.indices }
    is AskAnswer.Text -> question.takesText && answer.text.isNotBlank()
}

/**
 * The keys that give Claude Code's question picker [answers] (one per question, in order), from
 * its first question:
 * - a choice is its digit, which picks it and moves on (with previews the digit only focuses it,
 *   and Enter picks it);
 * - an answer of one's own: the digit of the "Type something." row after the choices, then the
 *   text with Enter;
 * - several choices: their digits toggle them, Down past the last row reaches the Submit button,
 *   Enter presses it;
 * - unless it was a single question with one choice, a review screen follows, where Enter
 *   submits.
 *
 * The picker reads each step with what the one before changed, so they are sent one by one.
 */
fun answerSteps(questions: List<AskQuestion>, answers: List<AskAnswer>): List<InputStep> {
    require(answers.size == questions.size) { "one answer per question" }
    val steps = mutableListOf<InputStep>()
    fun keys(vararg keys: String) = steps.add(InputStep.Keys(keys.toList()))
    questions.zip(answers).forEach { (question, answer) ->
        require(isAnswered(question, answer)) { "unanswered: ${question.question}" }
        when (answer) {
            is AskAnswer.Choice -> {
                keys(digit(answer.index))
                if (question.hasPreviews) keys("enter")
            }
            is AskAnswer.Text -> {
                keys(digit(question.options.size))
                steps.add(InputStep.Text(answer.text.trim()))
            }
            is AskAnswer.Choices -> {
                answer.indexes.sorted().forEach { keys(digit(it)) }
                // From the first row: the choices, the "Type something" row, then Submit.
                repeat(question.options.size + 1) { keys("down") }
                keys("enter")
            }
        }
    }
    if (questions.size > 1 || questions.single().multiSelect) keys("enter")
    return steps
}

/**
 * The keys that pick "Chat about this" on the first question (the row after "Type something."),
 * which tells Claude the user wants to talk the questions over, then [message] as the reply.
 */
fun chatSteps(questions: List<AskQuestion>, message: String): List<InputStep> = buildList {
    add(InputStep.Keys(listOf(digit(questions.first().options.size + 1))))
    if (message.isNotBlank()) add(InputStep.Text(message.trim()))
}

/** The key of the row at [index] (from 0): its number. */
private fun digit(index: Int): String = (index + 1).toString()

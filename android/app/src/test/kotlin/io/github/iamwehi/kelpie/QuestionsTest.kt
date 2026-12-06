package io.github.iamwehi.kelpie

import io.github.iamwehi.kelpie.ui.agent.AskAnswer
import io.github.iamwehi.kelpie.ui.agent.AskOption
import io.github.iamwehi.kelpie.ui.agent.AskQuestion
import io.github.iamwehi.kelpie.ui.agent.InputStep
import io.github.iamwehi.kelpie.ui.agent.answerSteps
import io.github.iamwehi.kelpie.ui.agent.chatSteps
import io.github.iamwehi.kelpie.ui.agent.isAnswered
import io.github.iamwehi.kelpie.ui.agent.parseQuestions
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class QuestionsTest {
    private val input = """
        {
          "questions": [
            {
              "question": "Which database?",
              "header": "Database",
              "multiSelect": false,
              "options": [
                {"label": "SQLite", "description": "One file"},
                {"label": "Postgres", "description": "A server"}
              ]
            },
            {
              "question": "Which checks?",
              "header": "CI",
              "multiSelect": true,
              "options": [
                {"label": "fmt", "description": ""},
                {"label": "clippy", "description": ""},
                {"label": "tests", "description": ""}
              ]
            }
          ]
        }
    """.trimIndent()

    private fun keys(vararg keys: String) = InputStep.Keys(keys.toList())

    private fun single(vararg labels: String, preview: Boolean = false) =
        AskQuestion("Q?", "H", labels.map { AskOption(it, "", preview) }, multiSelect = false)

    @Test
    fun questionsAreReadFromTheToolInput() {
        val questions = parseQuestions(input)!!
        assertEquals(2, questions.size)
        assertEquals("Which database?", questions[0].question)
        assertEquals(listOf("SQLite", "Postgres"), questions[0].options.map { it.label })
        assertTrue(questions[0].takesText)
        assertTrue(questions[1].multiSelect)
        assertFalse(questions[1].takesText)
        // Cut short, not questions, or more choices than the picker numbers: no form.
        assertNull(parseQuestions(input.dropLast(20)))
        assertNull(parseQuestions("""{"command": "ls"}"""))
        assertNull(parseQuestions("""{"questions": []}"""))
        val many = (1..8).joinToString(",") { """{"label": "o$it"}""" }
        assertNull(parseQuestions("""{"questions": [{"question": "?", "options": [$many]}]}"""))
        val withPreview = """{"questions": [{"question": "?", "options": [{"label": "a", "preview": "<ui>"}, {"label": "b"}]}]}"""
        assertTrue(parseQuestions(withPreview)!!.single().hasPreviews)
    }

    @Test
    fun oneQuestionWithOneChoiceIsItsDigit() {
        assertEquals(listOf(keys("2")), answerSteps(listOf(single("a", "b")), listOf(AskAnswer.Choice(1))))
        // With previews the digit focuses, Enter picks.
        assertEquals(
            listOf(keys("1"), keys("enter")),
            answerSteps(listOf(single("a", "b", preview = true)), listOf(AskAnswer.Choice(0))),
        )
    }

    @Test
    fun anAnswerOfOnesOwnGoesInTheRowAfterTheChoices() {
        assertEquals(
            listOf(keys("4"), InputStep.Text("use DuckDB")),
            answerSteps(listOf(single("a", "b", "c")), listOf(AskAnswer.Text("  use DuckDB "))),
        )
    }

    @Test
    fun severalQuestionsEndOnTheReviewScreen() {
        val questions = parseQuestions(input)!!
        val steps = answerSteps(questions, listOf(AskAnswer.Choice(0), AskAnswer.Choices(setOf(2, 0))))
        assertEquals(
            listOf(
                keys("1"),
                // Toggles in order, then down past the three choices and the text row to Submit.
                keys("1"), keys("3"),
                keys("down"), keys("down"), keys("down"), keys("down"),
                keys("enter"),
                // Review your answers: Submit.
                keys("enter"),
            ),
            steps,
        )
        // A single multiple-choice question has the review screen too.
        assertEquals(
            listOf(keys("2"), keys("down"), keys("down"), keys("down"), keys("enter"), keys("enter")),
            answerSteps(listOf(questions[1].copy(options = questions[1].options.take(2))), listOf(AskAnswer.Choices(setOf(1)))),
        )
    }

    @Test
    fun answersMustBeComplete() {
        val questions = parseQuestions(input)!!
        assertFalse(isAnswered(questions[1], AskAnswer.Choices(emptySet())))
        assertFalse(isAnswered(questions[1], AskAnswer.Text("x")))
        assertFalse(isAnswered(questions[0], AskAnswer.Text(" ")))
        assertFalse(isAnswered(questions[0], AskAnswer.Choice(5)))
        assertFalse(isAnswered(questions[0], null))
        assertTrue(isAnswered(questions[0], AskAnswer.Text("x")))
    }

    @Test
    fun chattingPicksTheRowAfterTypeSomething() {
        val questions = parseQuestions(input)!!
        assertEquals(listOf(keys("4"), InputStep.Text("why SQLite?")), chatSteps(questions, " why SQLite? "))
        assertEquals(listOf(keys("4")), chatSteps(questions, ""))
    }
}

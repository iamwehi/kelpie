package io.github.iamwehi.kelpie.ui.agent

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Checkbox
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.listSaver
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshots.SnapshotStateList
import androidx.compose.runtime.toMutableStateList
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.unit.dp
import io.github.iamwehi.kelpie.R
import io.github.iamwehi.kelpie.ui.theme.LocalKelpieColors
import io.github.iamwehi.kelpie.ui.theme.MetaStyle

/** Answers survive rotation as text: `c:1`, `m:0,2`, `t:words`, or empty for none yet. */
private val AnswersSaver = listSaver<SnapshotStateList<AskAnswer?>, String>(
    save = { answers ->
        answers.map {
            when (it) {
                null -> ""
                is AskAnswer.Choice -> "c:${it.index}"
                is AskAnswer.Choices -> "m:" + it.indexes.joinToString(",")
                is AskAnswer.Text -> "t:${it.text}"
            }
        }
    },
    restore = { saved ->
        saved.map {
            when {
                it.startsWith("c:") -> AskAnswer.Choice(it.substring(2).toInt())
                it.startsWith("m:") -> AskAnswer.Choices(it.substring(2).split(',').filter(String::isNotEmpty).map(String::toInt).toSet())
                it.startsWith("t:") -> AskAnswer.Text(it.substring(2))
                else -> null
            }
        }.toMutableStateList()
    },
)

/**
 * The questions an agent asks ([QUESTION_TOOL]) as a form: a choice per question (or several, or
 * words of one's own), then Submit, which [onAnswer] sends as keys to the agent's picker. "Chat
 * about this" opens a field instead: the questions are put aside and the message goes to the
 * agent. [answering] while the keys are on their way.
 */
@Composable
fun QuestionCard(
    toolId: String,
    questions: List<AskQuestion>,
    answering: Boolean,
    onAnswer: (List<InputStep>) -> Unit,
    modifier: Modifier = Modifier,
) {
    val colors = LocalKelpieColors.current
    val scheme = MaterialTheme.colorScheme
    val answers = rememberSaveable(toolId, saver = AnswersSaver) {
        MutableList<AskAnswer?>(questions.size) { null }.toMutableStateList()
    }
    var chatting by rememberSaveable(toolId) { mutableStateOf(false) }
    var message by rememberSaveable(toolId) { mutableStateOf("") }
    val complete = questions.indices.all { isAnswered(questions[it], answers.getOrNull(it)) }
    Surface(
        color = scheme.surfaceContainerHigh,
        shape = MaterialTheme.shapes.large,
        border = BorderStroke(1.dp, colors.warn.copy(alpha = 0.45f)),
        modifier = modifier.fillMaxWidth(),
    ) {
        Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(14.dp)) {
            Text(
                pluralStringResource(R.plurals.question_title, questions.size, questions.size),
                style = MaterialTheme.typography.labelLarge,
                color = colors.warn,
            )
            questions.forEachIndexed { index, question ->
                if (index > 0) HorizontalDivider(color = scheme.outlineVariant)
                QuestionBlock(
                    question = question,
                    answer = answers.getOrNull(index),
                    enabled = !answering && !chatting,
                    onAnswer = { answers[index] = it },
                )
            }
            AnimatedVisibility(chatting) {
                OutlinedTextField(
                    value = message,
                    onValueChange = { message = it },
                    placeholder = { Text(stringResource(R.string.question_chat_hint)) },
                    enabled = !answering,
                    keyboardOptions = KeyboardOptions(imeAction = ImeAction.Send),
                    keyboardActions = KeyboardActions(onSend = { if (message.isNotBlank()) onAnswer(chatSteps(questions, message)) }),
                    shape = MaterialTheme.shapes.medium,
                    maxLines = 5,
                    modifier = Modifier.fillMaxWidth(),
                )
            }
            Row(verticalAlignment = Alignment.CenterVertically) {
                TextButton(onClick = { chatting = !chatting }, enabled = !answering) {
                    Text(stringResource(if (chatting) R.string.question_back else R.string.question_chat))
                }
                Spacer(Modifier.weight(1f))
                if (answering) {
                    CircularProgressIndicator(Modifier.size(18.dp), strokeWidth = 2.dp)
                    Text(
                        stringResource(R.string.question_sending),
                        style = MaterialTheme.typography.labelLarge,
                        color = scheme.onSurfaceVariant,
                        modifier = Modifier.padding(start = 8.dp),
                    )
                } else {
                    Button(
                        onClick = {
                            if (chatting) {
                                onAnswer(chatSteps(questions, message))
                            } else {
                                onAnswer(answerSteps(questions, answers.map { it!! }))
                            }
                        },
                        enabled = if (chatting) message.isNotBlank() else complete,
                        colors = ButtonDefaults.buttonColors(containerColor = colors.accent, contentColor = colors.onAccent),
                    ) {
                        Text(stringResource(if (chatting) R.string.send else R.string.question_submit))
                    }
                }
            }
        }
    }
}

@Composable
private fun QuestionBlock(question: AskQuestion, answer: AskAnswer?, enabled: Boolean, onAnswer: (AskAnswer?) -> Unit) {
    val scheme = MaterialTheme.colorScheme
    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
            if (question.header.isNotBlank()) {
                Surface(color = scheme.secondaryContainer, contentColor = scheme.onSecondaryContainer, shape = MaterialTheme.shapes.extraSmall) {
                    Text(question.header, style = MaterialTheme.typography.labelMedium, modifier = Modifier.padding(horizontal = 8.dp, vertical = 3.dp))
                }
            }
            if (question.multiSelect) {
                Text(stringResource(R.string.question_any), style = MetaStyle, color = scheme.onSurfaceVariant)
            }
        }
        MarkdownText(question.question)
        Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
            question.options.forEachIndexed { index, option ->
                val selected = when (answer) {
                    is AskAnswer.Choice -> answer.index == index
                    is AskAnswer.Choices -> index in answer.indexes
                    else -> false
                }
                OptionRow(
                    label = option.label,
                    description = option.description.takeIf { it.isNotBlank() },
                    selected = selected,
                    multiple = question.multiSelect,
                    enabled = enabled,
                ) {
                    onAnswer(
                        if (question.multiSelect) {
                            val chosen = (answer as? AskAnswer.Choices)?.indexes.orEmpty()
                            AskAnswer.Choices(if (index in chosen) chosen - index else chosen + index)
                        } else {
                            AskAnswer.Choice(index)
                        },
                    )
                }
            }
            if (question.takesText) {
                val own = answer as? AskAnswer.Text
                OptionRow(
                    label = stringResource(R.string.question_other),
                    description = null,
                    selected = own != null,
                    multiple = false,
                    enabled = enabled,
                ) { if (own == null) onAnswer(AskAnswer.Text("")) }
                AnimatedVisibility(own != null) {
                    OutlinedTextField(
                        value = own?.text.orEmpty(),
                        onValueChange = { onAnswer(AskAnswer.Text(it)) },
                        placeholder = { Text(stringResource(R.string.question_other_hint)) },
                        enabled = enabled,
                        shape = MaterialTheme.shapes.medium,
                        maxLines = 4,
                        modifier = Modifier.fillMaxWidth().padding(start = 44.dp, top = 2.dp),
                    )
                }
            }
        }
    }
}

/** A choice: a radio button (or a checkbox, for [multiple]) with its label and description. */
@Composable
private fun OptionRow(label: String, description: String?, selected: Boolean, multiple: Boolean, enabled: Boolean, onClick: () -> Unit) {
    val scheme = MaterialTheme.colorScheme
    Surface(
        onClick = onClick,
        enabled = enabled,
        selected = selected,
        color = if (selected) scheme.secondaryContainer.copy(alpha = 0.55f) else scheme.surfaceContainerHigh,
        shape = MaterialTheme.shapes.medium,
        modifier = Modifier.fillMaxWidth(),
    ) {
        // Set aside (while chatting, or on its way): dimmed with its controls.
        Row(
            Modifier.alpha(if (enabled) 1f else 0.5f).padding(end = 12.dp, top = 2.dp, bottom = 2.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            // The row takes the click; the control only shows the state.
            if (multiple) {
                Checkbox(checked = selected, onCheckedChange = null, enabled = enabled, modifier = Modifier.padding(12.dp))
            } else {
                RadioButton(selected = selected, onClick = null, enabled = enabled, modifier = Modifier.padding(12.dp))
            }
            Column(Modifier.weight(1f).padding(vertical = 6.dp), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                Text(label, style = MaterialTheme.typography.titleSmall)
                description?.let {
                    Text(it, style = MaterialTheme.typography.bodyMedium, color = scheme.onSurfaceVariant)
                }
            }
        }
    }
}

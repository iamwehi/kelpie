package io.github.iamwehi.kelpie.ui.agent

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowLeft
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
import androidx.compose.material3.Button
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import io.github.iamwehi.kelpie.R
import io.github.iamwehi.kelpie.core.AgentState
import io.github.iamwehi.kelpie.ui.theme.LocalKelpieColors
import io.github.iamwehi.kelpie.ui.theme.MetaStyle

/**
 * The conversation as messages: the user's in bubbles, the agent's as Markdown, tool calls as
 * rows that open to show input and result. While the agent is blocked, its question (read from
 * the terminal [screen]) ends the list with a button per choice; [onKey] sends the choice's key.
 * Where the conversation forks, a switcher above the next message picks the branch to read
 * ([onBranch]; null returns to the one the agent is on).
 */
@Composable
fun ChatView(
    chat: ChatUiState,
    status: AgentState?,
    screen: String?,
    onKey: (String) -> Unit,
    onBranch: (String?) -> Unit,
    onShowTerminal: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val list = rememberLazyListState()
    // Follow new messages unless the user scrolled up to read.
    var follow by remember { mutableStateOf(true) }
    LaunchedEffect(list) {
        snapshotFlow { list.isScrollInProgress to list.canScrollForward }.collect { (scrolling, more) ->
            if (scrolling) follow = !more
        }
    }
    val blocked = status == AgentState.BLOCKED
    val prompt = remember(screen, blocked, chat.live) { if (chat.live && blocked && screen != null) readPrompt(screen) else null }
    val last = chat.items.lastOrNull()
    LaunchedEffect(chat.items.size, last, status, prompt) {
        if (follow) list.scrollToItem(list.layoutInfo.totalItemsCount.coerceAtLeast(1) - 1, Int.MAX_VALUE / 2)
    }
    SelectionContainer(modifier) {
        LazyColumn(
            state = list,
            contentPadding = PaddingValues(horizontal = 14.dp, vertical = 12.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            if (chat.truncated) {
                item(key = "truncated") {
                    Text(
                        stringResource(R.string.chat_truncated),
                        style = MetaStyle,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                        textAlign = TextAlign.Center,
                        modifier = Modifier.fillMaxWidth(),
                    )
                }
            }
            items(chat.items, key = { it.id }, contentType = { it::class }) { item ->
                Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    chat.branches[item.id]?.let { BranchSwitcher(it, onBranch) }
                    when (item) {
                        is ChatItem.User -> UserBubble(item.text)
                        is ChatItem.Assistant -> MarkdownText(item.text, Modifier.fillMaxWidth())
                        is ChatItem.Tool -> ToolRow(item, waiting = chat.live && blocked && item === last)
                    }
                }
            }
            when {
                // An abandoned branch: the agent's state and question belong to the live one.
                !chat.live -> item(key = "not-live") {
                    Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
                        Text(
                            stringResource(R.string.chat_other_branch),
                            style = MetaStyle,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                            modifier = Modifier.weight(1f),
                        )
                        TextButton(onClick = { onBranch(null) }) { Text(stringResource(R.string.chat_current_branch)) }
                    }
                }
                prompt != null -> item(key = "prompt") { PromptCard(prompt, onKey, onShowTerminal) }
                chat.live && status == AgentState.WORKING -> item(key = "working") {
                    Text(
                        stringResource(R.string.chat_working),
                        style = MetaStyle,
                        color = LocalKelpieColors.current.active,
                    )
                }
            }
        }
    }
}

/** "‹ 2 / 3 ›" above the first message after a fork. */
@Composable
private fun BranchSwitcher(branch: ChatBranch, onBranch: (String?) -> Unit) {
    Row(
        Modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.End,
        verticalAlignment = Alignment.CenterVertically,
    ) {
        IconButton(
            onClick = { onBranch(branch.leaves[branch.index - 1]) },
            enabled = branch.index > 0,
            modifier = Modifier.size(36.dp),
        ) {
            Icon(Icons.AutoMirrored.Filled.KeyboardArrowLeft, contentDescription = stringResource(R.string.chat_previous_branch))
        }
        Text(
            stringResource(R.string.chat_branch_position, branch.index + 1, branch.leaves.size),
            style = MetaStyle,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
        IconButton(
            onClick = { onBranch(branch.leaves[branch.index + 1]) },
            enabled = branch.index < branch.leaves.lastIndex,
            modifier = Modifier.size(36.dp),
        ) {
            Icon(Icons.AutoMirrored.Filled.KeyboardArrowRight, contentDescription = stringResource(R.string.chat_next_branch))
        }
    }
}

@Composable
private fun UserBubble(text: String) {
    Box(Modifier.fillMaxWidth(), contentAlignment = Alignment.CenterEnd) {
        Surface(
            color = MaterialTheme.colorScheme.secondaryContainer,
            contentColor = MaterialTheme.colorScheme.onSecondaryContainer,
            shape = RoundedCornerShape(20.dp, 20.dp, 6.dp, 20.dp),
            modifier = Modifier.widthIn(max = 480.dp).padding(start = 40.dp),
        ) {
            Text(text, style = MaterialTheme.typography.bodyLarge, modifier = Modifier.padding(horizontal = 14.dp, vertical = 10.dp))
        }
    }
}

/** A tool call on one line; tap to see what went in and what came out. */
@Composable
private fun ToolRow(tool: ChatItem.Tool, waiting: Boolean) {
    var open by rememberSaveable(tool.id) { mutableStateOf(false) }
    val scheme = MaterialTheme.colorScheme
    val colors = LocalKelpieColors.current
    Surface(
        color = scheme.surfaceContainer,
        shape = MaterialTheme.shapes.medium,
        modifier = Modifier.fillMaxWidth(),
    ) {
        Column {
            Row(
                Modifier.fillMaxWidth().clickable { open = !open }.padding(horizontal = 12.dp, vertical = 9.dp),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(tool.name, style = MaterialTheme.typography.labelLarge, fontWeight = FontWeight.Bold, maxLines = 1)
                Text(
                    tool.summary,
                    fontFamily = FontFamily.Monospace,
                    style = MaterialTheme.typography.bodySmall,
                    color = scheme.onSurfaceVariant,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
                when {
                    tool.failed -> Text(stringResource(R.string.chat_tool_failed), style = MetaStyle, color = colors.bad)
                    tool.result == null && !waiting ->
                        Text(stringResource(R.string.chat_tool_running), style = MetaStyle, color = colors.active)
                }
            }
            AnimatedVisibility(open) {
                Column(
                    Modifier.padding(start = 12.dp, end = 12.dp, bottom = 12.dp),
                    verticalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    tool.input?.let { Detail(stringResource(R.string.chat_tool_input), it) }
                    tool.result?.takeIf { it.isNotEmpty() }?.let { Detail(stringResource(R.string.chat_tool_result), it) }
                }
            }
        }
    }
}

@Composable
private fun Detail(label: String, text: String) {
    Text(label, style = MetaStyle, color = MaterialTheme.colorScheme.onSurfaceVariant)
    CodeBox(text, Modifier.heightIn(max = 280.dp).verticalScroll(rememberScrollState()))
}

/** What a blocked agent asks, with a button per choice (or a way to the terminal when none was found). */
@Composable
private fun PromptCard(prompt: Prompt, onKey: (String) -> Unit, onShowTerminal: () -> Unit) {
    val colors = LocalKelpieColors.current
    Surface(
        color = MaterialTheme.colorScheme.surfaceContainerHigh,
        shape = MaterialTheme.shapes.large,
        modifier = Modifier.fillMaxWidth(),
    ) {
        Column(Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Text(stringResource(R.string.chat_blocked), style = MaterialTheme.typography.titleSmall, color = colors.warn)
            if (prompt.text.isNotBlank()) {
                CodeBox(prompt.text, Modifier.heightIn(max = 260.dp).verticalScroll(rememberScrollState()))
            }
            prompt.options.forEachIndexed { index, option ->
                val label = "${option.key}. ${option.label}"
                if (index == 0) {
                    Button(
                        onClick = { onKey(option.key) },
                        colors = ButtonDefaults.buttonColors(containerColor = colors.accent, contentColor = colors.onAccent),
                        modifier = Modifier.fillMaxWidth(),
                    ) { Text(label) }
                } else {
                    OutlinedButton(onClick = { onKey(option.key) }, modifier = Modifier.fillMaxWidth()) { Text(label) }
                }
            }
            if (prompt.options.isEmpty()) {
                TextButton(onClick = onShowTerminal) { Text(stringResource(R.string.show_terminal)) }
            }
        }
    }
}

package io.github.iamwehi.kelpie.ui.agent

import io.github.iamwehi.kelpie.core.KelpieException
import io.github.iamwehi.kelpie.core.TranscriptItemRecord
import io.github.iamwehi.kelpie.data.HostsRepository
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow

/** One entry of the conversation as the app shows it. */
sealed interface ChatItem {
    val id: String

    data class User(override val id: String, val text: String) : ChatItem

    /** The agent's answer, in Markdown. */
    data class Assistant(override val id: String, val text: String) : ChatItem

    /** A tool call with its result, once there is one. */
    data class Tool(
        override val id: String,
        val toolId: String,
        val name: String,
        val summary: String,
        val input: String?,
        val result: String? = null,
        val failed: Boolean = false,
    ) : ChatItem
}

data class ChatUiState(
    val items: List<ChatItem> = emptyList(),
    /** Older messages were left out; the terminal has them. */
    val truncated: Boolean = false,
) {
    /** There is a conversation to show; otherwise the terminal is all there is. */
    val available: Boolean get() = items.isNotEmpty()
}

/** [current] (or nothing, when [reset]) followed by [new]; tool results join their calls. */
fun mergeTranscript(current: List<ChatItem>, new: List<TranscriptItemRecord>, reset: Boolean): List<ChatItem> {
    val items = if (reset) mutableListOf() else current.toMutableList()
    for (record in new) {
        when (record) {
            is TranscriptItemRecord.User -> items += ChatItem.User(record.id, record.text)
            is TranscriptItemRecord.Assistant -> items += ChatItem.Assistant(record.id, record.text)
            is TranscriptItemRecord.ToolCall ->
                items += ChatItem.Tool(record.id, record.toolId, record.name, record.summary, record.input)
            is TranscriptItemRecord.ToolResult -> {
                // A result whose call was left out (too far back) has nothing to join.
                val at = items.indexOfLast { it is ChatItem.Tool && it.toolId == record.toolId }
                if (at >= 0) {
                    items[at] = (items[at] as ChatItem.Tool).copy(result = record.text, failed = record.isError)
                }
            }
        }
    }
    return items
}

/**
 * An agent's conversation, read from the transcript its host keeps. Hosts and agents without one
 * leave it empty, and so does any failure: the screen then falls back to the terminal.
 */
class ChatFeed(
    private val repository: HostsRepository,
    private val hostId: String,
    private val paneId: String,
) {
    private val chat = MutableStateFlow(ChatUiState())
    private var cursor: String? = null

    val state: StateFlow<ChatUiState> = chat.asStateFlow()

    /** Fetches what is new. Keeps asking while there is no transcript: one appears with the first message. */
    suspend fun refresh() {
        if (repository.hostStates.value.firstOrNull { it.id == hostId }?.transcripts != true) return
        val transcript = try {
            repository.transcript(hostId, paneId, cursor)
        } catch (_: KelpieException) {
            // Whatever was read stays; the terminal view reports connection trouble.
            return
        }
        if (transcript == null) {
            cursor = null
            chat.value = ChatUiState()
            return
        }
        cursor = transcript.cursor
        if (transcript.reset || transcript.items.isNotEmpty()) {
            val current = chat.value
            chat.value = ChatUiState(
                items = mergeTranscript(current.items, transcript.items, transcript.reset),
                truncated = if (transcript.reset) transcript.truncated else current.truncated,
            )
        }
    }
}

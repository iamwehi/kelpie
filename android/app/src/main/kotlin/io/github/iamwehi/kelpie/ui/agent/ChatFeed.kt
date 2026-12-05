package io.github.iamwehi.kelpie.ui.agent

import io.github.iamwehi.kelpie.core.KelpieException
import io.github.iamwehi.kelpie.core.TranscriptItemRecord
import io.github.iamwehi.kelpie.data.HostsRepository
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock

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

/** A fork shown above an item: which of [leaves] (one per branch) the conversation follows. */
data class ChatBranch(val index: Int, val leaves: List<String>)

data class ChatUiState(
    val items: List<ChatItem> = emptyList(),
    /** Older messages were left out; the terminal has them. */
    val truncated: Boolean = false,
    /** Forks, by the id of the first item after each. */
    val branches: Map<String, ChatBranch> = emptyMap(),
    /** The branch shown is the one the agent is on; replies always go there. */
    val live: Boolean = true,
) {
    /** There is a conversation to show; otherwise the terminal is all there is. */
    val available: Boolean get() = items.isNotEmpty()
}

/**
 * [current] (or nothing, when [reset]) with [new]: an item whose id is already there replaces it
 * (agents that keep conversations in a database update them in place), the others follow, and
 * tool results join their calls.
 */
fun mergeTranscript(current: List<ChatItem>, new: List<TranscriptItemRecord>, reset: Boolean): List<ChatItem> {
    val items = if (reset) mutableListOf() else current.toMutableList()
    fun put(item: ChatItem) {
        val at = items.indexOfLast { it.id == item.id }
        if (at >= 0) items[at] = item else items += item
    }
    for (record in new) {
        when (record) {
            is TranscriptItemRecord.User -> put(ChatItem.User(record.id, record.text))
            is TranscriptItemRecord.Assistant -> put(ChatItem.Assistant(record.id, record.text))
            is TranscriptItemRecord.ToolCall -> {
                // A call sent again keeps the result it already has.
                val known = items.lastOrNull { it.id == record.id } as? ChatItem.Tool
                put(ChatItem.Tool(record.id, record.toolId, record.name, record.summary, record.input, known?.result, known?.failed == true))
            }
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

    /** The branch asked for; null follows the agent. */
    private var branch: String? = null
    private val refreshing = Mutex()

    val state: StateFlow<ChatUiState> = chat.asStateFlow()

    /** Fetches what is new. Keeps asking while there is no transcript: one appears with the first message. */
    suspend fun refresh(): Unit = refreshing.withLock {
        if (repository.hostStates.value.firstOrNull { it.id == hostId }?.transcripts != true) return@withLock
        val transcript = try {
            repository.transcript(hostId, paneId, cursor, branch)
        } catch (_: KelpieException) {
            // Whatever was read stays; the terminal view reports connection trouble.
            return@withLock
        }
        if (transcript == null) {
            cursor = null
            branch = null
            chat.value = ChatUiState()
            return@withLock
        }
        cursor = transcript.cursor
        // Back on the agent's own branch: follow it from here on, wherever it goes.
        if (transcript.live) branch = null
        val current = chat.value
        val forks = transcript.branches.associate { it.itemId to ChatBranch(it.index.toInt(), it.leaves) }
        chat.value = ChatUiState(
            items = mergeTranscript(current.items, transcript.items, transcript.reset),
            truncated = if (transcript.reset) transcript.truncated else current.truncated,
            branches = if (transcript.reset) forks else current.branches + forks,
            live = transcript.live,
        )
    }

    /** Shows the branch continuing from [leaf] (one of a [ChatBranch]'s leaves). */
    suspend fun showBranch(leaf: String) {
        refreshing.withLock {
            branch = leaf
            cursor = null
        }
        refresh()
    }

    /** Back to the branch the agent is on. */
    suspend fun showLive() {
        refreshing.withLock {
            branch = null
            cursor = null
        }
        refresh()
    }
}

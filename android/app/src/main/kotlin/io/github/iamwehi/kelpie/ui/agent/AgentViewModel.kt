package io.github.iamwehi.kelpie.ui.agent

import android.content.ContentResolver
import android.net.Uri
import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import io.github.iamwehi.kelpie.core.AgentRecord
import io.github.iamwehi.kelpie.core.KelpieException
import io.github.iamwehi.kelpie.data.HostsRepository
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharingStarted
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.receiveAsFlow
import kotlinx.coroutines.flow.stateIn
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.io.IOException

/** A quick-key button: its label and the herdr keys it sends. */
data class QuickKey(val label: String, val keys: List<String>)

val QUICK_KEYS = listOf(
    QuickKey("y", listOf("y")),
    QuickKey("n", listOf("n")),
    QuickKey("enter", listOf("enter")),
    QuickKey("esc", listOf("esc")),
    QuickKey("ctrl-c", listOf("ctrl+c")),
    QuickKey("↑", listOf("up")),
    QuickKey("↓", listOf("down")),
)

data class AgentUiState(
    val agent: AgentRecord? = null,
    val output: String? = null,
    /** The host lets the app close this agent. */
    val canClose: Boolean = false,
    val closing: Boolean = false,
    /** Largest file the host accepts; null when it takes none. */
    val uploadLimit: Long? = null,
    /** A file is being sent. */
    val uploading: Boolean = false,
    /** How much of it has arrived, 0 to 1; null when its size is unknown. */
    val uploadProgress: Float? = null,
)

/** Time between the keys of an answer, for the agent's screen to catch up. */
private const val STEP_DELAY_MS = 350L

/** One agent's screen text (polled) and input, shared by the detail and full-screen views. */
class AgentViewModel(
    private val repository: HostsRepository,
    private val hostId: String,
    private val paneId: String,
) : ViewModel() {
    private val output = MutableStateFlow<String?>(null)
    private val closing = MutableStateFlow(false)
    /** The upload in progress: bytes sent and total (null when unknown). */
    private val uploading = MutableStateFlow<Pair<Long, Long?>?>(null)
    private val uploaded = Channel<String>(Channel.BUFFERED)
    private val errors = Channel<String>(Channel.BUFFERED)
    private val closedEvents = Channel<Unit>(Channel.CONFLATED)
    private val answeringState = MutableStateFlow(false)

    /** Answers to the agent's questions are being sent. */
    val answering: StateFlow<Boolean> = answeringState

    /** The conversation as messages, when the host can read the agent's transcript. */
    val chat = ChatFeed(repository, hostId, paneId)

    /** Failures to show once. */
    val messages = errors.receiveAsFlow()

    /** Emits once the agent has been closed. */
    val closed = closedEvents.receiveAsFlow()

    /** Paths of files saved on the host, to add to the reply. */
    val attachments = uploaded.receiveAsFlow()

    val state: StateFlow<AgentUiState> = combine(
        repository.agents,
        repository.hostStates,
        output,
        closing,
        uploading,
    ) { agents, hosts, text, isClosing, isUploading ->
        val host = hosts.firstOrNull { it.id == hostId }
        AgentUiState(
            agent = agents.firstOrNull { it.hostId == hostId && it.paneId == paneId },
            output = text,
            canClose = host?.close == true,
            closing = isClosing,
            uploadLimit = host?.maxUploadBytes?.toLong(),
            uploading = isUploading != null,
            uploadProgress = isUploading?.let { (sent, total) -> total?.let { sent.toFloat() / it } },
        )
    }.stateIn(viewModelScope, SharingStarted.WhileSubscribed(5_000), AgentUiState())

    /** Re-reads the screen every [intervalMs] while called (i.e. while the view is shown). */
    suspend fun pollOutput(intervalMs: Long) {
        while (true) {
            reload()
            delay(intervalMs)
        }
    }

    /** As [pollOutput], and follows the conversation too. */
    suspend fun poll(intervalMs: Long) {
        while (true) {
            chat.refresh()
            reload()
            delay(intervalMs)
        }
    }

    /** Shows another branch of the conversation, or (null) the one the agent is on. */
    fun showBranch(leaf: String?) {
        viewModelScope.launch { if (leaf == null) chat.showLive() else chat.showBranch(leaf) }
    }

    private suspend fun reload() {
        // The pane is going away; reading it would only fail.
        if (closing.value) return
        try {
            output.value = repository.output(hostId, paneId)
        } catch (e: KelpieException) {
            errors.trySend(e.message ?: e.toString())
        }
    }

    fun send(text: String?, keys: List<String>) {
        viewModelScope.launch {
            try {
                repository.send(hostId, paneId, text, keys)
                delay(300)
                reload()
                chat.refresh()
            } catch (e: KelpieException) {
                errors.trySend(e.message ?: e.toString())
            }
        }
    }

    /**
     * Sends [steps] one at a time, a moment apart: the agent's picker reads each key with what the
     * one before changed on its screen.
     */
    fun answer(steps: List<InputStep>) {
        if (answeringState.value || steps.isEmpty()) return
        viewModelScope.launch {
            answeringState.value = true
            try {
                steps.forEachIndexed { index, step ->
                    if (index > 0) delay(STEP_DELAY_MS)
                    when (step) {
                        is InputStep.Keys -> repository.send(hostId, paneId, null, step.keys)
                        is InputStep.Text -> repository.send(hostId, paneId, step.text, listOf("enter"))
                    }
                }
                delay(STEP_DELAY_MS)
                reload()
                chat.refresh()
            } catch (e: KelpieException) {
                errors.trySend(e.message ?: e.toString())
            } finally {
                answeringState.value = false
            }
        }
    }

    /** Closes the agent: its pane, or its tab or workspace if nothing else is there. */
    fun close() {
        if (closing.value) return
        viewModelScope.launch {
            closing.value = true
            try {
                repository.closeSession(hostId, paneId)
                closedEvents.trySend(Unit)
            } catch (e: KelpieException) {
                closing.value = false
                errors.trySend(e.message ?: e.toString())
            }
        }
    }

    /**
     * Sends the file at [uri] to the host in chunks and emits its path there on [attachments]. A
     * file known to be over the host's limit is not sent; [tooLarge] says so.
     */
    fun upload(resolver: ContentResolver, uri: Uri, tooLarge: (name: String, limit: Long) -> String) {
        val limit = state.value.uploadLimit ?: return
        if (uploading.value != null) return
        viewModelScope.launch {
            uploading.value = 0L to null
            try {
                val file = withContext(Dispatchers.IO) { describe(resolver, uri) }
                if (file.size != null && file.size > limit) {
                    errors.trySend(tooLarge(file.name, limit))
                    return@launch
                }
                uploading.value = 0L to file.size
                val sent = withContext(Dispatchers.IO) {
                    resolver.openInputStream(uri)?.use { input ->
                        val source = StreamSource(input) { sent -> uploading.value = sent to file.size }
                        repository.upload(hostId, file.name, file.size, source)
                    }
                } ?: throw IOException("cannot open ${file.name}")
                uploaded.trySend(sent)
            } catch (e: KelpieException) {
                errors.trySend(e.message ?: e.toString())
            } catch (e: IOException) {
                errors.trySend(e.message ?: e.toString())
            } catch (e: SecurityException) {
                errors.trySend(e.message ?: e.toString())
            } finally {
                uploading.value = null
            }
        }
    }
}

package io.github.iamwehi.kelpie.ui.agent

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import io.github.iamwehi.kelpie.core.AgentRecord
import io.github.iamwehi.kelpie.core.KelpieException
import io.github.iamwehi.kelpie.data.HostsRepository
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharingStarted
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.receiveAsFlow
import kotlinx.coroutines.flow.stateIn
import kotlinx.coroutines.launch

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
)

/** One agent's screen text (polled) and input, shared by the detail and full-screen views. */
class AgentViewModel(
    private val repository: HostsRepository,
    private val hostId: String,
    private val paneId: String,
) : ViewModel() {
    private val output = MutableStateFlow<String?>(null)
    private val closing = MutableStateFlow(false)
    private val errors = Channel<String>(Channel.BUFFERED)
    private val closedEvents = Channel<Unit>(Channel.CONFLATED)

    /** Failures to show once. */
    val messages = errors.receiveAsFlow()

    /** Emits once the agent has been closed. */
    val closed = closedEvents.receiveAsFlow()

    val state: StateFlow<AgentUiState> = combine(
        repository.agents,
        repository.hostStates,
        output,
        closing,
    ) { agents, hosts, text, isClosing ->
        AgentUiState(
            agent = agents.firstOrNull { it.hostId == hostId && it.paneId == paneId },
            output = text,
            canClose = hosts.firstOrNull { it.id == hostId }?.close == true,
            closing = isClosing,
        )
    }.stateIn(viewModelScope, SharingStarted.WhileSubscribed(5_000), AgentUiState())

    /** Re-reads the screen every [intervalMs] while called (i.e. while the view is shown). */
    suspend fun pollOutput(intervalMs: Long) {
        while (true) {
            reload()
            delay(intervalMs)
        }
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
            } catch (e: KelpieException) {
                errors.trySend(e.message ?: e.toString())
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
}

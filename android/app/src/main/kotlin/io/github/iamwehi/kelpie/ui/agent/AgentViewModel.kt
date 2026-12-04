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

data class AgentUiState(val agent: AgentRecord? = null, val output: String? = null)

/** One agent's screen text (polled) and input, shared by the detail and full-screen views. */
class AgentViewModel(
    private val repository: HostsRepository,
    private val hostId: String,
    private val paneId: String,
) : ViewModel() {
    private val output = MutableStateFlow<String?>(null)
    private val errors = Channel<String>(Channel.BUFFERED)

    /** Failures to show once. */
    val messages = errors.receiveAsFlow()

    val state: StateFlow<AgentUiState> = combine(repository.agents, output) { agents, text ->
        AgentUiState(agents.firstOrNull { it.hostId == hostId && it.paneId == paneId }, text)
    }.stateIn(viewModelScope, SharingStarted.WhileSubscribed(5_000), AgentUiState())

    /** Re-reads the screen every [intervalMs] while called (i.e. while the view is shown). */
    suspend fun pollOutput(intervalMs: Long) {
        while (true) {
            reload()
            delay(intervalMs)
        }
    }

    private suspend fun reload() {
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
}

package io.github.iamwehi.kelpie.ui.session

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import io.github.iamwehi.kelpie.core.AgentRecord
import io.github.iamwehi.kelpie.core.ConnectionStatus
import io.github.iamwehi.kelpie.core.KelpieException
import io.github.iamwehi.kelpie.core.SessionOptionsRecord
import io.github.iamwehi.kelpie.core.WorkspaceRecord
import io.github.iamwehi.kelpie.data.HostsRepository
import io.github.iamwehi.kelpie.data.UiPreferences
import kotlinx.coroutines.Job
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharingStarted
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.receiveAsFlow
import kotlinx.coroutines.flow.stateIn
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

/** The session kind of a plain shell (no agent), as bridges name it. */
const val SHELL = "shell"

/** Of what a bridge [offered], the agents, and whether it can start a plain shell. */
fun splitShell(offered: List<String>): Pair<List<String>, Boolean> = offered.filter { it != SHELL } to (SHELL in offered)

/** A host that can start sessions now. */
data class SessionHost(val id: String, val label: String)

sealed interface OptionsState {
    data object Loading : OptionsState

    data class Failed(val message: String) : OptionsState

    data class Loaded(
        val agents: List<String>,
        val directories: List<String>,
        val workspaces: List<WorkspaceRecord>,
        /** The host can start a plain shell. */
        val shell: Boolean = false,
        /** Agents that can be given a model, with models to suggest. */
        val models: Map<String, List<String>> = emptyMap(),
        /** Agents with profiles (Hermes), the one used by default first. */
        val profiles: Map<String, List<String>> = emptyMap(),
    ) : OptionsState
}

data class NewSessionState(
    val hosts: List<SessionHost> = emptyList(),
    val hostId: String? = null,
    val options: OptionsState = OptionsState.Loading,
    val agent: String? = null,
    val directory: String = "",
    val workspaceId: String? = null,
    val prompt: String = "",
    /** The model asked for; blank: the agent's default. */
    val model: String = "",
    /** The profile chosen; null: the one the agent uses by default. */
    val profile: String? = null,
    val starting: Boolean = false,
    val error: String? = null,
) {
    val shell: Boolean get() = agent == SHELL

    /** The models to suggest for the chosen agent, or null when it cannot be given one. */
    val models: List<String>?
        get() = (options as? OptionsState.Loaded)?.models?.get(agent)

    /** The chosen agent's profiles, when there is a choice (more than one). */
    val profiles: List<String>?
        get() = (options as? OptionsState.Loaded)?.profiles?.get(agent)?.takeIf { it.size > 1 }

    /** The profile the session starts with, of [profiles]. */
    val selectedProfile: String?
        get() = profiles?.let { all -> profile?.takeIf { it in all } ?: all.first() }

    val canStart: Boolean
        get() = !starting && hostId != null && agent != null && directory.isNotBlank() &&
            options is OptionsState.Loaded
}

/** The form's choices, without the host list (which comes from the repository). */
private data class Form(
    val hostId: String?,
    val options: OptionsState = OptionsState.Loading,
    val agent: String? = null,
    val directory: String = "",
    val workspaceId: String? = null,
    val prompt: String = "",
    val model: String = "",
    val profile: String? = null,
    val starting: Boolean = false,
    val error: String? = null,
)

/**
 * Agents to offer first: those already running on the host (most used first), then the rest in
 * the bridge's order.
 */
fun orderAgents(offered: List<String>, running: List<AgentRecord>, hostId: String): List<String> {
    val seen = running.filter { it.hostId == hostId }.mapNotNull { it.agent }
        .groupingBy { it }.eachCount().entries.sortedByDescending { it.value }.map { it.key }
    return seen.filter { it in offered } + offered.filter { it !in seen }
}

/** Shows `~/x` for directories under [home]. */
fun abbreviate(dir: String, home: String): String = when {
    dir == home -> "~"
    home.isNotEmpty() && dir.startsWith("$home/") -> "~/" + dir.removePrefix("$home/")
    else -> dir
}

class NewSessionViewModel(
    private val repository: HostsRepository,
    private val preferences: UiPreferences,
    initialHost: String?,
) : ViewModel() {
    private val form = MutableStateFlow(Form(hostId = initialHost))
    private val events = Channel<StartedSession>(Channel.BUFFERED)
    private var loading: Job? = null

    /** Emitted once a session has started. */
    val started = events.receiveAsFlow()

    val state: StateFlow<NewSessionState> = combine(repository.hostStates, form) { hosts, f ->
        val usable = hosts.filter { it.status == ConnectionStatus.Connected && it.sessions }
            .map { SessionHost(it.id, it.label) }
        NewSessionState(
            hosts = usable,
            hostId = f.hostId,
            options = f.options,
            agent = f.agent,
            directory = f.directory,
            workspaceId = f.workspaceId,
            prompt = f.prompt,
            model = f.model,
            profile = f.profile,
            starting = f.starting,
            error = f.error,
        )
    }.stateIn(viewModelScope, SharingStarted.WhileSubscribed(5_000), NewSessionState())

    init {
        viewModelScope.launch {
            // Pick a host once the list is known: the requested one if usable, else the first.
            state.collect { s ->
                val current = form.value.hostId
                if ((current == null || s.hosts.none { it.id == current }) && s.hosts.isNotEmpty()) {
                    selectHost(s.hosts.first().id)
                } else if (current != null && loading == null && s.hosts.any { it.id == current }) {
                    selectHost(current)
                }
            }
        }
    }

    fun selectHost(hostId: String) {
        if (hostId == form.value.hostId && loading != null) return
        form.update { Form(hostId = hostId, prompt = it.prompt) }
        reload()
    }

    fun reload() {
        val hostId = form.value.hostId ?: return
        loading?.cancel()
        form.update { it.copy(options = OptionsState.Loading, error = null) }
        loading = viewModelScope.launch {
            try {
                val options = repository.sessionOptions(hostId)
                applyOptions(hostId, options)
            } catch (e: KelpieException) {
                form.update { it.copy(options = OptionsState.Failed(e.message ?: e.toString())) }
            }
        }
    }

    private suspend fun applyOptions(hostId: String, options: SessionOptionsRecord) {
        val (lastAgent, lastDir) = preferences.lastSession(hostId)
        val (offered, shell) = splitShell(options.agents)
        val agents = orderAgents(offered, repository.agents.value, hostId)
        val dirs = options.directories.map { abbreviate(it, options.home) }
        val agent = lastAgent?.takeIf { a -> a in agents || (shell && a == SHELL) }
            ?: agents.firstOrNull() ?: SHELL.takeIf { shell }
        val model = agent?.let { preferences.lastModel(hostId, it) }.orEmpty()
        val profile = agent?.let { preferences.lastProfile(hostId, it) }
        form.update {
            if (it.hostId != hostId) return@update it
            it.copy(
                options = OptionsState.Loaded(agents, dirs, options.workspaces, shell, options.models, options.profiles),
                agent = agent,
                directory = lastDir ?: dirs.firstOrNull().orEmpty(),
                workspaceId = null,
                model = model,
                profile = profile,
            )
        }
    }

    /** Picks [agent], with the model and profile last chosen with it on this host. */
    fun selectAgent(agent: String) {
        val hostId = form.value.hostId ?: return
        form.update { it.copy(agent = agent, model = "", profile = null) }
        viewModelScope.launch {
            val model = preferences.lastModel(hostId, agent)
            val profile = preferences.lastProfile(hostId, agent)
            form.update {
                if (it.hostId != hostId || it.agent != agent) return@update it
                it.copy(
                    model = it.model.ifEmpty { model.orEmpty() },
                    profile = it.profile ?: profile,
                )
            }
        }
    }

    fun selectProfile(profile: String) = form.update { it.copy(profile = profile) }

    fun setModel(model: String) = form.update { it.copy(model = model, error = null) }

    fun setDirectory(dir: String) = form.update { it.copy(directory = dir, error = null) }

    fun selectWorkspace(id: String?) = form.update { it.copy(workspaceId = id) }

    fun setPrompt(text: String) = form.update { it.copy(prompt = text) }

    fun start() {
        val f = form.value
        val hostId = f.hostId ?: return
        val agent = f.agent ?: return
        form.update { it.copy(starting = true, error = null) }
        viewModelScope.launch {
            try {
                // A shell takes no first message.
                val prompt = f.prompt.trim().ifEmpty { null }?.takeIf { agent != SHELL }
                val offered = (f.options as? OptionsState.Loaded)?.models.orEmpty()
                val model = f.model.trim().ifEmpty { null }?.takeIf { agent in offered }
                val profiles = (f.options as? OptionsState.Loaded)?.profiles?.get(agent)?.takeIf { it.size > 1 }
                val chosen = profiles?.let { all -> f.profile?.takeIf { it in all } ?: all.first() }
                // The first is the one the agent uses anyway: left to it.
                val profile = chosen?.takeIf { it != profiles.first() }
                val started = repository.startSession(hostId, agent, f.directory.trim(), f.workspaceId, prompt, model, profile)
                preferences.rememberSession(hostId, agent, f.directory.trim(), model, chosen)
                val draft = prompt?.takeIf { !started.prompted }
                events.send(StartedSession(hostId, started.paneId, draft, shell = agent == SHELL))
            } catch (e: KelpieException) {
                form.update { it.copy(starting = false, error = e.message ?: e.toString()) }
            }
        }
    }
}

package io.github.iamwehi.kelpie.data

import android.util.Log
import io.github.iamwehi.kelpie.core.AgentRecord
import io.github.iamwehi.kelpie.core.DeviceKey
import io.github.iamwehi.kelpie.core.HostListener
import io.github.iamwehi.kelpie.core.HostRecord
import io.github.iamwehi.kelpie.core.HostStateRecord
import io.github.iamwehi.kelpie.core.KelpieException
import io.github.iamwehi.kelpie.core.KelpieHosts
import io.github.iamwehi.kelpie.core.NewSessionRecord
import io.github.iamwehi.kelpie.core.SessionOptionsRecord
import io.github.iamwehi.kelpie.core.SessionStartedRecord
import io.github.iamwehi.kelpie.core.TerminalListener
import io.github.iamwehi.kelpie.core.TerminalSession
import io.github.iamwehi.kelpie.core.UploadSource
import io.github.iamwehi.kelpie.core.TranscriptRecord
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharingStarted
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.flow.stateIn
import kotlinx.coroutines.launch

/** Paired hosts and their live state, backed by kelpie-core. */
class HostsRepository(
    private val store: HostStore,
    val deviceKey: DeviceKey,
    deviceId: String,
    scope: CoroutineScope,
    pushEndpoints: PushEndpoints,
) {
    private val states = MutableStateFlow<List<HostStateRecord>>(emptyList())
    private val inbox = MutableStateFlow<List<AgentRecord>>(emptyList())

    /** Connection state of every host. */
    val hostStates: StateFlow<List<HostStateRecord>> = states.asStateFlow()

    /** Every agent on every host, most urgent first. */
    val agents: StateFlow<List<AgentRecord>> = inbox.asStateFlow()

    /** Hosts as paired. */
    val hosts: StateFlow<List<HostRecord>> = store.hosts.stateIn(scope, SharingStarted.Eagerly, emptyList())

    /** The paired hosts have been read: until then [hosts] is empty without meaning none. */
    val hostsLoaded: StateFlow<Boolean> = store.hosts.map { true }.stateIn(scope, SharingStarted.Eagerly, false)

    /** Hosts as paired, read from storage (no placeholder before the first read, unlike [hosts]). */
    val storedHosts: Flow<List<HostRecord>> = store.hosts

    private val core = KelpieHosts(
        deviceKey.privateOpenssh,
        deviceId,
        object : HostListener {
            override fun onHosts(hosts: List<HostStateRecord>) {
                states.value = hosts
            }

            override fun onAgents(agents: List<AgentRecord>) {
                inbox.value = agents
            }
        },
    )

    init {
        // Hosts first, then where each sends this phone's notifications (core only knows hosts it has).
        scope.launch {
            combine(store.hosts, pushEndpoints.all, ::Pair).collect { (hosts, endpoints) ->
                try {
                    core.setHosts(hosts)
                    hosts.forEach { core.setPush(it.id, endpoints[it.id]?.toRecord()) }
                } catch (e: KelpieException) {
                    Log.w(TAG, "invalid stored host", e)
                }
            }
        }
    }

    fun start() = core.start()

    fun stop() = core.stop()

    fun refresh() = core.refresh()

    suspend fun add(host: HostRecord) = store.put(host)

    suspend fun remove(id: String) = store.remove(id)

    suspend fun output(hostId: String, paneId: String): String = core.output(hostId, paneId, null)

    /**
     * The agent's conversation after the cursor [after] (or its recent part), on the branch
     * continuing from [branch] rather than the agent's current one when given; null when the host
     * has no transcript for it.
     */
    suspend fun transcript(hostId: String, paneId: String, after: String?, branch: String?): TranscriptRecord? =
        core.transcript(hostId, paneId, after, branch)

    /** Attaches to [paneId]'s live terminal at [cols] × [rows]; its screen arrives at [listener]. */
    suspend fun openTerminal(
        hostId: String,
        paneId: String,
        cols: Int,
        rows: Int,
        listener: TerminalListener,
    ): TerminalSession = core.openTerminal(hostId, paneId, cols.toUShort(), rows.toUShort(), listener)

    suspend fun send(hostId: String, paneId: String, text: String?, keys: List<String>) =
        core.sendInput(hostId, paneId, text, keys)

    /** Closes the agent in [paneId] (its pane, or its tab or workspace if nothing else is there). */
    suspend fun closeSession(hostId: String, paneId: String) = core.closeSession(hostId, paneId)

    /**
     * Sends a file to [hostId] in chunks read from [source] (saved in a private temporary
     * directory there); returns its path on the host.
     */
    suspend fun upload(hostId: String, name: String, size: Long?, source: UploadSource): String =
        core.upload(hostId, name, size?.toULong(), source)

    /** Asks [hostId] to send this phone a test notification now. */
    suspend fun testPush(hostId: String) = core.testPush(hostId)

    suspend fun sessionOptions(hostId: String): SessionOptionsRecord = core.sessionOptions(hostId)

    /**
     * Starts [agent] in [cwd], with [model] and [profile] when given; returns once it is ready,
     * blocked, or slow to start (~30 s).
     */
    suspend fun startSession(
        hostId: String,
        agent: String,
        cwd: String,
        workspaceId: String?,
        prompt: String?,
        model: String? = null,
        profile: String? = null,
    ): SessionStartedRecord = core.startSession(hostId, NewSessionRecord(agent, cwd, workspaceId, prompt, model, profile))

    private companion object {
        const val TAG = "Kelpie"
    }
}

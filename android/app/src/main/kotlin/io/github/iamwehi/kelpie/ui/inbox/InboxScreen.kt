package io.github.iamwehi.kelpie.ui.inbox

import androidx.activity.compose.BackHandler
import androidx.compose.animation.animateColorAsState
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.background
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.LazyRow
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.Delete
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.SegmentedButton
import androidx.compose.material3.SegmentedButtonDefaults
import androidx.compose.material3.SingleChoiceSegmentedButtonRow
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.ExtendedFloatingActionButton
import androidx.compose.material3.FilterChip
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.material3.pulltorefresh.PullToRefreshBox
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.compositeOver
import androidx.compose.ui.platform.LocalResources
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.ViewModel
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.viewModelScope
import androidx.lifecycle.viewmodel.compose.viewModel
import io.github.iamwehi.kelpie.R
import io.github.iamwehi.kelpie.core.AgentRecord
import io.github.iamwehi.kelpie.core.AgentState
import io.github.iamwehi.kelpie.core.ConnectionStatus
import io.github.iamwehi.kelpie.core.HostRecord
import io.github.iamwehi.kelpie.core.KelpieException
import io.github.iamwehi.kelpie.data.HostsRepository
import io.github.iamwehi.kelpie.data.InboxGrouping
import io.github.iamwehi.kelpie.data.UiPreferences
import io.github.iamwehi.kelpie.ui.EmptyState
import io.github.iamwehi.kelpie.ui.Mascot
import io.github.iamwehi.kelpie.ui.SectionLabel
import io.github.iamwehi.kelpie.ui.StatusIndicator
import io.github.iamwehi.kelpie.ui.Tone
import io.github.iamwehi.kelpie.ui.color
import io.github.iamwehi.kelpie.ui.session.SHELL
import io.github.iamwehi.kelpie.ui.since
import io.github.iamwehi.kelpie.ui.statusLabel
import io.github.iamwehi.kelpie.ui.theme.LocalKelpieColors
import io.github.iamwehi.kelpie.ui.theme.MetaStyle
import io.github.iamwehi.kelpie.ui.title
import io.github.iamwehi.kelpie.ui.tone
import kotlinx.coroutines.async
import kotlinx.coroutines.awaitAll
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharingStarted
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.receiveAsFlow
import kotlinx.coroutines.flow.runningFold
import kotlinx.coroutines.flow.stateIn
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

/** How far along a host's connection is, as the inbox tells it. */
enum class HostLink { CONNECTED, CONNECTING, UNREACHABLE }

/** A host the inbox can be filtered by. */
data class HostFilter(val id: String, val label: String, val link: HostLink = HostLink.CONNECTED)

/** A workspace (on one host) the inbox can be narrowed to, or grouped by. */
data class WorkspaceFilter(val hostId: String, val workspaceId: String, val label: String, val hostLabel: String) {
    val key: String get() = "$hostId/$workspaceId"
}

data class InboxState(
    val agents: List<AgentRecord> = emptyList(),
    val hosts: List<HostFilter> = emptyList(),
    val selectedHost: String? = null,
    /** The workspaces of the agents the host filter leaves, to narrow further. */
    val workspaces: List<WorkspaceFilter> = emptyList(),
    /** [WorkspaceFilter.key] of the workspace shown alone. */
    val selectedWorkspace: String? = null,
    val grouping: InboxGrouping = InboxGrouping.STATUS,
    val refreshing: Boolean = false,
    val hasHosts: Boolean = false,
    /** The paired hosts are known (read from storage). */
    val loaded: Boolean = false,
    /** [keyOf] the agents picked (by holding one) to close together; empty: not picking. */
    val picked: Set<String> = emptySet(),
    /** The picked sessions are being closed. */
    val closing: Boolean = false,
) {
    val picking: Boolean get() = picked.isNotEmpty()

    /** Hosts not connected yet: their agents are still to come. */
    val connecting: List<HostFilter> get() = hosts.filter { it.link == HostLink.CONNECTING }
    val unreachable: List<HostFilter> get() = hosts.filter { it.link == HostLink.UNREACHABLE }
}

/** Identifies [agent] across hosts. */
fun keyOf(agent: AgentRecord): String = "${agent.hostId}/${agent.paneId}"

/** Of the [picked] keys, those of [agents] still shown: one that ended or was filtered away goes. */
fun stillPicked(picked: Set<String>, agents: List<AgentRecord>): Set<String> =
    if (picked.isEmpty()) picked else agents.map(::keyOf).filterTo(mutableSetOf()) { it in picked }

/** How closing the picked sessions went: how many closed, and the first failure's reason. */
data class Closed(val closed: Int, val failed: Int, val reason: String?)

/** Agents of the selected host (all hosts when `hostId` is null), keeping the inbox order. */
fun filterAgents(agents: List<AgentRecord>, hostId: String?): List<AgentRecord> =
    if (hostId == null) agents else agents.filter { it.hostId == hostId }

/** As [filterAgents], and of one workspace ([WorkspaceFilter.key]) when [workspace] is set. */
fun filterAgents(agents: List<AgentRecord>, hostId: String?, workspace: String?): List<AgentRecord> =
    filterAgents(agents, hostId).filter { workspace == null || workspaceOf(it).key == workspace }

fun workspaceOf(agent: AgentRecord) = WorkspaceFilter(agent.hostId, agent.workspaceId, agent.workspace, agent.hostLabel)

/**
 * The workspaces [agents] are in, by host and then name: a steady order, unlike the inbox's,
 * which follows what the agents are doing.
 */
fun workspacesOf(agents: List<AgentRecord>): List<WorkspaceFilter> =
    agents.map(::workspaceOf)
        .distinctBy { it.key }
        .sortedWith(compareBy({ it.hostLabel.lowercase() }, { it.label.lowercase() }, { it.workspaceId }))
        .let(::numberAlikes)

/**
 * Workspaces of one host with the same name told apart: the second is "name 2", and so on
 * (in the order of their ids, which stays put).
 */
private fun numberAlikes(workspaces: List<WorkspaceFilter>): List<WorkspaceFilter> {
    val seen = mutableMapOf<Pair<String, String>, Int>()
    return workspaces.map { workspace ->
        val n = seen.merge(workspace.hostId to workspace.label, 1, Int::plus)!!
        if (n == 1) workspace else workspace.copy(label = "${workspace.label} $n")
    }
}

/** The link a host is at, given its connection [status] and the link it was at before. */
fun linkOf(status: ConnectionStatus?, previous: HostLink?): HostLink = when (status) {
    is ConnectionStatus.Connected -> HostLink.CONNECTED
    is ConnectionStatus.Failed, is ConnectionStatus.Unauthorized -> HostLink.UNREACHABLE
    // Retrying a host that failed is not news: it stays unreachable until it answers.
    is ConnectionStatus.Connecting, is ConnectionStatus.Disconnected, null ->
        if (previous == HostLink.UNREACHABLE) HostLink.UNREACHABLE else HostLink.CONNECTING
}

/** The groups the inbox is split into, most pressing first. */
enum class InboxSection { ATTENTION, WORKING, DONE, QUIET }

fun sectionOf(state: AgentState): InboxSection = when (state) {
    AgentState.BLOCKED, AgentState.ERROR -> InboxSection.ATTENTION
    AgentState.WORKING -> InboxSection.WORKING
    AgentState.DONE -> InboxSection.DONE
    AgentState.IDLE, AgentState.UNKNOWN -> InboxSection.QUIET
}

/** Splits [agents] into the non-empty sections, keeping the inbox order within each. */
fun groupAgents(agents: List<AgentRecord>): List<Pair<InboxSection, List<AgentRecord>>> {
    val bySection = agents.groupBy { sectionOf(it.status) }
    return InboxSection.entries.mapNotNull { section -> bySection[section]?.let { section to it } }
}

/**
 * Splits [agents] by workspace, the workspace with the most pressing agent first (then the
 * inbox order); within each, the inbox order.
 */
fun groupByWorkspace(agents: List<AgentRecord>): List<Pair<WorkspaceFilter, List<AgentRecord>>> {
    val named = workspacesOf(agents).associateBy { it.key }
    return agents.groupBy { workspaceOf(it).key }
        .values
        .sortedBy { members -> members.minOf { sectionOf(it.status).ordinal } }
        .map { members -> named.getValue(workspaceOf(members.first()).key) to members }
}

private data class Loaded(
    val agents: List<AgentRecord>,
    val hosts: List<HostRecord>,
    val links: Map<String, HostLink>,
    val loaded: Boolean,
)

private data class Selection(val host: String? = null, val workspace: String? = null)

class InboxViewModel(private val repository: HostsRepository, private val preferences: UiPreferences) : ViewModel() {
    private val selection = MutableStateFlow(Selection())
    private val refreshing = MutableStateFlow(false)
    private val picked = MutableStateFlow<Set<String>>(emptySet())
    private val closing = MutableStateFlow(false)
    private val closedEvents = Channel<Closed>(Channel.BUFFERED)

    /** Emitted when closing the picked sessions has finished. */
    val closed = closedEvents.receiveAsFlow()
    private val links = repository.hostStates.runningFold(emptyMap<String, HostLink>()) { previous, states ->
        states.associate { it.id to linkOf(it.status, previous[it.id]) }
    }

    val state: StateFlow<InboxState> = combine(
        combine(repository.agents, repository.hosts, links, repository.hostsLoaded) { agents, hosts, hostLinks, loaded ->
            Loaded(agents, hosts, hostLinks, loaded)
        },
        selection,
        combine(refreshing, picked, closing) { r, p, c -> Triple(r, p, c) },
        preferences.inboxGrouping,
    ) { (agents, hosts, hostLinks, loaded), chosen, (isRefreshing, pickedKeys, isClosing), grouping ->
        val host = chosen.host?.takeIf { id -> hosts.any { it.id == id } }
        val ofHost = filterAgents(agents, host)
        val workspaces = workspacesOf(ofHost)
        val workspace = chosen.workspace?.takeIf { key -> workspaces.any { it.key == key } }
        val shown = filterAgents(ofHost, null, workspace)
        InboxState(
            agents = shown,
            hosts = hosts.map { HostFilter(it.id, it.label, hostLinks[it.id] ?: HostLink.CONNECTING) },
            selectedHost = host,
            workspaces = workspaces,
            selectedWorkspace = workspace,
            grouping = grouping,
            refreshing = isRefreshing,
            hasHosts = hosts.isNotEmpty(),
            loaded = loaded,
            picked = stillPicked(pickedKeys, shown),
            closing = isClosing,
        )
    }.stateIn(viewModelScope, SharingStarted.WhileSubscribed(5_000), InboxState())

    /** Shows one host's agents (all when null); the workspace chosen on another host goes. */
    fun select(hostId: String?) {
        selection.value = Selection(host = hostId)
    }

    fun selectWorkspace(key: String?) {
        selection.value = selection.value.copy(workspace = key)
    }

    /** Adds [agent] to the picked ones, or takes it out. */
    fun togglePick(agent: AgentRecord) {
        val key = keyOf(agent)
        picked.update { current -> stillPicked(current, state.value.agents).let { if (key in it) it - key else it + key } }
    }

    fun pickAll() {
        picked.value = state.value.agents.mapTo(mutableSetOf(), ::keyOf)
    }

    fun clearPicks() {
        picked.value = emptySet()
    }

    /**
     * Closes the picked sessions, all at once. Those that could not be closed stay picked; [closed]
     * says how it went.
     */
    fun closePicked() {
        if (closing.value) return
        val current = state.value
        val targets = current.agents.filter { keyOf(it) in current.picked }
        if (targets.isEmpty()) return
        closing.value = true
        viewModelScope.launch {
            val failures = targets.map { agent ->
                async {
                    try {
                        repository.closeSession(agent.hostId, agent.paneId)
                        null
                    } catch (e: KelpieException) {
                        agent to (e.message ?: e.toString())
                    }
                }
            }.awaitAll().filterNotNull()
            picked.value = failures.mapTo(mutableSetOf()) { keyOf(it.first) }
            closing.value = false
            closedEvents.send(Closed(targets.size - failures.size, failures.size, failures.firstOrNull()?.second))
        }
    }

    fun setGrouping(grouping: InboxGrouping) {
        viewModelScope.launch { preferences.setInboxGrouping(grouping) }
    }

    fun refresh() {
        repository.refresh()
        viewModelScope.launch {
            refreshing.value = true
            delay(800)
            refreshing.value = false
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun InboxScreen(
    repository: HostsRepository,
    preferences: UiPreferences,
    selected: Pair<String, String>?,
    onOpen: (AgentRecord) -> Unit,
    onAddHost: () -> Unit,
    onNewSession: (hostId: String?) -> Unit,
) {
    val vm = viewModel { InboxViewModel(repository, preferences) }
    val state by vm.state.collectAsStateWithLifecycle()
    val colors = LocalKelpieColors.current
    val snackbar = remember { SnackbarHostState() }
    val scope = rememberCoroutineScope()
    val resources = LocalResources.current
    var confirming by remember { mutableStateOf(false) }
    BackHandler(enabled = state.picking) { vm.clearPicks() }
    LaunchedEffect(vm) {
        vm.closed.collect { result ->
            snackbar.showSnackbar(
                if (result.failed > 0) {
                    resources.getQuantityString(R.plurals.sessions_close_failed, result.failed, result.failed, result.reason.orEmpty())
                } else {
                    resources.getQuantityString(R.plurals.sessions_closed, result.closed, result.closed)
                },
            )
        }
    }
    fun closePicked() {
        scope.launch { if (preferences.confirmClose.first()) confirming = true else vm.closePicked() }
    }
    // Keeps "5 minutes ago" current.
    val now by produceState(System.currentTimeMillis()) {
        while (true) {
            delay(30_000)
            value = System.currentTimeMillis()
        }
    }
    val groups = remember(state.agents) { groupAgents(state.agents) }
    val byWorkspace = remember(state.agents) { groupByWorkspace(state.agents) }
    // Grouping by workspace is moot when one workspace is shown.
    val grouped = state.grouping == InboxGrouping.WORKSPACE && state.selectedWorkspace == null
    val sectionNames = InboxSection.entries.associateWith { sectionName(it) }
    val sections: List<Triple<String, String, List<AgentRecord>>> = if (grouped) {
        byWorkspace.map { (workspace, agents) ->
            val name = if (state.selectedHost == null && state.hosts.size > 1) {
                "${workspace.label} · ${workspace.hostLabel}"
            } else {
                workspace.label
            }
            Triple("ws:${workspace.key}", name, agents)
        }
    } else {
        groups.map { (section, agents) -> Triple(section.name, sectionNames.getValue(section), agents) }
    }
    Scaffold(
        topBar = {
            if (state.picking) {
                TopAppBar(
                    title = { Text(pluralStringResource(R.plurals.inbox_picked, state.picked.size, state.picked.size)) },
                    navigationIcon = {
                        IconButton(onClick = vm::clearPicks) {
                            Icon(Icons.Filled.Close, contentDescription = stringResource(R.string.cancel))
                        }
                    },
                    actions = {
                        if (state.picked.size < state.agents.size) {
                            TextButton(onClick = vm::pickAll, enabled = !state.closing) { Text(stringResource(R.string.select_all)) }
                        }
                        if (state.closing) {
                            CircularProgressIndicator(Modifier.padding(horizontal = 12.dp).size(22.dp), strokeWidth = 2.5.dp)
                        } else {
                            IconButton(onClick = ::closePicked) {
                                Icon(
                                    Icons.Filled.Delete,
                                    contentDescription = stringResource(R.string.close_picked),
                                    tint = MaterialTheme.colorScheme.error,
                                )
                            }
                        }
                    },
                    colors = TopAppBarDefaults.topAppBarColors(containerColor = MaterialTheme.colorScheme.surfaceContainerHigh),
                )
            }
        },
        snackbarHost = { SnackbarHost(snackbar) },
        floatingActionButton = {
            if (state.hasHosts && !state.picking) {
                ExtendedFloatingActionButton(
                    onClick = { onNewSession(state.selectedHost) },
                    icon = { Icon(Icons.Filled.Add, contentDescription = null) },
                    text = { Text(stringResource(R.string.new_session)) },
                    containerColor = colors.accent,
                    contentColor = colors.onAccent,
                )
            }
        },
    ) { padding ->
        PullToRefreshBox(
            isRefreshing = state.refreshing,
            onRefresh = vm::refresh,
            modifier = Modifier.fillMaxSize().padding(padding),
        ) {
            if (!state.loaded) {
                Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) { CircularProgressIndicator() }
            } else if (!state.hasHosts) {
                EmptyState(stringResource(R.string.inbox_no_hosts_title), stringResource(R.string.inbox_no_hosts)) {
                    Button(onClick = onAddHost) { Text(stringResource(R.string.add_host)) }
                }
            } else {
                LazyColumn(
                    Modifier.fillMaxSize(),
                    contentPadding = PaddingValues(start = 16.dp, end = 16.dp, top = 8.dp, bottom = 96.dp),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    item(key = "summary") { Summary(state.agents, loading = state.connecting.isNotEmpty()) }
                    if (state.connecting.isNotEmpty() || state.unreachable.isNotEmpty()) {
                        item(key = "links") { Links(state.connecting, state.unreachable, Modifier.animateItem()) }
                    }
                    if (state.hosts.size > 1) {
                        item(key = "hosts") {
                            ChipRow {
                                item {
                                    FilterChip(
                                        selected = state.selectedHost == null,
                                        onClick = { vm.select(null) },
                                        label = { Text(stringResource(R.string.all_hosts)) },
                                        shape = CircleShape,
                                    )
                                }
                                items(state.hosts, key = { it.id }) { host ->
                                    FilterChip(
                                        selected = state.selectedHost == host.id,
                                        onClick = { vm.select(host.id) },
                                        label = { Text(host.label) },
                                        leadingIcon = { LinkMark(host.link) },
                                        shape = CircleShape,
                                    )
                                }
                            }
                        }
                    }
                    if (state.workspaces.size > 1) {
                        item(key = "workspaces") {
                            WorkspaceRow(
                                state = state,
                                onSelect = vm::selectWorkspace,
                                onGrouping = vm::setGrouping,
                                modifier = Modifier.animateItem(),
                            )
                        }
                    }
                    sections.forEach { (key, name, agents) ->
                        item(key = key) {
                            SectionLabel(
                                name,
                                Modifier.animateItem().padding(start = 4.dp, top = 12.dp, bottom = 2.dp),
                                count = agents.size,
                                color = if (key == InboxSection.ATTENTION.name) {
                                    Tone.WARN.color()
                                } else {
                                    MaterialTheme.colorScheme.onSurfaceVariant
                                },
                            )
                        }
                        items(agents, key = { "${it.hostId}/${it.paneId}" }) { agent ->
                            AgentCard(
                                agent,
                                now,
                                selected = selected == agent.hostId to agent.paneId,
                                picked = keyOf(agent) in state.picked,
                                onClick = { if (state.picking) vm.togglePick(agent) else onOpen(agent) },
                                onLongClick = { vm.togglePick(agent) },
                                modifier = Modifier.animateItem(),
                            )
                        }
                    }
                }
            }
        }
    }
    if (confirming) {
        ConfirmClose(
            count = state.picked.size,
            onConfirm = {
                confirming = false
                vm.closePicked()
            },
            onDismiss = { confirming = false },
        )
    }
}

@Composable
private fun sectionName(section: InboxSection): String = stringResource(sectionLabel(section))

/** Asks before closing [count] picked sessions. */
@Composable
private fun ConfirmClose(count: Int, onConfirm: () -> Unit, onDismiss: () -> Unit) {
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text(pluralStringResource(R.plurals.close_sessions_title, count, count)) },
        text = { Text(stringResource(R.string.close_sessions_text)) },
        confirmButton = {
            TextButton(onClick = onConfirm) {
                Text(stringResource(R.string.close_session), color = MaterialTheme.colorScheme.error)
            }
        },
        dismissButton = { TextButton(onClick = onDismiss) { Text(stringResource(R.string.cancel)) } },
    )
}

/** Filter chips in one line, centered when they fit and scrolling when they do not. */
@Composable
private fun ChipRow(modifier: Modifier = Modifier, content: LazyListScope.() -> Unit) {
    LazyRow(
        modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.spacedBy(8.dp, Alignment.CenterHorizontally),
        verticalAlignment = Alignment.CenterVertically,
        content = content,
    )
}

/** On a host's chip: a spinner while it connects, a red dot when it cannot be reached. */
@Composable
private fun LinkMark(link: HostLink) {
    when (link) {
        HostLink.CONNECTED -> {}
        HostLink.CONNECTING -> CircularProgressIndicator(Modifier.size(14.dp), strokeWidth = 2.dp)
        HostLink.UNREACHABLE -> Box(Modifier.size(8.dp).background(Tone.BAD.color(), CircleShape))
    }
}

/** "Connecting to …" while hosts are still on their way, and which cannot be reached. */
@Composable
private fun Links(connecting: List<HostFilter>, unreachable: List<HostFilter>, modifier: Modifier = Modifier) {
    val scheme = MaterialTheme.colorScheme
    Column(
        modifier.fillMaxWidth().padding(vertical = 2.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.spacedBy(4.dp),
    ) {
        if (connecting.isNotEmpty()) {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                CircularProgressIndicator(Modifier.size(14.dp), strokeWidth = 2.dp)
                Text(
                    stringResource(R.string.inbox_connecting, connecting.joinToString(", ") { it.label }),
                    style = MetaStyle,
                    color = scheme.onSurfaceVariant,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }
        if (unreachable.isNotEmpty()) {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                Box(Modifier.size(8.dp).background(Tone.BAD.color(), CircleShape))
                Text(
                    stringResource(R.string.inbox_unreachable, unreachable.joinToString(", ") { it.label }),
                    style = MetaStyle,
                    color = scheme.onSurfaceVariant,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }
    }
}

/** The workspaces to narrow the inbox to, and the switch between grouping by status and by workspace. */
@Composable
private fun WorkspaceRow(
    state: InboxState,
    onSelect: (String?) -> Unit,
    onGrouping: (InboxGrouping) -> Unit,
    modifier: Modifier = Modifier,
) {
    // Across hosts, a workspace's name may not say which host it is on.
    val showHost = state.selectedHost == null && state.hosts.size > 1
    Column(modifier, verticalArrangement = Arrangement.spacedBy(6.dp), horizontalAlignment = Alignment.CenterHorizontally) {
        ChipRow {
            item(key = "all") {
                FilterChip(
                    selected = state.selectedWorkspace == null,
                    onClick = { onSelect(null) },
                    label = { Text(stringResource(R.string.all_workspaces)) },
                    shape = CircleShape,
                )
            }
            items(state.workspaces, key = { it.key }) { workspace ->
                FilterChip(
                    selected = state.selectedWorkspace == workspace.key,
                    onClick = { onSelect(if (state.selectedWorkspace == workspace.key) null else workspace.key) },
                    label = {
                        Text(workspace.label)
                        if (showHost) {
                            Text(
                                " · ${workspace.hostLabel}",
                                style = MetaStyle,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                        }
                    },
                    shape = CircleShape,
                )
            }
        }
        if (state.selectedWorkspace == null) {
            SingleChoiceSegmentedButtonRow {
                listOf(InboxGrouping.STATUS to R.string.group_by_status, InboxGrouping.WORKSPACE to R.string.group_by_workspace)
                    .forEachIndexed { index, (grouping, label) ->
                        SegmentedButton(
                            selected = state.grouping == grouping,
                            onClick = { onGrouping(grouping) },
                            shape = SegmentedButtonDefaults.itemShape(index, 2),
                            icon = {},
                            label = { Text(stringResource(label), style = MaterialTheme.typography.labelMedium) },
                        )
                    }
            }
        }
    }
}

private fun sectionLabel(section: InboxSection): Int = when (section) {
    InboxSection.ATTENTION -> R.string.status_blocked
    InboxSection.WORKING -> R.string.status_working
    InboxSection.DONE -> R.string.section_done
    InboxSection.QUIET -> R.string.status_idle
}

/** The header card: how many agents are waiting (amber when any are), and what the rest are doing. */
@Composable
private fun Summary(all: List<AgentRecord>, loading: Boolean) {
    val colors = LocalKelpieColors.current
    val scheme = MaterialTheme.colorScheme
    // Plain shells are counted apart: they have no status to tell.
    val (shells, agents) = all.partition { it.agent == SHELL }
    val counts = InboxSection.entries.associateWith { section -> agents.count { sectionOf(it.status) == section } }
    val waiting = counts.getValue(InboxSection.ATTENTION)
    val container by animateColorAsState(if (waiting > 0) colors.accent else scheme.surfaceContainerHigh, label = "container")
    val content by animateColorAsState(if (waiting > 0) colors.onAccent else scheme.onSurface, label = "content")
    val rest = listOf(
        InboxSection.WORKING to R.plurals.count_working,
        InboxSection.DONE to R.plurals.count_done,
        InboxSection.QUIET to R.plurals.count_idle,
    ).filter { (section, _) -> counts.getValue(section) > 0 }
        .map { (section, label) -> pluralStringResource(label, counts.getValue(section), counts.getValue(section)) }
        .plus(listOfNotNull(shells.size.takeIf { it > 0 }?.let { pluralStringResource(R.plurals.count_terminals, it, it) }))
        // A count wraps whole, never between its number and its word.
        .joinToString(" · ") { it.replace(' ', '\u00A0') }

    Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
        Surface(color = container, contentColor = content, shape = MaterialTheme.shapes.extraLarge) {
            Row(
                Modifier.fillMaxWidth().padding(start = 22.dp, end = 16.dp, top = 18.dp, bottom = 18.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    SectionLabel(stringResource(R.string.inbox), color = content.copy(alpha = 0.7f))
                    Text(
                        when {
                            waiting > 0 -> pluralStringResource(R.plurals.inbox_need_you, waiting, waiting)
                            agents.isEmpty() && loading -> stringResource(R.string.inbox_connecting_title)
                            agents.isEmpty() -> stringResource(R.string.inbox_no_agents)
                            // "All quiet" would be wrong while some are still at work.
                            counts.getValue(InboxSection.WORKING) > 0 -> stringResource(R.string.inbox_nothing_needs_you)
                            else -> stringResource(R.string.inbox_all_quiet)
                        },
                        style = MaterialTheme.typography.headlineMedium,
                    )
                    if (rest.isNotEmpty()) {
                        Text(rest, style = MetaStyle, color = content.copy(alpha = 0.75f))
                    }
                }
                Mascot(size = 64.dp)
            }
        }
        if (agents.isNotEmpty()) {
            Row(Modifier.fillMaxWidth().padding(horizontal = 4.dp), horizontalArrangement = Arrangement.spacedBy(3.dp)) {
                listOf(Tone.WARN, Tone.BAD, Tone.ACTIVE, Tone.GOOD, Tone.MUTED).forEach { tone ->
                    val count = agents.count { it.status.tone() == tone }
                    if (count > 0) {
                        Box(Modifier.weight(count.toFloat()).height(6.dp).background(tone.color(), CircleShape))
                    }
                }
            }
        }
    }
}

/** An agent in the inbox: tap opens it (or, while picking, picks it); holding it picks it. */
@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun AgentCard(
    agent: AgentRecord,
    now: Long,
    selected: Boolean,
    picked: Boolean,
    onClick: () -> Unit,
    onLongClick: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val scheme = MaterialTheme.colorScheme
    val tone = agent.status.tone()
    val color = tone.color()
    val urgent = tone == Tone.WARN || tone == Tone.BAD
    val shape = MaterialTheme.shapes.large
    Surface(
        shape = shape,
        color = when {
            picked -> scheme.secondaryContainer
            selected -> scheme.surfaceContainerHighest
            urgent -> color.copy(alpha = 0.12f).compositeOver(scheme.surfaceContainer)
            else -> scheme.surfaceContainer
        },
        border = when {
            picked || selected -> BorderStroke(2.dp, scheme.primary)
            urgent -> BorderStroke(1.dp, color.copy(alpha = 0.45f))
            else -> null
        },
        modifier = modifier
            .fillMaxWidth()
            .clip(shape)
            .combinedClickable(
                onClick = onClick,
                onLongClick = onLongClick,
                onLongClickLabel = stringResource(R.string.pick_session),
            ),
    ) {
        Row(
            Modifier.padding(14.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(14.dp),
        ) {
            if (picked) {
                Box(Modifier.size(42.dp).background(scheme.primary, CircleShape), contentAlignment = Alignment.Center) {
                    Icon(Icons.Filled.Check, contentDescription = null, tint = scheme.onPrimary)
                }
            } else {
                Box(Modifier.size(42.dp).background(color.copy(alpha = 0.14f), CircleShape), contentAlignment = Alignment.Center) {
                    StatusIndicator(tone)
                }
            }
            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(3.dp)) {
                Text(agent.title(), style = MaterialTheme.typography.titleMedium, maxLines = 1, overflow = TextOverflow.Ellipsis)
                Text(
                    stringResource(R.string.agent_location, agent.hostLabel, agent.workspace, agent.tab),
                    style = MetaStyle,
                    color = scheme.onSurfaceVariant,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
            Column(horizontalAlignment = Alignment.End, verticalArrangement = Arrangement.spacedBy(3.dp)) {
                Text(
                    if (agent.agent == SHELL) stringResource(R.string.session_terminal) else stringResource(statusLabel(agent.status)),
                    style = MaterialTheme.typography.labelMedium,
                    fontWeight = FontWeight.SemiBold,
                    color = color,
                )
                Text(since(agent.statusSinceMs, now), style = MaterialTheme.typography.labelSmall, color = scheme.onSurfaceVariant)
            }
        }
    }
}

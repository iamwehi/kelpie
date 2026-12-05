package io.github.iamwehi.kelpie.ui.inbox

import androidx.compose.animation.animateColorAsState
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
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
import androidx.compose.foundation.lazy.LazyRow
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Add
import androidx.compose.material3.Button
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.ExtendedFloatingActionButton
import androidx.compose.material3.FilterChip
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.pulltorefresh.PullToRefreshBox
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.compositeOver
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
import io.github.iamwehi.kelpie.data.HostsRepository
import io.github.iamwehi.kelpie.ui.EmptyState
import io.github.iamwehi.kelpie.ui.Mascot
import io.github.iamwehi.kelpie.ui.SectionLabel
import io.github.iamwehi.kelpie.ui.StatusIndicator
import io.github.iamwehi.kelpie.ui.Tone
import io.github.iamwehi.kelpie.ui.color
import io.github.iamwehi.kelpie.ui.since
import io.github.iamwehi.kelpie.ui.statusLabel
import io.github.iamwehi.kelpie.ui.theme.LocalKelpieColors
import io.github.iamwehi.kelpie.ui.theme.MetaStyle
import io.github.iamwehi.kelpie.ui.title
import io.github.iamwehi.kelpie.ui.tone
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharingStarted
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.stateIn
import kotlinx.coroutines.launch

/** A host the inbox can be filtered by. */
data class HostFilter(val id: String, val label: String)

data class InboxState(
    val agents: List<AgentRecord> = emptyList(),
    val hosts: List<HostFilter> = emptyList(),
    val selectedHost: String? = null,
    val refreshing: Boolean = false,
    val hasHosts: Boolean = false,
)

/** Agents of the selected host (all hosts when `hostId` is null), keeping the inbox order. */
fun filterAgents(agents: List<AgentRecord>, hostId: String?): List<AgentRecord> =
    if (hostId == null) agents else agents.filter { it.hostId == hostId }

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

class InboxViewModel(private val repository: HostsRepository) : ViewModel() {
    private val selected = MutableStateFlow<String?>(null)
    private val refreshing = MutableStateFlow(false)

    val state: StateFlow<InboxState> = combine(
        repository.agents,
        repository.hosts,
        selected,
        refreshing,
    ) { agents, hosts, selectedHost, isRefreshing ->
        val host = selectedHost?.takeIf { id -> hosts.any { it.id == id } }
        InboxState(
            agents = filterAgents(agents, host),
            hosts = hosts.map { HostFilter(it.id, it.label) },
            selectedHost = host,
            refreshing = isRefreshing,
            hasHosts = hosts.isNotEmpty(),
        )
    }.stateIn(viewModelScope, SharingStarted.WhileSubscribed(5_000), InboxState())

    fun select(hostId: String?) {
        selected.value = hostId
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
    selected: Pair<String, String>?,
    onOpen: (AgentRecord) -> Unit,
    onAddHost: () -> Unit,
    onNewSession: (hostId: String?) -> Unit,
) {
    val vm = viewModel { InboxViewModel(repository) }
    val state by vm.state.collectAsStateWithLifecycle()
    val colors = LocalKelpieColors.current
    // Keeps "5 minutes ago" current.
    val now by produceState(System.currentTimeMillis()) {
        while (true) {
            delay(30_000)
            value = System.currentTimeMillis()
        }
    }
    val groups = remember(state.agents) { groupAgents(state.agents) }
    Scaffold(
        floatingActionButton = {
            if (state.hasHosts) {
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
            if (!state.hasHosts) {
                EmptyState(stringResource(R.string.inbox_no_hosts_title), stringResource(R.string.inbox_no_hosts)) {
                    Button(onClick = onAddHost) { Text(stringResource(R.string.add_host)) }
                }
            } else {
                LazyColumn(
                    Modifier.fillMaxSize(),
                    contentPadding = PaddingValues(start = 16.dp, end = 16.dp, top = 8.dp, bottom = 96.dp),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    item(key = "summary") { Summary(state.agents) }
                    if (state.hosts.size > 1) {
                        item(key = "hosts") {
                            LazyRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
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
                                        shape = CircleShape,
                                    )
                                }
                            }
                        }
                    }
                    groups.forEach { (section, agents) ->
                        item(key = section.name) {
                            SectionLabel(
                                stringResource(sectionLabel(section)),
                                Modifier.animateItem().padding(start = 4.dp, top = 12.dp, bottom = 2.dp),
                                count = agents.size,
                                color = if (section == InboxSection.ATTENTION) {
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
                                onClick = { onOpen(agent) },
                                modifier = Modifier.animateItem(),
                            )
                        }
                    }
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
private fun Summary(agents: List<AgentRecord>) {
    val colors = LocalKelpieColors.current
    val scheme = MaterialTheme.colorScheme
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
        .joinToString(" · ")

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
                            agents.isEmpty() -> stringResource(R.string.inbox_no_agents)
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

@Composable
private fun AgentCard(
    agent: AgentRecord,
    now: Long,
    selected: Boolean,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val scheme = MaterialTheme.colorScheme
    val tone = agent.status.tone()
    val color = tone.color()
    val urgent = tone == Tone.WARN || tone == Tone.BAD
    Surface(
        onClick = onClick,
        shape = MaterialTheme.shapes.large,
        color = when {
            selected -> scheme.surfaceContainerHighest
            urgent -> color.copy(alpha = 0.12f).compositeOver(scheme.surfaceContainer)
            else -> scheme.surfaceContainer
        },
        border = when {
            selected -> BorderStroke(2.dp, scheme.primary)
            urgent -> BorderStroke(1.dp, color.copy(alpha = 0.45f))
            else -> null
        },
        modifier = modifier.fillMaxWidth(),
    ) {
        Row(
            Modifier.padding(14.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(14.dp),
        ) {
            Box(Modifier.size(42.dp).background(color.copy(alpha = 0.14f), CircleShape), contentAlignment = Alignment.Center) {
                StatusIndicator(tone)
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
                    stringResource(statusLabel(agent.status)),
                    style = MaterialTheme.typography.labelMedium,
                    fontWeight = FontWeight.SemiBold,
                    color = color,
                )
                Text(since(agent.statusSinceMs, now), style = MaterialTheme.typography.labelSmall, color = scheme.onSurfaceVariant)
            }
        }
    }
}

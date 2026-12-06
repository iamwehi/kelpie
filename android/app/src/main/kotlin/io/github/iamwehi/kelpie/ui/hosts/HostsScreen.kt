package io.github.iamwehi.kelpie.ui.hosts

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.Delete
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.ExtendedFloatingActionButton
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import io.github.iamwehi.kelpie.R
import io.github.iamwehi.kelpie.core.ConnectionStatus
import io.github.iamwehi.kelpie.core.HostRecord
import io.github.iamwehi.kelpie.core.HostStateRecord
import io.github.iamwehi.kelpie.data.HostsRepository
import io.github.iamwehi.kelpie.ui.EmptyState
import io.github.iamwehi.kelpie.ui.StatusIndicator
import io.github.iamwehi.kelpie.ui.Tone
import io.github.iamwehi.kelpie.ui.color
import io.github.iamwehi.kelpie.ui.theme.LocalKelpieColors
import io.github.iamwehi.kelpie.ui.theme.MetaStyle
import kotlinx.coroutines.launch

/** One line describing a host's connection. */
@Composable
fun connectionText(state: HostStateRecord?): String = when (val status = state?.status) {
    null, ConnectionStatus.Disconnected -> stringResource(R.string.host_disconnected)
    ConnectionStatus.Connecting -> stringResource(R.string.host_connecting)
    ConnectionStatus.Connected -> when {
        !state.herdrConnected -> stringResource(R.string.host_connected_no_server, state.herdrServer ?: "herdr")
        state.postQuantum == true -> stringResource(R.string.host_connected_pq)
        else -> stringResource(R.string.host_connected_classic)
    }
    ConnectionStatus.Unauthorized -> stringResource(R.string.host_unauthorized)
    is ConnectionStatus.Failed -> status.message.replaceFirstChar { it.uppercase() }
}

/** How a host's connection is doing, for its color and glyph. */
fun connectionTone(state: HostStateRecord?): Tone = when (state?.status) {
    null, ConnectionStatus.Disconnected -> Tone.MUTED
    ConnectionStatus.Connecting -> Tone.ACTIVE
    ConnectionStatus.Connected -> if (state.herdrConnected) Tone.GOOD else Tone.WARN
    ConnectionStatus.Unauthorized -> Tone.WARN
    is ConnectionStatus.Failed -> Tone.BAD
}

@Composable
fun HostsScreen(
    repository: HostsRepository,
    selected: String?,
    onAddHost: () -> Unit,
    onOpenHost: (String) -> Unit,
) {
    val hosts by repository.hosts.collectAsStateWithLifecycle()
    val states by repository.hostStates.collectAsStateWithLifecycle()
    val agents by repository.agents.collectAsStateWithLifecycle()
    var removing by remember { mutableStateOf<HostRecord?>(null) }
    val scope = rememberCoroutineScope()
    val colors = LocalKelpieColors.current
    Scaffold(
        floatingActionButton = {
            ExtendedFloatingActionButton(
                onClick = onAddHost,
                icon = { Icon(Icons.Filled.Add, contentDescription = null) },
                text = { Text(stringResource(R.string.add_host)) },
                containerColor = colors.accent,
                contentColor = colors.onAccent,
            )
        },
    ) { padding ->
        if (hosts.isEmpty()) {
            EmptyState(
                stringResource(R.string.hosts_empty_title),
                stringResource(R.string.inbox_no_hosts),
                Modifier.padding(padding),
            )
        } else {
            LazyColumn(
                Modifier.fillMaxSize().padding(padding),
                contentPadding = PaddingValues(start = 16.dp, end = 16.dp, top = 8.dp, bottom = 96.dp),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                item(key = "header") {
                    val connected = hosts.count { host ->
                        states.firstOrNull { it.id == host.id }?.status == ConnectionStatus.Connected
                    }
                    Column(Modifier.padding(start = 4.dp, top = 12.dp, bottom = 8.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                        Text(stringResource(R.string.hosts), style = MaterialTheme.typography.headlineLarge)
                        Text(
                            pluralStringResource(R.plurals.hosts_connected, hosts.size, connected, hosts.size),
                            style = MetaStyle,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                }
                items(hosts, key = { it.id }) { host ->
                    HostCard(
                        host,
                        state = states.firstOrNull { it.id == host.id },
                        agentCount = agents.count { it.hostId == host.id },
                        selected = host.id == selected,
                        onClick = { onOpenHost(host.id) },
                        onRemove = { removing = host },
                        modifier = Modifier.animateItem(),
                    )
                }
            }
        }
    }
    removing?.let { host ->
        AlertDialog(
            onDismissRequest = { removing = null },
            title = { Text(stringResource(R.string.remove_host_title, host.label)) },
            text = { Text(stringResource(R.string.remove_host_text)) },
            confirmButton = {
                TextButton(onClick = {
                    scope.launch { repository.remove(host.id) }
                    removing = null
                }) { Text(stringResource(R.string.remove)) }
            },
            dismissButton = { TextButton(onClick = { removing = null }) { Text(stringResource(R.string.cancel)) } },
        )
    }
}

@Composable
private fun HostCard(
    host: HostRecord,
    state: HostStateRecord?,
    agentCount: Int,
    selected: Boolean,
    onClick: () -> Unit,
    onRemove: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val scheme = MaterialTheme.colorScheme
    val tone = connectionTone(state)
    val color = tone.color()
    Surface(
        onClick = onClick,
        shape = MaterialTheme.shapes.large,
        color = if (selected) scheme.surfaceContainerHighest else scheme.surfaceContainer,
        border = if (selected) BorderStroke(2.dp, scheme.primary) else null,
        modifier = modifier.fillMaxWidth(),
    ) {
        Row(
            Modifier.padding(start = 14.dp, top = 14.dp, bottom = 14.dp, end = 4.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(14.dp),
        ) {
            Box {
                Box(
                    Modifier.size(48.dp).background(color.copy(alpha = 0.16f), MaterialTheme.shapes.medium),
                    contentAlignment = Alignment.Center,
                ) {
                    Text(
                        host.label.trim().take(1).uppercase(),
                        style = MaterialTheme.typography.titleLarge,
                        fontWeight = FontWeight.Black,
                        color = color,
                    )
                }
                Box(
                    Modifier.align(Alignment.BottomEnd).offset(x = 5.dp, y = 5.dp).size(22.dp).background(scheme.surface, CircleShape),
                    contentAlignment = Alignment.Center,
                ) {
                    StatusIndicator(tone, size = 16.dp)
                }
            }
            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(3.dp)) {
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    Text(
                        host.label,
                        style = MaterialTheme.typography.titleMedium,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.weight(1f, fill = false),
                    )
                    if (agentCount > 0) {
                        Text(
                            pluralStringResource(R.plurals.agent_count, agentCount, agentCount),
                            style = MaterialTheme.typography.labelSmall,
                            color = scheme.onSurfaceVariant,
                            maxLines = 1,
                            modifier = Modifier.background(scheme.surfaceContainerHighest, CircleShape).padding(horizontal = 8.dp, vertical = 3.dp),
                        )
                    }
                }
                val last = host.hops.last()
                val jumps = host.hops.size - 1
                Text(
                    "${last.user}@${last.host}" + if (jumps > 0) " · " + pluralStringResource(R.plurals.via_jumps, jumps, jumps) else "",
                    style = MetaStyle,
                    color = scheme.onSurfaceVariant,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                Text(connectionText(state), style = MaterialTheme.typography.bodySmall, color = color)
            }
            IconButton(onClick = onRemove) {
                Icon(Icons.Filled.Delete, contentDescription = stringResource(R.string.remove_host), tint = scheme.onSurfaceVariant)
            }
        }
    }
}

package io.github.iamwehi.kelpie.ui.session

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Close
import androidx.compose.material3.AssistChip
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilterChip
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.viewmodel.compose.viewModel
import io.github.iamwehi.kelpie.R
import io.github.iamwehi.kelpie.data.HostsRepository
import io.github.iamwehi.kelpie.data.UiPreferences
import io.github.iamwehi.kelpie.ui.SectionLabel
import io.github.iamwehi.kelpie.ui.theme.LocalKelpieColors
import io.github.iamwehi.kelpie.ui.theme.MetaStyle
import io.github.iamwehi.kelpie.ui.theme.Mono

/**
 * Where a started session went, and the prompt left to send if the agent was not ready; [shell]
 * when it is a plain shell, best used in the terminal.
 */
data class StartedSession(val hostId: String, val paneId: String, val draft: String?, val shell: Boolean = false)

/** Agents shown before "More agents". */
private const val FEATURED_AGENTS = 6

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun NewSessionScreen(
    repository: HostsRepository,
    preferences: UiPreferences,
    initialHost: String?,
    onClose: () -> Unit,
    onStarted: (StartedSession) -> Unit,
) {
    val vm = viewModel { NewSessionViewModel(repository, preferences, initialHost) }
    val state by vm.state.collectAsStateWithLifecycle()
    var allAgents by rememberSaveable { mutableStateOf(false) }
    LaunchedEffect(vm) { vm.started.collect(onStarted) }

    Scaffold(
        topBar = {
            TopAppBar(
                title = { Text(stringResource(R.string.new_session)) },
                navigationIcon = {
                    IconButton(onClick = onClose) {
                        Icon(Icons.Filled.Close, contentDescription = stringResource(R.string.cancel))
                    }
                },
            )
        },
    ) { padding ->
        Column(
            Modifier.padding(padding).imePadding().verticalScroll(rememberScrollState()).padding(16.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            if (state.hosts.isEmpty()) {
                Text(stringResource(R.string.new_session_no_hosts), style = MaterialTheme.typography.bodyLarge)
                return@Column
            }
            val enabled = !state.starting

            Section(stringResource(R.string.host))
            FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                state.hosts.forEach { host ->
                    FilterChip(
                        selected = host.id == state.hostId,
                        onClick = { vm.selectHost(host.id) },
                        label = { Text(host.label) },
                        enabled = enabled,
                    )
                }
            }

            when (val options = state.options) {
                OptionsState.Loading -> CircularProgressIndicator(Modifier.align(Alignment.CenterHorizontally))
                is OptionsState.Failed -> {
                    Text(options.message, color = MaterialTheme.colorScheme.error)
                    OutlinedButton(onClick = vm::reload) { Text(stringResource(R.string.retry)) }
                }
                is OptionsState.Loaded -> {
                    Section(stringResource(R.string.agent))
                    val shown = if (allAgents) options.agents else options.agents.take(FEATURED_AGENTS).let {
                        val agent = state.agent
                        if (agent != null && agent != SHELL && agent !in it) it + agent else it
                    }
                    FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        if (options.shell) {
                            FilterChip(
                                selected = state.shell,
                                onClick = { vm.selectAgent(SHELL) },
                                label = { Text(stringResource(R.string.session_terminal)) },
                                leadingIcon = {
                                    Icon(painterResource(R.drawable.ic_terminal), contentDescription = null, Modifier.size(18.dp))
                                },
                                enabled = enabled,
                            )
                        }
                        shown.forEach { agent ->
                            FilterChip(
                                selected = agent == state.agent,
                                onClick = { vm.selectAgent(agent) },
                                label = { Text(agent) },
                                enabled = enabled,
                            )
                        }
                        if (!allAgents && options.agents.size > shown.size) {
                            AssistChip(
                                onClick = { allAgents = true },
                                label = { Text(stringResource(R.string.more_agents)) },
                                enabled = enabled,
                            )
                        }
                    }

                    state.profiles?.let { profiles ->
                        Section(stringResource(R.string.profile))
                        FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                            profiles.forEach { profile ->
                                FilterChip(
                                    selected = profile == state.selectedProfile,
                                    onClick = { vm.selectProfile(profile) },
                                    label = { Text(profile) },
                                    enabled = enabled,
                                )
                            }
                        }
                    }

                    state.models?.let { suggested ->
                        Section(stringResource(R.string.model))
                        OutlinedTextField(
                            value = state.model,
                            onValueChange = vm::setModel,
                            placeholder = { Text(stringResource(R.string.model_hint)) },
                            singleLine = true,
                            enabled = enabled,
                            textStyle = MaterialTheme.typography.bodyMedium.copy(fontFamily = Mono),
                            shape = MaterialTheme.shapes.medium,
                            modifier = Modifier.fillMaxWidth(),
                        )
                        FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                            FilterChip(
                                selected = state.model.isBlank(),
                                onClick = { vm.setModel("") },
                                label = { Text(stringResource(R.string.model_default)) },
                                enabled = enabled,
                            )
                            suggested.forEach { model ->
                                FilterChip(
                                    selected = model == state.model.trim(),
                                    onClick = { vm.setModel(model) },
                                    label = { Text(model, maxLines = 1, overflow = TextOverflow.Ellipsis) },
                                    enabled = enabled,
                                )
                            }
                        }
                    }

                    Section(stringResource(R.string.directory))
                    OutlinedTextField(
                        value = state.directory,
                        onValueChange = vm::setDirectory,
                        singleLine = true,
                        enabled = enabled,
                        textStyle = MaterialTheme.typography.bodyMedium.copy(fontFamily = Mono),
                        shape = MaterialTheme.shapes.medium,
                        modifier = Modifier.fillMaxWidth(),
                    )
                    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                        options.directories.filter { it != state.directory }.take(5).forEach { dir ->
                            Surface(
                                onClick = { vm.setDirectory(dir) },
                                enabled = enabled,
                                shape = MaterialTheme.shapes.small,
                                color = MaterialTheme.colorScheme.surfaceContainer,
                                modifier = Modifier.fillMaxWidth(),
                            ) {
                                Text(
                                    dir,
                                    style = MetaStyle,
                                    maxLines = 1,
                                    overflow = TextOverflow.StartEllipsis,
                                    modifier = Modifier.padding(horizontal = 14.dp, vertical = 12.dp),
                                )
                            }
                        }
                    }

                    if (options.workspaces.isNotEmpty()) {
                        Section(stringResource(R.string.open_in))
                        FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                            FilterChip(
                                selected = state.workspaceId == null,
                                onClick = { vm.selectWorkspace(null) },
                                label = { Text(stringResource(R.string.new_workspace)) },
                                enabled = enabled,
                            )
                            options.workspaces.forEach { ws ->
                                FilterChip(
                                    selected = ws.id == state.workspaceId,
                                    onClick = { vm.selectWorkspace(ws.id) },
                                    label = { Text(stringResource(R.string.tab_in, ws.label)) },
                                    enabled = enabled,
                                )
                            }
                        }
                    }

                    if (!state.shell) {
                        Section(stringResource(R.string.first_message))
                        OutlinedTextField(
                            value = state.prompt,
                            onValueChange = vm::setPrompt,
                            placeholder = { Text(stringResource(R.string.first_message_hint)) },
                            enabled = enabled,
                            minLines = 3,
                            shape = MaterialTheme.shapes.medium,
                            modifier = Modifier.fillMaxWidth(),
                        )
                    }

                    state.error?.let { Text(it, color = MaterialTheme.colorScheme.error) }
                    val colors = LocalKelpieColors.current
                    Button(
                        onClick = vm::start,
                        enabled = state.canStart,
                        colors = ButtonDefaults.buttonColors(containerColor = colors.accent, contentColor = colors.onAccent),
                        modifier = Modifier.fillMaxWidth().padding(top = 8.dp).heightIn(min = 54.dp),
                    ) {
                        if (state.starting) {
                            CircularProgressIndicator(Modifier.size(20.dp), strokeWidth = 2.dp)
                            Spacer(Modifier.width(12.dp))
                            Text(
                                if (state.shell) {
                                    stringResource(R.string.opening_terminal)
                                } else {
                                    stringResource(R.string.starting_agent, state.agent.orEmpty())
                                },
                            )
                        } else {
                            Text(
                                when {
                                    state.shell -> stringResource(R.string.open_terminal)
                                    state.agent != null -> stringResource(R.string.start_agent, state.agent!!)
                                    else -> stringResource(R.string.start)
                                },
                            )
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun Section(title: String) {
    SectionLabel(title, Modifier.padding(top = 8.dp), color = MaterialTheme.colorScheme.primary)
}

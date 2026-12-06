package io.github.iamwehi.kelpie.ui.agent

import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.MoreVert
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.TextButton
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.viewmodel.compose.viewModel
import io.github.iamwehi.kelpie.R
import io.github.iamwehi.kelpie.ui.session.SHELL
import io.github.iamwehi.kelpie.data.HostsRepository
import io.github.iamwehi.kelpie.data.UiPreferences
import io.github.iamwehi.kelpie.push.Notifier
import io.github.iamwehi.kelpie.ui.StatusChip
import io.github.iamwehi.kelpie.ui.theme.LocalKelpieColors
import io.github.iamwehi.kelpie.ui.theme.MetaStyle
import io.github.iamwehi.kelpie.ui.title
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import io.github.iamwehi.kelpie.ui.theme.Mono

/**
 * One agent: its conversation (or, when the host has no transcript for it or the user asks, its
 * terminal screen), quick keys and a reply field. [draft] pre-fills the reply (a first prompt
 * that could not be sent yet). The menu closes the agent; [onClosed] runs once it is gone.
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun AgentScreen(
    repository: HostsRepository,
    preferences: UiPreferences,
    hostId: String,
    paneId: String,
    draft: String?,
    onBack: () -> Unit,
    onFullScreen: () -> Unit,
    onClosed: () -> Unit,
) {
    val vm = viewModel(key = "agent/$hostId/$paneId") { AgentViewModel(repository, hostId, paneId) }
    val state by vm.state.collectAsStateWithLifecycle()
    val snackbar = remember { SnackbarHostState() }
    val scroll = rememberScrollState()
    val colors = LocalKelpieColors.current
    val chat by vm.chat.state.collectAsStateWithLifecycle()
    val answering by vm.answering.collectAsStateWithLifecycle()
    // The conversation when there is one; the terminal as a fallback, or when asked for.
    var preferTerminal by rememberSaveable { mutableStateOf(false) }
    val showChat = chat.available && !preferTerminal
    LaunchedEffect(vm) { vm.poll(intervalMs = 2_000) }
    // While this agent is on screen its notification is redundant.
    val context = LocalContext.current
    DisposableEffect(hostId, paneId) {
        val shown = hostId to paneId
        Notifier.viewing = shown
        Notifier(context).cancel(hostId, paneId)
        onDispose { if (Notifier.viewing == shown) Notifier.viewing = null }
    }
    LaunchedEffect(vm) { vm.messages.collect { snackbar.showSnackbar(it) } }
    LaunchedEffect(vm) { vm.closed.collect { onClosed() } }
    var menuOpen by remember { mutableStateOf(false) }
    var confirming by remember { mutableStateOf(false) }
    val scope = rememberCoroutineScope()
    LaunchedEffect(state.output, showChat) { scroll.scrollTo(scroll.maxValue) }

    Scaffold(
        topBar = {
            TopAppBar(
                title = {
                    Column {
                        Text(state.agent?.title() ?: paneId, maxLines = 1, overflow = TextOverflow.Ellipsis)
                        state.agent?.let {
                            Text(
                                stringResource(R.string.agent_location, it.hostLabel, it.workspace, it.tab),
                                style = MetaStyle,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                    }
                },
                navigationIcon = {
                    IconButton(onClick = onBack) {
                        Icon(Icons.AutoMirrored.Filled.ArrowBack, contentDescription = stringResource(R.string.back))
                    }
                },
                actions = {
                    // A plain shell has no status to tell.
                    state.agent?.takeIf { it.agent != SHELL }?.let { StatusChip(it.status, Modifier.padding(end = 4.dp)) }
                    if (chat.available) {
                        IconButton(onClick = { preferTerminal = !preferTerminal }) {
                            Icon(
                                painterResource(if (showChat) R.drawable.ic_terminal else R.drawable.ic_chat),
                                contentDescription = stringResource(if (showChat) R.string.show_terminal else R.string.show_chat),
                            )
                        }
                    }
                    IconButton(onClick = onFullScreen) {
                        Icon(painterResource(R.drawable.ic_fullscreen), contentDescription = stringResource(R.string.full_screen))
                    }
                    if (state.canClose) {
                        IconButton(onClick = { menuOpen = true }) {
                            Icon(Icons.Filled.MoreVert, contentDescription = stringResource(R.string.more))
                        }
                        DropdownMenu(expanded = menuOpen, onDismissRequest = { menuOpen = false }) {
                            DropdownMenuItem(
                                text = { Text(stringResource(R.string.close_session), color = MaterialTheme.colorScheme.error) },
                                leadingIcon = { Icon(Icons.Filled.Close, contentDescription = null, tint = MaterialTheme.colorScheme.error) },
                                enabled = !state.closing,
                                onClick = {
                                    menuOpen = false
                                    scope.launch {
                                        if (preferences.confirmClose.first()) confirming = true else vm.close()
                                    }
                                },
                            )
                        }
                    }
                },
            )
        },
        snackbarHost = { SnackbarHost(snackbar) },
    ) { padding ->
        Column(Modifier.fillMaxSize().padding(padding).imePadding()) {
            if (showChat) {
                ChatView(
                    chat = chat,
                    status = state.agent?.status,
                    screen = state.output,
                    onKey = { vm.send(null, listOf(it)) },
                    answering = answering,
                    onAnswer = vm::answer,
                    onBranch = vm::showBranch,
                    onShowTerminal = { preferTerminal = true },
                    modifier = Modifier.weight(1f).fillMaxWidth(),
                )
            } else Surface(
                color = colors.terminal,
                contentColor = colors.onTerminal,
                shape = RoundedCornerShape(topStart = 22.dp, topEnd = 22.dp),
                modifier = Modifier.weight(1f).fillMaxWidth(),
            ) {
                SelectionContainer(Modifier.verticalScroll(scroll).horizontalScroll(rememberScrollState())) {
                    Text(
                        state.output ?: stringResource(R.string.loading_output),
                        fontFamily = Mono,
                        style = MaterialTheme.typography.bodySmall,
                        softWrap = false,
                        modifier = Modifier.padding(14.dp),
                    )
                }
            }
            ReplyBar(vm, draft = draft.orEmpty())
        }
    }
    if (confirming) {
        val name = state.agent?.title() ?: paneId
        AlertDialog(
            onDismissRequest = { confirming = false },
            title = { Text(stringResource(R.string.close_session_title, name)) },
            text = {
                Text(stringResource(if (state.agent?.agent == SHELL) R.string.close_shell_text else R.string.close_session_text))
            },
            confirmButton = {
                TextButton(onClick = {
                    confirming = false
                    vm.close()
                }) { Text(stringResource(R.string.close_session), color = MaterialTheme.colorScheme.error) }
            },
            dismissButton = { TextButton(onClick = { confirming = false }) { Text(stringResource(R.string.cancel)) } },
        )
    }
}

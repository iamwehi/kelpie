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
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.viewmodel.compose.viewModel
import io.github.iamwehi.kelpie.R
import io.github.iamwehi.kelpie.data.HostsRepository
import io.github.iamwehi.kelpie.ui.StatusChip
import io.github.iamwehi.kelpie.ui.theme.LocalKelpieColors
import io.github.iamwehi.kelpie.ui.theme.MetaStyle
import io.github.iamwehi.kelpie.ui.title

/**
 * One agent: its screen, quick keys and a reply field. [draft] pre-fills the reply (a first prompt
 * that could not be sent yet).
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun AgentScreen(
    repository: HostsRepository,
    hostId: String,
    paneId: String,
    draft: String?,
    onBack: () -> Unit,
    onFullScreen: () -> Unit,
) {
    val vm = viewModel(key = "agent/$hostId/$paneId") { AgentViewModel(repository, hostId, paneId) }
    val state by vm.state.collectAsStateWithLifecycle()
    val snackbar = remember { SnackbarHostState() }
    val scroll = rememberScrollState()
    val colors = LocalKelpieColors.current
    LaunchedEffect(vm) { vm.pollOutput(intervalMs = 2_000) }
    LaunchedEffect(vm) { vm.messages.collect { snackbar.showSnackbar(it) } }
    LaunchedEffect(state.output) { scroll.scrollTo(scroll.maxValue) }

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
                    state.agent?.let { StatusChip(it.status, Modifier.padding(end = 4.dp)) }
                    IconButton(onClick = onFullScreen) {
                        Icon(painterResource(R.drawable.ic_fullscreen), contentDescription = stringResource(R.string.full_screen))
                    }
                },
            )
        },
        snackbarHost = { SnackbarHost(snackbar) },
    ) { padding ->
        Column(Modifier.fillMaxSize().padding(padding).imePadding()) {
            Surface(
                color = colors.terminal,
                contentColor = colors.onTerminal,
                shape = RoundedCornerShape(topStart = 22.dp, topEnd = 22.dp),
                modifier = Modifier.weight(1f).fillMaxWidth(),
            ) {
                SelectionContainer(Modifier.verticalScroll(scroll).horizontalScroll(rememberScrollState())) {
                    Text(
                        state.output ?: stringResource(R.string.loading_output),
                        fontFamily = FontFamily.Monospace,
                        style = MaterialTheme.typography.bodySmall,
                        softWrap = false,
                        modifier = Modifier.padding(14.dp),
                    )
                }
            }
            ReplyBar(vm, draft = draft.orEmpty())
        }
    }
}

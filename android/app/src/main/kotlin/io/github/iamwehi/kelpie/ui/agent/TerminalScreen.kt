package io.github.iamwehi.kelpie.ui.agent

import android.app.Activity
import androidx.compose.foundation.gestures.rememberTransformableState
import androidx.compose.foundation.gestures.transformable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.displayCutout
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.ime
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.union
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material.icons.filled.KeyboardArrowUp
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.viewmodel.compose.viewModel
import io.github.iamwehi.kelpie.R
import io.github.iamwehi.kelpie.data.HostsRepository
import io.github.iamwehi.kelpie.data.UiPreferences
import io.github.iamwehi.kelpie.ui.theme.LocalKelpieColors
import kotlinx.coroutines.delay

/**
 * An agent's terminal screen filling the whole display: system bars hidden (swipe to peek), the
 * screen kept on, pinch to change the text size. On hosts that serve live terminals it is the
 * pane's real terminal (libghostty-vt in kelpie-core) with a key bar; elsewhere the polled screen
 * text with quick keys and the reply field. The keys can be folded away.
 */
@Composable
fun TerminalScreen(
    repository: HostsRepository,
    preferences: UiPreferences,
    hostId: String,
    paneId: String,
    onExit: () -> Unit,
) {
    val hosts by repository.hostStates.collectAsStateWithLifecycle()
    val live = hosts.firstOrNull { it.id == hostId }?.terminal == true
    if (live) {
        LiveTerminalScreen(repository, preferences, hostId, paneId, onExit)
    } else {
        PolledTerminalScreen(repository, preferences, hostId, paneId, onExit)
    }
}

/** The pane's live terminal, full screen. */
@Composable
private fun LiveTerminalScreen(
    repository: HostsRepository,
    preferences: UiPreferences,
    hostId: String,
    paneId: String,
    onExit: () -> Unit,
) {
    val vm = viewModel(key = "live/$hostId/$paneId") { LiveTerminalViewModel(repository, hostId, paneId) }
    val savedSize by preferences.terminalFontSize.collectAsStateWithLifecycle(UiPreferences.DEFAULT_FONT_SIZE)
    var liveSize by remember { mutableFloatStateOf(Float.NaN) }
    val fontSize = if (liveSize.isNaN()) savedSize else liveSize
    var controls by rememberSaveable { mutableStateOf(true) }
    val zoom = rememberTransformableState { change, _, _ ->
        liveSize = (fontSize * change).coerceIn(UiPreferences.MIN_FONT_SIZE, UiPreferences.MAX_FONT_SIZE)
    }

    ImmersiveMode()
    LaunchedEffect(liveSize) {
        if (!liveSize.isNaN()) {
            delay(500)
            preferences.setTerminalFontSize(liveSize)
        }
    }

    val colors = LocalKelpieColors.current
    Surface(color = colors.terminal, contentColor = colors.onTerminal, modifier = Modifier.fillMaxSize()) {
        Column(Modifier.windowInsetsPadding(WindowInsets.displayCutout.union(WindowInsets.ime))) {
            Box(Modifier.weight(1f).fillMaxWidth().transformable(zoom, canPan = { false })) {
                LiveTerminal(
                    vm,
                    fontSize = fontSize,
                    foreground = colors.onTerminal,
                    background = colors.terminal,
                    modifier = Modifier.fillMaxSize().padding(4.dp),
                )
                TerminalControls(controls, onToggle = { controls = !controls }, onExit, Modifier.align(Alignment.TopEnd))
            }
            if (controls) {
                TerminalKeyBar(vm)
            }
        }
    }
}

@Composable
private fun TerminalControls(controls: Boolean, onToggle: () -> Unit, onExit: () -> Unit, modifier: Modifier) {
    Surface(
        shape = CircleShape,
        color = MaterialTheme.colorScheme.surfaceContainerHigh,
        shadowElevation = 2.dp,
        modifier = modifier.padding(8.dp),
    ) {
        Row {
            IconButton(onClick = onToggle) {
                Icon(
                    if (controls) Icons.Filled.KeyboardArrowDown else Icons.Filled.KeyboardArrowUp,
                    contentDescription = stringResource(if (controls) R.string.hide_controls else R.string.show_controls),
                )
            }
            IconButton(onClick = onExit) {
                Icon(painterResource(R.drawable.ic_fullscreen_exit), contentDescription = stringResource(R.string.exit_full_screen))
            }
        }
    }
}

/** The screen text read every second, for hosts without live terminals. */
@Composable
private fun PolledTerminalScreen(
    repository: HostsRepository,
    preferences: UiPreferences,
    hostId: String,
    paneId: String,
    onExit: () -> Unit,
) {
    val vm = viewModel(key = "terminal/$hostId/$paneId") { AgentViewModel(repository, hostId, paneId) }
    val state by vm.state.collectAsStateWithLifecycle()
    val savedSize by preferences.terminalFontSize.collectAsStateWithLifecycle(UiPreferences.DEFAULT_FONT_SIZE)
    var liveSize by remember { mutableFloatStateOf(Float.NaN) }
    val fontSize = if (liveSize.isNaN()) savedSize else liveSize
    var controls by rememberSaveable { mutableStateOf(true) }
    val snackbar = remember { SnackbarHostState() }
    val vertical = rememberScrollState()
    val zoom = rememberTransformableState { change, _, _ ->
        liveSize = (fontSize * change).coerceIn(UiPreferences.MIN_FONT_SIZE, UiPreferences.MAX_FONT_SIZE)
    }

    ImmersiveMode()
    LaunchedEffect(vm) { vm.pollOutput(intervalMs = 1_000) }
    LaunchedEffect(vm) { vm.messages.collect { snackbar.showSnackbar(it) } }
    LaunchedEffect(state.output, fontSize) { vertical.scrollTo(vertical.maxValue) }
    // Save the size once a pinch settles.
    LaunchedEffect(liveSize) {
        if (!liveSize.isNaN()) {
            delay(500)
            preferences.setTerminalFontSize(liveSize)
        }
    }

    val colors = LocalKelpieColors.current
    Surface(color = colors.terminal, contentColor = colors.onTerminal, modifier = Modifier.fillMaxSize()) {
        Column(Modifier.windowInsetsPadding(WindowInsets.displayCutout.union(WindowInsets.ime))) {
            Box(Modifier.weight(1f).fillMaxWidth().transformable(zoom, canPan = { false })) {
                SelectionContainer(Modifier.fillMaxSize().verticalScroll(vertical).horizontalScroll(rememberScrollState())) {
                    Text(
                        state.output ?: stringResource(R.string.loading_output),
                        fontFamily = FontFamily.Monospace,
                        fontSize = fontSize.sp,
                        lineHeight = (fontSize * 1.2f).sp,
                        softWrap = false,
                        modifier = Modifier.padding(8.dp),
                    )
                }
                TerminalControls(controls, onToggle = { controls = !controls }, onExit, Modifier.align(Alignment.TopEnd))
                SnackbarHost(snackbar, Modifier.align(Alignment.BottomCenter))
            }
            if (controls) {
                ReplyBar(vm)
            }
        }
    }
}

/** Hides the system bars (they come back briefly on a swipe) and keeps the screen on. */
@Composable
private fun ImmersiveMode() {
    val view = LocalView.current
    DisposableEffect(view) {
        val window = (view.context as? Activity)?.window
        val controller = window?.let { WindowCompat.getInsetsController(it, view) }
        controller?.systemBarsBehavior = WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
        controller?.hide(WindowInsetsCompat.Type.systemBars())
        view.keepScreenOn = true
        onDispose {
            controller?.show(WindowInsetsCompat.Type.systemBars())
            view.keepScreenOn = false
        }
    }
}

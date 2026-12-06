package io.github.iamwehi.kelpie.ui

import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Settings
import androidx.compose.material3.Badge
import androidx.compose.material3.BadgedBox
import androidx.compose.material3.Icon
import androidx.compose.material3.Text
import androidx.compose.material3.adaptive.ExperimentalMaterial3AdaptiveApi
import androidx.compose.material3.adaptive.currentWindowAdaptiveInfo
import androidx.compose.material3.adaptive.navigation3.ListDetailSceneStrategy
import androidx.compose.material3.adaptive.navigation3.rememberListDetailSceneStrategy
import androidx.compose.material3.adaptive.navigationsuite.NavigationSuiteScaffold
import androidx.compose.material3.adaptive.navigationsuite.NavigationSuiteScaffoldDefaults
import androidx.compose.material3.adaptive.navigationsuite.NavigationSuiteType
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.viewmodel.navigation3.rememberViewModelStoreNavEntryDecorator
import androidx.navigation3.runtime.NavBackStack
import androidx.navigation3.runtime.NavKey
import androidx.navigation3.runtime.entryProvider
import androidx.navigation3.runtime.rememberNavBackStack
import androidx.navigation3.runtime.rememberSaveableStateHolderNavEntryDecorator
import androidx.navigation3.ui.NavDisplay
import io.github.iamwehi.kelpie.R
import io.github.iamwehi.kelpie.core.AgentState
import io.github.iamwehi.kelpie.data.HostsRepository
import io.github.iamwehi.kelpie.data.UiPreferences
import io.github.iamwehi.kelpie.push.PushController
import io.github.iamwehi.kelpie.ui.agent.AgentScreen
import io.github.iamwehi.kelpie.ui.agent.TerminalScreen
import io.github.iamwehi.kelpie.ui.hosts.HostsScreen
import io.github.iamwehi.kelpie.ui.inbox.InboxScreen
import io.github.iamwehi.kelpie.ui.pairing.AddHostScreen
import io.github.iamwehi.kelpie.ui.pairing.PairingScreen
import io.github.iamwehi.kelpie.ui.theme.LocalKelpieColors
import io.github.iamwehi.kelpie.ui.session.NewSessionScreen
import io.github.iamwehi.kelpie.ui.settings.SettingsScreen
import kotlinx.coroutines.flow.StateFlow
import kotlinx.serialization.Serializable

/** An agent to open from outside the app's navigation (a notification). */
data class AgentTarget(val hostId: String, val paneId: String)

@Serializable
data object InboxRoute : NavKey

@Serializable
data object HostsRoute : NavKey

@Serializable
data object SettingsRoute : NavKey

@Serializable
data object AddHostRoute : NavKey

@Serializable
data class PairingRoute(val hostId: String) : NavKey

/** An agent; [draft] pre-fills the reply field. */
@Serializable
data class AgentRoute(val hostId: String, val paneId: String, val draft: String? = null) : NavKey

/** An agent's terminal, full screen. */
@Serializable
data class TerminalRoute(val hostId: String, val paneId: String) : NavKey

/** Start an agent, on [hostId] if it can. */
@Serializable
data class NewSessionRoute(val hostId: String? = null) : NavKey

private const val INBOX_SCENE = "inbox"
private const val HOSTS_SCENE = "hosts"

/** Routes shown in the detail pane: opening another one replaces it instead of stacking. */
private fun NavKey.isDetail() =
    this is AgentRoute || this is NewSessionRoute || this is PairingRoute || this is AddHostRoute

/** Opens [route] as the detail of the current list. */
private fun NavBackStack<NavKey>.showDetail(route: NavKey) {
    if (last().isDetail()) removeAt(lastIndex)
    add(route)
}

@OptIn(ExperimentalMaterial3AdaptiveApi::class)
@Composable
fun KelpieNavigation(
    repository: HostsRepository,
    preferences: UiPreferences,
    push: PushController,
    openAgent: StateFlow<AgentTarget?>,
    onOpened: () -> Unit,
) {
    val backStack = rememberNavBackStack(InboxRoute)
    val listDetail = rememberListDetailSceneStrategy<NavKey>()
    val top = backStack.last()
    val suiteType = NavigationSuiteScaffoldDefaults.calculateFromAdaptiveInfo(currentWindowAdaptiveInfo())
    // On phones the bar shows on the top-level screens only; on wider windows the rail stays next
    // to the list-detail panes. The full-screen terminal hides it.
    val showSuite = top !is TerminalRoute &&
        (top == InboxRoute || top == HostsRoute || top == SettingsRoute || suiteType != NavigationSuiteType.NavigationBar)
    fun switchTo(route: NavKey) {
        backStack.clear()
        backStack.add(route)
    }
    fun back() {
        backStack.removeLastOrNull()
    }
    val toOpen by openAgent.collectAsStateWithLifecycle()
    LaunchedEffect(toOpen) {
        val target = toOpen ?: return@LaunchedEffect
        switchTo(InboxRoute)
        backStack.add(AgentRoute(target.hostId, target.paneId))
        onOpened()
    }
    val selectedAgent = (top as? AgentRoute)?.let { it.hostId to it.paneId }
    val selectedHost = (top as? PairingRoute)?.hostId
    val agents by repository.agents.collectAsStateWithLifecycle()
    val waiting = agents.count { it.status == AgentState.BLOCKED || it.status == AgentState.ERROR }
    val colors = LocalKelpieColors.current

    NavigationSuiteScaffold(
        navigationSuiteItems = {
            item(
                selected = backStack.first() == HostsRoute,
                onClick = { switchTo(HostsRoute) },
                icon = { Icon(painterResource(R.drawable.ic_computer), contentDescription = null) },
                label = { Text(stringResource(R.string.hosts)) },
            )
            item(
                selected = backStack.first() == InboxRoute,
                onClick = { switchTo(InboxRoute) },
                icon = {
                    BadgedBox(
                        badge = {
                            if (waiting > 0) {
                                Badge(containerColor = colors.accent, contentColor = colors.onAccent) { Text(waiting.toString()) }
                            }
                        },
                    ) {
                        Icon(painterResource(R.drawable.ic_inbox), contentDescription = null)
                    }
                },
                label = { Text(stringResource(R.string.inbox)) },
            )
            item(
                selected = backStack.first() == SettingsRoute,
                onClick = { switchTo(SettingsRoute) },
                icon = { Icon(Icons.Filled.Settings, contentDescription = null) },
                label = { Text(stringResource(R.string.settings)) },
            )
        },
        layoutType = if (showSuite) suiteType else NavigationSuiteType.None,
    ) {
        NavDisplay(
            backStack = backStack,
            onBack = ::back,
            sceneStrategies = listOf(listDetail),
            entryDecorators = listOf(
                rememberSaveableStateHolderNavEntryDecorator(),
                rememberViewModelStoreNavEntryDecorator(),
            ),
            entryProvider = entryProvider {
                entry<InboxRoute>(
                    metadata = ListDetailSceneStrategy.listPane(
                        sceneKey = INBOX_SCENE,
                        detailPlaceholder = { Placeholder(stringResource(R.string.select_agent)) },
                    ),
                ) {
                    InboxScreen(
                        repository,
                        preferences,
                        selected = selectedAgent,
                        onOpen = { backStack.showDetail(AgentRoute(it.hostId, it.paneId)) },
                        onAddHost = { switchTo(HostsRoute); backStack.add(AddHostRoute) },
                        onNewSession = { host -> backStack.showDetail(NewSessionRoute(host)) },
                    )
                }
                entry<AgentRoute>(metadata = ListDetailSceneStrategy.detailPane(INBOX_SCENE)) { route ->
                    AgentScreen(
                        repository,
                        preferences,
                        route.hostId,
                        route.paneId,
                        draft = route.draft,
                        onBack = ::back,
                        onFullScreen = { backStack.add(TerminalRoute(route.hostId, route.paneId)) },
                        onClosed = { backStack.remove(route) },
                    )
                }
                entry<NewSessionRoute>(metadata = ListDetailSceneStrategy.detailPane(INBOX_SCENE)) { route ->
                    NewSessionScreen(
                        repository,
                        preferences,
                        initialHost = route.hostId,
                        onClose = ::back,
                        onStarted = { s ->
                            backStack.showDetail(AgentRoute(s.hostId, s.paneId, s.draft))
                            // A shell is for typing in: straight to its terminal, when the host shows it.
                            if (s.shell && repository.hostStates.value.any { it.id == s.hostId && it.terminal }) {
                                backStack.add(TerminalRoute(s.hostId, s.paneId))
                            }
                        },
                    )
                }
                entry<TerminalRoute> { route ->
                    TerminalScreen(repository, preferences, route.hostId, route.paneId, onExit = ::back)
                }
                entry<HostsRoute>(
                    metadata = ListDetailSceneStrategy.listPane(
                        sceneKey = HOSTS_SCENE,
                        detailPlaceholder = { Placeholder(stringResource(R.string.select_host)) },
                    ),
                ) {
                    HostsScreen(
                        repository,
                        selected = selectedHost,
                        onAddHost = { backStack.showDetail(AddHostRoute) },
                        onOpenHost = { backStack.showDetail(PairingRoute(it)) },
                    )
                }
                entry<SettingsRoute> {
                    SettingsScreen(repository, preferences, push)
                }
                entry<AddHostRoute>(metadata = ListDetailSceneStrategy.detailPane(HOSTS_SCENE)) {
                    AddHostScreen(
                        repository,
                        onBack = ::back,
                        onAdded = { id -> backStack.showDetail(PairingRoute(id)) },
                    )
                }
                entry<PairingRoute>(metadata = ListDetailSceneStrategy.detailPane(HOSTS_SCENE)) { route ->
                    PairingScreen(repository, route.hostId, onDone = ::back)
                }
            },
        )
    }
}

/** The empty detail pane on wide screens. */
@Composable
private fun Placeholder(text: String) {
    EmptyState(stringResource(R.string.app_name), text)
}

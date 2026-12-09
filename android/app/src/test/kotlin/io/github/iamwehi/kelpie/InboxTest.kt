package io.github.iamwehi.kelpie

import io.github.iamwehi.kelpie.core.AgentRecord
import io.github.iamwehi.kelpie.core.AgentState
import io.github.iamwehi.kelpie.ui.agent.QUICK_KEYS
import io.github.iamwehi.kelpie.core.ConnectionStatus
import io.github.iamwehi.kelpie.ui.inbox.HostLink
import io.github.iamwehi.kelpie.ui.inbox.InboxSection
import io.github.iamwehi.kelpie.ui.inbox.filterAgents
import io.github.iamwehi.kelpie.ui.inbox.groupAgents
import io.github.iamwehi.kelpie.ui.inbox.groupByWorkspace
import io.github.iamwehi.kelpie.ui.inbox.keyOf
import io.github.iamwehi.kelpie.ui.inbox.linkOf
import io.github.iamwehi.kelpie.ui.inbox.stillPicked
import io.github.iamwehi.kelpie.ui.inbox.workspacesOf
import org.junit.Assert.assertEquals
import org.junit.Test

class InboxTest {
    private fun agent(host: String, pane: String, state: AgentState) =
        AgentRecord(host, host.uppercase(), pane, "claude", state, 0u, "ws", "w1", "tab", null)

    private fun inWorkspace(host: String, pane: String, state: AgentState, id: String, name: String) =
        AgentRecord(host, host.uppercase(), pane, "claude", state, 0u, name, id, "tab", null)

    @Test
    fun workspacesAreListedSteadilyAndFilterByHostAndId() {
        val agents = listOf(
            inWorkspace("b", "p1", AgentState.BLOCKED, "w2", "api"),
            inWorkspace("a", "p2", AgentState.WORKING, "w1", "web"),
            inWorkspace("a", "p3", AgentState.IDLE, "w9", "api"),
            // Same name on the same host, another workspace.
            inWorkspace("a", "p4", AgentState.IDLE, "w7", "api"),
            inWorkspace("a", "p5", AgentState.DONE, "w1", "web"),
        )
        assertEquals(listOf("a/w7", "a/w9", "a/w1", "b/w2"), workspacesOf(agents).map { it.key })
        // Same name on one host: numbered, in the order of their ids.
        assertEquals(listOf("api", "api 2", "web", "api"), workspacesOf(agents).map { it.label })
        assertEquals(listOf(agents[1], agents[4]), filterAgents(agents, null, "a/w1"))
        assertEquals(listOf(agents[2]), filterAgents(agents, "a", "a/w9"))
        assertEquals(emptyList<AgentRecord>(), filterAgents(agents, "b", "a/w9"))
        assertEquals(listOf(agents[0], agents[1], agents[2], agents[3], agents[4]), filterAgents(agents, null, null))
    }

    @Test
    fun workspaceGroupsPutThePressingFirst() {
        val agents = listOf(
            inWorkspace("a", "p1", AgentState.IDLE, "w1", "quiet"),
            inWorkspace("a", "p2", AgentState.WORKING, "w2", "busy"),
            inWorkspace("a", "p3", AgentState.BLOCKED, "w3", "stuck"),
            inWorkspace("a", "p4", AgentState.BLOCKED, "w2", "busy"),
        )
        assertEquals(
            listOf("busy" to listOf(agents[1], agents[3]), "stuck" to listOf(agents[2]), "quiet" to listOf(agents[0])),
            groupByWorkspace(agents).map { (workspace, members) -> workspace.label to members },
        )
        // Groups carry the numbered names too.
        val alike = listOf(
            inWorkspace("a", "p1", AgentState.IDLE, "w2", "site"),
            inWorkspace("a", "p2", AgentState.BLOCKED, "w1", "site"),
        )
        assertEquals(listOf("site", "site 2"), groupByWorkspace(alike).map { it.first.label })
    }

    @Test
    fun hostsConnectThenStayUnreachableUntilTheyAnswer() {
        assertEquals(HostLink.CONNECTING, linkOf(null, null))
        assertEquals(HostLink.CONNECTING, linkOf(ConnectionStatus.Connecting, null))
        assertEquals(HostLink.CONNECTED, linkOf(ConnectionStatus.Connected, HostLink.CONNECTING))
        assertEquals(HostLink.UNREACHABLE, linkOf(ConnectionStatus.Failed("refused"), HostLink.CONNECTING))
        // Retrying after a failure is not "connecting" again.
        assertEquals(HostLink.UNREACHABLE, linkOf(ConnectionStatus.Connecting, HostLink.UNREACHABLE))
        assertEquals(HostLink.CONNECTED, linkOf(ConnectionStatus.Connected, HostLink.UNREACHABLE))
        // Back from the background: connecting again.
        assertEquals(HostLink.CONNECTING, linkOf(ConnectionStatus.Connecting, HostLink.CONNECTED))
    }

    @Test
    fun filterKeepsInboxOrder() {
        val agents = listOf(
            agent("a", "w1:p1", AgentState.BLOCKED),
            agent("b", "w1:p1", AgentState.BLOCKED),
            agent("a", "w1:p2", AgentState.WORKING),
        )
        assertEquals(agents, filterAgents(agents, null))
        assertEquals(listOf(agents[0], agents[2]), filterAgents(agents, "a"))
        assertEquals(emptyList<AgentRecord>(), filterAgents(agents, "zzz"))
    }

    @Test
    fun emptyHostIdMatchesNothing() {
        val agents = listOf(
            agent("b", "w1:p1", AgentState.DONE),
            agent("a", "w1:p2", AgentState.WORKING),
            agent("b", "w1:p3", AgentState.ERROR),
        )
        assertEquals(emptyList<AgentRecord>(), filterAgents(agents, ""))
        assertEquals(listOf(agents[0], agents[2]), filterAgents(agents, "b"))
    }

    @Test
    fun groupsPutAttentionFirstAndKeepOrderWithin() {
        val agents = listOf(
            agent("a", "p1", AgentState.WORKING),
            agent("a", "p2", AgentState.ERROR),
            agent("a", "p3", AgentState.IDLE),
            agent("a", "p4", AgentState.BLOCKED),
            agent("a", "p5", AgentState.UNKNOWN),
        )
        assertEquals(
            listOf(
                InboxSection.ATTENTION to listOf(agents[1], agents[3]),
                InboxSection.WORKING to listOf(agents[0]),
                InboxSection.QUIET to listOf(agents[2], agents[4]),
            ),
            groupAgents(agents),
        )
        assertEquals(emptyList<Pair<InboxSection, List<AgentRecord>>>(), groupAgents(emptyList()))
    }

    @Test
    fun quickKeysMatchTheBuildPrompt() {
        assertEquals(
            listOf("y", "n", "enter", "esc", "ctrl+c", "up", "down"),
            QUICK_KEYS.flatMap { it.keys },
        )
    }

    @Test
    fun pickedSessionsAreThoseStillShown() {
        val a = agent("a", "p1", AgentState.IDLE)
        val b = agent("b", "p1", AgentState.DONE)
        // The same pane id on two hosts is two sessions.
        assertEquals(setOf("a/p1", "b/p1"), setOf(keyOf(a), keyOf(b)))
        val picked = setOf(keyOf(a), keyOf(b))
        assertEquals(picked, stillPicked(picked, listOf(a, b)))
        // One ended, or is filtered away: it is no longer picked.
        assertEquals(setOf("b/p1"), stillPicked(picked, listOf(b)))
        assertEquals(emptySet<String>(), stillPicked(emptySet(), listOf(a, b)))
    }
}

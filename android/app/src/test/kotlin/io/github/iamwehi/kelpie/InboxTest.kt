package io.github.iamwehi.kelpie

import io.github.iamwehi.kelpie.core.AgentRecord
import io.github.iamwehi.kelpie.core.AgentState
import io.github.iamwehi.kelpie.ui.agent.QUICK_KEYS
import io.github.iamwehi.kelpie.ui.inbox.InboxSection
import io.github.iamwehi.kelpie.ui.inbox.filterAgents
import io.github.iamwehi.kelpie.ui.inbox.groupAgents
import org.junit.Assert.assertEquals
import org.junit.Test

class InboxTest {
    private fun agent(host: String, pane: String, state: AgentState) =
        AgentRecord(host, host.uppercase(), pane, "claude", state, 0u, "ws", "tab", null)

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
}

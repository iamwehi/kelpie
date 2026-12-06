package io.github.iamwehi.kelpie

import io.github.iamwehi.kelpie.core.AgentRecord
import io.github.iamwehi.kelpie.core.AgentState
import io.github.iamwehi.kelpie.ui.session.NewSessionState
import io.github.iamwehi.kelpie.ui.session.OptionsState
import io.github.iamwehi.kelpie.ui.session.abbreviate
import io.github.iamwehi.kelpie.ui.session.orderAgents
import io.github.iamwehi.kelpie.ui.session.splitShell
import org.junit.Assert.assertEquals
import org.junit.Test

class NewSessionTest {
    private fun running(host: String, agent: String?) =
        AgentRecord(host, host, "w1:p1", agent, AgentState.IDLE, 0u, "ws", "w1", "tab", null)

    @Test
    fun agentsInUseOnTheHostComeFirst() {
        val offered = listOf("pi", "claude", "codex", "gemini")
        val agents = listOf(
            running("a", "codex"),
            running("a", "claude"),
            running("a", "claude"),
            running("b", "gemini"),
            running("a", null),
            running("a", "notoffered"),
        )
        assertEquals(listOf("claude", "codex", "pi", "gemini"), orderAgents(offered, agents, "a"))
        assertEquals(offered, orderAgents(offered, emptyList(), "a"))
    }

    @Test
    fun homeIsShownAsTilde() {
        assertEquals("~", abbreviate("/home/ann", "/home/ann"))
        assertEquals("~/src/kelpie", abbreviate("/home/ann/src/kelpie", "/home/ann"))
        assertEquals("/home/annex", abbreviate("/home/annex", "/home/ann"))
        assertEquals("/srv", abbreviate("/srv", ""))
    }

    @Test
    fun canStartNeedsALoadedHostAgentAndDirectory() {
        val ready = NewSessionState(
            hostId = "h",
            options = OptionsState.Loaded(emptyList(), emptyList(), emptyList()),
            agent = "claude",
            directory = "/src",
        )
        assertEquals(true, ready.canStart)
        assertEquals(false, ready.copy(starting = true).canStart)
        assertEquals(false, ready.copy(hostId = null).canStart)
        assertEquals(false, ready.copy(agent = null).canStart)
        assertEquals(false, ready.copy(directory = "").canStart)
        assertEquals(false, ready.copy(directory = " \t").canStart)
        assertEquals(false, ready.copy(options = OptionsState.Loading).canStart)
        assertEquals(false, ready.copy(options = OptionsState.Failed("offline")).canStart)
    }

    @Test
    fun equalCountsKeepFirstSeenOrder() {
        val offered = listOf("pi", "claude", "codex")
        val agents = listOf(
            running("b", "pi"),
            running("a", "codex"),
            running("a", "notoffered"),
            running("a", "claude"),
            running("b", "claude"),
        )
        assertEquals(listOf("codex", "claude", "pi"), orderAgents(offered, agents, "a"))
    }

    @Test
    fun emptyHomeLeavesThePathUnchanged() {
        assertEquals("/Users/ann", abbreviate("/Users/ann", ""))
        assertEquals("~", abbreviate("/Users/ann", "/Users/ann"))
    }

    @Test
    fun aShellIsOfferedApartFromTheAgents() {
        assertEquals(listOf("claude", "codex") to true, splitShell(listOf("claude", "shell", "codex")))
        // Older bridges offer no shell.
        assertEquals(listOf("claude") to false, splitShell(listOf("claude")))
    }
}

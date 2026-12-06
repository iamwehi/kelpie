package io.github.iamwehi.kelpie

import io.github.iamwehi.kelpie.R
import io.github.iamwehi.kelpie.core.AgentRecord
import io.github.iamwehi.kelpie.core.AgentState
import io.github.iamwehi.kelpie.ui.statusLabel
import io.github.iamwehi.kelpie.ui.title
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotEquals
import org.junit.Test

class StatusTest {
    @Test
    fun titlePrefersPaneNameThenAgentThenPaneId() {
        fun record(agent: String?, paneName: String?) =
            AgentRecord("h", "Host", "w1:p1", agent, AgentState.IDLE, 0u, "ws", "w1", "tab", paneName)

        assertEquals("pane", record("claude", "pane").title())
        assertEquals("claude", record("claude", null).title())
        assertEquals("w1:p1", record(null, null).title())
    }

    @Test
    fun statusLabelsAreStableAndDistinct() {
        val labels = AgentState.entries.map { state ->
            val id = statusLabel(state)
            assertEquals(id, statusLabel(state))
            id
        }
        for (i in labels.indices) {
            for (j in i + 1 until labels.size) {
                assertNotEquals(labels[i], labels[j])
            }
        }
        assertEquals(R.string.status_blocked, statusLabel(AgentState.BLOCKED))
        assertEquals(R.string.status_error, statusLabel(AgentState.ERROR))
        assertEquals(R.string.status_done, statusLabel(AgentState.DONE))
        assertEquals(R.string.status_working, statusLabel(AgentState.WORKING))
        assertEquals(R.string.status_idle, statusLabel(AgentState.IDLE))
        assertEquals(R.string.status_unknown, statusLabel(AgentState.UNKNOWN))
    }
}

package io.github.iamwehi.kelpie.ui.agent

import android.os.Handler
import android.os.Looper
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.ProcessLifecycleOwner
import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import io.github.iamwehi.kelpie.core.KelpieException
import io.github.iamwehi.kelpie.core.ScreenUpdateRecord
import io.github.iamwehi.kelpie.core.TerminalCellRecord
import io.github.iamwehi.kelpie.core.TerminalKey
import io.github.iamwehi.kelpie.core.TerminalListener
import io.github.iamwehi.kelpie.core.TerminalSession
import io.github.iamwehi.kelpie.core.terminalMods
import io.github.iamwehi.kelpie.data.HostsRepository
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch

/** Where the live terminal is. */
sealed interface TerminalPhase {
    /** Opening; [again] after the connection was lost (the last screen stays shown). */
    data class Connecting(val again: Boolean = false) : TerminalPhase
    data object Open : TerminalPhase
    /** Ended: the program exited ([exitCode]), the connection failed ([error]), or neither. */
    data class Ended(val exitCode: Int?, val error: String?) : TerminalPhase
}

/** The cursor as last reported; [x]/[y] null when it is off screen. */
data class TerminalCursor(val x: Int?, val y: Int?, val visible: Boolean, val style: Int, val color: Int?)

/**
 * A pane's live terminal: emulated in kelpie-core (libghostty-vt), drawn here from the rows it
 * reports. The grid is replaced row by row on the main thread; [frame] changes with every update.
 *
 * A lost connection (the app went to the background, the network dropped) is reopened on its
 * own, with backoff and only while the app is in the foreground. A program that exited, or a
 * bridge that refused, is left ended until the user asks again.
 */
class LiveTerminalViewModel(
    private val repository: HostsRepository,
    private val hostId: String,
    private val paneId: String,
) : ViewModel() {
    private val main = Handler(Looper.getMainLooper())
    private var session: TerminalSession? = null
    private var opening = false
    private var size: TerminalSize? = null
    private var attempts = 0
    private var retry: Job? = null
    private val appState = ProcessLifecycleOwner.get().lifecycle.currentStateFlow

    /** Rows of cells, top first; replaced (never mutated) when a row changes. */
    var grid: Array<List<TerminalCellRecord>> = emptyArray()
        private set
    var frame by mutableIntStateOf(0)
        private set
    var phase by mutableStateOf<TerminalPhase>(TerminalPhase.Connecting())
        private set
    var cursor by mutableStateOf(TerminalCursor(null, null, visible = false, style = 1, color = null))
        private set
    var title by mutableStateOf<String?>(null)
        private set
    var scrolledBack by mutableStateOf(false)
        private set
    /** Ctrl is held for the next key (the key bar's sticky Ctrl). */
    var ctrlLatched by mutableStateOf(false)
        private set

    private val listener = object : TerminalListener {
        override fun onScreen(update: ScreenUpdateRecord) {
            main.post { apply(update) }
        }

        override fun onClosed(exitCode: Int?, error: String?) {
            main.post {
                session?.close()
                session = null
                // An exit code means the program ended (or herdr refused the attach): not a
                // connection to restore.
                if (exitCode == null && error != null) lost(error) else phase = TerminalPhase.Ended(exitCode, error)
            }
        }
    }

    /** The view's size in cells and the pixel size of a cell; opens the terminal the first time. */
    fun layout(next: TerminalSize) {
        if (next == size) return
        size = next
        val open = session
        if (open != null) {
            open.resize(next.cols.toUShort(), next.rows.toUShort(), next.cellWidthPx.toUInt(), next.cellHeightPx.toUInt())
        } else if (phase is TerminalPhase.Connecting && retry == null) {
            connect()
        }
    }

    /** Opens the terminal again after it ended. */
    fun reconnect() {
        if (session != null || opening) return
        retry?.cancel()
        retry = null
        attempts = 0
        phase = TerminalPhase.Connecting(again = grid.isNotEmpty())
        connect()
    }

    /** The connection failed or dropped: try again shortly, or give up after a while. */
    private fun lost(error: String) {
        if (attempts >= MAX_ATTEMPTS) {
            phase = TerminalPhase.Ended(null, error)
            return
        }
        phase = TerminalPhase.Connecting(again = true)
        retry?.cancel()
        retry = viewModelScope.launch {
            appState.first { it.isAtLeast(Lifecycle.State.STARTED) }
            delay((500L shl attempts).coerceAtMost(8_000L))
            attempts++
            retry = null
            connect()
        }
    }

    private fun connect() {
        val size = size ?: return
        if (opening) return
        opening = true
        viewModelScope.launch {
            try {
                val opened = repository.openTerminal(hostId, paneId, size.cols, size.rows, listener)
                session = opened
                attempts = 0
                phase = TerminalPhase.Open
                // The size may have changed while it was opening; the cell size is sent now.
                val now = this@LiveTerminalViewModel.size ?: size
                opened.resize(now.cols.toUShort(), now.rows.toUShort(), now.cellWidthPx.toUInt(), now.cellHeightPx.toUInt())
            } catch (e: KelpieException.Refused) {
                opening = false
                phase = TerminalPhase.Ended(null, e.message ?: e.toString())
            } catch (e: KelpieException) {
                opening = false
                lost(e.message ?: e.toString())
            } finally {
                opening = false
            }
        }
    }

    private fun apply(update: ScreenUpdateRecord) {
        val rows = update.rows.toInt()
        if (update.full || grid.size != rows) {
            grid = Array(rows) { y -> grid.getOrNull(y) ?: emptyList() }
        }
        val next = grid.copyOf()
        for (row in update.rowsChanged) {
            val y = row.y.toInt()
            if (y in next.indices) next[y] = row.cells
        }
        grid = next
        cursor = TerminalCursor(
            x = update.cursorX?.toInt(),
            y = update.cursorY?.toInt(),
            visible = update.cursorVisible,
            style = update.cursorStyle,
            color = update.cursorColor?.toInt(),
        )
        update.title?.let { title = it.ifBlank { null } }
        scrolledBack = update.scrolledBack
        frame++
    }

    /** Text from the keyboard; with the sticky Ctrl latched, its first character as Ctrl+key. */
    fun type(text: String) {
        val open = session ?: return
        if (text.isEmpty()) return
        if (ctrlLatched) {
            ctrlLatched = false
            open.key(TerminalKey.Character(text.take(1)), terminalMods(false, true, false))
            if (text.length > 1) open.typeText(text.drop(1))
        } else {
            open.typeText(text)
        }
    }

    fun key(key: TerminalKey, shift: Boolean = false, ctrl: Boolean = false, alt: Boolean = false) {
        val open = session ?: return
        val withCtrl = ctrl || ctrlLatched
        ctrlLatched = false
        open.key(key, terminalMods(shift, withCtrl, alt))
    }

    fun toggleCtrl() {
        ctrlLatched = !ctrlLatched
    }

    fun paste(text: String) = session?.paste(text)

    fun scroll(rows: Int) {
        if (rows != 0) session?.scroll(rows)
    }

    fun scrollToBottom() = session?.scrollToBottom()

    private companion object {
        /** About 25 s of tries (0.5 s doubling to 8 s) before showing the Reconnect button. */
        const val MAX_ATTEMPTS = 6
    }

    override fun onCleared() {
        session?.let {
            it.detach()
            it.close()
        }
        session = null
    }
}

/** A terminal view's size: cells, and the pixel size of one. */
data class TerminalSize(val cols: Int, val rows: Int, val cellWidthPx: Int, val cellHeightPx: Int)

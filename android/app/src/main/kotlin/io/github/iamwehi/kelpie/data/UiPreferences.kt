package io.github.iamwehi.kelpie.data

import androidx.datastore.core.DataStore
import androidx.datastore.preferences.core.Preferences
import androidx.datastore.preferences.core.booleanPreferencesKey
import androidx.datastore.preferences.core.edit
import androidx.datastore.preferences.core.floatPreferencesKey
import androidx.datastore.preferences.core.stringPreferencesKey
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.map

/** Light or dark: as the device says, or fixed. */
enum class ThemeMode { SYSTEM, LIGHT, DARK }

/** How the inbox splits its agents: by what they are doing, or by workspace. */
enum class InboxGrouping { STATUS, WORKSPACE }

/** Small UI choices worth remembering: settings, terminal text size, and what the last session used. */
class UiPreferences(private val store: DataStore<Preferences>) {
    val themeMode: Flow<ThemeMode> = store.data.map { prefs ->
        prefs[THEME]?.let { name -> ThemeMode.entries.firstOrNull { it.name == name } } ?: ThemeMode.SYSTEM
    }

    suspend fun setThemeMode(mode: ThemeMode) {
        store.edit { it[THEME] = mode.name }
    }

    val inboxGrouping: Flow<InboxGrouping> = store.data.map { prefs ->
        prefs[GROUPING]?.let { name -> InboxGrouping.entries.firstOrNull { it.name == name } } ?: InboxGrouping.STATUS
    }

    suspend fun setInboxGrouping(grouping: InboxGrouping) {
        store.edit { it[GROUPING] = grouping.name }
    }

    /** Ask before closing a session. */
    val confirmClose: Flow<Boolean> = store.data.map { it[CONFIRM_CLOSE] ?: true }

    suspend fun setConfirmClose(confirm: Boolean) {
        store.edit { it[CONFIRM_CLOSE] = confirm }
    }

    /** Terminal text size in sp. */
    val terminalFontSize: Flow<Float> = store.data.map { it[FONT_SIZE] ?: DEFAULT_FONT_SIZE }

    suspend fun setTerminalFontSize(sp: Float) {
        store.edit { it[FONT_SIZE] = sp.coerceIn(MIN_FONT_SIZE, MAX_FONT_SIZE) }
    }

    /** The agent and directory last used to start a session on [hostId]. */
    suspend fun lastSession(hostId: String): Pair<String?, String?> {
        val prefs = store.data.first()
        return prefs[agentKey(hostId)] to prefs[dirKey(hostId)]
    }

    /** The model last asked for when starting [agent] on [hostId]; null: the agent's default. */
    suspend fun lastModel(hostId: String, agent: String): String? = store.data.first()[modelKey(hostId, agent)]

    /** The profile last chosen when starting [agent] on [hostId]. */
    suspend fun lastProfile(hostId: String, agent: String): String? = store.data.first()[profileKey(hostId, agent)]

    suspend fun rememberSession(
        hostId: String,
        agent: String,
        directory: String,
        model: String? = null,
        profile: String? = null,
    ) {
        store.edit {
            it[agentKey(hostId)] = agent
            it[dirKey(hostId)] = directory
            if (model != null) it[modelKey(hostId, agent)] = model else it.remove(modelKey(hostId, agent))
            if (profile != null) it[profileKey(hostId, agent)] = profile
        }
    }

    companion object {
        const val DEFAULT_FONT_SIZE = 12f
        const val MIN_FONT_SIZE = 6f
        const val MAX_FONT_SIZE = 28f
        private val FONT_SIZE = floatPreferencesKey("terminal_font_sp")
        private val THEME = stringPreferencesKey("theme_mode")
        private val GROUPING = stringPreferencesKey("inbox_grouping")
        private val CONFIRM_CLOSE = booleanPreferencesKey("confirm_close")
        private fun agentKey(hostId: String) = stringPreferencesKey("session_agent_$hostId")
        private fun dirKey(hostId: String) = stringPreferencesKey("session_dir_$hostId")
        private fun modelKey(hostId: String, agent: String) = stringPreferencesKey("session_model_${hostId}_$agent")
        private fun profileKey(hostId: String, agent: String) = stringPreferencesKey("session_profile_${hostId}_$agent")
    }
}

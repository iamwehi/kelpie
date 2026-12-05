package io.github.iamwehi.kelpie

import android.Manifest
import android.content.Intent
import android.content.pm.PackageManager
import android.graphics.Color
import android.os.Build
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.SystemBarStyle
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.getValue
import androidx.core.content.ContextCompat
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.lifecycleScope
import androidx.lifecycle.repeatOnLifecycle
import io.github.iamwehi.kelpie.data.ThemeMode
import io.github.iamwehi.kelpie.push.Notifier
import io.github.iamwehi.kelpie.ui.AgentTarget
import io.github.iamwehi.kelpie.ui.KelpieNavigation
import io.github.iamwehi.kelpie.ui.theme.KelpieTheme
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.launch
import org.unifiedpush.android.connector.UnifiedPush

class MainActivity : ComponentActivity() {
    /** An agent to open, from a tapped notification. */
    private val openAgent = MutableStateFlow<AgentTarget?>(null)

    /** Asked once per process, when a host first offers notifications. */
    private var askedForPush = false

    private val notificationPermission = registerForActivityResult(ActivityResultContracts.RequestPermission()) {}

    override fun onCreate(savedInstanceState: Bundle?) {
        enableEdgeToEdge()
        super.onCreate(savedInstanceState)
        val app = application as KelpieApplication
        // After a configuration change the launching intent was already handled.
        if (savedInstanceState == null) handle(intent)
        lifecycleScope.launch {
            repeatOnLifecycle(Lifecycle.State.STARTED) {
                app.hosts.hostStates
                    .map { states -> states.any { it.pushKey != null } }
                    .distinctUntilChanged()
                    .collect { offered -> if (offered) setUpPush(app) }
            }
        }
        setContent {
            val theme by app.preferences.themeMode.collectAsStateWithLifecycle(ThemeMode.SYSTEM)
            val dark = when (theme) {
                ThemeMode.SYSTEM -> isSystemInDarkTheme()
                ThemeMode.LIGHT -> false
                ThemeMode.DARK -> true
            }
            // System bar icons follow the app's theme, which may differ from the device's.
            DisposableEffect(dark) {
                val style = SystemBarStyle.auto(Color.TRANSPARENT, Color.TRANSPARENT) { dark }
                enableEdgeToEdge(statusBarStyle = style, navigationBarStyle = style)
                onDispose {}
            }
            KelpieTheme(theme) {
                KelpieNavigation(app.hosts, app.preferences, app.push, openAgent, onOpened = { openAgent.value = null })
            }
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        handle(intent)
    }

    private fun handle(intent: Intent?) {
        if (intent?.action != Notifier.ACTION_OPEN_AGENT) return
        val host = intent.getStringExtra(Notifier.EXTRA_HOST) ?: return
        val pane = intent.getStringExtra(Notifier.EXTRA_PANE) ?: return
        openAgent.value = AgentTarget(host, pane)
    }

    /** Picks a UnifiedPush distributor (the system's default, or asks) and asks to show notifications. */
    private fun setUpPush(app: KelpieApplication) {
        if (askedForPush) return
        askedForPush = true
        if (app.push.current() == null) {
            UnifiedPush.tryUseCurrentOrDefaultDistributor(this) { ok -> if (ok) app.push.distributorReady() }
        }
        val granted = Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU ||
            ContextCompat.checkSelfPermission(this, Manifest.permission.POST_NOTIFICATIONS) == PackageManager.PERMISSION_GRANTED
        if (!granted) notificationPermission.launch(Manifest.permission.POST_NOTIFICATIONS)
    }
}

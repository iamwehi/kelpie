package io.github.iamwehi.kelpie.ui.settings

import android.Manifest
import android.content.ClipData
import android.content.ClipDescription
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.os.PersistableBundle
import android.provider.Settings
import android.widget.Toast
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SegmentedButton
import androidx.compose.material3.SegmentedButtonDefaults
import androidx.compose.material3.SingleChoiceSegmentedButtonRow
import androidx.compose.material3.Slider
import androidx.compose.material3.SliderState
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.ClipEntry
import androidx.compose.ui.platform.LocalClipboard
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalUriHandler
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.core.app.NotificationManagerCompat
import androidx.core.content.ContextCompat
import androidx.lifecycle.compose.LifecycleResumeEffect
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import io.github.iamwehi.kelpie.R
import io.github.iamwehi.kelpie.core.ConnectionStatus
import io.github.iamwehi.kelpie.core.HostStateRecord
import io.github.iamwehi.kelpie.core.KelpieException
import io.github.iamwehi.kelpie.core.PushStatus
import io.github.iamwehi.kelpie.data.HostsRepository
import io.github.iamwehi.kelpie.data.ThemeMode
import io.github.iamwehi.kelpie.data.UiPreferences
import io.github.iamwehi.kelpie.push.Distributor
import io.github.iamwehi.kelpie.push.PushController
import io.github.iamwehi.kelpie.ui.SectionLabel
import io.github.iamwehi.kelpie.ui.theme.LocalKelpieColors
import io.github.iamwehi.kelpie.ui.theme.MetaStyle
import kotlinx.coroutines.launch
import kotlin.math.roundToInt
import org.unifiedpush.android.connector.FailedReason
import io.github.iamwehi.kelpie.ui.theme.Mono

private const val SOURCE_URL = "https://github.com/iamwehi/kelpie"
private const val NTFY_URL = "https://f-droid.org/packages/io.heckel.ntfy/"

@Composable
fun SettingsScreen(repository: HostsRepository, preferences: UiPreferences, push: PushController) {
    val theme by preferences.themeMode.collectAsStateWithLifecycle(ThemeMode.SYSTEM)
    val fontSize by preferences.terminalFontSize.collectAsStateWithLifecycle(UiPreferences.DEFAULT_FONT_SIZE)
    val confirmClose by preferences.confirmClose.collectAsStateWithLifecycle(true)
    val scope = rememberCoroutineScope()

    Scaffold { padding ->
        LazyColumn(
            Modifier.fillMaxSize().padding(padding),
            contentPadding = PaddingValues(start = 16.dp, end = 16.dp, top = 8.dp, bottom = 32.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            item(key = "header") {
                Text(
                    stringResource(R.string.settings),
                    style = MaterialTheme.typography.headlineLarge,
                    modifier = Modifier.padding(start = 4.dp, top = 12.dp, bottom = 8.dp),
                )
            }
            item(key = "appearance") {
                Group(stringResource(R.string.settings_appearance)) {
                    Text(stringResource(R.string.settings_theme), style = MaterialTheme.typography.titleMedium)
                    SingleChoiceSegmentedButtonRow(Modifier.fillMaxWidth()) {
                        val modes = ThemeMode.entries
                        modes.forEachIndexed { i, mode ->
                            SegmentedButton(
                                selected = theme == mode,
                                onClick = { scope.launch { preferences.setThemeMode(mode) } },
                                shape = SegmentedButtonDefaults.itemShape(i, modes.size),
                            ) { Text(stringResource(themeLabel(mode))) }
                        }
                    }
                }
            }
            item(key = "terminal") {
                Group(stringResource(R.string.settings_terminal)) {
                    FontSizeSetting(fontSize) { scope.launch { preferences.setTerminalFontSize(it) } }
                }
            }
            item(key = "sessions") {
                Group(stringResource(R.string.settings_sessions)) {
                    SwitchRow(
                        title = stringResource(R.string.settings_confirm_close),
                        subtitle = stringResource(R.string.settings_confirm_close_text),
                        checked = confirmClose,
                        onChange = { scope.launch { preferences.setConfirmClose(it) } },
                    )
                }
            }
            item(key = "notifications") { NotificationsGroup(repository, push) }
            item(key = "device") { DeviceGroup(repository) }
            item(key = "about") { AboutGroup() }
        }
    }
}

private fun themeLabel(mode: ThemeMode): Int = when (mode) {
    ThemeMode.SYSTEM -> R.string.theme_system
    ThemeMode.LIGHT -> R.string.theme_light
    ThemeMode.DARK -> R.string.theme_dark
}

/** A labelled card holding one group of settings. */
@Composable
private fun Group(title: String, content: @Composable ColumnScope.() -> Unit) {
    Column(Modifier.padding(top = 8.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
        SectionLabel(title, Modifier.padding(start = 4.dp))
        Surface(
            color = MaterialTheme.colorScheme.surfaceContainer,
            shape = MaterialTheme.shapes.large,
            modifier = Modifier.fillMaxWidth(),
        ) {
            Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(12.dp), content = content)
        }
    }
}

@Composable
private fun SwitchRow(title: String, subtitle: String, checked: Boolean, onChange: (Boolean) -> Unit) {
    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(16.dp)) {
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
            Text(title, style = MaterialTheme.typography.titleMedium)
            Text(subtitle, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
        }
        Switch(checked = checked, onCheckedChange = onChange)
    }
}

/** Terminal text size: a slider with a sample, saved when let go (pinching the terminal also sets it). */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun FontSizeSetting(saved: Float, onSave: (Float) -> Unit) {
    val min = UiPreferences.MIN_FONT_SIZE
    val max = UiPreferences.MAX_FONT_SIZE
    // One step per whole sp.
    val slider = remember { SliderState(saved, (max - min).toInt() - 1, min..max) }
    LaunchedEffect(saved) { slider.value = saved }
    val shown = slider.value
    Row(verticalAlignment = Alignment.CenterVertically) {
        Text(stringResource(R.string.settings_text_size), style = MaterialTheme.typography.titleMedium, modifier = Modifier.weight(1f))
        Text(stringResource(R.string.settings_text_size_value, shown.roundToInt()), style = MetaStyle)
    }
    Slider(
        slider,
        onValueChange = { slider.value = it },
        onValueChangeFinished = { onSave(slider.value) },
    )
    val colors = LocalKelpieColors.current
    Surface(
        color = colors.terminal,
        contentColor = colors.onTerminal,
        shape = MaterialTheme.shapes.medium,
        modifier = Modifier.fillMaxWidth(),
    ) {
        Text(
            stringResource(R.string.settings_text_size_sample),
            fontFamily = Mono,
            fontSize = shown.sp,
            lineHeight = (shown * 1.3f).sp,
            maxLines = 2,
            modifier = Modifier.padding(horizontal = 14.dp, vertical = 12.dp),
        )
    }
}

/** Where notifications come through (the UnifiedPush distributor), whether Android shows them, and each host's state. */
@Composable
private fun NotificationsGroup(repository: HostsRepository, push: PushController) {
    val context = LocalContext.current
    val uri = LocalUriHandler.current
    val scope = rememberCoroutineScope()
    // Re-read on return: a distributor may have been installed, or notifications turned on.
    var refresh by remember { mutableIntStateOf(0) }
    LifecycleResumeEffect(Unit) {
        refresh++
        onPauseOrDispose {}
    }
    val current = remember(refresh) { push.current() }
    val available = remember(refresh) { push.available() }
    val shown = remember(refresh) { NotificationManagerCompat.from(context).areNotificationsEnabled() }
    // Once refused, Android no longer asks: its notification settings are the way back.
    val openSettings = {
        context.startActivity(
            Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS).putExtra(Settings.EXTRA_APP_PACKAGE, context.packageName),
        )
    }
    val permission = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
        refresh++
        if (!granted) openSettings()
    }
    val hosts by repository.hostStates.collectAsStateWithLifecycle()
    val failures by push.registrationFailures.collectAsStateWithLifecycle()

    Group(stringResource(R.string.settings_notifications)) {
        if (available.isEmpty()) {
            Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                Text(stringResource(R.string.push_no_distributor), style = MaterialTheme.typography.titleMedium)
                Text(
                    stringResource(R.string.push_no_distributor_text),
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
            OutlinedButton(onClick = { uri.openUri(NTFY_URL) }) { Text(stringResource(R.string.push_get_ntfy)) }
        } else {
            DistributorChoice(current, available) { push.choose(it.packageName); refresh++ }
        }
        if (!shown) {
            Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                Text(stringResource(R.string.push_blocked), style = MaterialTheme.typography.titleMedium)
                Text(
                    stringResource(R.string.push_blocked_text),
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
            FilledTonalButton(onClick = {
                val askable = Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
                    ContextCompat.checkSelfPermission(context, Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED
                if (askable) permission.launch(Manifest.permission.POST_NOTIFICATIONS) else openSettings()
            }) { Text(stringResource(R.string.push_turn_on)) }
        }
        val sent = stringResource(R.string.push_test_sent)
        val failed = stringResource(R.string.push_test_failed)
        hosts.forEach { host ->
            HostPushRow(host, failures[host.id], current) {
                scope.launch {
                    val message = try {
                        repository.testPush(host.id)
                        sent
                    } catch (e: KelpieException) {
                        e.message ?: failed
                    }
                    Toast.makeText(context, message, Toast.LENGTH_LONG).show()
                }
            }
        }
    }
}

/** The distributor in use, and the others to switch to. */
@Composable
private fun DistributorChoice(current: Distributor?, available: List<Distributor>, onChoose: (Distributor) -> Unit) {
    Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
        Text(stringResource(R.string.push_distributor), style = MaterialTheme.typography.titleMedium)
        Text(
            current?.let { stringResource(R.string.push_distributor_current, it.label) }
                ?: stringResource(R.string.push_distributor_none),
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
    }
    if (available.size > 1 || current == null) {
        Column(Modifier.selectableGroup()) {
            available.forEach { distributor ->
                val selected = distributor.packageName == current?.packageName
                Row(
                    Modifier
                        .fillMaxWidth()
                        .selectable(selected = selected, role = Role.RadioButton) { if (!selected) onChoose(distributor) }
                        .padding(vertical = 4.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    RadioButton(selected = selected, onClick = null)
                    Text(distributor.label, style = MaterialTheme.typography.bodyLarge)
                }
            }
        }
    }
}

/** One host: whether its notifications reach this phone, and a test. */
@Composable
private fun HostPushRow(host: HostStateRecord, failure: FailedReason?, distributor: Distributor?, onTest: () -> Unit) {
    val connected = host.status == ConnectionStatus.Connected
    val status = when {
        failure != null -> when (failure) {
            FailedReason.ACTION_REQUIRED -> stringResource(R.string.push_failed_action, distributor?.label ?: "")
            FailedReason.NETWORK -> stringResource(R.string.push_failed_network)
            else -> stringResource(R.string.push_failed_internal)
        }
        else -> when (val push = host.push) {
            PushStatus.Registered -> stringResource(R.string.push_on)
            is PushStatus.Failed -> push.message.replaceFirstChar { it.uppercase() }
            PushStatus.Unregistered ->
                if (distributor == null) stringResource(R.string.push_needs_distributor) else stringResource(R.string.push_waiting)
            PushStatus.Unavailable ->
                if (connected) stringResource(R.string.push_host_off) else stringResource(R.string.push_not_connected)
        }
    }
    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(16.dp)) {
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
            Text(host.label, style = MaterialTheme.typography.titleMedium)
            Text(status, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
        }
        TextButton(onClick = onTest, enabled = connected && host.push == PushStatus.Registered) {
            Text(stringResource(R.string.push_test))
        }
    }
}

/** This phone's key, to authorize it on a host without the pairing flow. */
@Composable
private fun DeviceGroup(repository: HostsRepository) {
    val key = repository.deviceKey
    val clipboard = LocalClipboard.current
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    Group(stringResource(R.string.settings_device)) {
        Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
            Text(stringResource(R.string.settings_device_key), style = MaterialTheme.typography.titleMedium)
            Text(key.fingerprint, style = MetaStyle, color = MaterialTheme.colorScheme.onSurfaceVariant)
        }
        Text(
            stringResource(R.string.settings_device_key_text),
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            FilledTonalButton(onClick = {
                scope.launch { clipboard.setClipEntry(ClipEntry(ClipData.newPlainText("Kelpie key", key.publicOpenssh))) }
            }) { Text(stringResource(R.string.copy)) }
            OutlinedButton(onClick = {
                val send = Intent(Intent.ACTION_SEND).setType("text/plain").putExtra(Intent.EXTRA_TEXT, key.publicOpenssh)
                context.startActivity(Intent.createChooser(send, null))
            }) { Text(stringResource(R.string.share)) }
        }
        PrivateKeyExport(key.privateOpenssh)
    }
}

/**
 * Hands the private key to the clipboard or another app, after a warning and the phone's screen
 * lock. The key leaves the app unencrypted: whoever gets it can connect as this phone.
 */
@Composable
private fun PrivateKeyExport(privateKey: String) {
    val clipboard = LocalClipboard.current
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    var asking by remember { mutableStateOf(false) }
    val unlockTitle = stringResource(R.string.settings_export_key_unlock)

    fun export(action: () -> Unit) {
        asking = false
        if (!confirmScreenLock(context, unlockTitle, action)) {
            Toast.makeText(context, R.string.settings_export_key_no_lock, Toast.LENGTH_LONG).show()
        }
    }

    TextButton(onClick = { asking = true }) { Text(stringResource(R.string.settings_export_key)) }
    if (asking) {
        AlertDialog(
            onDismissRequest = { asking = false },
            title = { Text(stringResource(R.string.settings_export_key_title)) },
            text = { Text(stringResource(R.string.settings_export_key_text)) },
            dismissButton = { TextButton(onClick = { asking = false }) { Text(stringResource(R.string.cancel)) } },
            confirmButton = {
                Row {
                    TextButton(onClick = {
                        export {
                            val clip = ClipData.newPlainText("Kelpie private key", privateKey)
                            // Keeps the key out of the clipboard preview and keyboard suggestions.
                            clip.description.extras = PersistableBundle().apply { putBoolean(SENSITIVE_CLIP, true) }
                            scope.launch { clipboard.setClipEntry(ClipEntry(clip)) }
                        }
                    }) { Text(stringResource(R.string.copy)) }
                    TextButton(onClick = {
                        export {
                            val send = Intent(Intent.ACTION_SEND).setType("text/plain").putExtra(Intent.EXTRA_TEXT, privateKey)
                            context.startActivity(Intent.createChooser(send, null))
                        }
                    }) { Text(stringResource(R.string.share)) }
                }
            },
        )
    }
}

/** `ClipDescription.EXTRA_IS_SENSITIVE`, which has a name only from API 33 but is honoured by older keyboards. */
private val SENSITIVE_CLIP =
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) ClipDescription.EXTRA_IS_SENSITIVE else "android.content.extra.IS_SENSITIVE"

@Composable
private fun AboutGroup() {
    val context = LocalContext.current
    val uri = LocalUriHandler.current
    val version = remember {
        runCatching { context.packageManager.getPackageInfo(context.packageName, 0).versionName }.getOrNull() ?: "?"
    }
    Group(stringResource(R.string.settings_about)) {
        Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
            Text(stringResource(R.string.settings_version, version), style = MaterialTheme.typography.titleMedium)
            Text(stringResource(R.string.settings_license), style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
            Text(stringResource(R.string.settings_fonts), style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
        }
        OutlinedButton(onClick = { uri.openUri(SOURCE_URL) }) { Text(stringResource(R.string.settings_source)) }
    }
}

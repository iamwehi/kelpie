package io.github.iamwehi.kelpie.ui.settings

import android.content.ClipData
import android.content.Intent
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SegmentedButton
import androidx.compose.material3.SegmentedButtonDefaults
import androidx.compose.material3.SingleChoiceSegmentedButtonRow
import androidx.compose.material3.Slider
import androidx.compose.material3.SliderState
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.ClipEntry
import androidx.compose.ui.platform.LocalClipboard
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalUriHandler
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import io.github.iamwehi.kelpie.R
import io.github.iamwehi.kelpie.data.HostsRepository
import io.github.iamwehi.kelpie.data.ThemeMode
import io.github.iamwehi.kelpie.data.UiPreferences
import io.github.iamwehi.kelpie.ui.SectionLabel
import io.github.iamwehi.kelpie.ui.theme.LocalKelpieColors
import io.github.iamwehi.kelpie.ui.theme.MetaStyle
import kotlinx.coroutines.launch
import kotlin.math.roundToInt

private const val SOURCE_URL = "https://github.com/iamwehi/kelpie"

@Composable
fun SettingsScreen(repository: HostsRepository, preferences: UiPreferences) {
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
            fontFamily = FontFamily.Monospace,
            fontSize = shown.sp,
            lineHeight = (shown * 1.3f).sp,
            maxLines = 2,
            modifier = Modifier.padding(horizontal = 14.dp, vertical = 12.dp),
        )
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
    }
}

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
        }
        OutlinedButton(onClick = { uri.openUri(SOURCE_URL) }) { Text(stringResource(R.string.settings_source)) }
    }
}

package io.github.iamwehi.kelpie.ui.pairing

import android.content.ClipData
import android.content.Intent
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material3.Button
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.compositeOver
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.platform.ClipEntry
import androidx.compose.ui.platform.LocalClipboard
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import io.github.iamwehi.kelpie.R
import io.github.iamwehi.kelpie.core.ConnectionStatus
import io.github.iamwehi.kelpie.core.qrCode
import io.github.iamwehi.kelpie.data.HostsRepository
import io.github.iamwehi.kelpie.ui.QrDark
import io.github.iamwehi.kelpie.ui.QrLight
import io.github.iamwehi.kelpie.ui.Mascot
import io.github.iamwehi.kelpie.ui.StatusIndicator
import io.github.iamwehi.kelpie.ui.color
import io.github.iamwehi.kelpie.ui.hosts.connectionText
import io.github.iamwehi.kelpie.ui.hosts.connectionTone
import io.github.iamwehi.kelpie.ui.theme.MetaStyle
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

/** Shows this phone's key so the user can authorize it on the host, and the host's live state. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun PairingScreen(repository: HostsRepository, hostId: String, onDone: () -> Unit) {
    val hosts by repository.hosts.collectAsStateWithLifecycle()
    val states by repository.hostStates.collectAsStateWithLifecycle()
    val host = hosts.firstOrNull { it.id == hostId }
    val state = states.firstOrNull { it.id == hostId }
    val connected = state?.status == ConnectionStatus.Connected
    val publicKey = repository.deviceKey.publicOpenssh
    val context = LocalContext.current
    val clipboard = LocalClipboard.current
    val scope = rememberCoroutineScope()

    // While waiting for the key to be authorized, retry often instead of backing off.
    LaunchedEffect(connected) {
        while (!connected) {
            delay(3_000)
            repository.refresh()
        }
    }

    Scaffold(
        topBar = {
            TopAppBar(
                title = { Text(host?.label ?: hostId) },
                navigationIcon = {
                    IconButton(onClick = onDone) {
                        Icon(Icons.AutoMirrored.Filled.ArrowBack, contentDescription = stringResource(R.string.back))
                    }
                },
            )
        },
    ) { padding ->
        Column(
            Modifier.padding(padding).padding(16.dp).verticalScroll(rememberScrollState()),
            verticalArrangement = Arrangement.spacedBy(16.dp),
        ) {
            val tone = connectionTone(state)
            Surface(
                color = tone.color().copy(alpha = 0.14f).compositeOver(MaterialTheme.colorScheme.surfaceContainer),
                shape = MaterialTheme.shapes.large,
                modifier = Modifier.fillMaxWidth(),
            ) {
                Row(
                    Modifier.padding(16.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(12.dp),
                ) {
                    StatusIndicator(tone, size = 26.dp)
                    Text(connectionText(state), style = MaterialTheme.typography.titleMedium)
                }
            }
            if (connected) {
                Column(
                    Modifier.fillMaxWidth().padding(vertical = 24.dp),
                    horizontalAlignment = Alignment.CenterHorizontally,
                    verticalArrangement = Arrangement.spacedBy(12.dp),
                ) {
                    Mascot()
                    Text(stringResource(R.string.pairing_connected_title), style = MaterialTheme.typography.headlineSmall)
                    Text(
                        stringResource(R.string.pairing_connected),
                        style = MaterialTheme.typography.bodyLarge,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                        textAlign = TextAlign.Center,
                    )
                }
            } else {
                Text(stringResource(R.string.pairing_instructions, host?.label ?: hostId), style = MaterialTheme.typography.bodyLarge)
                if ((host?.hops?.size ?: 1) > 1) {
                    Text(stringResource(R.string.pairing_jump_instructions), style = MaterialTheme.typography.bodyMedium)
                }
                KeyQr(publicKey, Modifier.align(Alignment.CenterHorizontally).widthIn(max = 280.dp).fillMaxWidth())
                Surface(color = MaterialTheme.colorScheme.surfaceContainer, shape = MaterialTheme.shapes.medium) {
                    SelectionContainer {
                        Text(
                            publicKey,
                            fontFamily = FontFamily.Monospace,
                            style = MaterialTheme.typography.bodySmall,
                            modifier = Modifier.padding(14.dp),
                        )
                    }
                }
                Text(
                    stringResource(R.string.key_fingerprint, repository.deviceKey.fingerprint),
                    style = MetaStyle,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    FilledTonalButton(onClick = {
                        scope.launch { clipboard.setClipEntry(ClipEntry(ClipData.newPlainText("Kelpie key", publicKey))) }
                    }) { Text(stringResource(R.string.copy)) }
                    FilledTonalButton(onClick = {
                        val send = Intent(Intent.ACTION_SEND).setType("text/plain").putExtra(Intent.EXTRA_TEXT, publicKey)
                        context.startActivity(Intent.createChooser(send, null))
                    }) { Text(stringResource(R.string.share)) }
                }
            }
            Button(onClick = onDone, modifier = Modifier.align(Alignment.End)) {
                Text(stringResource(R.string.done))
            }
        }
    }
}

@Composable
private fun KeyQr(text: String, modifier: Modifier = Modifier) {
    val qr = remember(text) { qrCode(text) }
    val size = qr.size.toInt()
    Canvas(modifier.aspectRatio(1f).clip(MaterialTheme.shapes.large).background(QrLight).padding(14.dp)) {
        val cell = this.size.width / size
        for (y in 0 until size) {
            for (x in 0 until size) {
                if (qr.modules[y * size + x]) {
                    drawRect(QrDark, topLeft = Offset(x * cell, y * cell), size = Size(cell + 0.5f, cell + 0.5f))
                }
            }
        }
    }
}

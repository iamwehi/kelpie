package io.github.iamwehi.kelpie.ui.pairing

import android.Manifest
import android.content.pm.PackageManager
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material3.Button
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import io.github.iamwehi.kelpie.R
import io.github.iamwehi.kelpie.core.KelpieException
import io.github.iamwehi.kelpie.core.parsePairing
import io.github.iamwehi.kelpie.data.HostsRepository
import io.github.iamwehi.kelpie.ui.CodeBlock
import io.github.iamwehi.kelpie.ui.theme.LocalKelpieColors
import kotlinx.coroutines.launch

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun AddHostScreen(repository: HostsRepository, onBack: () -> Unit, onAdded: (String) -> Unit) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    var cameraAllowed by remember {
        mutableStateOf(context.checkSelfPermission(Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED)
    }
    val askCamera = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { cameraAllowed = it }
    var pasted by remember { mutableStateOf("") }
    var error by remember { mutableStateOf<String?>(null) }
    var adding by remember { mutableStateOf(false) }

    fun accept(text: String) {
        if (adding) return
        val host = try {
            parsePairing(text)
        } catch (e: KelpieException) {
            error = e.message
            return
        }
        adding = true
        scope.launch {
            repository.add(host)
            onAdded(host.id)
        }
    }

    Scaffold(
        topBar = {
            TopAppBar(
                title = { Text(stringResource(R.string.add_host)) },
                navigationIcon = {
                    IconButton(onClick = onBack) {
                        Icon(Icons.AutoMirrored.Filled.ArrowBack, contentDescription = stringResource(R.string.back))
                    }
                },
            )
        },
    ) { padding ->
        Column(
            Modifier.padding(padding).imePadding().verticalScroll(rememberScrollState()).padding(16.dp),
            verticalArrangement = Arrangement.spacedBy(16.dp),
        ) {
            Text(stringResource(R.string.add_host_intro), style = MaterialTheme.typography.bodyLarge)
            CodeBlock("kelpie-bridge pair", prompt = "$")
            Box(
                Modifier
                    .fillMaxWidth()
                    .aspectRatio(1f)
                    .clip(MaterialTheme.shapes.extraLarge)
                    .background(MaterialTheme.colorScheme.surfaceContainer)
                    .border(2.dp, LocalKelpieColors.current.accent, MaterialTheme.shapes.extraLarge),
                contentAlignment = Alignment.Center,
            ) {
                if (cameraAllowed) {
                    QrScanner(onText = ::accept, modifier = Modifier.fillMaxWidth().aspectRatio(1f))
                } else {
                    FilledTonalButton(onClick = { askCamera.launch(Manifest.permission.CAMERA) }) {
                        Text(stringResource(R.string.allow_camera))
                    }
                }
            }
            OutlinedTextField(
                value = pasted,
                onValueChange = {
                    pasted = it
                    error = null
                },
                label = { Text(stringResource(R.string.pairing_code)) },
                placeholder = { Text("KELPIE1 …") },
                isError = error != null,
                supportingText = error?.let { { Text(it) } },
                shape = MaterialTheme.shapes.medium,
                modifier = Modifier.fillMaxWidth(),
                minLines = 2,
            )
            Button(onClick = { accept(pasted) }, enabled = pasted.isNotBlank() && !adding, modifier = Modifier.fillMaxWidth()) {
                Text(stringResource(R.string.add))
            }
        }
    }
}

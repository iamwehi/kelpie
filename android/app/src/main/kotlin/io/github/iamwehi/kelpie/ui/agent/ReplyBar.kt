package io.github.iamwehi.kelpie.ui.agent

import android.net.Uri
import android.text.format.Formatter
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.PickVisualMediaRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.Send
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.FilledIconButton
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.IconButtonDefaults
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextField
import androidx.compose.material3.TextFieldDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import io.github.iamwehi.kelpie.R
import io.github.iamwehi.kelpie.ui.theme.LocalKelpieColors

/**
 * Quick keys and a reply field; a reply is sent followed by Enter. The paperclip sends an image or
 * file to the host and adds its path there to the reply.
 */
@Composable
fun ReplyBar(vm: AgentViewModel, draft: String = "") {
    var reply by rememberSaveable { mutableStateOf(draft) }
    val state by vm.state.collectAsStateWithLifecycle()
    val scheme = MaterialTheme.colorScheme
    val colors = LocalKelpieColors.current
    val context = LocalContext.current.applicationContext
    LaunchedEffect(vm) { vm.attachments.collect { reply = withPath(reply, it) } }
    fun attach(uri: Uri?) {
        if (uri == null) return
        vm.upload(context.contentResolver, uri) { name, limit ->
            context.getString(R.string.upload_too_large, name, Formatter.formatShortFileSize(context, limit))
        }
    }
    val pickImage = rememberLauncherForActivityResult(ActivityResultContracts.PickVisualMedia(), ::attach)
    val pickFile = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocument(), ::attach)
    var attachMenu by remember { mutableStateOf(false) }
    fun sendReply() {
        if (reply.isNotEmpty()) {
            vm.send(reply, listOf("enter"))
            reply = ""
        }
    }
    Surface(color = scheme.surfaceContainer) {
        Column {
            Row(
                Modifier.horizontalScroll(rememberScrollState()).padding(start = 12.dp, end = 12.dp, top = 6.dp),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                QUICK_KEYS.forEach { key -> KeyCap(key.label) { vm.send(null, key.keys) } }
            }
            Row(
                Modifier.padding(start = 12.dp, end = 12.dp, top = 4.dp, bottom = 10.dp),
                verticalAlignment = Alignment.Bottom,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                if (state.uploadLimit != null) {
                    Box(Modifier.padding(bottom = 4.dp)) {
                        IconButton(onClick = { attachMenu = true }, enabled = !state.uploading) {
                            val progress = state.uploadProgress
                            if (state.uploading && progress != null) {
                                CircularProgressIndicator(progress = { progress }, Modifier.size(22.dp), strokeWidth = 2.5.dp)
                            } else if (state.uploading) {
                                CircularProgressIndicator(Modifier.size(22.dp), strokeWidth = 2.5.dp)
                            } else {
                                Icon(painterResource(R.drawable.ic_attach), contentDescription = stringResource(R.string.attach))
                            }
                        }
                        DropdownMenu(expanded = attachMenu, onDismissRequest = { attachMenu = false }) {
                            DropdownMenuItem(
                                text = { Text(stringResource(R.string.attach_image)) },
                                onClick = {
                                    attachMenu = false
                                    pickImage.launch(PickVisualMediaRequest(ActivityResultContracts.PickVisualMedia.ImageOnly))
                                },
                            )
                            DropdownMenuItem(
                                text = { Text(stringResource(R.string.attach_file)) },
                                onClick = {
                                    attachMenu = false
                                    pickFile.launch(arrayOf("*/*"))
                                },
                            )
                        }
                    }
                }
                TextField(
                    value = reply,
                    onValueChange = { reply = it },
                    placeholder = { Text(stringResource(R.string.reply_hint)) },
                    keyboardOptions = KeyboardOptions(imeAction = ImeAction.Send),
                    keyboardActions = KeyboardActions(onSend = { sendReply() }),
                    shape = MaterialTheme.shapes.extraLarge,
                    colors = TextFieldDefaults.colors(
                        focusedContainerColor = scheme.surfaceContainerHighest,
                        unfocusedContainerColor = scheme.surfaceContainerHighest,
                        focusedIndicatorColor = Color.Transparent,
                        unfocusedIndicatorColor = Color.Transparent,
                    ),
                    modifier = Modifier.weight(1f),
                    maxLines = 4,
                )
                FilledIconButton(
                    onClick = ::sendReply,
                    enabled = reply.isNotEmpty(),
                    colors = IconButtonDefaults.filledIconButtonColors(containerColor = colors.accent, contentColor = colors.onAccent),
                    modifier = Modifier.padding(bottom = 4.dp),
                ) {
                    Icon(Icons.AutoMirrored.Filled.Send, contentDescription = stringResource(R.string.send))
                }
            }
        }
    }
}

/** A quick key drawn as a keyboard key. */
@Composable
private fun KeyCap(label: String, onClick: () -> Unit) {
    val scheme = MaterialTheme.colorScheme
    Surface(
        onClick = onClick,
        shape = MaterialTheme.shapes.small,
        color = scheme.surfaceContainerHighest,
        border = BorderStroke(1.dp, scheme.outlineVariant),
    ) {
        Text(
            label,
            fontFamily = FontFamily.Monospace,
            style = MaterialTheme.typography.labelLarge,
            modifier = Modifier.padding(horizontal = 16.dp, vertical = 9.dp),
        )
    }
}

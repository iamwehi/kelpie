package io.github.iamwehi.kelpie.ui.agent

import android.content.ContentResolver
import android.net.Uri
import android.provider.OpenableColumns
import io.github.iamwehi.kelpie.core.UploadSource
import java.io.InputStream

/** A picked file's display name, and its size when the provider knows it. */
data class PickedFile(val name: String, val size: Long?)

/** Looks up [uri]'s name and size. Blocking: call off the main thread. */
fun describe(resolver: ContentResolver, uri: Uri): PickedFile {
    var name: String? = null
    var size: Long? = null
    resolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE), null, null, null)?.use { c ->
        if (c.moveToFirst()) {
            name = c.getColumnIndex(OpenableColumns.DISPLAY_NAME).takeIf { it >= 0 && !c.isNull(it) }?.let(c::getString)
            size = c.getColumnIndex(OpenableColumns.SIZE).takeIf { it >= 0 && !c.isNull(it) }?.let(c::getLong)
        }
    }
    // The file's own size: the provider's index can lag behind a file that changed.
    val actual = runCatching { resolver.openFileDescriptor(uri, "r")?.use { it.statSize } }.getOrNull()
    return PickedFile(name ?: uri.lastPathSegment ?: "upload", sizeOf(actual, size))
}

/**
 * The size to announce for an upload: the file's own ([actual], from its descriptor), else what
 * the provider's index says ([indexed]); negative means unknown (a pipe, or a provider that
 * does not say).
 */
fun sizeOf(actual: Long?, indexed: Long?): Long? = actual?.takeIf { it >= 0 } ?: indexed?.takeIf { it >= 0 }

/**
 * Feeds [input] to kelpie-core one chunk at a time, so a file is never held in memory whole.
 * [onSent] hears how many bytes the host has (on a background thread).
 */
class StreamSource(private val input: InputStream, private val onSent: (Long) -> Unit) : UploadSource {
    override fun read(max: UInt): ByteArray {
        val buffer = ByteArray(max.toInt())
        var filled = 0
        while (filled < buffer.size) {
            val n = input.read(buffer, filled, buffer.size - filled)
            if (n < 0) break
            filled += n
        }
        return if (filled == buffer.size) buffer else buffer.copyOf(filled)
    }

    override fun onProgress(sent: ULong) = onSent(sent.toLong())
}

/** [reply] with [path] appended, separated by spaces; quoted if it contains whitespace. */
fun withPath(reply: String, path: String): String {
    val quoted = if (path.any(Char::isWhitespace)) "'$path'" else path
    val sep = if (reply.isEmpty() || reply.last().isWhitespace()) "" else " "
    return "$reply$sep$quoted "
}

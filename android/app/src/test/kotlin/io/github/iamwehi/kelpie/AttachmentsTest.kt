package io.github.iamwehi.kelpie

import io.github.iamwehi.kelpie.ui.agent.StreamSource
import io.github.iamwehi.kelpie.ui.agent.sizeOf
import io.github.iamwehi.kelpie.ui.agent.withPath
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Test
import java.io.ByteArrayInputStream

class AttachmentsTest {
    @Test
    fun pathsAreAddedToTheReply() {
        assertEquals("/tmp/a.png ", withPath("", "/tmp/a.png"))
        assertEquals("look at /tmp/a.png ", withPath("look at", "/tmp/a.png"))
        assertEquals("look at /tmp/a.png ", withPath("look at ", "/tmp/a.png"))
        assertEquals("'/tmp/my dir/a.png' ", withPath("", "/tmp/my dir/a.png"))
    }

    @Test
    fun theSourceFillsWholeChunksFromASlowStream() {
        val data = ByteArray(10) { it.toByte() }
        // Hands out at most 3 bytes per read.
        val slow = object : java.io.InputStream() {
            val inner = ByteArrayInputStream(data)
            override fun read() = inner.read()
            override fun read(b: ByteArray, off: Int, len: Int) = inner.read(b, off, minOf(len, 3))
        }
        var sent = 0L
        val source = StreamSource(slow) { sent = it }
        assertArrayEquals(data.copyOfRange(0, 4), source.read(4u))
        assertArrayEquals(data.copyOfRange(4, 8), source.read(4u))
        assertArrayEquals(data.copyOfRange(8, 10), source.read(4u))
        assertArrayEquals(ByteArray(0), source.read(4u))
        source.onProgress(10u)
        assertEquals(10L, sent)
    }

    @Test
    fun theFilesOwnSizeWinsOverTheIndex() {
        // The index lags behind a file that grew.
        assertEquals(23_934L, sizeOf(actual = 23_934, indexed = 5_575))
        // A pipe has no size of its own: the provider's word, else unknown.
        assertEquals(5_575L, sizeOf(actual = -1, indexed = 5_575))
        assertEquals(5_575L, sizeOf(actual = null, indexed = 5_575))
        assertEquals(null, sizeOf(actual = -1, indexed = null))
        assertEquals(0L, sizeOf(actual = 0, indexed = 12))
    }
}

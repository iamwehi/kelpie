package io.github.iamwehi.kelpie

import io.github.iamwehi.kelpie.data.HostCodec
import io.github.iamwehi.kelpie.data.StoredHop
import io.github.iamwehi.kelpie.data.StoredHost
import io.github.iamwehi.kelpie.data.toRecord
import io.github.iamwehi.kelpie.data.toStored
import kotlinx.serialization.SerializationException
import org.junit.Assert.assertEquals
import org.junit.Assert.assertThrows
import org.junit.Test

class HostCodecTest {
    private val hop = StoredHop("devbox.lan", 22, "ann", "SHA256:abc", requirePq = true)
    private val host = StoredHost("id1", "devbox", listOf(hop), "/run/user/1000/kelpie/bridge.sock")

    @Test
    fun roundTrips() {
        assertEquals(listOf(host), HostCodec.decode(HostCodec.encode(listOf(host))))
        assertEquals(emptyList<StoredHost>(), HostCodec.decode(null))
    }

    @Test
    fun ignoresFieldsFromNewerVersions() {
        val text = HostCodec.encode(listOf(host)).replace("\"label\"", "\"future\":1,\"label\"")
        assertEquals(listOf(host), HostCodec.decode(text))
    }

    @Test
    fun pairingAgainReplacesTheHost() {
        val other = host.copy(id = "id2")
        val renamed = host.copy(label = "devbox2")
        assertEquals(listOf(other, renamed), HostCodec.put(listOf(host, other), renamed))
    }

    @Test
    fun roundTripsThroughTheRecord() {
        val stored = host.copy(hops = listOf(hop.copy(port = 2222)))
        val record = stored.toRecord()
        assertEquals(2222.toUShort(), record.hops.single().port)
        assertEquals(stored, record.toStored())
    }

    @Test
    fun putAppendsANewId() {
        val other = host.copy(id = "id2")
        val added = host.copy(id = "id0")
        assertEquals(listOf(host, other, added), HostCodec.put(listOf(host, other), added))
    }

    @Test
    fun decodeRejectsNonJson() {
        assertThrows(SerializationException::class.java) {
            HostCodec.decode("not json")
        }
    }
}

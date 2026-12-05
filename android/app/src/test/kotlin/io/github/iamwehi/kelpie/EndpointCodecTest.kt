package io.github.iamwehi.kelpie

import io.github.iamwehi.kelpie.data.EndpointCodec
import io.github.iamwehi.kelpie.data.StoredEndpoint
import org.junit.Assert.assertEquals
import org.junit.Test

class EndpointCodecTest {
    private val endpoint = StoredEndpoint("https://ntfy.example/upAbc", "BKey", "auth")

    @Test
    fun roundTripsEndpointsByHost() {
        val map = mapOf("host-1" to endpoint, "host-2" to endpoint.copy(endpoint = "https://ntfy.example/upDef"))
        assertEquals(map, EndpointCodec.decode(EndpointCodec.encode(map)))
    }

    @Test
    fun missingOrUnreadableStorageIsEmpty() {
        assertEquals(emptyMap<String, StoredEndpoint>(), EndpointCodec.decode(null))
        assertEquals(emptyMap<String, StoredEndpoint>(), EndpointCodec.decode("not json"))
    }

    @Test
    fun ignoresFieldsFromNewerVersions() {
        val text = """{"h":{"endpoint":"https://e","p256dh":"k","auth":"a","temporary":true}}"""
        assertEquals(mapOf("h" to StoredEndpoint("https://e", "k", "a")), EndpointCodec.decode(text))
    }
}

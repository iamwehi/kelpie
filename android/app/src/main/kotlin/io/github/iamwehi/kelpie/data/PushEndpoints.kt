package io.github.iamwehi.kelpie.data

import androidx.datastore.core.DataStore
import androidx.datastore.preferences.core.Preferences
import androidx.datastore.preferences.core.edit
import androidx.datastore.preferences.core.stringPreferencesKey
import io.github.iamwehi.kelpie.core.PushSubscriptionRecord
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.map
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json

/** Where a host sends this phone's notifications, as the UnifiedPush distributor handed it out. */
@Serializable
data class StoredEndpoint(val endpoint: String, val p256dh: String, val auth: String)

fun StoredEndpoint.toRecord() = PushSubscriptionRecord(endpoint, p256dh, auth)

/** JSON form of the endpoint map; unknown fields are ignored so newer versions can add some. */
object EndpointCodec {
    private val json = Json { ignoreUnknownKeys = true }

    fun encode(endpoints: Map<String, StoredEndpoint>): String = json.encodeToString(endpoints)

    fun decode(text: String?): Map<String, StoredEndpoint> =
        text?.let { runCatching { json.decodeFromString<Map<String, StoredEndpoint>>(it) }.getOrNull() } ?: emptyMap()
}

/** Push endpoints by host id (one UnifiedPush instance per host). */
class PushEndpoints(private val dataStore: DataStore<Preferences>) {
    private val key = stringPreferencesKey("push_endpoints")

    val all: Flow<Map<String, StoredEndpoint>> = dataStore.data.map { EndpointCodec.decode(it[key]) }

    suspend fun put(hostId: String, endpoint: StoredEndpoint) {
        dataStore.edit { it[key] = EndpointCodec.encode(EndpointCodec.decode(it[key]) + (hostId to endpoint)) }
    }

    suspend fun remove(hostId: String) {
        dataStore.edit { it[key] = EndpointCodec.encode(EndpointCodec.decode(it[key]) - hostId) }
    }
}

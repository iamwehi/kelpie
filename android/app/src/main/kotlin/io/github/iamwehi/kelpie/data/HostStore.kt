package io.github.iamwehi.kelpie.data

import androidx.datastore.core.DataStore
import androidx.datastore.preferences.core.Preferences
import androidx.datastore.preferences.core.edit
import androidx.datastore.preferences.core.stringPreferencesKey
import io.github.iamwehi.kelpie.core.HopRecord
import io.github.iamwehi.kelpie.core.HostRecord
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.map
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json

@Serializable
data class StoredHop(val host: String, val port: Int, val user: String, val hostKey: String, val requirePq: Boolean)

@Serializable
data class StoredHost(val id: String, val label: String, val hops: List<StoredHop>, val socket: String)

/** JSON form of the host list; unknown fields are ignored so newer versions can add some. */
object HostCodec {
    private val json = Json { ignoreUnknownKeys = true }

    fun encode(hosts: List<StoredHost>): String = json.encodeToString(hosts)

    fun decode(text: String?): List<StoredHost> = text?.let { json.decodeFromString<List<StoredHost>>(it) } ?: emptyList()

    /** Adds `host`, replacing one with the same id (pairing again updates the host in place). */
    fun put(hosts: List<StoredHost>, host: StoredHost): List<StoredHost> =
        hosts.filterNot { it.id == host.id } + host
}

fun StoredHost.toRecord() = HostRecord(
    id = id,
    label = label,
    hops = hops.map { HopRecord(it.host, it.port.toUShort(), it.user, it.hostKey, it.requirePq) },
    socket = socket,
)

fun HostRecord.toStored() = StoredHost(
    id = id,
    label = label,
    hops = hops.map { StoredHop(it.host, it.port.toInt(), it.user, it.hostKey, it.requirePq) },
    socket = socket,
)

/** Paired hosts, in pairing order. */
class HostStore(private val dataStore: DataStore<Preferences>) {
    private val key = stringPreferencesKey("hosts")

    val hosts: Flow<List<HostRecord>> = dataStore.data.map { prefs -> HostCodec.decode(prefs[key]).map { it.toRecord() } }

    suspend fun put(host: HostRecord) {
        dataStore.edit { prefs -> prefs[key] = HostCodec.encode(HostCodec.put(HostCodec.decode(prefs[key]), host.toStored())) }
    }

    suspend fun remove(id: String) {
        dataStore.edit { prefs -> prefs[key] = HostCodec.encode(HostCodec.decode(prefs[key]).filterNot { it.id == id }) }
    }
}

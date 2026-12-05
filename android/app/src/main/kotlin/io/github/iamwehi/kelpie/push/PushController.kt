package io.github.iamwehi.kelpie.push

import android.content.Context
import android.content.pm.PackageManager
import android.util.Log
import io.github.iamwehi.kelpie.data.HostsRepository
import io.github.iamwehi.kelpie.data.PushEndpoints
import io.github.iamwehi.kelpie.data.StoredEndpoint
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import org.unifiedpush.android.connector.FailedReason
import org.unifiedpush.android.connector.UnifiedPush

/** A UnifiedPush distributor app (ntfy, NextPush, …). */
data class Distributor(val packageName: String, val label: String)

/**
 * Notifications through UnifiedPush: one registration ("instance") per host, with the host's
 * VAPID key. The distributor hands out an endpoint per host ([onEndpoint]); kelpie-core gives it
 * to that host, which then pushes encrypted notices to it.
 */
class PushController(
    private val context: Context,
    private val hosts: HostsRepository,
    private val endpoints: PushEndpoints,
    private val scope: CoroutineScope,
) {
    /** Host ids and the key each was registered with in this process (re-registered on every start). */
    private val registered = mutableMapOf<String, String>()
    private val failures = MutableStateFlow<Map<String, FailedReason>>(emptyMap())
    private val wantsDistributor = MutableStateFlow(false)

    /** Why the distributor could not register a host, by host id. */
    val registrationFailures: StateFlow<Map<String, FailedReason>> = failures.asStateFlow()

    /** A host offers notifications but no distributor is chosen yet: the activity should ask for one. */
    val needsDistributor: StateFlow<Boolean> = wantsDistributor.asStateFlow()

    init {
        scope.launch {
            hosts.hostStates.collect { states ->
                val offering = states.filter { it.pushKey != null }
                wantsDistributor.value = offering.isNotEmpty() && current() == null
                offering.forEach { register(it.id, it.label, it.pushKey!!) }
            }
        }
        // A removed host's registration goes with it.
        scope.launch {
            combine(hosts.storedHosts, endpoints.all, ::Pair).collect { (paired, stored) ->
                val ids = paired.map { it.id }.toSet()
                (stored.keys + synchronized(registered) { registered.keys }).filterNot { it in ids }.forEach { forget(it) }
            }
        }
    }

    private fun register(hostId: String, label: String, key: String) {
        if (current() == null) return
        synchronized(registered) {
            if (registered[hostId] == key) return
            registered[hostId] = key
        }
        try {
            UnifiedPush.register(context, hostId, messageForDistributor = "Kelpie: $label", vapid = key)
        } catch (e: Exception) {
            // A malformed key from the host (the connector checks its format).
            Log.w(TAG, "cannot register $hostId for push", e)
        }
    }

    private fun forget(hostId: String) {
        synchronized(registered) { registered.remove(hostId) }
        UnifiedPush.unregister(context, hostId)
        scope.launch { endpoints.remove(hostId) }
    }

    /** The distributor in use, if one is chosen and still installed. */
    fun current(): Distributor? =
        (UnifiedPush.getAckDistributor(context) ?: UnifiedPush.getSavedDistributor(context))?.let(::describe)

    /** Every installed distributor. */
    fun available(): List<Distributor> = UnifiedPush.getDistributors(context).map(::describe)

    /** Uses [packageName] from now on and registers every host with it. */
    fun choose(packageName: String) {
        UnifiedPush.saveDistributor(context, packageName)
        distributorReady()
    }

    /** A distributor was chosen (or confirmed): register every host that offers push. */
    fun distributorReady() {
        synchronized(registered) { registered.clear() }
        wantsDistributor.value = false
        failures.value = emptyMap()
        scope.launch {
            hosts.hostStates.first().filter { it.pushKey != null }.forEach { register(it.id, it.label, it.pushKey!!) }
        }
    }

    fun onEndpoint(hostId: String, endpoint: StoredEndpoint) {
        failures.value -= hostId
        scope.launch {
            if (hosts.storedHosts.first().any { it.id == hostId }) endpoints.put(hostId, endpoint) else forget(hostId)
        }
    }

    fun onFailed(hostId: String, reason: FailedReason) {
        Log.w(TAG, "push registration for $hostId failed: $reason")
        synchronized(registered) { registered.remove(hostId) }
        failures.value += hostId to reason
    }

    fun onUnregistered(hostId: String) {
        synchronized(registered) { registered.remove(hostId) }
        scope.launch { endpoints.remove(hostId) }
    }

    private fun describe(packageName: String): Distributor {
        val pm = context.packageManager
        val label = try {
            pm.getApplicationLabel(pm.getApplicationInfo(packageName, 0)).toString()
        } catch (_: PackageManager.NameNotFoundException) {
            packageName
        }
        return Distributor(packageName, label)
    }

    private companion object {
        const val TAG = "KelpiePush"
    }
}

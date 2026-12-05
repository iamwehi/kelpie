package io.github.iamwehi.kelpie

import android.app.Application
import android.content.Context
import android.os.Build
import androidx.datastore.preferences.preferencesDataStore
import androidx.lifecycle.DefaultLifecycleObserver
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.ProcessLifecycleOwner
import io.github.iamwehi.kelpie.data.DeviceKeyStore
import io.github.iamwehi.kelpie.data.HostStore
import io.github.iamwehi.kelpie.data.HostsRepository
import io.github.iamwehi.kelpie.data.PushEndpoints
import io.github.iamwehi.kelpie.data.UiPreferences
import io.github.iamwehi.kelpie.push.Notifier
import io.github.iamwehi.kelpie.push.PushController
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.SupervisorJob

private val Context.kelpieStore by preferencesDataStore("kelpie")

class KelpieApplication : Application() {
    lateinit var hosts: HostsRepository
        private set
    lateinit var preferences: UiPreferences
        private set
    lateinit var push: PushController
        private set

    override fun onCreate() {
        super.onCreate()
        val key = DeviceKeyStore(noBackupFilesDir).loadOrCreate("kelpie@${Build.MODEL}")
        // The device id is the start of the key's fingerprint (stable and already public); the
        // bridge relies on this rule (kelpie_proto::device_id) to revoke a device by its key.
        val deviceId = key.fingerprint.removePrefix("SHA256:").take(16)
        preferences = UiPreferences(kelpieStore)
        val scope = CoroutineScope(SupervisorJob())
        val endpoints = PushEndpoints(kelpieStore)
        hosts = HostsRepository(HostStore(kelpieStore), key, deviceId, scope, endpoints)
        Notifier.createChannels(this)
        push = PushController(this, hosts, endpoints, scope)
        // Connect only while the app is visible; push notifications cover the background.
        ProcessLifecycleOwner.get().lifecycle.addObserver(
            object : DefaultLifecycleObserver {
                override fun onStart(owner: LifecycleOwner) = hosts.start()

                override fun onStop(owner: LifecycleOwner) = hosts.stop()
            },
        )
    }
}

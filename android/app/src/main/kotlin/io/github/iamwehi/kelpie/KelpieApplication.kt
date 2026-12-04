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
import io.github.iamwehi.kelpie.data.UiPreferences
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.SupervisorJob

private val Context.kelpieStore by preferencesDataStore("kelpie")

class KelpieApplication : Application() {
    lateinit var hosts: HostsRepository
        private set
    lateinit var preferences: UiPreferences
        private set

    override fun onCreate() {
        super.onCreate()
        val key = DeviceKeyStore(noBackupFilesDir).loadOrCreate("kelpie@${Build.MODEL}")
        // The bridge only uses the device id to tell devices apart; the key fingerprint is stable
        // and already public.
        val deviceId = key.fingerprint.removePrefix("SHA256:").take(16)
        preferences = UiPreferences(kelpieStore)
        hosts = HostsRepository(HostStore(kelpieStore), key, deviceId, CoroutineScope(SupervisorJob()))
        // Connect only while the app is visible; push covers the background (M4).
        ProcessLifecycleOwner.get().lifecycle.addObserver(
            object : DefaultLifecycleObserver {
                override fun onStart(owner: LifecycleOwner) = hosts.start()

                override fun onStop(owner: LifecycleOwner) = hosts.stop()
            },
        )
    }
}

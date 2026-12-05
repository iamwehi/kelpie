package io.github.iamwehi.kelpie.push

import android.util.Log
import io.github.iamwehi.kelpie.KelpieApplication
import io.github.iamwehi.kelpie.core.decodePushNotice
import io.github.iamwehi.kelpie.data.StoredEndpoint
import org.unifiedpush.android.connector.FailedReason
import org.unifiedpush.android.connector.PushService
import org.unifiedpush.android.connector.data.PushEndpoint
import org.unifiedpush.android.connector.data.PushMessage

/** Receives endpoints and (decrypted) messages from the distributor; the instance is a host id. */
class KelpiePushService : PushService() {
    private val push get() = (application as KelpieApplication).push

    override fun onNewEndpoint(endpoint: PushEndpoint, instance: String) {
        // The connector always generates Web Push keys; without them the host cannot encrypt.
        val keys = endpoint.pubKeySet ?: run {
            Log.w(TAG, "endpoint for $instance has no keys")
            return
        }
        push.onEndpoint(instance, StoredEndpoint(endpoint.url, keys.pubKey, keys.auth))
    }

    override fun onMessage(message: PushMessage, instance: String) {
        if (!message.decrypted) {
            Log.w(TAG, "dropped a message for $instance that did not decrypt")
            return
        }
        val notice = decodePushNotice(message.content) ?: return
        Notifier(this).show(notice)
    }

    override fun onRegistrationFailed(reason: FailedReason, instance: String) = push.onFailed(instance, reason)

    override fun onUnregistered(instance: String) = push.onUnregistered(instance)

    private companion object {
        const val TAG = "KelpiePush"
    }
}

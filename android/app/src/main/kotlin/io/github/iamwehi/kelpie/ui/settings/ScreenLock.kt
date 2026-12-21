package io.github.iamwehi.kelpie.ui.settings

import android.app.KeyguardManager
import android.content.Context
import android.hardware.biometrics.BiometricManager.Authenticators
import android.hardware.biometrics.BiometricPrompt
import android.os.Build
import android.os.CancellationSignal

/**
 * Asks for the phone's screen lock (biometrics, or PIN, pattern or password) and calls
 * [onConfirmed] once it is given. Returns false, without asking, if the phone has no screen lock.
 */
fun confirmScreenLock(context: Context, title: String, onConfirmed: () -> Unit): Boolean {
    if (context.getSystemService(KeyguardManager::class.java)?.isDeviceSecure != true) return false
    val builder = BiometricPrompt.Builder(context).setTitle(title)
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
        builder.setAllowedAuthenticators(Authenticators.BIOMETRIC_STRONG or Authenticators.DEVICE_CREDENTIAL)
    } else {
        @Suppress("DEPRECATION")
        builder.setDeviceCredentialAllowed(true)
    }
    val callback = object : BiometricPrompt.AuthenticationCallback() {
        override fun onAuthenticationSucceeded(result: BiometricPrompt.AuthenticationResult) = onConfirmed()
    }
    builder.build().authenticate(CancellationSignal(), context.mainExecutor, callback)
    return true
}

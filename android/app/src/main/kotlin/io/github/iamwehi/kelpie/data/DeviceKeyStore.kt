package io.github.iamwehi.kelpie.data

import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.security.keystore.StrongBoxUnavailableException
import io.github.iamwehi.kelpie.core.DeviceKey
import io.github.iamwehi.kelpie.core.deviceKeyInfo
import io.github.iamwehi.kelpie.core.generateDeviceKey
import java.io.File
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/**
 * The device's SSH key, generated on the device and stored encrypted with an AES-GCM key held by
 * the Android Keystore (StrongBox when available). The file lives in `noBackupFilesDir` and is
 * also excluded from backup and device transfer by the data extraction rules.
 */
class DeviceKeyStore(private val dir: File) {
    private val file = File(dir, "device_key.bin")

    /** Loads the key, creating one on first use. If it cannot be decrypted (the Keystore key was
     * lost, e.g. after a restore), a new key replaces it and hosts must be paired again. */
    fun loadOrCreate(comment: String): DeviceKey {
        if (file.exists()) {
            runCatching { return deviceKeyInfo(decrypt(file.readBytes())) }
            file.delete()
        }
        val key = generateDeviceKey(comment)
        val tmp = File(dir, "device_key.bin.tmp")
        tmp.writeBytes(encrypt(key.privateOpenssh))
        check(tmp.renameTo(file)) { "cannot store the device key" }
        return key
    }

    private fun wrappingKey(): SecretKey {
        val keyStore = KeyStore.getInstance(KEYSTORE).apply { load(null) }
        (keyStore.getKey(ALIAS, null) as? SecretKey)?.let { return it }
        return try {
            generateWrappingKey(strongBox = true)
        } catch (_: StrongBoxUnavailableException) {
            generateWrappingKey(strongBox = false)
        }
    }

    private fun generateWrappingKey(strongBox: Boolean): SecretKey {
        val spec = KeyGenParameterSpec.Builder(ALIAS, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
            .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
            .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
            .setKeySize(256)
            .setIsStrongBoxBacked(strongBox)
            .build()
        return KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, KEYSTORE).run {
            init(spec)
            generateKey()
        }
    }

    private fun encrypt(plain: String): ByteArray {
        val cipher = Cipher.getInstance(TRANSFORMATION).apply { init(Cipher.ENCRYPT_MODE, wrappingKey()) }
        val iv = cipher.iv
        return byteArrayOf(iv.size.toByte()) + iv + cipher.doFinal(plain.toByteArray())
    }

    private fun decrypt(data: ByteArray): String {
        val ivLength = data[0].toInt()
        val iv = data.copyOfRange(1, 1 + ivLength)
        val cipher = Cipher.getInstance(TRANSFORMATION).apply {
            init(Cipher.DECRYPT_MODE, wrappingKey(), GCMParameterSpec(128, iv))
        }
        return String(cipher.doFinal(data, 1 + ivLength, data.size - 1 - ivLength))
    }

    private companion object {
        const val KEYSTORE = "AndroidKeyStore"
        const val ALIAS = "kelpie-device-key-wrap"
        const val TRANSFORMATION = "AES/GCM/NoPadding"
    }
}

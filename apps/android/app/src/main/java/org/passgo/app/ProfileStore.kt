package org.passgo.app

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.AtomicFile
import java.io.File
import java.io.InputStream
import java.io.ByteArrayOutputStream
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

class ProfileStore(private val context: Context) {
    companion object {
        // Activity recreation and the VPN service use separate store instances.
        private val credentialsLock = Any()
    }

    val profile get() = File(context.filesDir, "client.toml")
    private val encrypted get() = AtomicFile(File(context.filesDir, "credentials.bin"))
    private fun key(): SecretKey {
        val store = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
        (store.getKey("passgo", null) as? SecretKey)?.let { return it }
        return KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore").apply {
            init(KeyGenParameterSpec.Builder("passgo", KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM).setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE).build())
        }.generateKey()
    }
    fun saveSecrets(text: String) {
        val bytes = NodeCredentials.encode(text)
        synchronized(credentialsLock) {
            val cipher = Cipher.getInstance("AES/GCM/NoPadding").apply { init(Cipher.ENCRYPT_MODE, key()) }
            val out = encrypted.startWrite()
            try { out.write(cipher.iv); out.write(cipher.doFinal(bytes)); encrypted.finishWrite(out) }
            catch (e: Exception) { encrypted.failWrite(out); throw e }
        }
    }
    fun secrets(): ByteArray = synchronized(credentialsLock) {
        val bytes = try { encrypted.openRead().use { it.readLimited(NodeCredentials.MAX_BYTES + 28) } }
        catch (e: java.io.FileNotFoundException) {
            if (encrypted.baseFile.exists()) throw e
            return@synchronized "{}".toByteArray()
        }
        require(bytes.size in 29..NodeCredentials.MAX_BYTES + 28)
        Cipher.getInstance("AES/GCM/NoPadding").apply {
            init(Cipher.DECRYPT_MODE, key(), GCMParameterSpec(128, bytes.copyOfRange(0, 12)))
        }.doFinal(bytes.copyOfRange(12, bytes.size))
    }
}

internal fun InputStream.readLimited(limit: Int): ByteArray {
    val out = ByteArrayOutputStream()
    val buffer = ByteArray(8192)
    while (true) {
        val n = read(buffer)
        if (n < 0) return out.toByteArray()
        require(out.size() + n <= limit)
        out.write(buffer, 0, n)
    }
}

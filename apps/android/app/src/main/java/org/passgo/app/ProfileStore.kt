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
import org.json.JSONObject

class ProfileStore(private val context: Context) {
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
    fun saveProfile(bytes: ByteArray) {
        require(bytes.size in 1..1048576)
        val file = AtomicFile(profile)
        val out = file.startWrite()
        try { out.write(bytes); file.finishWrite(out) } catch (e: Exception) { file.failWrite(out); throw e }
    }
    fun saveSecrets(text: String) {
        require(text.toByteArray().size <= 16384)
        val values = JSONObject(text)
        require(values.length() in 1..16)
        values.keys().forEach { require(it.length <= 128 && values.getString(it).matches(Regex("[a-fA-F0-9]{64}"))) }
        val cipher = Cipher.getInstance("AES/GCM/NoPadding").apply { init(Cipher.ENCRYPT_MODE, key()) }
        val out = encrypted.startWrite()
        try { out.write(cipher.iv); out.write(cipher.doFinal(text.toByteArray())); encrypted.finishWrite(out) }
        catch (e: Exception) { encrypted.failWrite(out); throw e }
    }
    fun secrets(): ByteArray {
        val bytes = encrypted.openRead().use { it.readLimited(16432) }
        require(bytes.size in 29..16412)
        return Cipher.getInstance("AES/GCM/NoPadding").apply {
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

package org.passgo.app

import org.json.JSONObject
import org.json.JSONTokener
import org.json.JSONException

/** The same UTF-8 limits apply before editing and before encrypted storage. */
internal object NodeCredentials {
    const val MAX_BYTES = 16 * 1024
    private val token = Regex("[a-fA-F0-9]{64}")

    fun accepts(text: String) = text.length <= MAX_BYTES && text.toByteArray(Charsets.UTF_8).size <= MAX_BYTES

    fun encode(text: String): ByteArray {
        require(text.length <= MAX_BYTES)
        val bytes = text.toByteArray(Charsets.UTF_8)
        require(bytes.size <= MAX_BYTES)
        val values = try {
            val reader = JSONTokener(text)
            val parsed = reader.nextValue() as? JSONObject ?: throw IllegalArgumentException()
            require(reader.nextClean() == '\u0000')
            parsed
        } catch (_: JSONException) { throw IllegalArgumentException("凭据 JSON 格式无效") }
        require(values.length() in 1..16)
        values.keys().forEach {
            val value = values.get(it) as? String ?: throw IllegalArgumentException()
            require(it.toByteArray(Charsets.UTF_8).size <= 128 && token.matches(value))
        }
        // Android's parser accepts additional spellings; the native core consumes strict JSON.
        return values.toString().toByteArray(Charsets.UTF_8).also { require(it.size <= MAX_BYTES) }
    }
}

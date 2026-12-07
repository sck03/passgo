package org.passgo.app

import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import org.json.JSONObject

/** One bounded bridge shared by native forms, rules, file and QR imports. */
internal object ProfileApi {
    private fun decode(bytes: ByteArray): JSONObject {
        val value = JSONObject(bytes.toString(Charsets.UTF_8))
        if (!value.isNull("error")) throw ProfileFailure(value.optString("outcome", "unknown"), value.optString("error_field").takeUnless { it == "null" || it.isEmpty() }, value.getString("error"))
        check(value.getInt("version") == 1) { "配置接口版本不兼容" }
        return value
    }
    private fun once(store: ProfileStore, action: JSONObject): JSONObject {
        val input = JSONObject().put("version",1).put("action",action).toString().toByteArray()
        require(input.size <= 65536) { "配置改动超过 64 KiB，请分批保存" }
        val bytes = Native.profile(store.profile.path.toByteArray(),input)
        require(bytes.size <= 65536)
        return decode(bytes)
    }
    suspend fun request(store: ProfileStore, action: JSONObject): JSONObject = withContext(Dispatchers.IO) {
        val deadline = android.os.SystemClock.elapsedRealtime() + 60000
        fun read(a: JSONObject): JSONObject {
            check(android.os.SystemClock.elapsedRealtime() < deadline) { "配置读取超时" }
            return once(store, a)
        }
        if (action.getString("type") == "export") {
            val text = StringBuilder(); var size = 0; var revision: String? = null; var digest: String? = null; var total = -1
            var result: JSONObject? = null
            for (i in 0 until 256) {
                kotlinx.coroutines.currentCoroutineContext().ensureActive()
                val response = read(JSONObject().put("type","export_chunk").put("revision", revision ?: JSONObject.NULL).put("offset", size))
                val part = response.getJSONObject("explanation"); val chunk = part.getString("text")
                val end = size + chunk.toByteArray(Charsets.UTF_8).size
                val count = part.getInt("total")
                check(count in 1..1048576 && (total == -1 || total == count) && part.getInt("offset") == size && part.getInt("next") == end && end > size && end <= count)
                check(revision == null || revision == part.getString("revision")); check(digest == null || digest == part.getString("sha256"))
                revision = part.getString("revision"); digest = part.getString("sha256"); total = count; size = end; text.append(chunk)
                if(size == total) { part.put("text",text.toString()); result = response; break }
            }
            check(result != null) { "配置分块不完整" }
            val sha = java.security.MessageDigest.getInstance("SHA-256").digest(text.toString().toByteArray()).joinToString("") { "%02x".format(it) }
            check(sha == digest) { "配置备份摘要不匹配" }
            return@withContext result
        }
        val response = read(action)
        if (!response.isNull("profile")) {
            val profile = response.getJSONObject("profile"); val fields = profile.getJSONArray("fields"); val total = profile.optInt("total",fields.length())
            try {
                check(total in fields.length()..1024)
                while (fields.length() < total) {
                    kotlinx.coroutines.currentCoroutineContext().ensureActive()
                    val next = read(JSONObject().put("type","inspect_page").put("revision",profile.getString("revision")).put("offset",fields.length())).getJSONObject("profile")
                    val page = next.getJSONArray("fields")
                    check(next.getString("revision") == profile.getString("revision") && next.getInt("total") == total && next.getInt("offset") == fields.length() && page.length() in 1..(total-fields.length()))
                    for (i in 0 until page.length()) fields.put(page.getJSONObject(i))
                }
            } catch (e: Exception) {
                if(action.getString("type") in listOf("save","import_ca","clear_ca")) throw ProfileFailure("saved_read_failed", null, "保存已确认，但读取新配置未完成；请只读核对，勿重复保存：${e.message}")
                throw e
            }
        }
        response
    }
    suspend fun importProfile(store: ProfileStore, data: ByteArray, preview: JSONObject? = null): JSONObject = withContext(Dispatchers.IO) {
        require(data.size in 1..1048576)
        decode(Native.importProfile(store.profile.path.toByteArray(),data,
            (preview?.getString("revision") ?: "").toByteArray(),(preview?.getString("candidate_sha256") ?: "").toByteArray()))
    }
}

internal class ProfileFailure(val outcome: String, val field: String?, detail: String) : IllegalStateException(
    (when(outcome) { "not_committed" -> "未提交"; "saved_read_failed" -> "已保存，视图读取失败"; "read_failed" -> "读取失败"; else -> "结果未知待核对" }) + "：" + detail
)

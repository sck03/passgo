package org.passgo.app

import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import org.json.JSONObject

/** One bounded bridge shared by native forms, rules, file and QR imports. */
internal object ProfileApi {
    private fun decode(bytes: ByteArray): JSONObject {
        val value = JSONObject(bytes.toString(Charsets.UTF_8))
        if (!value.isNull("error")) error(value.getString("error"))
        check(value.getInt("version") == 1) { "配置接口版本不兼容" }
        return value
    }
    suspend fun request(store: ProfileStore, action: JSONObject): JSONObject = withContext(Dispatchers.IO) {
        val input = JSONObject().put("version",1).put("action",action).toString().toByteArray()
        require(input.size <= 65536) { "规则文档超过 64 KiB，请缩小单条规则" }
        decode(Native.profile(store.profile.path.toByteArray(),input))
    }
    suspend fun importProfile(store: ProfileStore, data: ByteArray, preview: JSONObject? = null): JSONObject = withContext(Dispatchers.IO) {
        require(data.size in 1..1048576)
        decode(Native.importProfile(store.profile.path.toByteArray(),data,
            (preview?.getString("revision") ?: "").toByteArray(),(preview?.getString("candidate_sha256") ?: "").toByteArray()))
    }
}

package org.passgo.app

import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import org.json.JSONObject

/** Serializes management traffic; only confirmed snapshots leave this boundary. */
class CoreControl {
    private val requests = Mutex()
    suspend fun request(command: JSONObject): JSONObject = requests.withLock {
        val handle = TunnelService.handle
        check(handle > 0) { "服务未连接" }
        val result = withContext(Dispatchers.IO) {
            JSONObject(String(Native.command(handle,
                JSONObject().put("version", 2).put("command", command).toString().toByteArray())))
        }
        check(handle == TunnelService.handle) { "服务已经重新连接，请刷新状态" }
        check(result.isNull("error")) { result.optString("error") }
        val snapshot = result.getJSONObject("snapshot")
        if (!result.isNull("probe")) snapshot.put("last_probe", result.getJSONObject("probe"))
        snapshot
    }
}

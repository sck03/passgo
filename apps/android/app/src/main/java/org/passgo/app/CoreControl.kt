package org.passgo.app

import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.withContext
import org.json.JSONObject

/** Bounded independent reads/probes; mutations still serialize and retain CAS. */
class CoreControl {
    private val writes = Mutex()
    private val reads = Mutex()
    private val probes = Mutex()
    suspend fun request(command: JSONObject): JSONObject {
        val gate = when (command.optString("type")) {
            "snapshot", "watch" -> reads
            "test_node" -> probes
            else -> writes
        }
        check(gate.tryLock()) { "同类操作正在进行，请稍后重试" }
        try {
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
        return snapshot
        } finally { gate.unlock() }
    }
}

package org.passgo.app

import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.withContext
import org.json.JSONObject

/** Bounded independent reads/probes; mutations still serialize and retain CAS. */
internal interface ControlTransport {
    suspend fun request(command: JSONObject): JSONObject
    suspend fun poll(current: JSONObject?, full: Boolean): JSONObject?
}
internal class CoreControl : ControlTransport {
    private val writes = Mutex()
    private val reads = Mutex()
    private val probes = Mutex()
    override suspend fun request(command: JSONObject): JSONObject {
        val gate = when (Native.controlKind(command.optString("type").toByteArray())) {
            1 -> reads
            2 -> probes
            else -> writes
        }
        check(gate.tryLock()) { "同类操作正在进行，请稍后重试" }
        try {
            return exchange(command)
        } finally {
            gate.unlock()
        }
    }

    private suspend fun exchange(command: JSONObject): JSONObject {
        val handle = TunnelService.handle
        check(handle > 0) { "服务未连接" }
        val result = withContext(Dispatchers.IO) {
            val request = JSONObject().put("version", 2).put("command", command).toString().toByteArray()
            val reply = Native.command(handle, request)
            val error = String(Native.validateControl(request, reply))
            check(error.isEmpty()) { error }
            JSONObject(String(reply))
        }
        check(handle == TunnelService.handle) { "服务已经重新连接，请刷新状态" }
        check(result.isNull("error")) { result.optString("error") }
        if (command.optString("type") in listOf("health", "verify_saved_config")) return result.getJSONObject("health")
        val snapshot = result.getJSONObject("snapshot")
        if (!result.isNull("probe")) snapshot.put("last_probe", result.getJSONObject("probe"))
        return snapshot
    }

    override suspend fun poll(current: JSONObject?, full: Boolean): JSONObject? {
        if (current == null || full || current.optJSONObject("resources")?.optInt("flows_used", 0) != 0) {
            val command = JSONObject().put("type", "snapshot")
            if (current != null && !current.isNull("flows_after")) command.put("type", "flow_page")
                .put("after", current.getLong("flows_after")).put("expected_instance", current.getString("instance"))
                .put("expected_generation", current.getLong("generation"))
            return request(command)
        }
        val health = request(JSONObject().put("type", "health"))
        val changed = listOf("instance", "generation", "network_generation", "sequence", "running").any {
            health.opt(it) != current.opt(it)
        }
        return if (changed) request(JSONObject().put("type", "snapshot")) else null
    }
}

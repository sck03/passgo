package org.passgo.app

import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.withContext
import org.json.JSONObject

/** The published tree is immutable. Only copy the map whose keys will change. */
internal fun JSONObject.copyFields(): JSONObject {
    val copy = JSONObject()
    keys().forEach { key -> copy.put(key, get(key)) }
    return copy
}

/** Keep the byte totals and both rates from one confirmed core sample. */
internal fun JSONObject.withCounters(health: JSONObject): JSONObject? {
    var update: JSONObject? = null
    fun count(source: String, key: String = source, optional: Boolean = false) {
        val value = if (optional && health.isNull(source)) null else health.getLong(source)
        if (value == (opt(key) as? Number)?.toLong()) return
        val target = update ?: copyFields().also { update = it }
        target.put(key, value ?: JSONObject.NULL)
    }
    count("active_flows", "flows_total")
    count("application_upload_bytes")
    count("application_download_bytes")
    count("application_upload_rate", optional = true)
    count("application_download_rate", optional = true)
    return update
}

/** Bounded independent reads/probes; mutations still serialize and retain CAS. */
internal interface ControlTransport {
    suspend fun request(command: JSONObject): JSONObject
    suspend fun poll(current: JSONObject?, full: Boolean): JSONObject?
}
internal class CoreControl : ControlTransport {
    companion object {
        const val VERSION = 4
        fun encode(command: JSONObject): ByteArray =
            JSONObject().put("version", VERSION).put("command", command).toString().toByteArray()
    }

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
            val request = encode(command)
            val reply = Native.command(handle, request)
            val error = String(Native.validateControl(request, reply))
            check(error.isEmpty()) { error }
            JSONObject(String(reply))
        }
        check(handle == TunnelService.handle) { "服务已经重新连接，请刷新状态" }
        check(result.isNull("error")) { result.optString("error") }
        if (command.optString("type") in listOf("health", "verify_saved_config")) return result.getJSONObject("health")
        if (command.optString("type") == "flow_page") return result.getJSONObject("flow_page")
        val snapshot = result.getJSONObject("snapshot")
        if (!result.isNull("probe")) snapshot.put("last_probe", result.getJSONObject("probe"))
        return snapshot
    }

    override suspend fun poll(current: JSONObject?, full: Boolean): JSONObject? {
        if (current == null || full) {
            return request(JSONObject().put("type", "snapshot"))
        }
        val health = request(JSONObject().put("type", "health"))
        val changed = listOf("instance", "generation", "network_generation", "sequence", "running").any {
            health.opt(it) != current.opt(it)
        }
        if (changed) return request(JSONObject().put("type", "snapshot"))
        return current.withCounters(health)
    }
}

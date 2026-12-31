package org.passgo.app

import androidx.compose.runtime.*
import kotlinx.coroutines.*
import org.json.JSONObject

/** Confirmed UI state and request coordination. Drafts remain owned by the page. */
internal class ClientController(
    private val control: ControlTransport,
    private val scope: CoroutineScope,
    private val handle: () -> Long = { TunnelService.handle },
    private val operationKind: (String) -> Int = { Native.controlKind(it.toByteArray()) }
) {
    var state by mutableStateOf<JSONObject?>(null); private set
    var fresh by mutableStateOf(false); private set
    var error by mutableStateOf("")
    var pending by mutableStateOf(false); private set
    private var reading = false
    var measuring by mutableStateOf(false); private set
    private val revision = ControlRevision()
    // One latest user request per read kind. Periodic polls never join this queue.
    private val waiting = linkedMapOf<String, () -> Unit>()
    private fun requestRead(kind: String, action: () -> Unit) {
        val ticket = revision.capture(handle())
        val instance = state?.optString("instance")
        val generation = state?.optLong("generation")
        waiting[kind] = {
            if (!pending && revision.belongsToWrite(ticket, handle()) &&
                instance == state?.optString("instance") && generation == state?.optLong("generation")) action()
        }
    }
    private fun finishRead() {
        reading = false
        while (!reading && waiting.isNotEmpty()) waiting.remove(waiting.keys.first())?.invoke()
    }
    fun foreground() {
        waiting.clear()
        revision.advance()
        fresh = false
    }
    fun disconnected() {
        waiting.clear()
        state = null
        fresh = false
        revision.advance()
    }
    private fun publish(next: JSONObject): Boolean {
        val previous = state
        if (previous != null && previous.optString("instance") == next.optString("instance") &&
            next.optLong("sequence") < previous.optLong("sequence")) return false
        if (previous != null && listOf("instance", "generation", "network_generation").all { previous.opt(it) == next.opt(it) }) {
            if (next.isNull("backpressure") && !previous.isNull("backpressure")) {
                next.put("backpressure", previous.getJSONObject("backpressure"))
                val remote = previous.optJSONObject("resources")?.optJSONObject("remote")
                if (remote != null) next.optJSONObject("resources")?.put("remote", remote)
            }
            if (!next.has("last_probe") && previous.has("last_probe"))
                next.put("last_probe", previous.getJSONObject("last_probe"))
        }
        state = next
        fresh = true
        if (previous != null && previous.optString("instance") != next.optString("instance")) revision.advance()
        else revision.published()
        return true
    }
    private fun flowPage(page: JSONObject): JSONObject {
        val previous = state ?: error("连接状态未知，请重新读取")
        val health = page.getJSONObject("health")
        check(listOf("instance", "generation", "network_generation", "running").all { previous.opt(it) == health.opt(it) }
            && health.getLong("sequence") >= previous.optLong("sequence")) { "连接状态已变化，请重新读取" }
        return JSONObject(previous, previous.keys().asSequence().toList().toTypedArray())
            .put("sequence", health.getLong("sequence"))
            .put("application_upload_bytes", health.getLong("application_upload_bytes"))
            .put("application_download_bytes", health.getLong("application_download_bytes"))
            .put("flows_total", health.getLong("active_flows"))
            .put("flows", page.getJSONArray("flows"))
            .put("flows_after", page.opt("after") ?: JSONObject.NULL)
            .put("flows_next", page.opt("next") ?: JSONObject.NULL)
    }
    fun send(type: String, values: Map<String, Any> = emptyMap(), confirmed: () -> Unit = {}) {
        if (!fresh) { error="核心状态未知待核对；保留当前表单，请先只读刷新"; return }
        val kind = operationKind(type)
        val probe = kind == 2
        val read = kind == 1
        if (pending || (probe && measuring)) return
        if (read && reading) {
            requestRead(type) { send(type, values, confirmed) }
            return
        }
        if (read) reading = true else if (probe) measuring = true else {
            pending = true
            waiting.clear()
            revision.advance()
        }
        val instance = state?.optString("instance") ?: ""
        val generation = state?.optLong("generation") ?: 0
        val ticket = revision.capture(handle())
        scope.launch {
            try {
                val command = JSONObject().put("type", type).put("expected_instance", instance).put("expected_generation", generation)
                values.forEach { (key, value) -> command.put(key, value) }
                val reply = control.request(command)
                val next = if (type == "flow_page") flowPage(reply) else reply
                if (!revision.belongsToWrite(ticket, handle()) || state?.optString("instance") != instance) return@launch
                if (probe && (pending || state?.optLong("generation") != generation || next.optLong("generation") != generation || state?.optLong("network_generation") != next.optLong("network_generation"))) return@launch
                if (publish(next)) { confirmed(); error = "" }
            } catch (e: CancellationException) {
                if (!read && !probe && revision.belongsToWrite(ticket, handle())) {
                    fresh = false
                    error = "操作等待已取消，结果未知；请只读核对，勿重复操作"
                    revision.advance()
                }
                throw e
            } catch (e: Exception) {
                // A newer display does not acknowledge this particular mutation.
                val current = if (!read && !probe) revision.belongsToWrite(ticket, handle())
                    else revision.isCurrent(ticket, handle())
                if (current) {
                    error = e.message ?: "操作未确认，请核对当前状态"
                    fresh = false
                    revision.advance()
                    val refresh = revision.capture(ticket.handle)
                    try {
                        val snapshot = control.request(JSONObject().put("type", "snapshot"))
                        if (revision.isCurrent(refresh, handle())) publish(snapshot)
                    } catch (cancelled: CancellationException) {
                        throw cancelled
                    } catch (_: Exception) {
                        // Keep the original failure and require a fresh snapshot.
                    }
                }
            } finally { if (read) finishRead() else if (probe) measuring = false else pending = false }
        }
    }
    suspend fun refresh(full: Boolean, manual: Boolean = false, connections: Boolean = false) {
        if (pending || handle() <= 0) return
        if (reading) {
            if (manual) requestRead("snapshot") {
                scope.launch(start = CoroutineStart.UNDISPATCHED) { refresh(full, true, connections) }
            }
            return
        }
        val ticket = revision.capture(handle())
        reading = true
        try {
            val current = state?.takeIf { fresh && (connections || it.isNull("flows_after")) }
            val next = if (connections && current != null) {
                control.request(JSONObject().put("type", "flow_page")
                    .put("after", current.opt("flows_after") ?: JSONObject.NULL)
                    .put("expected_instance", current.getString("instance"))
                    .put("expected_generation", current.getLong("generation")))
            } else control.poll(current, full)
            if (revision.isCurrent(ticket, handle()) && next != null) {
                publish(if (connections && current != null) flowPage(next) else next)
                if (manual) error = ""
            }
        } catch (e: CancellationException) {
            throw e
        } catch (_: Exception) {
            if (revision.isCurrent(ticket, handle())) {
                fresh = false
                revision.advance()
                if (manual) error = "只读核对失败，草稿保留"
            }
        } finally { finishRead() }
    }
}

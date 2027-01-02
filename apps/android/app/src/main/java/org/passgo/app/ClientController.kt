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
    var connectionPage by mutableStateOf<JSONObject?>(null); private set
    var connectionNotice by mutableStateOf(""); private set
    private var connectionsVisible = false
    private var pageRevision = 0L
    fun showConnections(visible: Boolean) {
        if (connectionsVisible == visible) return
        connectionsVisible = visible
        pageRevision++
        waiting.remove("flow_page")
        connectionPage = null
        connectionNotice = ""
    }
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
        val base = state ?: return
        val view = pageRevision
        waiting[kind] = {
            if (!pending && view == pageRevision && revision.belongsToWrite(ticket, handle()) &&
                ConnectionPage.sameScope(state, base)) action()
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
        connectionPage = null
        connectionNotice = ""
        fresh = false
        revision.advance()
    }
    private fun publish(next: JSONObject, page: JSONObject? = null): Boolean {
        val previous = state
        if (previous != null && previous.optString("instance") == next.optString("instance") &&
            next.optLong("sequence") < previous.optLong("sequence")) return false
        if (previous != null && ConnectionPage.sameScope(previous, next)) {
            if (next.isNull("backpressure") && !previous.isNull("backpressure")) {
                next.put("backpressure", previous.getJSONObject("backpressure"))
                val remote = previous.optJSONObject("resources")?.optJSONObject("remote")
                if (remote != null) next.optJSONObject("resources")?.let {
                    next.put("resources", it.copyFields().put("remote", remote))
                }
            }
            if (!next.has("last_probe") && previous.has("last_probe"))
                next.put("last_probe", previous.getJSONObject("last_probe"))
        }
        state = if (!fresh || !ConnectionPage.sameScope(previous, next)) {
            // Do not show a rate from before foregrounding or switching networks.
            next.copyFields().apply {
                remove("application_upload_rate")
                remove("application_download_rate")
            }
        } else next
        connectionPage = page
        fresh = true
        if (previous != null && previous.optString("instance") != next.optString("instance")) revision.advance()
        else revision.published()
        return true
    }
    // Publish the complete configuration and its explicit endpoint page together.
    // A missing follow-up reply must never cause a second close request.
    private suspend fun display(base: JSONObject, ticket: ControlRevision.Ticket,
        page: JSONObject? = null, requested: Any? = null, acceptedClose: Boolean = false): Boolean {
        if (!revision.isCurrent(ticket, handle())) return false
        if (!connectionsVisible) return page == null && publish(base)
        val view = pageRevision
        val previous = state
        if (previous != null && previous.optString("instance") == base.optString("instance") &&
            base.getLong("sequence") < previous.getLong("sequence")) return false
        if (!ConnectionPage.sameScope(previous, base)) connectionPage = null
        val after = if (page != null) requested else connectionPage?.opt("after")
        try {
            val detail = page ?: control.request(ConnectionPage.request(base, after))
            if (!revision.isCurrent(ticket, handle()) || view != pageRevision) return false
            if (!ConnectionPage.sameScope(base, detail.getJSONObject("health"))) connectionPage = null
            val next = ConnectionPage.merge(base, detail, after)
            if (!publish(next, detail)) return false
            connectionNotice = when {
                !detail.isNull("after") && detail.getJSONArray("flows").length() == 0 -> "本页连接已结束，可返回首页"
                acceptedClose -> "关闭请求已受理，连接以最新列表为准"
                else -> ""
            }
            return true
        } catch (e: CancellationException) {
            throw e
        } catch (_: Exception) {
            if (revision.isCurrent(ticket, handle()) && view == pageRevision) {
                fresh = false
                revision.advance()
                connectionNotice = (if (acceptedClose) "关闭请求已受理。" else "") +
                    "连接详情未确认，请只读核对"
            }
            return false
        }
    }
    fun send(type: String, values: Map<String, Any> = emptyMap(), confirmed: () -> Unit = {}) {
        if (!fresh) { error="核心状态未知待核对；保留当前表单，请先只读刷新"; return }
        val kind = operationKind(type)
        val probe = kind == 2
        val read = kind == 1
        val pageRead = type == "flow_page"
        if ((pageRead || type == "close_flow") && (!connectionsVisible || connectionPage == null)) return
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
        val view = pageRevision
        scope.launch {
            var accepted = false
            try {
                val command = JSONObject().put("type", type).put("expected_instance", instance).put("expected_generation", generation)
                values.forEach { (key, value) -> command.put(key, value) }
                val reply = control.request(command)
                if (!revision.belongsToWrite(ticket, handle()) || state?.optString("instance") != instance) return@launch
                if (pageRead && view != pageRevision) return@launch
                if (probe && (pending || state?.optLong("generation") != generation || !ConnectionPage.sameScope(state, reply))) return@launch
                if (!read && !probe) {
                    accepted = true
                    confirmed()
                    error = ""
                }
                val shown = if (pageRead) display(state ?: return@launch, ticket, reply, values["after"])
                    else display(reply, revision.capture(handle()), acceptedClose = type == "close_flow")
                if (shown && !accepted) { confirmed(); error = "" }
            } catch (e: CancellationException) {
                if (!read && !probe && revision.belongsToWrite(ticket, handle())) {
                    fresh = false
                    error = if (accepted) "操作已受理，请只读核对最新状态" else "操作等待已取消，结果未知；请只读核对，勿重复操作"
                    revision.advance()
                }
                throw e
            } catch (e: Exception) {
                // A newer display does not acknowledge this particular mutation.
                val current = if (!read && !probe) revision.belongsToWrite(ticket, handle())
                    else revision.isCurrent(ticket, handle())
                if (current && (!pageRead || view == pageRevision)) {
                    error = e.message ?: "操作未确认，请核对当前状态"
                    fresh = false
                    revision.advance()
                    val refresh = revision.capture(ticket.handle)
                    try {
                        val snapshot = control.request(JSONObject().put("type", "snapshot"))
                        display(snapshot, refresh)
                    } catch (cancelled: CancellationException) {
                        throw cancelled
                    } catch (_: Exception) {
                        // Keep the original failure and require a fresh snapshot.
                    }
                }
            } finally { if (read) finishRead() else if (probe) measuring = false else pending = false }
        }
    }
    suspend fun refresh(full: Boolean, manual: Boolean = false, connections: Boolean = connectionsVisible) {
        showConnections(connections)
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
            val current = state?.takeIf { fresh }
            val next = if (connections && !full && current != null) current else control.poll(current, full)
            if (next != null && display(next, ticket) && manual) error = ""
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

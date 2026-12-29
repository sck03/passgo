package org.passgo.app

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import org.json.JSONObject

/** One writer per private draft slot. Only user edits arm the debounce timer. */
internal class DraftWriter(private val rule: Boolean = false) {
    private val slot = if (rule) "rule_draft" else "draft"
    private val lock = Mutex()
    private var pending: Job? = null
    private var ownsDraft = false
    var status by mutableStateOf("")
        private set

    fun recovered() { ownsDraft = true }

    fun schedule(scope: CoroutineScope, store: ProfileStore, build: () -> JSONObject?) {
        pending?.cancel()
        pending = scope.launch {
            delay(600)
            try {
                lock.withLock {
                    currentCoroutineContext().ensureActive()
                    val action = build()
                    if (action == null && !ownsDraft) return@withLock
                    if (action != null) ownsDraft = true
                    val result = ProfileApi.request(store, action ?: JSONObject().put("type", "clear_$slot"))
                    check(result.optString("outcome") == if (action == null) "draft_cleared" else "draft_saved")
                    ownsDraft = action != null
                    status = if (ownsDraft) "私有草稿已保存，24 小时内可手动恢复" else ""
                }
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                status = "草稿未落盘：${e.message}"
            }
        }
    }

    suspend fun discardChanges(store: ProfileStore) {
        pending?.cancel()
        if (ownsDraft) clear(store)
    }

    suspend fun beforeReload() {
        pending?.join()
        ownsDraft = false
        status = ""
    }

    suspend fun clear(store: ProfileStore, notice: String = "") {
        pending?.cancel()
        pending = null
        lock.withLock {
            val result = ProfileApi.request(store, JSONObject().put("type", "clear_$slot"))
            check(result.optString("outcome") == "draft_cleared")
            ownsDraft = false
            status = notice
        }
    }
}

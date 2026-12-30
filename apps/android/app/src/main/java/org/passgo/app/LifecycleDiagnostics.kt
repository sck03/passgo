package org.passgo.app

import android.system.ErrnoException
import androidx.compose.foundation.layout.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.repeatOnLifecycle
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.withContext
import org.json.JSONObject
import java.text.DateFormat
import java.util.Date

/** Event IDs belong to the bounded native catalogue; arbitrary exception text never crosses it. */
internal object LifecycleDiagnostics {
    const val CREDENTIALS_FAILED = 2
    const val VPN_CONFIGURING = 20
    const val VPN_SETTINGS_FAILED = 21
    const val VPN_PERMISSION_DENIED = 22
    const val VPN_READY = 23
    const val PACKET_INPUT_FAILED = 24
    const val PACKET_OUTPUT_FAILED = 25
    const val VPN_RELEASE_FAILED = 32
    const val START_CANCELLED = 33
    const val VPN_LAUNCH_FAILED = 35
    const val VPN_SETTINGS_READING = 36

    fun record(attempt: Long, code: Int, error: Exception? = null) {
        var cause: Throwable? = error
        var osCode = 0
        repeat(4) {
            if (cause is ErrnoException) osCode = (cause as ErrnoException).errno
            cause = cause?.cause
        }
        Native.lifecycleRecord(attempt, code, osCode)
    }
    fun snapshot(): String = Native.lifecycleDiagnostics().takeIf { it.size <= 32768 }
        ?.toString(Charsets.UTF_8).orEmpty()
}

@Composable
internal fun LifecycleLog() {
    var data by remember { mutableStateOf("") }
    val owner = LocalLifecycleOwner.current
    LaunchedEffect(owner) {
        owner.lifecycle.repeatOnLifecycle(Lifecycle.State.STARTED) {
            while (isActive) {
                data = withContext(Dispatchers.IO) { runCatching { LifecycleDiagnostics.snapshot() }.getOrDefault("") }
                delay(1000)
            }
        }
    }
    val records = remember(data) {
        runCatching {
            val value = JSONObject(data)
            check(value.optInt("version") == 1)
            val rows = value.getJSONArray("records")
            check(rows.length() <= 64)
            (rows.length() - 1 downTo 0).map { rows.getJSONObject(it) }
        }.getOrDefault(emptyList())
    }
    Column(Modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(8.dp)) {
        SectionTitle("启动与运行日志")
        Text("按本次启动阶段显示；连接失败或断开后仍可查看。最近记录在前。", style = MaterialTheme.typography.bodySmall)
        if (records.isEmpty()) Text("暂无启动记录")
        val time = remember { DateFormat.getTimeInstance(DateFormat.MEDIUM) }
        records.forEach { record ->
            val summary = record.optString("summary").take(256)
            val level = when (record.optString("level")) { "error" -> "错误"; "warning" -> "警告"; else -> "信息" }
            Text("${time.format(Date(record.optLong("at_ms")))} · $level · $summary",
                color = if (record.optString("level") == "error") MaterialTheme.colorScheme.error else MaterialTheme.colorScheme.onSurface)
            DiagnosticGroup("技术信息 · ${record.optString("code").take(64)}") {
                "启动编号 ${record.optLong("attempt")} · 阶段 ${record.optString("stage").take(32)} · 系统代码 ${record.optInt("os_code")} · 原因 ${record.optString("reason").take(64).ifEmpty { "无" }}"
            }
        }
    }
}

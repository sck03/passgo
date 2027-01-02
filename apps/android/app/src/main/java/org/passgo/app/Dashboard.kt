package org.passgo.app

import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.*
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.*
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.unit.dp
import org.json.JSONObject

@Composable
internal fun Dashboard(state: JSONObject?, service: String, active: Boolean, fresh: Boolean, writable: Boolean,
    saved: Boolean, toggle: () -> Unit, openConnections: () -> Unit, mode: (String) -> Unit) {
    val compact = LocalConfiguration.current.screenHeightDp < 500
    val stacked = LocalConfiguration.current.run { screenWidthDp / fontScale < 360 }
    val spacing = if (compact) 10.dp else 16.dp
    Column(Modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(spacing)) {
        val status: @Composable () -> Unit = {
            Column {
                Text("系统 VPN", style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
                Text(service, style = MaterialTheme.typography.titleLarge, modifier = Modifier.semantics { heading() })
                Text(when {
                    !fresh -> "核心状态待核对"
                    state?.optBoolean("running") == true -> "核心运行中"
                    else -> "核心已停止"
                }, style = MaterialTheme.typography.labelMedium,
                    color = if (fresh) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.onSurfaceVariant)
            }
        }
        val connection: @Composable () -> Unit = {
            Button(onClick = toggle, enabled = service != "正在断开") {
                Text(when { service == "正在连接" -> "取消连接"; active -> "断开"; else -> "连接" })
            }
        }
        if (stacked) Column(verticalArrangement = Arrangement.spacedBy(12.dp)) { status(); connection() }
        else Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            Box(Modifier.weight(1f)) { status() }
            connection()
        }
        SectionTitle("出站模式")
        Segments(listOf("rule", "global", "direct"), state?.optString("outbound_mode").orEmpty(), writable,
            { when (it) { "rule" -> "规则"; "global" -> "全局"; else -> "直连" } }, mode)
        val preferred = state?.optJSONArray("nodes")?.optString(0)?.takeIf { it.isNotBlank() }
        Text(if (!fresh) "出站状态待核对" else "首选节点 · ${preferred ?: "未配置"} · " +
            Diagnostics.label(state?.optString("node_strategy", "待核对") ?: "待核对"))
        DashboardPair(320, first = {
            TrafficCard(state, fresh, "download", "应用下载")
        }, second = {
            TrafficCard(state, fresh, "upload", "应用上传")
        })
        OutlinedButton(onClick = openConnections, modifier = Modifier.fillMaxWidth()) {
            Text("活动连接 · ${state?.opt("flows_total") ?: "未知"}")
        }
        if (!saved) Text("请先在配置页导入配置文件")
        DashboardPair(550, first = {
            SectionTitle("协议策略")
            val protocol = state?.optJSONArray("protocol_order")?.optString(0)
            Text("首选协议 · " + (protocol?.let(Protocols::label) ?: "待核对"))
            Text(Diagnostics.label(state?.optString("protocol_strategy", "待核对") ?: "待核对"))
        }, second = {
            SectionTitle("配置状态")
            Text("本机文件 · ${if (saved) "已保存" else "尚未导入"}")
            Text("配置版本 · ${if (fresh) state?.opt("generation") ?: "未确认" else "未确认"}")
            state?.optJSONObject("fake_ip")?.let {
                Text("FakeIP · ${it.opt("used")} / ${it.optInt("capacity")} · ${it.optString("state")}")
            }
        })
        Text("客户端 v${BuildConfig.VERSION_NAME}", style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant)
    }
}


@Composable
private fun DashboardPair(minWidth: Int, first: @Composable () -> Unit, second: @Composable () -> Unit) {
    BoxWithConstraints(Modifier.fillMaxWidth()) {
        val scale = LocalDensity.current.fontScale.coerceAtLeast(1f)
        val spacing = Arrangement.spacedBy(12.dp)
        if (maxWidth >= (minWidth * scale).dp) {
            Row(Modifier.fillMaxWidth(), horizontalArrangement = spacing) {
                Column(Modifier.weight(1f), verticalArrangement = spacing) { first() }
                Column(Modifier.weight(1f), verticalArrangement = spacing) { second() }
            }
        } else {
            Column(Modifier.fillMaxWidth(), verticalArrangement = spacing) { first(); second() }
        }
    }
}

@Composable
private fun TrafficCard(state: JSONObject?, fresh: Boolean, field: String, title: String) {
    OutlinedCard(Modifier.fillMaxWidth(), shape = RoundedCornerShape(14.dp)) {
        Column(Modifier.padding(14.dp)) {
            Text(title, style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
            Text(Diagnostics.traffic(state.takeIf { fresh }, "application_${field}_rate", true), style = MaterialTheme.typography.titleLarge)
            Text("累计 " + Diagnostics.traffic(state, "application_${field}_bytes"), style = MaterialTheme.typography.bodySmall)
        }
    }
}

package org.passgo.app

import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.*
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.*
import androidx.compose.ui.unit.dp
import org.json.JSONObject

@Composable
internal fun Dashboard(state: JSONObject?, service: String, active: Boolean, fresh: Boolean, writable: Boolean,
    saved: Boolean, toggle: () -> Unit, openConnections: () -> Unit, mode: (String) -> Unit) {
    Column(Modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(16.dp)) {
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            Column(Modifier.weight(1f)) {
                Text("系统 VPN", style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
                Text(service, style = MaterialTheme.typography.titleLarge, modifier = Modifier.semantics { heading() })
                Text(if (fresh) "核心状态已确认" else "核心状态待核对", style = MaterialTheme.typography.labelMedium,
                    color = if (fresh) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.onSurfaceVariant)
            }
            Button(onClick = toggle, enabled = service != "正在断开") {
                Text(when { service == "正在连接" -> "取消连接"; active -> "断开"; else -> "连接" })
            }
        }
        SectionTitle("出站模式")
        Segments(listOf("rule", "global", "direct"), state?.optString("outbound_mode").orEmpty(), writable,
            { when (it) { "rule" -> "规则"; "global" -> "全局"; else -> "直连" } }, mode)
        HorizontalDivider()
        Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            for ((field, title) in listOf("upload" to "应用上传", "download" to "应用下载")) {
                OutlinedCard(Modifier.weight(1f), shape = RoundedCornerShape(14.dp)) {
                  Column(Modifier.padding(14.dp)) {
                    Text(title, style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
                    Text(Diagnostics.traffic(state, "application_${field}_rate", true), style = MaterialTheme.typography.titleLarge)
                    Text("累计 " + Diagnostics.traffic(state, "application_${field}_bytes"), style = MaterialTheme.typography.bodySmall)
                  }
                }
            }
        }
        OutlinedButton(onClick = openConnections, modifier = Modifier.fillMaxWidth()) {
            Text("活动连接 · ${state?.opt("flows_total") ?: "未知"}")
        }
        HorizontalDivider()
        SectionTitle("当前出站")
        Text("首选节点 · " + (state?.optJSONArray("nodes")?.optString(0)?.takeIf { it.isNotBlank() } ?: "未配置"))
        Text("节点策略 · " + Diagnostics.label(state?.optString("node_strategy", "待核对") ?: "待核对"))
        SectionTitle("配置状态")
        Text("本机文件 · ${if (saved) "已保存" else "尚未导入"}")
        Text("配置版本 · ${if (fresh) state?.opt("generation") ?: "未确认" else "未确认"}")
        state?.optJSONObject("fake_ip")?.let {
            Text("FakeIP · ${it.opt("used")} / ${it.optInt("capacity")} · ${it.optString("state")}")
        }
        Text("客户端 v${BuildConfig.VERSION_NAME}", style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant)
    }
}

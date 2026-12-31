package org.passgo.app

import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.ArrowDropDown
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import org.json.JSONObject

/** Native presentation controls; the selected target is sent unchanged to core. */
@Composable
internal fun MeasurementSelection(state: JSONObject?, node: String, protocol: String,
    selectNode: (String) -> Unit, selectProtocol: (String) -> Unit) {
    Column {
        Choice("测试节点", node, Diagnostics.nodes(state), select = selectNode)
        Choice("测试协议", protocol, Diagnostics.protocols(state), display = Protocols::label, select = selectProtocol)
    }
}

internal fun LazyListScope.measurementHistory(measurements: JSONObject) {
    val samples = measurements.optJSONArray("samples")
    item {
        SectionTitle("测量记录 · ${samples?.length() ?: 0}/${measurements.optInt("total")}")
        Text("有效期 ${measurements.optLong("interval_secs")} 秒 · 容差 ${measurements.optLong("tolerance_ms")} ms",
            style = MaterialTheme.typography.bodySmall)
    }
    if (samples == null) return
    items(samples.length()) { index ->
        val sample = samples.optJSONObject(index) ?: return@items
        val status = if (sample.optBoolean("fresh")) "有效" else "已过期或未测量"
        ListItem(
            content = { Text("${sample.optString("node")} / ${sample.optString("protocol")} / ${sample.optString("carrier")}") },
            supportingContent = {
                Text("$status · ${sample.optString("age_ms", "未知")} ms 前\n${sample.optString("reason")} · 来源：${sample.optString("source", "未知")}")
            },
            trailingContent = { Text(if (sample.isNull("delay_ms")) "未知" else "${sample.optLong("delay_ms")} ms") }
        )
        HorizontalDivider()
    }
}

@Composable
internal fun Choice(label: String, value: String, values: List<String>, enabled: Boolean = true,
    display: (String) -> String = { it }, available: (String) -> Boolean = { true }, select: (String) -> Unit) {
    var expanded by remember { mutableStateOf(false) }
    Box {
        TextButton(onClick = { expanded = true }, enabled = enabled && values.isNotEmpty(),
            modifier = Modifier.fillMaxWidth(), contentPadding = PaddingValues(vertical = 12.dp)) {
            Text(label, Modifier.weight(1f))
            Text(if (value in values) display(value) else "请选择", Modifier.weight(1.6f, fill = false))
            Icon(Icons.Default.ArrowDropDown, null)
        }
        DropdownMenu(expanded = expanded && enabled, onDismissRequest = { expanded = false }) {
            values.forEach { candidate ->
                DropdownMenuItem(text = { Text(display(candidate)) }, enabled = available(candidate), onClick = { select(candidate); expanded = false })
            }
        }
    }
}

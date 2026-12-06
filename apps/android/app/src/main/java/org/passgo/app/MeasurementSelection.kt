package org.passgo.app

import androidx.compose.foundation.layout.Column
import androidx.compose.material3.*
import androidx.compose.runtime.*
import org.json.JSONObject

/** Native presentation controls; the selected target is sent unchanged to core. */
@Composable
internal fun MeasurementSelection(state: JSONObject?, node: String, protocol: String,
    selectNode: (String) -> Unit, selectProtocol: (String) -> Unit) {
    Column {
        Choice("测试节点", node, Diagnostics.nodes(state), selectNode)
        Choice("测试协议", protocol, Diagnostics.protocols(state), selectProtocol)
    }
}

@Composable
private fun Choice(label: String, value: String, values: List<String>, select: (String) -> Unit) {
    var expanded by remember { mutableStateOf(false) }
    Column {
        OutlinedButton(onClick = { expanded = true }, enabled = values.isNotEmpty()) {
            Text(label + "：" + if (value in values) value else "请选择")
        }
        DropdownMenu(expanded = expanded, onDismissRequest = { expanded = false }) {
            values.forEach { candidate ->
                DropdownMenuItem(text = { Text(candidate) }, onClick = { select(candidate); expanded = false })
            }
        }
    }
}

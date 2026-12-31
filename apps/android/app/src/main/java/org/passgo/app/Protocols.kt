package org.passgo.app

import org.json.JSONArray
import org.json.JSONObject

/** Metadata only; the core continues to negotiate each selected path. */
internal object Protocols {
    private val labels by lazy {
        val catalog = JSONArray(String(Native.protocolCatalog()))
        (0 until catalog.length()).associate { index ->
            val entry = catalog.getJSONObject(index)
            entry.getString("key") to entry.getString("label")
        }
    }
    data class Option(val key: String, val label: String, val selection: JSONObject?) {
        val selectable get() = selection?.opt("selectable") == true
        val status get() = when {
            selection?.opt("selectable") !is Boolean -> "等待核心确认"
            !selectable -> if (selection.optString("reason") == "PROTOCOL_PORTS_REQUIRED")
                "不可选，需先补全节点专用端口" else "当前不可选"
            selection.opt("enabled") == true -> "已启用"
            selection.opt("enabled") == false -> "可添加并启用"
            else -> "启用状态未知"
        }
    }

    fun options(state: JSONObject?): List<Option> {
        val catalog = state?.optJSONArray("protocol_catalog")
            ?: return emptyList()
        return (0 until catalog.length()).mapNotNull { index ->
            val entry = catalog.optJSONObject(index) ?: return@mapNotNull null
            val key = entry.optString("key").takeIf { it.isNotBlank() } ?: return@mapNotNull null
            Option(key, entry.optString("label", key), entry.optJSONObject("selection"))
        }
    }

    fun label(key: String): String = labels[key.lowercase()] ?: key
}

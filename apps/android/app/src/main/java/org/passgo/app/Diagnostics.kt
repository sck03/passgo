package org.passgo.app

import org.json.JSONObject

/** Presentation only. Unknown capability values remain unknown. */
internal object Diagnostics {
    private fun capability(value: JSONObject, key: String) =
        if (value.isNull(key) || !value.has(key)) "未验证" else if (value.optBoolean(key)) "支持" else "不支持"
    fun probe(value: JSONObject?) = value?.let { "${it.optString("node")} / ${it.optString("protocol")} / ${it.optString("carrier")}：${it.optLong("delay_ms")} ms" } ?: "未测量"
    fun paths(state: JSONObject?): String {
        val paths = state?.optJSONArray("paths") ?: return "未知"
        return (0 until paths.length()).joinToString("\n") { i ->
            val p = paths.getJSONObject(i)
            val age = if (p.isNull("verified_seconds_ago")) "尚未测量" else "${p.optLong("verified_seconds_ago")} 秒前"
            "${p.optString("node")} / ${p.optString("carrier")}：原生 UDP ${capability(p, "native_udp")}，修复 ${capability(p, "folio_repair")}；$age · ${p.optString("reason") }"
        }.ifEmpty { "尚未测量" }
    }
    fun cooldowns(state: JSONObject?): String {
        val values = state?.optJSONArray("cooldowns") ?: return "未知"
        return (0 until values.length()).joinToString("\n") { i ->
            val c = values.getJSONObject(i)
            "${c.optString("layer")}：冷却 ${c.optInt("cooling_scopes")}，等待确认 ${c.optInt("awaiting_confirmation_scopes")}；最长 ${c.optLong("max_retry_after_ms")} ms · ${c.optString("reason") }"
        }
    }
    fun events(state: JSONObject?): String {
        val values = state?.optJSONArray("events") ?: return "无记录"
        return (maxOf(0, values.length() - 8) until values.length()).joinToString("\n") { values.getJSONObject(it).optString("reason") }
    }
}

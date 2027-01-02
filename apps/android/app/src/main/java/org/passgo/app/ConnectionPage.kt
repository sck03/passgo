package org.passgo.app

import org.json.JSONObject

/** Endpoint rows are never sourced from a redacted snapshot. */
internal object ConnectionPage {
    private const val PAGE_SIZE = 7

    fun sameScope(a: JSONObject?, b: JSONObject): Boolean =
        a != null && a.getString("instance") == b.getString("instance") &&
            a.getLong("generation") == b.getLong("generation") &&
            a.getLong("network_generation") == b.getLong("network_generation") &&
            a.getBoolean("running") == b.getBoolean("running")

    fun request(base: JSONObject, after: Any?) = JSONObject()
        .put("type", "flow_page").put("after", after ?: JSONObject.NULL)
        .put("expected_instance", base.getString("instance"))
        .put("expected_generation", base.getLong("generation"))

    fun merge(base: JSONObject, page: JSONObject, after: Any?): JSONObject {
        val health = page.getJSONObject("health")
        val cursor = (after as? Number)?.toLong()
        check(sameScope(base, health) && health.getLong("sequence") >= base.getLong("sequence") &&
            cursor == page.cursor("after")) { "连接状态已变化，请只读核对" }
        val rows = page.getJSONArray("flows")
        check(rows.length() <= PAGE_SIZE && rows.length() <= health.getLong("active_flows"))
        var previous = cursor ?: 0L
        repeat(rows.length()) { index ->
            val row = rows.getJSONObject(index)
            val id = checkNotNull(row.cursor("id"))
            check(id > previous && row.optJSONObject("endpoints") != null)
            previous = id
        }
        page.cursor("next")?.let { check(rows.length() != 0 && it == previous) }
        return (base.withCounters(health) ?: base.copyFields()).put("sequence", health.getLong("sequence"))
    }

    private fun JSONObject.cursor(key: String): Long? = when (val value = opt(key)) {
        null, JSONObject.NULL -> null
        is Long -> value
        is Int -> value.toLong()
        else -> error("连接分页游标无效，请只读核对")
    }
}

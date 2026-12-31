package org.passgo.app

import org.json.JSONObject

/** Schema metadata drives navigation, confirmation and safe draft storage. */
internal object ProfileFields {
    val common = listOf("网络", "节点", "节点组")
    val categories = common + listOf("DNS", "传输与资源", "TUN", "订阅", "数据集", "其他")
    fun fields(profile: JSONObject?): List<JSONObject> {
        val fields = profile?.optJSONArray("fields") ?: return emptyList()
        return (0 until fields.length()).map { fields.getJSONObject(it) }
    }
    fun category(section: String) = when (section) {
        "inbound" -> "网络"; "dns" -> "DNS"; "nodes" -> "节点"; "proxy_groups" -> "节点组"
        "transport", "resources", "url_test" -> "传输与资源"
        "tun" -> "TUN"; "subscription", "profile_source" -> "订阅"; "updates" -> "数据集"
        else -> "其他"
    }
    fun overlay(profile: JSONObject?, values: Map<String, String>, sensitive: Boolean = false): Map<String, String> {
        val fields = fields(profile).associateBy { it.getString("key") }
        return values.filter { (key, value) -> fields[key]?.let {
            (sensitive || !it.getBoolean("sensitive")) && it.getString("value") != value
        } == true }
    }
    fun removals(profile: JSONObject?, values: Map<String, String>) = fields(profile).filter {
        it.getBoolean("removable") && it.getString("value") == "true" && values[it.getString("key")] == "false"
    }.map { it.getString("section") }
}

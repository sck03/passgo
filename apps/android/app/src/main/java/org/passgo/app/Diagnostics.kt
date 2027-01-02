package org.passgo.app

import org.json.JSONObject

/** Presentation only. Unknown capability values remain unknown. */
internal object Diagnostics {
    fun traffic(state: JSONObject?, key: String, rate: Boolean = false): String {
        val amount = (state?.opt(key) as? Number)?.toDouble() ?: return if (rate) "待采样" else "未知"
        if ((key == "upload_bytes_per_second" || key == "bulk_bytes_per_second") && amount == 0.0) return "未设置固定限速"
        var value = amount
        var index = 0
        while (value >= 1024 && index < units.lastIndex) { value /= 1024; index++ }
        val number = if (index == 0) value.toLong().toString() else "%.1f".format(java.util.Locale.ROOT, value)
        return "$number ${units[index]}" + if (rate) "/s" else ""
    }
    fun monitor(state: JSONObject?) = when (state?.opt("network_monitor_active")) {
        true -> "运行中"
        false -> "未启用"
        else -> "未知"
    }
    private val units = listOf("B", "KiB", "MiB", "GiB", "TiB", "PiB")
    fun selection(value: String, labels: JSONObject?): String {
        if(labels==null) return selection(value)
        return value.split(';').take(2).joinToString("；") { part ->
            val code=part.substringAfter(':')
            val prefix=if(part.startsWith("node:")) "节点：" else if(part.startsWith("path:")) "协议：" else ""
            prefix+labels.optString(code,"选择依据未知")
        }
    }
    fun resources(state: JSONObject?): String = state?.optJSONObject("resources")?.let {
        "业务 ${it.count("flows_used")} 条（含建连，可选配额 ${it.quota("flows_limit")}），缓冲预留 ${traffic(it,"flow_buffer_used")}/${traffic(it,"flow_buffer_limit")}（独立于 RSS），测速 ${it.count("measurements_used")}/${it.count("measurements_limit")}，配置操作 ${it.count("commands_used")}/${it.count("commands_limit")}" +
        "\n等待连接 ${it.count("pending_used")}/${it.count("pending_limit")}；底层承载 ${it.count("connections_used")} 条（含建立中），单条复用 ${(it.opt("streams_per_connection") as? Number)?.toLong()?.takeIf { n -> n > 0 }?.let { n -> "$n 条业务" } ?: "协商额度"}" +
        (it.optJSONObject("remote")?.let remote@ { r ->
            val c = r.optJSONObject("capacity") ?: return@remote null
            val global = c.quota("global_limit")
            val device = if (c.has("device_limit") && c.isNull("device_limit")) "共享" else c.quota("device_limit")
            "\n上次诊断 ${state.optJSONObject("backpressure")?.opt("sampled_at") ?: "未知"} · 远端 ${r.optString("node")} / ${r.optString("carrier")}，业务 ${c.count("global_used")} 条（配额 $global），当前身份 ${c.count("device_used")} 条（配额 $device），缓冲预留 ${traffic(c,"buffer_used")} / ${traffic(c,"buffer_limit")}，其中承载 ${traffic(c,"connection_buffer_used")}（读取时样本年龄 ${r.count("age_ms")} ms，非实时）" +
            "\n本设备 · 建立中 ${c.count("opening")} · TCP ${c.count("tcp")} · UDP ${c.count("udp")} · 分离 ${c.count("detached")}" +
            "\n远端待处理 · 全局 ${c.count("pending_used")} / ${c.pending("pending_limit")} · 本设备 ${c.count("device_pending_used")} / ${c.pending("device_pending_limit")}"
        } ?: "\n远端容量尚未采样") +
        "\n" + it.optString("limits", "") + "\n缓冲池：" + (it.optJSONObject("memory")?.let { m ->
            val retention = when (m.opt("retention_suppressed")) { true -> "暂缓"; false -> "允许"; else -> "未知" }
            "缓存 ${traffic(m,"cached_bytes")} / ${traffic(m,"cache_limit_bytes")}；使用中 ${traffic(m,"in_use_bytes")}；缓存保留 $retention（独立于 RSS）"
        } ?: "未知") + "\n" + (it.optJSONObject("capabilities")?.let { c ->
            c.keys().asSequence().sorted().joinToString("\n") { key -> c.optString(key) }
        } ?: "能力说明未知") + "\n" + ingress(it.optJSONObject("udp_ingress"))
    } ?: "未知"

    private fun ingress(d: JSONObject?): String {
        if (d == null) return "入口丢弃未采集"
        val reasons = d.optJSONObject("packet_rejections")?.let { counts ->
            counts.keys().asSequence().sorted().joinToString("，") { key -> "$key ${counts.count(key)} 次" }
                .ifEmpty { "暂无记录" }
        } ?: "未采集"
        return "入口丢弃合计 ${d.count("packets")} 次 / ${d.count("bytes")} B" +
            "\n队列满 ${d.count("queue_full")}，队列关闭 ${d.count("queue_closed")}，关联缓冲不足 ${d.count("flow_limit")}，DNS 名额 ${d.count("dns_limit")}" +
            "\n入口解析拒绝（传输层可能未知）· $reasons"
    }
    fun nodes(state: JSONObject?): List<String> {
        val nodes = state?.optJSONArray("nodes") ?: return emptyList()
        return (0 until nodes.length()).map { nodes.optString(it) }
    }
    fun protocols(state: JSONObject?): List<String> {
        val protocols = state?.optJSONArray("protocol_order") ?: return emptyList()
        return (0 until protocols.length()).map { protocols.optString(it).lowercase(java.util.Locale.ROOT) }
    }
    fun containsNode(state: JSONObject?, name: String) = name.isNotEmpty() && name in nodes(state)
    fun selection(value: String) = value.replace("node:", "节点 ").replace("path:", "协议 ").replace(";", "；")
        .replace("DIRECT_RULE", "规则直连").replace("RULE_PIN", "规则指定").replace("PINNED", "手动固定")
        .replace("ELIGIBLE_ORDER", "合格候选顺序").replace("INSUFFICIENT_SAMPLES", "样本不足，保留顺序")
        .replace("PASSIVE_BOOTSTRAP", "新业务补齐样本，空闲不探测")
        .replace("STABILITY_HOLD", "容差或冷却期内保持").replace("HTTP_DELAY_TOLERANCE", "HTTP 延迟及容差")
        .replace("OPEN_LATENCY", "开流延迟").replace("FIRST_BYTE_P95", "首响应 p95")
        .replace("APPLICATION_GOODPUT", "应用有效速率").replace("UDP_SEQUENCE_COVERAGE", "UDP 序列覆盖率")
    fun label(key: String) = when(key) {
        "manual" -> "手动选择"; "fallback" -> "顺序回退"; "urltest" -> "响应延迟优选"; "auto" -> "自动"
        "ipv4-only" -> "仅 IPv4"; "ipv6-only" -> "仅 IPv6"
        "rule" -> "规则分流"; "global" -> "全局代理"; "direct" -> "直连"
        "bypass-cn" -> "大陆直连"; "proxy-all" -> "全部代理"; "balanced" -> "默认规则"
        else -> key
    }
    private val ratePattern = Regex("[0-9]{1,19}(?:\\.[0-9]{1,10})?")
    fun uploadBytes(value: String, scale: Int): Long? {
        if (scale <= 0 || !ratePattern.matches(value)) return null
        return runCatching { value.toBigDecimal().multiply(scale.toBigDecimal()).longValueExact() }.getOrNull()
    }
    fun budget(state:JSONObject?) = state?.optJSONObject("budget")?.let {b ->
        listOf("encoded_data_bytes" to "编码数据","control_bytes" to "控制","repair_bytes" to "可靠补洞","redundancy_bytes" to "校验","recovery_control_bytes" to "恢复控制").joinToString("\n"){(key,label)->"$label · ${traffic(b,key)}"} +
            "\n发送前过期 UDP ${b.opt("udp_expired_before_send") ?: "未知"}；可选发送未确认 ${b.opt("optional_send_unconfirmed") ?: "未知"}；等待任务 ${b.opt("pending_jobs") ?: "未知"}\n提交与预算计费不代表 WAN 字节或对端交付。"
    } ?: "未知"
    fun backpressure(state:JSONObject?) = state?.optJSONObject("backpressure")?.let {b ->
        "背压采样时间：${b.opt("sampled_at") ?: "未知"}\n进程驻留内存：${traffic(b,"resident_bytes")}（独立于受控预留）\n" + listOf("budget_wait_micros" to "预算等待","transport_send_wait_micros" to "承载提交等待","tcp_window_blocked_micros" to "TCP 窗口等待","tcp_write_pending_micros" to "本地待写时间").joinToString("\n"){(key,label)->"$label · ${b.opt(key) ?: "未知"} μs"} +
            "\n实际写入 ${traffic(b,"tcp_socket_written_bytes")}；待写高水位 ${traffic(b,"tcp_pending_peak_bytes")}\n累计等待可能重叠，不能相加；只代表上次主动读取。"
    } ?: "尚未主动读取"
    private fun JSONObject.count(key: String) = if (isNull(key)) "未知" else optString(key)
    private fun JSONObject.pending(key: String) = if (optLong(key, -1) == 0L) "不排队" else count(key)
    private fun JSONObject.quota(key: String) =
        (opt(key) as? Number)?.let { if (it.toDouble() == 0.0) "未设置" else it.toString() } ?: "未知"

    fun datagrams(flow: JSONObject) = buildList {
        val udp = flow.optJSONObject("udp")
        if (udp != null) with(udp) {
            add("UDP 业务包 · 提交 ${count("sent")} · 回包入队 ${count("received")} · 回包丢弃 ${count("dropped")}（含公平份额 ${count("fair_share_dropped")}）· 旧路径丢弃 ${count("stale_dropped")}")
            add("出站等待 ${count("send_waits")} 次 · 出站 / 回包占用 ${count("send_queue_bytes")} / ${count("reply_queue_bytes")} B · 峰值 ${count("send_peak_bytes")} / ${count("reply_peak_bytes")} B")
        } else if (flow.optJSONObject("endpoints")?.optString("network").equals("udp", true)) {
            add("UDP 业务包统计未采集")
        }
        if (flow.optString("carrier").equals("H2", true)) {
            if (flow.optString("mode") == "stream-dgram") add("H2 流内封装")
            return@buildList
        }
        val records = flow.optJSONObject("datagrams")
        if (records == null) {
            if (flow.optString("carrier").equals("H3", true)) add("H3 传输记录未采集")
            return@buildList
        }
        with(records) {
            add("H3 传输记录 · 提交 ${count("sent")} · 匹配 ${count("received")} · 激活前丢弃 ${count("inactive_dropped")} · 队列丢弃 ${count("queue_dropped")}")
            add("超长 ${count("too_large")} · 发送失败 ${count("send_failed")} · 等待 ${count("send_wait_micros")} μs")
        }
        val detail = records.optJSONObject("detail")
        if (detail == null) add("H3 入队与丢弃原因未采集")
        else with(detail) {
            add("入队 ${count("enqueued")} · 字节不足 ${count("byte_dropped")} · 公平份额 ${count("fair_dropped")} · 请求关闭 ${count("closed_dropped")} · 修复存储不足 ${count("repair_dropped")}")
            add("占用 ${count("queued_bytes")} B · 峰值 ${count("peak_bytes")} B · 最长排队 ${count("max_queue_micros")} μs")
            if (optLong("needs") > 0 || optLong("repair_peak_bytes") > 0)
                add("NEED ${count("needs")} 次 / ${count("need_bytes")} B · 修复占用 ${count("repair_bytes")} B · 峰值 ${count("repair_peak_bytes")} B")
        }
    }.joinToString("\n")
    fun endpoint(value: JSONObject?): String? {
        val host = value?.optString("host")?.takeIf { it.isNotEmpty() } ?: return null
        val port = value.opt("port") as? Number ?: return null
        return (if (':' in host) "[$host]" else host) + ":$port"
    }
    fun matches(flow: JSONObject, query: String): Boolean {
        if (query.isBlank()) return true
        val path = if (flow.optString("selection_reason") == "DIRECT_RULE") "直连 direct" else "代理 proxy"
        val endpoints = flow.optJSONObject("endpoints")
        val addresses = listOfNotNull(endpoint(endpoints?.optJSONObject("target")),
            endpoint(endpoints?.optJSONObject("source")), endpoints?.optString("connected_peer"))
        return addresses.any { it.contains(query, true) } || path.contains(query, true) || listOf("id", "node", "protocol", "carrier", "mode", "node_family", "target_family")
            .any { flow.optString(it).contains(query, ignoreCase = true) }
    }
    private fun capability(value: JSONObject, key: String) =
        if (value.isNull(key) || !value.has(key)) "未验证" else if (value.optBoolean(key)) "支持" else "不支持"
    fun probe(value: JSONObject?) = value?.let {
        val source = if (it.optBoolean("cached")) "缓存结果" else "本次测量"
        "${it.optString("node")} / ${it.optString("protocol")} / ${it.optString("carrier")}：${it.optLong("delay_ms")} ms（$source，来源：${it.optString("source", "未知")}，返回时样本年龄 ${it.optLong("age_ms")} ms；HTTP 响应，UDP 质量另计）"
    } ?: "未测量"
    fun paths(state: JSONObject?, node: String? = null): String {
        val paths = state?.optJSONArray("paths") ?: return "未知"
        return (0 until paths.length()).map { paths.getJSONObject(it) }
            .filter { node == null || it.optString("node") == node }.joinToString("\n") { p ->
            val delivery = when {
                p.optString("carrier").equals("H2", true) -> "UDP 流内封装"
                p.optString("carrier").equals("H3", true) && p.opt("native_udp") == true ->
                    "已协商 H3 数据报，Folio 修复 ${capability(p, "folio_repair")}"
                else -> "未确认原生数据报"
            }
            val age = if (p.isNull("verified_seconds_ago")) "尚未测量" else "${p.optLong("verified_seconds_ago")} 秒前"
            val quality = p.optJSONObject("quality")?.let { q -> "QUIC RTT ${q.opt("rtt_ms")} ms，累计丢失/发送 ${q.opt("lost_packets")}/${q.opt("sent_packets")}，UDP 载荷 MTU ${q.opt("datagram_mtu")} B；不等于业务数据报丢包率" } ?: "QUIC 路径测量未取得"
            "${p.optString("node")} / ${p.optString("carrier")}：对端协议 ${p.optJSONArray("protocols") ?: "未知"}；${delivery}，续接 ${capability(p, "anchor_resume")}；$age · ${p.optString("reason") }\n原生载荷上限 ${p.opt("native_payload")?.takeUnless { it == JSONObject.NULL } ?: "未知"} B；可靠载包本地上限 ${p.opt("reliable_payload")?.takeUnless { it == JSONObject.NULL } ?: "未知"} B（关联以协商值为准）；${p.optString("udp_reason")}\n$quality"
        }.ifEmpty { "尚未测量" }
    }
    fun cooldowns(state: JSONObject?): String {
        val values = state?.optJSONArray("cooldowns") ?: return "未知"
        return (0 until values.length()).joinToString("\n") { i ->
            val c = values.getJSONObject(i)
            "${c.optString("layer")}：冷却 ${c.optInt("cooling_scopes")}，等待确认 ${c.optInt("awaiting_confirmation_scopes")}；最长 ${c.optLong("max_retry_after_ms")} ms · ${c.optString("reason") }"
        }
    }
    private val terminal = setOf("EXPIRED", "TIMEOUT", "CANCELLED", "DIAL", "COMPLETED",
        "TRANSPORT_CLOSED", "TRANSPORT_IO", "FORWARD_IO", "TRANSPORT_FAILED", "ANCHOR_REATTACHED", "AUTH", "DENIED", "LIMIT")
    fun events(state: JSONObject?): String {
        val values = state?.optJSONArray("events") ?: return "无记录"
        val rows = mutableListOf<String>()
        val outcomes = mutableMapOf<Long, Int>()
        for (index in values.length() - 1 downTo 0) {
            val event = values.optJSONObject(index) ?: continue
            val reason = event.optString("reason")
            val code = reason.substringBefore(' ')
            val id = (event.opt("flow_id") as? Number)?.toLong()
            if (id != null && code.startsWith("ANCHOR_RECOVERY_")) {
                val row = outcomes.remove(id)
                if (row != null) {
                    rows[row] += " · 含恢复告警 $reason"
                    continue
                }
            }
            if (id != null && code in terminal) outcomes[id] = rows.size
            val title = if (code == "EXPIRED" || code == "OPEN_EXPIRED") {
                val fields = reason.split(' ')
                when {
                    fields.any { it in listOf("cause=cancelled", "stage=cancel", "stage=cancelled") } -> "请求已取消"
                    "stage=recovery" in fields -> "连接恢复期限已过"
                    "stage=probe" in fields || "stage=url-test" in fields -> "探测期限已过"
                    code == "OPEN_EXPIRED" || fields.any { it in listOf("stage=target-open", "stage=direct-connect", "stage=node-connect", "stage=handshake", "stage=open") } -> "建立连接的期限已过"
                    else -> "请求期限已过"
                } + " · "
            } else when (code) {
                "SETUP_TIMEOUT", "SETUP_UNAVAILABLE" -> "节点准备失败，后续结果未知 · "
                "TRANSPORT_IO", "TRANSPORT_FAILED", "TRANSPORT_CLOSED" -> "转发承载中断 · "
                "FORWARD_IO", "DIAL" -> "转发读写失败 · "
                else -> ""
            }
            rows.add((id?.let { "#$it · " } ?: "") + title + reason)
        }
        return rows.take(8).joinToString("\n").ifBlank { "无记录" }
    }
}

package org.passgo.app

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.filled.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.saveable.rememberSaveableStateHolder
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.rotate
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.*
import androidx.compose.ui.unit.dp
import org.json.JSONObject

internal enum class ClientPage(val title: String) {
    DASHBOARD("仪表盘"), PROXIES("代理"), PROFILES("配置"), NETWORK("网络"),
    MEASUREMENT("测量"), DIAGNOSTICS("诊断"), LOGS("日志"), CONNECTIONS("活动连接")
}

private enum class ClientTab(val page: ClientPage?, val icon: ImageVector) {
    HOME(ClientPage.DASHBOARD, Icons.Default.Home), PROXIES(ClientPage.PROXIES, Icons.Default.Share),
    PROFILES(ClientPage.PROFILES, Icons.Default.Edit), TOOLS(null, Icons.Default.Settings);

    val title get() = page?.title ?: "工具"
}

private val tools = listOf(ClientPage.NETWORK, ClientPage.MEASUREMENT, ClientPage.DIAGNOSTICS, ClientPage.LOGS)

@Composable
private fun ClientNavigation(tab: ClientTab, wide: Boolean, select: (ClientTab) -> Unit) {
    if (wide) {
        NavigationRail {
            Column(Modifier.verticalScroll(rememberScrollState())) {
                ClientTab.entries.forEach { entry ->
                    NavigationRailItem(selected = tab == entry, onClick = { select(entry) },
                        icon = { Icon(entry.icon, contentDescription = null) }, label = { Text(entry.title) })
                }
            }
        }
        return
    }
    val config = LocalConfiguration.current
    val labels = config.screenWidthDp / config.fontScale >= 260
    NavigationBar {
        ClientTab.entries.forEach { entry ->
            NavigationBarItem(selected = tab == entry, onClick = { select(entry) },
                icon = { Icon(entry.icon, contentDescription = if (labels) null else entry.title) },
                label = if (labels) ({ Text(entry.title, maxLines = 1) }) else null)
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun ClientScaffold(connectionsOpen: Boolean, showConnections: (Boolean) -> Unit,
    content: LazyListScope.(ClientPage, () -> Unit) -> Unit) {
    var tab by rememberSaveable { mutableStateOf(ClientTab.HOME) }
    var tool by rememberSaveable { mutableStateOf(ClientPage.NETWORK) }
    val page = if (connectionsOpen) ClientPage.CONNECTIONS else tab.page ?: tool
    val config = LocalConfiguration.current
    val wide = config.screenWidthDp / config.fontScale >= 600
    val short = config.screenHeightDp / config.fontScale < 420
    val compact = short || config.screenWidthDp / config.fontScale < 380
    val stateHolder = rememberSaveableStateHolder()
    BackHandler(connectionsOpen) { showConnections(false) }
    Scaffold(
        topBar = {
            if (!short || connectionsOpen) TopAppBar(title = { Text(when (page) {
                ClientPage.DASHBOARD -> "PassGo"
                ClientPage.CONNECTIONS -> page.title
                else -> tab.title
            }) }, navigationIcon = {
                if (connectionsOpen) IconButton(onClick = { showConnections(false) }) {
                    Icon(Icons.AutoMirrored.Filled.ArrowBack, "返回")
                }
            })
        },
        bottomBar = { if (!wide && !connectionsOpen) ClientNavigation(tab, false) { tab = it } }
    ) { padding ->
        Row(Modifier.fillMaxSize().padding(padding).consumeWindowInsets(padding).imePadding()) {
            if (wide && !connectionsOpen) ClientNavigation(tab, true) { tab = it }
            Column(Modifier.weight(1f).fillMaxHeight(), horizontalAlignment = Alignment.CenterHorizontally) {
                if (page in tools) Box(Modifier.widthIn(max = 760.dp).padding(horizontal = 16.dp)) {
                    Segments(tools, tool, true, ClientPage::title) { tool = it }
                }
                stateHolder.SaveableStateProvider(page.name) {
                    Surface(Modifier.widthIn(max = if (page == ClientPage.PROXIES || connectionsOpen) 1120.dp else 760.dp).fillMaxSize().padding(if (compact) 2.dp else 8.dp),
                        shape=RoundedCornerShape(12.dp),color=MaterialTheme.colorScheme.surface) {
                        LazyColumn(Modifier.fillMaxSize(), state = rememberLazyListState(),
                            contentPadding = PaddingValues(if (compact) 12.dp else 20.dp),
                            verticalArrangement = Arrangement.spacedBy(if (compact) 12.dp else 16.dp)) {
                            content(page) { showConnections(true) }
                        }
                    }
                }
            }
        }
    }
}

@Composable
internal fun SectionTitle(title: String) {
    Text(title, style = MaterialTheme.typography.titleMedium, color = MaterialTheme.colorScheme.primary,
        modifier = Modifier.semantics { heading() })
}

@Composable
internal fun DiagnosticGroup(title: String, details: () -> String) {
    var expanded by rememberSaveable(title) { mutableStateOf(false) }
    TextButton(onClick = { expanded = !expanded }, modifier = Modifier.fillMaxWidth().semantics {
        stateDescription = if (expanded) "已展开" else "已折叠"
    }) {
        Text(title, Modifier.weight(1f))
        Icon(Icons.Default.ArrowDropDown, null, Modifier.rotate(if (expanded) 180f else 0f))
    }
    if (expanded) Text(details(), style = MaterialTheme.typography.bodyMedium)
    HorizontalDivider()
}

@Composable
internal fun <T> Segments(options: List<T>, selected: T, enabled: Boolean, label: (T) -> String, select: (T) -> Unit) {
    val config = LocalConfiguration.current
    if (config.screenWidthDp / config.fontScale < 300) {
        Row(Modifier.fillMaxWidth().horizontalScroll(rememberScrollState()),
            horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            options.forEach { option ->
                FilterChip(selected = option == selected, enabled = enabled,
                    onClick = { if (option != selected) select(option) },
                    label = { Text(label(option)) })
            }
        }
        return
    }
    SingleChoiceSegmentedButtonRow(Modifier.fillMaxWidth()) {
        options.forEachIndexed { index, option ->
            SegmentedButton(selected = option == selected, onClick = { if (option != selected) select(option) },
                enabled = enabled, shape = SegmentedButtonDefaults.itemShape(index, options.size), icon = {},
                label = { Text(label(option)) })
        }
    }
}


@Composable
internal fun Strategies(state: JSONObject?, enabled: Boolean, send: (String, Map<String, Any>) -> Unit) {
    val nodes = Diagnostics.nodes(state)
    val order = Diagnostics.protocols(state)
    val catalog = state?.optJSONArray("strategy_catalog")
    val entries = (0 until (catalog?.length() ?: 0)).mapNotNull { catalog?.optJSONObject(it) }
    val strategies = entries.filter { it.isNull("unavailable") }.map { it.getString("key") }
    val labels = entries.associate { it.getString("key") to it.getString("label") }
    val label: (String) -> String = { labels[it] ?: it }
    val groups = state?.optJSONArray("proxy_groups")
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        val options = Protocols.options(state).associateBy { it.key }
        SectionTitle("默认节点")
        Choice("策略", state?.optString("node_strategy").orEmpty(), strategies, enabled && nodes.isNotEmpty(), label) {
            send("select_node", mapOf("name" to nodes.first(), "strategy" to it))
        }
        NodeList(state, nodes, enabled) {
            send("select_node", mapOf("name" to it, "strategy" to "manual"))
        }
        if (groups != null && groups.length() > 0) {
            HorizontalDivider()
            SectionTitle("命名组")
        }
        for (i in 0 until (groups?.length() ?: 0)) {
            val group = groups?.optJSONObject(i) ?: continue
            val name = group.getString("name")
            val members = group.getJSONArray("member_indices")
            val values = (0 until members.length()).mapNotNull { nodes.getOrNull(members.optInt(it, -1)) }
            val strategy = group.optString("strategy")
            if (strategy == "manual") {
                Choice(name, nodes.getOrNull(group.optInt("selected_index", -1)).orEmpty(), values, enabled) {
                    send("select_group", mapOf("group" to name, "member" to it))
                }
            } else Text("$name · ${label(strategy)}\n${values.joinToString(" → ")}")
        }
        HorizontalDivider()
        SectionTitle("默认协议")
        Choice("策略", state?.optString("protocol_strategy").orEmpty(), strategies, enabled && order.isNotEmpty(), label) {
            send("select", mapOf("protocol" to order.first(), "strategy" to it))
        }
        Choice("手动指定", order.firstOrNull().orEmpty(), options.keys.toList(), enabled,
            display = { key -> options[key]?.let { "${it.label} · ${it.status}" } ?: key },
            available = { key -> options[key]?.selectable == true }) {
            send("select", mapOf("protocol" to it, "strategy" to "manual"))
        }
        entries.filterNot { it.isNull("unavailable") }.forEach { entry ->
            Text(entry.getString("label") + " · " + entry.getString("unavailable"), style = MaterialTheme.typography.bodySmall)
        }
        DiagnosticGroup("选路依据") { state?.optString("selection_policy").orEmpty() }
        var notes by rememberSaveable {mutableStateOf(false)}
        TextButton(onClick={notes=!notes}) {Text(if(notes) "收起协议说明" else "协议能力说明")}
        if(notes) {
            val catalog=state?.optJSONArray("protocol_catalog")
            for(index in 0 until (catalog?.length() ?: 0)) {
                val protocol=catalog!!.getJSONObject(index)
                Text(protocol.getString("label") + " · " + options[protocol.optString("key")]?.status.orEmpty(),style=MaterialTheme.typography.titleSmall)
                Text(protocol.getString("description"),style=MaterialTheme.typography.bodySmall)
            }
        }
    }
}

@Composable
private fun NodeList(state: JSONObject?, nodes: List<String>, enabled: Boolean, pin: (String) -> Unit) {
    var inspected by rememberSaveable(state?.optString("instance")) { mutableStateOf("") }
    val selected = inspected.takeIf { it in nodes } ?: nodes.firstOrNull()
    val details: @Composable () -> Unit = {
        if (selected != null) {
            Text(selected, style = MaterialTheme.typography.titleMedium)
            val fixed = state?.optString("node_strategy") == "manual" && nodes.firstOrNull() == selected
            Button(onClick = { pin(selected) }, enabled = enabled && !fixed) {
                Text(if (fixed) "已固定" else "固定此节点")
            }
            DiagnosticGroup("路径与被动观测") { Diagnostics.paths(state, selected) }
        } else Text("尚未配置节点")
    }
    BoxWithConstraints(Modifier.fillMaxWidth()) {
        if (maxWidth >= (620 * LocalDensity.current.fontScale.coerceAtLeast(1f)).dp) {
            Row(horizontalArrangement = Arrangement.spacedBy(16.dp)) {
                Column(Modifier.weight(1f)) {
                    nodes.forEach { name ->
                        FilterChip(selected = selected == name, onClick = { inspected = name }, label = { Text(name) })
                    }
                }
                Column(Modifier.weight(1.2f)) { details() }
            }
        } else {
            Column {
                Choice("查看节点", selected.orEmpty(), nodes) { inspected = it }
                details()
            }
        }
    }
}

internal fun LazyListScope.connections(state: JSONObject?, detail: JSONObject?, filter: String, edit: (String) -> Unit,
    enabled: Boolean, page: (Long?) -> Unit, close: (Long) -> Unit) {
    item { OutlinedTextField(filter, edit, label = { Text("筛选目标、来源、节点或协议") },
        modifier = Modifier.fillMaxWidth(), singleLine = true) }
    val flows = detail?.optJSONArray("flows")
    val instance = state?.optString("instance").orEmpty()
    val visible = List(flows?.length() ?: 0) { flows!!.getJSONObject(it) }.filter { Diagnostics.matches(it, filter) }
    item {
        if (flows != null) Text("本页 ${flows.length()} 条，匹配 ${visible.size} 条，共 ${state?.opt("flows_total") ?: "未知"} 条")
        Row {
            TextButton(onClick = { page(null) }, enabled = enabled) { Text("首页") }
            TextButton(onClick = { detail?.getLong("next")?.let(page) }, enabled = enabled && detail != null && !detail.isNull("next")) { Text("下一页") }
        }
    }
    if (visible.isEmpty()) item { Text(when {
        flows == null -> "连接状态未知"
        flows.length() == 0 -> "暂无活动连接"
        else -> "没有匹配的连接"
    }) }
    if (visible.isNotEmpty()) item(key = "flows") {
        val revision = "$instance:${state?.opt("generation")}:${state?.opt("network_generation")}:${state?.opt("running")}:${detail?.opt("after")}"
        var inspected by rememberSaveable(revision) { mutableStateOf<Long?>(null) }
        BoxWithConstraints(Modifier.fillMaxWidth()) {
            val wide = maxWidth >= (620 * LocalDensity.current.fontScale.coerceAtLeast(1f)).dp
            val selected = visible.firstOrNull { it.getLong("id") == inspected } ?: visible.firstOrNull().takeIf { wide }
            BackHandler(!wide && selected != null) { inspected = null }
            Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(16.dp)) {
                Column(Modifier.weight(1f)) {
                    visible.forEach { flow ->
                        val id = flow.getLong("id")
                        val endpoints = flow.optJSONObject("endpoints")
                        val target = Diagnostics.endpoint(endpoints?.optJSONObject("target")) ?: "目标未提供"
                        val source = Diagnostics.endpoint(endpoints?.optJSONObject("source")) ?: "来源未提供"
                        val chosen = flow == selected
                        key(instance, id) {
                            ListItem(content = { Text("#$id · $target") },
                                supportingContent = { Text("来源 $source\n${flow.optString("node")} · ${flow.optString("protocol")} / ${flow.optString("carrier")}\n↑ ${Diagnostics.traffic(flow,"application_upload_bytes")}   ↓ ${Diagnostics.traffic(flow,"application_download_bytes")}") },
                                trailingContent = {
                                    TextButton(onClick = { inspected = if (!wide && chosen) null else id }) {
                                        Text(if (chosen) { if (wide) "已选" else "收起" } else "详情")
                                    }
                                })
                            if (!wide && chosen) ConnectionDetail(state, flow, enabled) { close(id) }
                            HorizontalDivider()
                        }
                    }
                }
                if (wide && selected != null) {
                    Column(Modifier.weight(1.1f)) {
                        ConnectionDetail(state, selected, enabled) { close(selected.getLong("id")) }
                    }
                }
            }
        }
    }
}

@Composable
private fun ConnectionDetail(state: JSONObject?, flow: JSONObject, enabled: Boolean, close: () -> Unit) {
    val endpoints = flow.optJSONObject("endpoints")
    val id = flow.getLong("id")
    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
        SectionTitle("连接 #$id")
        endpoints?.let {
            Text("${it.optString("network").uppercase(java.util.Locale.ROOT)} · ${it.optString("ingress", "入口未提供")}")
            if (!it.isNull("connected_peer")) Text("实际连接 IP ${it.getString("connected_peer")}")
        }
        Text("配置版本 ${flow.opt("configuration_generation") ?: "未知"} · 网络版本 ${flow.opt("network_generation") ?: "未知"}")
        Text("到节点 ${flow.optString("node_family")} · 到目标 ${flow.optString("target_family")}")
        if (!flow.isNull("node_port")) Text("入口端口 ${flow.opt("node_port")} · 下行端口 ${if (flow.isNull("download_port")) "未知" else flow.opt("download_port")}")
        if (!flow.isNull("negotiated_window")) Text("协商窗口上界 ${flow.optLong("negotiated_window")} B（按进展增长）")
        if (flow.optString("download_carrier").isNotEmpty()) Text("下行承载 ${flow.optString("download_carrier")}")
        if (flow.optString("download_family").isNotEmpty()) Text("下行到节点 ${flow.optString("download_family")}")
        flow.optJSONObject("download_quality")?.let {q->Text("下行 QUIC RTT ${q.opt("rtt_ms")} ms · 累计丢失/发送 ${q.opt("lost_packets")}/${q.opt("sent_packets")} · 载荷 MTU ${q.opt("datagram_mtu")} B")}
        if (flow.optString("profile").isNotEmpty()) Text("交付配置 ${flow.optString("profile")}")
        Text(Diagnostics.selection(flow.optString("selection_reason"), state?.optJSONObject("selection_reasons")))
        if (!flow.isNull("negotiated_payload")) Text("${flow.optString("mode")} 协商载荷 ${flow.optInt("negotiated_payload")} B")
        Diagnostics.datagrams(flow).takeIf { it.isNotEmpty() }?.let { Text(it) }
        TextButton(onClick = close, enabled = enabled,
            modifier = Modifier.semantics { contentDescription = "关闭连接 $id" }) { Text("关闭连接") }
    }
}

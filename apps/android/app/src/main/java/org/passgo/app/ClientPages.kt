package org.passgo.app

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.items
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
import androidx.compose.ui.semantics.*
import androidx.compose.ui.unit.dp
import org.json.JSONObject

internal enum class ClientPage(val title: String) {
    DASHBOARD("仪表盘"), PROXIES("代理"), PROFILES("配置"), NETWORK("网络"),
    MEASUREMENT("测量"), DIAGNOSTICS("诊断"), CONNECTIONS("活动连接")
}

private enum class ClientTab(val page: ClientPage?, val icon: ImageVector) {
    HOME(ClientPage.DASHBOARD, Icons.Default.Home), PROXIES(ClientPage.PROXIES, Icons.Default.Share),
    PROFILES(ClientPage.PROFILES, Icons.Default.Edit), TOOLS(null, Icons.Default.Settings);

    val title get() = page?.title ?: "工具"
}

private val tools = listOf(ClientPage.NETWORK, ClientPage.MEASUREMENT, ClientPage.DIAGNOSTICS)

@Composable
private fun ClientNavigation(tab: ClientTab, wide: Boolean, select: (ClientTab) -> Unit) {
    if (wide) {
        NavigationRail {
            ClientTab.entries.forEach { entry ->
                NavigationRailItem(selected = tab == entry, onClick = { select(entry) },
                    icon = { Icon(entry.icon, contentDescription = null) }, label = { Text(entry.title) })
            }
        }
        return
    }
    NavigationBar {
        ClientTab.entries.forEach { entry ->
            NavigationBarItem(selected = tab == entry, onClick = { select(entry) },
                icon = { Icon(entry.icon, contentDescription = null) }, label = { Text(entry.title) })
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun ClientScaffold(content: LazyListScope.(ClientPage, () -> Unit) -> Unit) {
    var tab by rememberSaveable { mutableStateOf(ClientTab.HOME) }
    var tool by rememberSaveable { mutableStateOf(ClientPage.NETWORK) }
    var connectionsOpen by rememberSaveable { mutableStateOf(false) }
    val page = if (connectionsOpen) ClientPage.CONNECTIONS else tab.page ?: tool
    val config = LocalConfiguration.current
    val wide = config.screenWidthDp >= 600 && config.screenHeightDp >= 480
    val stateHolder = rememberSaveableStateHolder()
    BackHandler(connectionsOpen) { connectionsOpen = false }
    Scaffold(
        topBar = {
            TopAppBar(title = { Text(when (page) {
                ClientPage.DASHBOARD -> "PassGo"
                ClientPage.CONNECTIONS -> page.title
                else -> tab.title
            }) }, navigationIcon = {
                if (connectionsOpen) IconButton(onClick = { connectionsOpen = false }) {
                    Icon(Icons.AutoMirrored.Filled.ArrowBack, "返回")
                }
            })
        },
        bottomBar = { if (!wide && !connectionsOpen) ClientNavigation(tab, false) { tab = it } }
    ) { padding ->
        Row(Modifier.fillMaxSize().padding(padding)) {
            if (wide && !connectionsOpen) ClientNavigation(tab, true) { tab = it }
            Column(Modifier.weight(1f).fillMaxHeight(), horizontalAlignment = Alignment.CenterHorizontally) {
                if (page in tools) Box(Modifier.widthIn(max = 760.dp).padding(horizontal = 16.dp)) {
                    Segments(tools, tool, true, ClientPage::title) { tool = it }
                }
                stateHolder.SaveableStateProvider(page.name) {
                    Surface(Modifier.widthIn(max = 760.dp).fillMaxSize().padding(8.dp),
                        shape=RoundedCornerShape(12.dp),color=MaterialTheme.colorScheme.surface) {
                        LazyColumn(Modifier.fillMaxSize(), state = rememberLazyListState(),
                            contentPadding = PaddingValues(20.dp), verticalArrangement = Arrangement.spacedBy(16.dp)) {
                            content(page) { connectionsOpen = true }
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
private fun <T> Segments(options: List<T>, selected: T, enabled: Boolean, label: (T) -> String, select: (T) -> Unit) {
    SingleChoiceSegmentedButtonRow(Modifier.fillMaxWidth()) {
        options.forEachIndexed { index, option ->
            SegmentedButton(selected = option == selected, onClick = { if (option != selected) select(option) },
                enabled = enabled, shape = SegmentedButtonDefaults.itemShape(index, options.size), icon = {},
                label = { Text(label(option)) })
        }
    }
}

@Composable
internal fun Dashboard(state: JSONObject?, service: String, active: Boolean, fresh: Boolean, writable: Boolean,
    saved: Boolean, toggle: () -> Unit, openConnections: () -> Unit, mode: (String) -> Unit) {
    Column(Modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(16.dp)) {
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            Column(Modifier.weight(1f)) {
                Text("系统 VPN", style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
                Text(service, style = MaterialTheme.typography.titleLarge, modifier = Modifier.semantics { heading() })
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
                Column(Modifier.weight(1f)) {
                    Text(title, style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
                    Text(Diagnostics.traffic(state, "application_${field}_rate", true), style = MaterialTheme.typography.titleLarge)
                    Text("累计 " + Diagnostics.traffic(state, "application_${field}_bytes"), style = MaterialTheme.typography.bodySmall)
                }
            }
        }
        OutlinedButton(onClick = openConnections, modifier = Modifier.fillMaxWidth()) {
            Text("活动连接 · ${state?.opt("flows_total") ?: "未知"}")
        }
        HorizontalDivider()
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

@Composable
internal fun Strategies(state: JSONObject?, enabled: Boolean, send: (String, Map<String, Any>) -> Unit) {
    val nodes = Diagnostics.nodes(state)
    val order = Diagnostics.protocols(state)
    val strategies = listOf("manual", "fallback", "urltest", "auto")
    val groups = state?.optJSONArray("proxy_groups")
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        SectionTitle("默认节点")
        Choice("策略", state?.optString("node_strategy").orEmpty(), strategies, enabled && nodes.isNotEmpty(), Diagnostics::label) {
            send("select_node", mapOf("name" to nodes.first(), "strategy" to it))
        }
        Choice("手动指定", nodes.firstOrNull().orEmpty(), nodes, enabled) {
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
            } else Text("$name · ${Diagnostics.label(strategy)}\n${values.joinToString(" → ")}")
        }
        HorizontalDivider()
        SectionTitle("默认协议")
        Choice("策略", state?.optString("protocol_strategy").orEmpty(), strategies, enabled && order.isNotEmpty(), Diagnostics::label) {
            send("select", mapOf("protocol" to order.first(), "strategy" to it))
        }
        Choice("手动指定", order.firstOrNull().orEmpty(), Protocols.keys, enabled) {
            send("select", mapOf("protocol" to it, "strategy" to "manual"))
        }
        Text(state?.optString("selection_policy").orEmpty(), style = MaterialTheme.typography.bodySmall)
        var notes by rememberSaveable {mutableStateOf(false)}
        TextButton(onClick={notes=!notes}) {Text(if(notes) "收起协议说明" else "协议能力说明")}
        if(notes) {
            val catalog=state?.optJSONArray("protocol_catalog")
            for(index in 0 until (catalog?.length() ?: 0)) {
                val protocol=catalog!!.getJSONObject(index)
                Text(protocol.getString("label"),style=MaterialTheme.typography.titleSmall)
                Text(protocol.getString("description"),style=MaterialTheme.typography.bodySmall)
            }
        }
    }
}

internal fun LazyListScope.connections(state: JSONObject?, filter: String, edit: (String) -> Unit,
    enabled: Boolean, page: (Long?) -> Unit, close: (String, Long) -> Unit) {
    item { OutlinedTextField(filter, edit, label = { Text("筛选路径、节点、协议或地址族") },
        modifier = Modifier.fillMaxWidth(), singleLine = true) }
    val flows = state?.optJSONArray("flows")
    val instance = state?.optString("instance").orEmpty()
    val visible = List(flows?.length() ?: 0) { flows!!.getJSONObject(it) }.filter { Diagnostics.matches(it, filter) }
    item {
        Text("本页 ${flows?.length() ?: 0} 条，共 ${state?.opt("flows_total") ?: "未知"} 条；筛选作用于本页")
        Row {
            TextButton(onClick = { page(null) }, enabled = enabled) { Text("首页") }
            TextButton(onClick = { page(state!!.getLong("flows_next")) }, enabled = enabled && state != null && !state.isNull("flows_next")) { Text("下一页") }
        }
    }
    if (visible.isEmpty()) item { Text(when {
        flows == null -> "连接状态未知"
        flows.length() == 0 -> "暂无活动连接"
        else -> "没有匹配的连接"
    }) }
    items(visible, key = { "$instance:${it.getLong("id")}" }) { flow ->
        val id = flow.getLong("id")
        var expanded by rememberSaveable(instance, id) { mutableStateOf(false) }
        ListItem(headlineContent = { Text("#$id · ${flow.optString("node")}") },
            supportingContent = { Text("${flow.optString("protocol")} / ${flow.optString("carrier")}\n↑ ${Diagnostics.traffic(flow,"application_upload_bytes")}   ↓ ${Diagnostics.traffic(flow,"application_download_bytes")}") },
            trailingContent = { TextButton(onClick = { expanded = !expanded }) { Text(if (expanded) "收起" else "详情") } })
        if (expanded) {
            Text("到节点 ${flow.optString("node_family")} · 到目标 ${flow.optString("target_family")}")
            if (!flow.isNull("node_port")) Text("入口端口 ${flow.opt("node_port")} · 下行端口 ${if (flow.isNull("download_port")) "未知" else flow.opt("download_port")}")
            if (!flow.isNull("negotiated_window")) Text("协商窗口上界 ${flow.optLong("negotiated_window")} B（按进展增长）")
            if (flow.optString("download_carrier").isNotEmpty()) Text("下行承载 ${flow.optString("download_carrier")}")
            if (flow.optString("download_family").isNotEmpty()) Text("下行到节点 ${flow.optString("download_family")}")
            flow.optJSONObject("download_quality")?.let {q->Text("下行 QUIC RTT ${q.opt("rtt_ms")} ms · 累计丢失/发送 ${q.opt("lost_packets")}/${q.opt("sent_packets")} · 载荷 MTU ${q.opt("datagram_mtu")} B")}
            if (flow.optString("profile").isNotEmpty()) Text("交付配置 ${flow.optString("profile")}")
            Text(Diagnostics.selection(flow.optString("selection_reason"), state?.optJSONObject("selection_reasons")))
            if (!flow.isNull("negotiated_payload")) Text("${flow.optString("mode")} 协商载荷 ${flow.optInt("negotiated_payload")} B")
            Text(Diagnostics.datagrams(flow.optJSONObject("datagrams")))
            TextButton(onClick = { close(instance, id) }, enabled = enabled,
                modifier = Modifier.semantics { contentDescription = "关闭连接 $id" }) { Text("关闭连接") }
        }
        HorizontalDivider()
    }
}

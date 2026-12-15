package org.passgo.app

import android.content.Intent
import android.net.VpnService
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.compose.setContent
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.*
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.repeatOnLifecycle
import kotlinx.coroutines.*
import org.json.JSONObject

class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContent { MaterialTheme { App() } }
    }
    @OptIn(ExperimentalMaterial3Api::class)
    @Composable private fun App() {
        var tab by rememberSaveable { mutableIntStateOf(0) }
        var state by remember { mutableStateOf<JSONObject?>(null) }
        var fresh by remember { mutableStateOf(false) }
        var error by remember { mutableStateOf("") }
        var credentials by remember { mutableStateOf("") }
        var uploadLimit by rememberSaveable { mutableStateOf("") }
        var pending by remember { mutableStateOf(false) }
        var measuring by remember { mutableStateOf(false) }
        var testNode by rememberSaveable { mutableStateOf("") }
        var testProtocol by rememberSaveable { mutableStateOf("") }
        var connectionFilter by rememberSaveable { mutableStateOf("") }
        val service by TunnelService.state.collectAsStateWithLifecycle()
        val scope = rememberCoroutineScope()
        val owner = LocalLifecycleOwner.current
        val store = remember { ProfileStore(applicationContext) }
        val control = remember { CoreControl() }
        val revision = remember { ControlRevision() }
        fun publish(next: JSONObject) {
            val previous = state
            if (previous != null && previous.optString("instance") == next.optString("instance") && previous.optLong("generation") == next.optLong("generation") && previous.optLong("network_generation") == next.optLong("network_generation") && !next.has("last_probe") && previous.has("last_probe"))
                next.put("last_probe", previous.getJSONObject("last_probe"))
            if (previous == null || previous.optString("instance") != next.optString("instance") ||
                next.optLong("sequence") >= previous.optLong("sequence")) {
                state = next
                fresh = true
                revision.advance()
            }
        }
        fun send(type: String, values: Map<String, Any> = emptyMap()) {
            if (!fresh) { error="核心状态未知待核对；保留当前表单，请先只读刷新"; return }
            val probe = type == "test_node"
            if (if (probe) measuring || pending else pending) return
            if (probe) measuring = true else {
                pending = true
                revision.advance()
            }
            val instance = state?.optString("instance") ?: ""
            val generation = state?.optLong("generation") ?: 0
            val ticket = revision.capture(TunnelService.handle)
            scope.launch {
                try {
                    val command = JSONObject().put("type", type).put("expected_instance", instance).put("expected_generation", generation)
                    values.forEach { (key, value) -> command.put(key, value) }
                    val next = control.request(command)
                    if (ticket.handle != TunnelService.handle || state?.optString("instance") != instance) return@launch
                    if (probe && (pending || state?.optLong("generation") != generation || state?.optLong("network_generation") != next.optLong("network_generation"))) return@launch
                    publish(next)
                    error = ""
                } catch (e: CancellationException) {
                    throw e
                } catch (e: Exception) {
                    if (revision.isCurrent(ticket, TunnelService.handle)) {
                        error = e.message ?: "操作未确认，请核对当前状态"
                        fresh = false
                        revision.advance()
                        val refresh = revision.capture(ticket.handle)
                        try {
                            val snapshot = control.request(JSONObject().put("type", "snapshot"))
                            if (revision.isCurrent(refresh, TunnelService.handle)) publish(snapshot)
                        }
                        catch (cancelled: CancellationException) { throw cancelled }
                        catch (_: Exception) { }
                    }
                }
                finally { if (probe) measuring = false else pending = false }
            }
        }
        LaunchedEffect(owner) {
            owner.lifecycle.repeatOnLifecycle(Lifecycle.State.STARTED) {
                var ticks = 0
                while (isActive) {
                    if (pending) { delay(1000); continue }
                    if (TunnelService.handle > 0) {
                        val ticket = revision.capture(TunnelService.handle)
                        try { control.poll(if(fresh) state else null, ticks++ % 5 == 0)?.let { if(revision.isCurrent(ticket, TunnelService.handle)) publish(it) } }
                        catch (e: CancellationException) { throw e }
                        catch (_: Exception) {
                            if (revision.isCurrent(ticket, TunnelService.handle)) {
                                fresh = false
                                revision.advance()
                            }
                        }
                    } else if (state != null) { state = null; fresh=false; revision.advance() }
                    delay(1000)
                }
            }
        }
        val permission = rememberLauncherForActivityResult(ActivityResultContracts.StartActivityForResult()) {
            if (it.resultCode == RESULT_OK) startForegroundService(Intent(this, TunnelService::class.java))
            else error = "VPN 授权未通过"
        }
        Scaffold(topBar = { TopAppBar(title = { Text("PassGo") }) }, bottomBar = {
            NavigationBar { listOf("仪表盘", "代理", "配置", "工具").forEachIndexed { index, title ->
                NavigationBarItem(selected = tab == index, onClick = { tab = index }, icon = { Text((index + 1).toString()) }, label = { Text(title) })
            } }
        }) { padding ->
            LazyColumn(Modifier.fillMaxSize().padding(padding).padding(16.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
                item { Text(service, style = MaterialTheme.typography.titleLarge, modifier = Modifier.semantics { heading() }) }
                if(!fresh && TunnelService.handle > 0) item {
                    Text("核心状态未知待核对；保留上次确认的数据与草稿。",modifier=Modifier.semantics { liveRegion=LiveRegionMode.Polite })
                    TextButton(onClick={scope.launch {try {publish(control.request(JSONObject().put("type","snapshot")))} catch(e:CancellationException){throw e} catch(_:Exception){error="只读核对失败，草稿保留"} }}) {Text("只读核对")}
                }
                if (error.isNotEmpty()) item { Text(error, color = MaterialTheme.colorScheme.error, modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite }) }
                when (tab) {
                    0 -> {
                        item { Text("上传 "+(state?.optLong("application_upload_bytes") ?: 0)+" B   下载 "+(state?.optLong("application_download_bytes") ?: 0)+" B") }
                        item { Text("应用速率 ↑ "+(state?.opt("application_upload_rate")?.takeUnless { it == org.json.JSONObject.NULL } ?: "待采样")+" / ↓ "+(state?.opt("application_download_rate")?.takeUnless { it == org.json.JSONObject.NULL } ?: "待采样")+" B/s") }
                        item { state?.optJSONObject("fake_ip")?.let { Text("FakeIP "+it.opt("used")+" / "+it.optInt("capacity")+" · "+it.optString("state")) } }
                        item { Text("活动连接 "+(state?.optJSONArray("flows")?.length() ?: 0)) }
                        item { Button(onClick = {
                            if (TunnelService.handle > 0 || service == "正在连接") startService(Intent(this@MainActivity, TunnelService::class.java).setAction("stop"))
                            else { val intent = VpnService.prepare(this@MainActivity); if (intent != null) permission.launch(intent) else startForegroundService(Intent(this@MainActivity, TunnelService::class.java)) }
                        }, enabled = service != "正在断开") { Text(if (service == "正在连接") "取消连接" else if (TunnelService.handle > 0) "断开" else "连接") } }
                        item { Text("配置：${if (store.profile.exists()) "已保存到本机" else "尚未导入"}；核心：${if (fresh && state != null) "已确认配置代数 ${state?.optLong("generation")}" else "尚未确认"}；VPN：$service。保存文件后需连接并确认生效。") }
                    }
                    1 -> {
                        item { Text("协议策略："+(state?.optString("protocol_strategy") ?: "未连接")) }
                        items(listOf("selector", "fallback", "urltest", "auto")) { strategy ->
                            OutlinedButton(onClick = { send("select", mapOf("protocol" to (state?.optJSONArray("protocol_order")?.optString(0) ?: "anchor"), "strategy" to strategy)) }, enabled = state != null && !pending) { Text("协议组 · ${Diagnostics.label(strategy)}") }
                        }
                        items(listOf("anchor", "quota", "folio")) { protocol ->
                            OutlinedButton(onClick = { send("select", mapOf("protocol" to protocol, "strategy" to "selector")) }, enabled = state != null && !pending) { Text(protocol) }
                        }
                        item { Text("节点策略："+(state?.optString("node_strategy") ?: "未连接")) }
                        items(listOf("selector", "fallback", "urltest", "auto")) { strategy ->
                            OutlinedButton(onClick = { send("select_node", mapOf("name" to state!!.getJSONArray("nodes").getString(0), "strategy" to strategy)) }, enabled = (state?.optJSONArray("nodes")?.length() ?: 0)>0 && !pending) { Text("节点组 · $strategy") }
                        }
                        val nodes = state?.optJSONArray("nodes")
                        items(nodes?.length() ?: 0) { i -> val name = nodes!!.getString(i)
                            OutlinedButton(onClick = { send("select_node", mapOf("name" to name, "strategy" to "selector")) }, enabled = !pending) { Text(name) }
                        }
                        val namedGroups = state?.optJSONArray("proxy_groups")
                        items(namedGroups?.length() ?: 0) { i ->
                            val group = namedGroups!!.getJSONObject(i)
                            val members = group.optJSONArray("member_indices")
                            Text(group.getString("name")+" · "+group.getString("strategy"))
                            for (j in 0 until (members?.length() ?: 0)) {
                                val index = members!!.getInt(j)
                                val name = nodes?.optString(index) ?: continue
                                val selected = group.has("selected_index") && group.optInt("selected_index", -1) == index
                                if (group.optString("strategy") == "manual") {
                                    OutlinedButton(onClick={send("select_group", mapOf("group" to group.getString("name"), "member" to name))},enabled=!pending && !selected) { Text(name+if(selected) "（已确认）" else "") }
                                } else { Text(name) }
                            }
                        }
                    }
                    2 -> {
                        item { Text("订阅更新："+(state?.optString("subscription_update_status") ?: "未连接")) }
                        item { Button(onClick = { send("update_subscription") }, enabled = state?.optBoolean("subscription_configured") == true && state?.optBoolean("subscription_update_running") != true && !pending) { Text("刷新订阅节点") } }
                        item { ProfileImport(store, enabled = TunnelService.handle == 0L && service != "正在连接") }
                        item { ProfileEditor(store, enabled = TunnelService.handle == 0L && service != "正在连接") }
                        item { RuleEditor(store, enabled = TunnelService.handle == 0L && service != "正在连接") }
                        item { AppRoutingEditor(enabled = TunnelService.handle == 0L && service !in setOf("正在连接", "正在断开")) }
                        item { Text("凭据格式：JSON 对象，键与配置中的 token_env 对应。保存在系统密钥库加密文件中。") }
                        item { OutlinedTextField(value = credentials, onValueChange = { if (it.length <= 16384) credentials = it }, label = { Text("凭据 JSON") }, visualTransformation = PasswordVisualTransformation(), modifier = Modifier.fillMaxWidth()) }
                        item { Button(onClick = { scope.launch { try { withContext(Dispatchers.IO) { store.saveSecrets(credentials) }; credentials = ""; error = "凭据已保存" } catch (_: Exception) { error = "凭据格式无效" } } }, enabled = TunnelService.handle == 0L) { Text("保存凭据") } }
                    }
                    3 -> {
                        item { Text("网络与带宽", style = MaterialTheme.typography.titleMedium, modifier = Modifier.semantics { heading() }) }
                        item { Text("到节点地址族："+(state?.optString("node_family") ?: "未连接")) }
                        items(listOf("auto", "ipv4-only", "ipv6-only")) { family -> OutlinedButton(onClick = { send("family", mapOf("family" to family)) }, enabled = state != null && !pending) { Text(Diagnostics.label(family)) } }
                        item { Text("出口模式："+(state?.optString("outbound_mode") ?: "未连接")) }
                        items(listOf("rule", "global", "direct")) { mode -> OutlinedButton(onClick = { send("outbound_mode", mapOf("mode" to mode)) }, enabled = state != null && !pending) { Text(Diagnostics.label(mode)) } }
                        item { Text("共享上限：${state?.optLong("upload_bytes_per_second") ?: 0} B/s；已计预算 ${state?.optLong("upload_bytes") ?: 0} B。WAN 未测量。") }
                        item { OutlinedTextField(uploadLimit, { if(it.length <= 12 && it.all { c -> c.isDigit() || c == '.' }) uploadLimit=it }, label={Text("新共享上限 Mbit/s（1 Mbit/s = 125000 B/s）")}) }
                        item { Button(onClick={Diagnostics.uploadBytes(uploadLimit)?.let { send("upload_limit",mapOf("bytes_per_second" to it)) }},enabled=state!=null && !pending && Diagnostics.uploadBytes(uploadLimit)!=null){Text("应用共享上限")}}
                        item { OutlinedButton(onClick={send("adaptive_upload",mapOf("enabled" to !(state?.optBoolean("adaptive_upload") ?: false)))},enabled=state!=null && !pending){Text(if(state?.optBoolean("adaptive_upload")==true) "关闭大流退让" else "开启大流退让")}}
                        item { OutlinedButton(onClick={send("update_rules")},enabled=state!=null && !pending && state?.optBoolean("rule_update_running")!=true){Text("更新规则")}}
                        item { Text("规则更新："+(state?.optString("rule_update_status") ?: "未知")) }
                        item { Text("测量与诊断", style = MaterialTheme.typography.titleMedium, modifier = Modifier.semantics { heading() }) }
                        item { Text("资源占用："+Diagnostics.resources(state)) }
                        item { MeasurementSelection(state, testNode, testProtocol, { testNode = it }, { testProtocol = it }) }
                        item { OutlinedButton(onClick={send("test_node",mapOf("name" to testNode,"protocol" to testProtocol))},enabled=state?.optJSONObject("url_test")!=null && !pending && !measuring && Diagnostics.containsNode(state, testNode) && testProtocol in Diagnostics.protocols(state)){Text(if(measuring) "正在测量，仍可断开或修改设置" else "测试所选节点与协议")}}
                        if(state?.optJSONObject("url_test")==null) item { Text("测速不可用：请先在配置编辑器启用 URLTest 并设置测试地址。") }
                        item { Text(state?.optString("selection_policy") ?: "请连接核心查看选路说明") }
                        item { Text("测量不修改策略；活动连接的实际路径在连接详情中显示。") }
                        item { Text("最近测量："+Diagnostics.probe(state?.optJSONObject("last_probe"))) }
                        val measurements = state?.optJSONObject("url_test")
                        if (measurements != null) {
                            item { Text("按需测量有效期 ${measurements.optLong("interval_secs")} 秒，容差 ${measurements.optLong("tolerance_ms")} ms。仅影响新连接；空闲时不探测，已有连接保持原路径。") }
                            val samples = measurements.optJSONArray("samples")
                            item { Text("测量摘要显示 ${samples?.length() ?: 0}/${measurements.optInt("total")}；其余节点可单独测量。") }
                            items(samples?.length() ?: 0) { index -> val sample = samples!!.getJSONObject(index)
                                Text("${sample.optString("node")} / ${sample.optString("protocol")} / ${sample.optString("carrier")} · ${sample.optString("delay_ms", "未知")} ms · ${sample.optString("age_ms", "未知")} ms 前 · ${if(sample.optBoolean("fresh")) "有效" else "已过期或未测量"} · ${sample.optString("reason")} · 来源：${sample.optString("source", "未知")}")
                            }
                        }
                        item { Text("路径能力（仅按需测量）："+Diagnostics.paths(state)) }
                        item { Text("作用域冷却（不代表节点整体不可用）："+Diagnostics.cooldowns(state)) }
                        item { Text("脱敏诊断："+Diagnostics.events(state)) }
                        item { Text("活动连接", style = MaterialTheme.typography.titleMedium) }
                        item { OutlinedTextField(connectionFilter, { if (it.length <= 128) connectionFilter = it }, label = { Text("筛选路径、节点、协议或地址族") }, singleLine = true) }
                        val flows = state?.optJSONArray("flows")
                        val instance = state?.optString("instance")
                        val visible = List(flows?.length() ?: 0) { flows!!.getJSONObject(it) }.filter { Diagnostics.matches(it, connectionFilter) }
                        items(visible, key = { "$instance:${it.getLong("id")}" }) { flow ->
                            Text(flow.optString("node")+" / "+flow.optString("protocol")+" / "+flow.optString("carrier"))
                            Text(flow.optString("node_family")+" → "+flow.optString("target_family"))
                            Text("选择依据："+Diagnostics.selection(flow.optString("selection_reason"),state?.optJSONObject("selection_reasons")))
                            if(!flow.isNull("negotiated_payload")) Text("${flow.optString("mode")} 实际协商载荷上限 ${flow.optInt("negotiated_payload")} B")
                            Text(Diagnostics.datagrams(flow.optJSONObject("datagrams")))
                            TextButton(onClick = { if (instance == state?.optString("instance")) send("close_flow", mapOf("flow_id" to flow.getLong("id"))) }, enabled = fresh && !pending,
                                modifier = Modifier.semantics { contentDescription = "关闭 ${flow.optString("node")} 的 ${flow.optString("protocol")} 连接 ${flow.optLong("id")}" }) { Text("关闭连接") }
                        }
                    }
                }
            }
        }
    }
}

package org.passgo.app

import android.content.Intent
import android.net.VpnService
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.compose.setContent
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.*
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.repeatOnLifecycle
import kotlinx.coroutines.*
import org.json.JSONObject

class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContent { MaterialTheme(colorScheme = if (isSystemInDarkTheme()) darkColorScheme() else lightColorScheme()) { App() } }
    }
    @Composable private fun App() {
        var state by remember { mutableStateOf<JSONObject?>(null) }
        var fresh by remember { mutableStateOf(false) }
        var error by remember { mutableStateOf("") }
        var credentials by remember { mutableStateOf("") }
        var uploadLimit by rememberSaveable { mutableStateOf("") }
        var limitBase by rememberSaveable { mutableStateOf("") }
        fun limitRevision() = state?.let { "${it.optString("instance")}:${it.optLong("generation")}" }.orEmpty()
        var pending by remember { mutableStateOf(false) }
        var reading by remember { mutableStateOf(false) }
        var savingSecrets by remember { mutableStateOf(false) }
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
            if (previous != null && previous.optString("instance") == next.optString("instance") && previous.optLong("generation") == next.optLong("generation") && previous.optLong("network_generation") == next.optLong("network_generation") && !next.has("backpressure") && previous.has("backpressure"))
                next.put("backpressure", previous.getJSONObject("backpressure"))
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
            if (type == "upload_limit" && limitBase != limitRevision()) { error = "核心版本已变化，请核对上限草稿"; return }
            val submittedLimit = uploadLimit
            val probe = type == "test_node"
            val read = type == "flow_page"
            if (if (read) reading else if (probe) measuring || pending else pending) return
            if (read) reading = true else if (probe) measuring = true else {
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
                    if (probe && (pending || state?.optLong("generation") != generation || next.optLong("generation") != generation || state?.optLong("network_generation") != next.optLong("network_generation"))) return@launch
                    publish(next)
                    if (type == "upload_limit" && uploadLimit == submittedLimit) {
                        uploadLimit = ""
                        limitBase = ""
                    }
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
                        } catch (cancelled: CancellationException) {
                            throw cancelled
                        } catch (_: Exception) {
                            // Keep the original failure and require a fresh snapshot.
                        }
                    }
                } finally { if (read) reading = false else if (probe) measuring = false else pending = false }
            }
        }
        suspend fun refresh(full: Boolean, manual: Boolean = false) {
            if (reading || pending || TunnelService.handle <= 0) return
            val ticket = revision.capture(TunnelService.handle)
            reading = true
            try {
                val next = control.poll(if (fresh) state else null, full)
                if (revision.isCurrent(ticket, TunnelService.handle) && next != null) {
                    publish(next)
                    if (manual) error = ""
                }
            } catch (e: CancellationException) {
                throw e
            } catch (_: Exception) {
                if (revision.isCurrent(ticket, TunnelService.handle)) {
                    fresh = false
                    revision.advance()
                    if (manual) error = "只读核对失败，草稿保留"
                }
            } finally { reading = false }
        }
        LaunchedEffect(owner) {
            owner.lifecycle.repeatOnLifecycle(Lifecycle.State.STARTED) {
                var ticks = 0
                while (isActive) {
                    if (pending) { delay(1000); continue }
                    if (TunnelService.handle > 0) {
                        refresh(ticks++ % 5 == 0)
                    } else if (state != null) { state = null; fresh=false; revision.advance() }
                    delay(1000)
                }
            }
        }
        val permission = rememberLauncherForActivityResult(ActivityResultContracts.StartActivityForResult()) {
            if (it.resultCode == RESULT_OK) startForegroundService(Intent(this, TunnelService::class.java))
            else error = "VPN 授权未通过"
        }
        val writable = fresh && !pending && state != null
        val editable = TunnelService.handle == 0L && service != "正在连接" && service != "正在断开"
        fun toggleTunnel() {
            val intent = Intent(this@MainActivity, TunnelService::class.java)
            if (TunnelService.handle > 0 || service == "正在连接") {
                startService(intent.setAction("stop"))
            } else {
                val request = VpnService.prepare(this@MainActivity)
                if (request != null) permission.launch(request) else startForegroundService(intent)
            }
        }
        ClientScaffold { page, openConnections ->
            if (!fresh && TunnelService.handle > 0) item(key = "reconcile") {
                Text("核心状态未知待核对；保留上次确认的数据与草稿。", modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite })
                TextButton(onClick = { scope.launch { refresh(true, true) } }, enabled = !reading && !pending) { Text("只读核对") }
            }
            if (error.isNotEmpty()) item(key = "feedback") {
                Text(error, color = MaterialTheme.colorScheme.error, modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite })
            }
            when (page) {
                ClientPage.DASHBOARD -> item {
                    Dashboard(state, service, TunnelService.handle > 0, fresh, writable, store.profile.exists(),
                        ::toggleTunnel, openConnections) { send("outbound_mode", mapOf("mode" to it)) }
                }
                ClientPage.PROXIES -> item { Strategies(state, writable, ::send) }
                ClientPage.PROFILES -> {
                    item { SectionTitle("订阅与配置文件") }
                    item { Text("订阅更新："+(state?.optString("subscription_update_status") ?: "未连接")) }
                    item { Button(onClick = { send("update_subscription") }, enabled = writable && state?.optBoolean("subscription_configured") == true && state?.optBoolean("subscription_update_running") != true) { Text("刷新订阅节点") } }
                    item(key = "import") { ProfileImport(store, enabled = editable) }
                    item { HorizontalDivider(); SectionTitle("节点与规则") }
                    item(key = "profile") { ProfileEditor(store, enabled = editable) }
                    item(key = "rules") { RuleEditor(store, enabled = editable) }
                    item(key = "apps") { AppRoutingEditor(enabled = editable) }
                    item { HorizontalDivider(); SectionTitle("节点凭据") }
                    item(key = "credentials") {
                        OutlinedTextField(value = credentials, onValueChange = { if (it.length <= 16384) credentials = it },
                            label = { Text("节点认证信息（JSON）") }, placeholder = { Text("{\"PASSGO_TOKEN\":\"64 位认证令牌\"}") }, visualTransformation = PasswordVisualTransformation(),
                            modifier = Modifier.fillMaxWidth())
                    }
                    item { Text("完整 VPS 订阅已包含认证信息，无需另填。仅不含认证信息的自建配置需要此项，名称须与节点的凭据标识一致。") }
                    item { Button(onClick = {
                        val submitted = credentials
                        savingSecrets = true
                        scope.launch {
                            try {
                                withContext(Dispatchers.IO) { store.saveSecrets(submitted) }
                                if (submitted == credentials) credentials = ""
                                error = "凭据已保存"
                            } catch (e: CancellationException) { throw e } catch (_: Exception) { error = "凭据保存失败，请核对格式" } finally { savingSecrets = false }
                        }
                    }, enabled = editable && !savingSecrets && credentials.isNotBlank()) { Text("保存凭据") } }
                }
                ClientPage.NETWORK -> {
                    item { SectionTitle("网络与带宽") }
                    item { Choice("中国大陆流量",state?.optString("routing_profile").orEmpty(),listOf("bypass-cn","proxy-all","balanced"),writable && state?.has("routing_profile")==true,Diagnostics::label) {send("routing",mapOf("profile" to it))} }
                    item { Choice("到节点地址族", state?.optString("node_family").orEmpty(), listOf("auto", "ipv4-only", "ipv6-only"), writable, Diagnostics::label) { send("family", mapOf("family" to it)) } }
                    item { Text("共享上限 · ${Diagnostics.traffic(state, "upload_bytes_per_second", true)}\n已计预算 · ${Diagnostics.traffic(state, "upload_bytes")}") }
                    val conflict = uploadLimit.isNotEmpty() && limitBase != limitRevision()
                    item(key = "upload-limit") { OutlinedTextField(uploadLimit, {
                        if (it.length <= 12 && it.all { c -> c.isDigit() || c == '.' }) {
                            if (uploadLimit.isEmpty()) limitBase = limitRevision()
                            uploadLimit = it
                        }
                    }, isError = conflict, label = { Text("新共享上限 Mbit/s") }, modifier = Modifier.fillMaxWidth(), singleLine = true) }
                    if (conflict) item { TextButton(onClick = { uploadLimit = ""; limitBase = "" }) { Text("版本已变化，放弃上限草稿") } }
                    item {
                        val bytes = Diagnostics.uploadBytes(uploadLimit)
                        Button(onClick = { bytes?.let { send("upload_limit", mapOf("bytes_per_second" to it)) } },
                            enabled = writable && !conflict && bytes != null) { Text("应用共享上限") }
                    }
                    item { ListItem(headlineContent = { Text("大流退让") }, trailingContent = {
                        Switch(checked = state?.optBoolean("adaptive_upload") == true, enabled = writable && state?.has("adaptive_upload") == true,
                            onCheckedChange = { send("adaptive_upload",mapOf("enabled" to it)) })
                    }) }
                    item { OutlinedButton(onClick = { send("update_rules") },
                        enabled = writable && state?.optBoolean("rule_update_running") != true) { Text("更新规则") } }
                    item { Text("规则更新："+(state?.optString("rule_update_status") ?: "未知")) }
                }
                ClientPage.MEASUREMENT -> {
                    item { SectionTitle("按需测量") }
                    item { MeasurementSelection(state, testNode, testProtocol, { testNode = it }, { testProtocol = it }) }
                    val measurements = state?.optJSONObject("url_test")
                    item {
                        OutlinedButton(onClick = { send("test_node", mapOf("name" to testNode, "protocol" to testProtocol)) },
                            enabled = writable && measurements != null && !measuring && Diagnostics.containsNode(state, testNode)
                                && testProtocol in Diagnostics.protocols(state)) {
                            Text(if (measuring) "正在测量" else "测试所选节点与协议")
                        }
                    }
                    item { Text("最近测量 · " + Diagnostics.probe(state?.optJSONObject("last_probe"))) }
                    if (measurements != null) measurementHistory(measurements)
                    else item { Text(if (fresh) "URLTest 未配置" else "核心状态待核对") }
                    state?.optString("selection_policy")?.let { policy ->
                        item { Text(policy, style = MaterialTheme.typography.bodySmall) }
                    }
                }
                ClientPage.DIAGNOSTICS -> {
                    item { OutlinedButton(onClick = openConnections) { Text("活动连接") } }
                    item { OutlinedButton(onClick={send("release_memory")},enabled=writable){Text("释放空闲内存")} }
                    item { OutlinedButton(onClick={send("clear_dns_cache")},enabled=writable){Text("清理 DNS 缓存")} }
                    item { Text("清理 DNS 正回答缓存，保留稳定 Fake-IP 映射和现有连接。",style=MaterialTheme.typography.bodySmall) }
                    item { Text("释放可重建缓存，正在使用的连接和稳定 Fake-IP 映射保留。",style=MaterialTheme.typography.bodySmall) }
                    item(key = "resources") { DiagnosticGroup("资源占用") { Diagnostics.resources(state) } }
                    item(key = "budget") { DiagnosticGroup("共享预算") { Diagnostics.budget(state) } }
                    item { OutlinedButton(onClick={send("diagnostics")},enabled=writable){Text("读取背压累计")} }
                    item(key = "backpressure") { DiagnosticGroup("上次主动读取的背压累计") { Diagnostics.backpressure(state) } }
                    item(key = "paths") { DiagnosticGroup("路径能力") { Diagnostics.paths(state) } }
                    item(key = "cooldowns") { DiagnosticGroup("作用域冷却") { Diagnostics.cooldowns(state) } }
                    item(key = "events") { DiagnosticGroup("最近原因码") { Diagnostics.events(state) } }
                }
                ClientPage.CONNECTIONS -> connections(state, connectionFilter, {
                    if (it.length <= 128) connectionFilter = it
                }, writable, { after -> send("flow_page", mapOf("after" to (after ?: JSONObject.NULL))) }) { instance, id ->
                    if (instance == state?.optString("instance")) send("close_flow", mapOf("flow_id" to id))
                }
            }
        }
    }
}

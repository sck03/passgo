package org.passgo.app

import android.content.Intent
import android.net.VpnService
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.compose.setContent
import androidx.activity.result.contract.ActivityResultContracts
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

// The activity result can arrive after a different VPN has become the owner.
internal fun vpnPermissionCurrent(accepted: Boolean, prepare: () -> Intent?): Boolean =
    accepted && prepare() == null

class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContent { ClientTheme { App() } }
    }
    @Composable private fun App() {
        val scope = rememberCoroutineScope()
        val controller = remember(scope) { ClientController(CoreControl(), scope) }
        val state = controller.state
        val fresh = controller.fresh
        val error = controller.error
        var credentials by remember { mutableStateOf("") }
        var uploadLimit by rememberSaveable { mutableStateOf("") }
        var uploadUnit by rememberSaveable { mutableStateOf("Mbps") }
        var limitBase by rememberSaveable { mutableStateOf("") }
        fun limitRevision() = state?.let { "${it.optString("instance")}:${it.optLong("generation")}" }.orEmpty()
        val pending = controller.pending
        var savingSecrets by remember { mutableStateOf(false) }
        var secretsStatus by remember { mutableStateOf("") }
        val measuring = controller.measuring
        var testNode by rememberSaveable { mutableStateOf("") }
        var testProtocol by rememberSaveable { mutableStateOf("") }
        var connectionFilter by rememberSaveable { mutableStateOf("") }
        val service by TunnelService.state.collectAsStateWithLifecycle()
        var connectionsOpen by rememberSaveable { mutableStateOf(false) }
        val owner = LocalLifecycleOwner.current
        val store = remember { ProfileStore(applicationContext) }
        fun send(type: String, values: Map<String, Any> = emptyMap()) {
            if (type == "upload_limit" && limitBase != limitRevision()) {
                controller.error = "核心版本已变化，请核对上限草稿"; return
            }
            val submitted = uploadLimit to uploadUnit
            controller.send(type, values) {
                if (type == "upload_limit" && (uploadLimit to uploadUnit) == submitted) { uploadLimit="";limitBase="" }
            }
        }
        LaunchedEffect(owner, connectionsOpen) {
            owner.lifecycle.repeatOnLifecycle(Lifecycle.State.STARTED) {
                controller.showConnections(connectionsOpen)
                var ticks = 0
                try {
                    while (isActive) {
                        if (!controller.pending) {
                            if (TunnelService.handle > 0) controller.refresh(ticks++ % 5 == 0)
                            else if (controller.state != null) controller.disconnected()
                        }
                        delay(1000)
                    }
                } finally {
                    if (!owner.lifecycle.currentState.isAtLeast(Lifecycle.State.STARTED)) controller.foreground()
                }
            }
        }
        fun launchFailure(error: Exception) {
            val code = if (error is SecurityException) LifecycleDiagnostics.VPN_PERMISSION_DENIED else LifecycleDiagnostics.VPN_LAUNCH_FAILED
            LifecycleDiagnostics.record(Native.lifecycleBegin(), code, error)
            controller.error = "系统未能启动 VPN，请在工具的日志中查看具体原因"
        }
        fun launchTunnel(intent: Intent) {
            try { startForegroundService(intent) } catch (error: Exception) { launchFailure(error) }
        }
        val permission = rememberLauncherForActivityResult(ActivityResultContracts.StartActivityForResult()) {
            try {
                if (vpnPermissionCurrent(it.resultCode == RESULT_OK) { VpnService.prepare(this@MainActivity) }) {
                    launchTunnel(Intent(this, TunnelService::class.java))
                } else {
                    LifecycleDiagnostics.record(Native.lifecycleBegin(), LifecycleDiagnostics.VPN_PERMISSION_DENIED)
                    controller.error = "VPN 授权未通过或已失效，请重新确认系统授权"
                }
            } catch (error: Exception) {
                launchFailure(error)
            }
        }
        val writable = fresh && !pending && state != null
        val editable = TunnelService.handle == 0L && service != "正在连接" && service != "正在断开"
        fun toggleTunnel() {
            val intent = Intent(this@MainActivity, TunnelService::class.java)
            if (TunnelService.handle > 0 || service == "正在连接") {
                try { startService(intent.setAction("stop")) }
                catch (_: IllegalStateException) { controller.error = "系统未接受断开请求，请核对 VPN 状态" }
                catch (_: SecurityException) { controller.error = "系统拒绝断开请求，请核对 VPN 权限" }
            } else {
                try {
                    val request = VpnService.prepare(this@MainActivity)
                    if (request != null) permission.launch(request) else launchTunnel(intent)
                } catch (error: Exception) { launchFailure(error) }
            }
        }
        ClientScaffold(connectionsOpen, { controller.showConnections(it); connectionsOpen = it }) { page, openConnections ->
            if (!fresh && TunnelService.handle > 0) item(key = "reconcile") {
                Text("核心状态未知待核对；保留上次确认的数据与草稿。", modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite })
                TextButton(onClick = { scope.launch { controller.refresh(true, true) } }, enabled = !pending) { Text("只读核对") }
            }
            if (error.isNotEmpty()) item(key = "feedback") {
                Text(error, color = MaterialTheme.colorScheme.error, modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite })
            }
            when (page) {
                ClientPage.DASHBOARD -> item {
                    Dashboard(state, service, TunnelService.handle > 0, fresh, writable, remember(store, service) { store.profile.exists() },
                        ::toggleTunnel, openConnections) { send("outbound_mode", mapOf("mode" to it)) }
                }
                ClientPage.PROXIES -> item { Strategies(state, writable, ::send) }
                ClientPage.PROFILES -> {
                    item { SectionTitle("订阅与配置文件") }
                    item { Text("订阅更新："+(state?.optString("subscription_update_status") ?: "未连接")) }
                    item { Button(onClick = { send("update_subscription") }, enabled = writable && state.optBoolean("subscription_configured") && !state.optBoolean("subscription_update_running")) { Text("刷新订阅节点") } }
                    item(key = "import") { ProfileImport(store, enabled = editable) }
                    item { HorizontalDivider(); SectionTitle("节点与规则") }
                    item(key = "profile") { ProfileEditor(store, enabled = editable) }
                    item(key = "rules") {
                        RuleEditor(store, enabled = editable)
                        Text("进程规则可编辑，命中取决于可信身份。" +
                            (state?.optJSONObject("resources")?.optJSONObject("capabilities")
                                ?.optString("process_identity")?.takeIf { it.isNotBlank() } ?: "当前核心的身份采集能力未知"))
                    }
                    item(key = "apps") { AppRoutingEditor(enabled = editable) }
                    item { HorizontalDivider(); SectionTitle("节点凭据") }
                    item(key = "credentials") {
                        OutlinedTextField(value = credentials, onValueChange = { if (NodeCredentials.accepts(it)) credentials = it },
                            label = { Text("节点认证信息（JSON）") }, placeholder = { Text("{\"PASSGO_TOKEN\":\"64 位认证令牌\"}") }, visualTransformation = PasswordVisualTransformation(),
                            modifier = Modifier.fillMaxWidth())
                    }
                    item { Text("完整 VPS 订阅已包含认证信息，无需另填。仅不含认证信息的自建配置需要此项，名称须与节点的凭据标识一致。") }
                    item { Button(onClick = {
                        if (savingSecrets || !editable || credentials.isBlank()) return@Button
                        val submitted = credentials
                        savingSecrets = true
                        secretsStatus = ""
                        scope.launch {
                            try {
                                withContext(Dispatchers.IO) { store.saveSecrets(submitted) }
                                if (submitted == credentials) credentials = ""
                                secretsStatus = "凭据已保存"
                            } catch (e: CancellationException) { throw e } catch (_: Exception) { secretsStatus = "凭据保存失败，请核对格式" } finally { savingSecrets = false }
                        }
                    }, enabled = editable && !savingSecrets && credentials.isNotBlank()) { Text("保存凭据") } }
                    if (secretsStatus.isNotEmpty()) item { Text(secretsStatus, modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite }) }
                }
                ClientPage.NETWORK -> {
                    item { SectionTitle("网络与带宽") }
                    item { Choice("中国大陆流量",state?.optString("routing_profile").orEmpty(),listOf("bypass-cn","proxy-all","balanced"),writable && state.has("routing_profile"),Diagnostics::label) {send("routing",mapOf("profile" to it))} }
                    item { Choice("到节点地址族", state?.optString("node_family").orEmpty(), listOf("auto", "ipv4-only", "ipv6-only"), writable, Diagnostics::label) { send("family", mapOf("family" to it)) } }
                    val catalog = state?.optJSONArray("upload_rates")
                    val rates = (0 until (catalog?.length() ?: 0)).mapNotNull { catalog?.optJSONObject(it) }
                    val rate = rates.firstOrNull { it.optString("unit") == uploadUnit }
                    val current = when (val value = rate?.optString("value")) {
                        null -> "未知"
                        "0" -> "不限速"
                        else -> "$value $uploadUnit"
                    }
                    item { Text("共享上限 · $current\n大流有效上限 · ${Diagnostics.traffic(state, "bulk_bytes_per_second", true)}\n网络监视 · ${Diagnostics.monitor(state)}\n已计预算 · ${Diagnostics.traffic(state, "upload_bytes")}") }
                    item { Choice("限速单位", uploadUnit, rates.map { it.getString("unit") }, !pending && uploadLimit.isEmpty()) { uploadUnit = it } }
                    val bytes = Diagnostics.uploadBytes(uploadLimit, rate?.optInt("scale") ?: 0)
                    val conflict = uploadLimit.isNotEmpty() && limitBase != limitRevision()
                    item(key = "upload-limit") { OutlinedTextField(uploadLimit, {
                        if (it.length <= 30 && it.all { c -> c in '0'..'9' || c == '.' }) {
                            if (uploadLimit.isEmpty()) limitBase = limitRevision()
                            uploadLimit = it
                        }
                    }, isError = conflict || (uploadLimit.isNotEmpty() && bytes == null),
                        label = { Text("新共享上限 $uploadUnit") }, supportingText = { Text("0 不限速，须可换算为整数 B/s；清空后可切换单位") },
                        modifier = Modifier.fillMaxWidth(), singleLine = true) }
                    if (conflict) item { TextButton(onClick = { uploadLimit = ""; limitBase = "" }) { Text("版本已变化，放弃上限草稿") } }
                    item {
                        Button(onClick = { bytes?.let { send("upload_limit", mapOf("bytes_per_second" to it)) } },
                            enabled = writable && !conflict && bytes != null) { Text("应用共享上限") }
                    }
                    item { ListItem(content = { Text("大流退让") }, trailingContent = {
                        Switch(checked = state?.optBoolean("adaptive_upload") == true, enabled = writable && state.has("adaptive_upload"),
                            onCheckedChange = { send("adaptive_upload",mapOf("enabled" to it)) })
                    }) }
                    item { OutlinedButton(onClick = { send("update_rules") },
                        enabled = writable && !state.optBoolean("rule_update_running")) { Text("更新规则") } }
                    item { Text("规则更新："+(state?.optString("rule_update_status") ?: "未知")) }
                }
                ClientPage.MEASUREMENT -> {
                    item { SectionTitle("按需测量") }
                    item { MeasurementSelection(state, testNode, testProtocol, { testNode = it }, { testProtocol = it }) }
                    val measurements = state?.optJSONObject("url_test")
                    item {
                        OutlinedButton(onClick = { send("test_node", mapOf("name" to testNode, "protocol" to testProtocol)) },
                            enabled = writable && state.optBoolean("running") && measurements != null && !measuring && Diagnostics.containsNode(state, testNode)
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
                    item { OutlinedButton(onClick={send("diagnostics")},enabled=writable){Text("读取背压和远端容量")} }
                    item(key = "backpressure") { DiagnosticGroup("上次主动读取的背压累计") { Diagnostics.backpressure(state) } }
                    item(key = "paths") { DiagnosticGroup("路径能力") { Diagnostics.paths(state) } }
                    item(key = "cooldowns") { DiagnosticGroup("作用域冷却") { Diagnostics.cooldowns(state) } }
                    item(key = "events") { DiagnosticGroup("最近原因码") { Diagnostics.events(state) } }
                }
                ClientPage.LOGS -> {
                    item(key = "recent-events") { DiagnosticGroup("最近请求与结果") { Diagnostics.events(state) } }
                    item(key = "lifecycle-log") { LifecycleLog() }
                }
                ClientPage.CONNECTIONS -> {
                    if (controller.connectionNotice.isNotEmpty()) item(key = "connection-notice") {
                        Text(controller.connectionNotice, modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite })
                    }
                    val detail = controller.connectionPage
                    connections(state, detail, connectionFilter, {
                        if (it.length <= 128) connectionFilter = it
                    }, writable && detail != null, { after -> send("flow_page", mapOf("after" to (after ?: JSONObject.NULL))) }) { id ->
                        if (detail === controller.connectionPage) send("close_flow", mapOf("flow_id" to id))
                    }
                }
            }
        }
    }
}

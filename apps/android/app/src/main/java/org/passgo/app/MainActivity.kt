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
        var tab by remember { mutableIntStateOf(0) }
        var state by remember { mutableStateOf<JSONObject?>(null) }
        var error by remember { mutableStateOf("") }
        var credentials by remember { mutableStateOf("") }
        var pending by remember { mutableStateOf(false) }
        val service by TunnelService.state.collectAsStateWithLifecycle()
        val scope = rememberCoroutineScope()
        val owner = LocalLifecycleOwner.current
        val store = remember { ProfileStore(this) }
        val control = remember { CoreControl() }
        fun publish(next: JSONObject) {
            val previous = state
            if (previous == null || previous.optString("instance") != next.optString("instance") ||
                next.optLong("sequence") >= previous.optLong("sequence")) state = next
        }
        fun send(type: String, values: Map<String, Any> = emptyMap()) {
            if (pending) return
            pending = true
            scope.launch {
                try {
                    val command = JSONObject().put("type", type).put("expected_generation", state?.getLong("generation") ?: 0)
                    values.forEach { (key, value) -> command.put(key, value) }
                    publish(control.request(command)); error = ""
                } catch (e: Exception) { error = e.message ?: "操作失败" }
                finally { pending = false }
            }
        }
        LaunchedEffect(owner) {
            owner.lifecycle.repeatOnLifecycle(Lifecycle.State.STARTED) {
                while (isActive) {
                    if (TunnelService.handle > 0) {
                        try { publish(control.request(JSONObject().put("type", "snapshot"))) }
                        catch (_: Exception) { state = null }
                    } else state = null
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
                if (error.isNotEmpty()) item { Text(error, color = MaterialTheme.colorScheme.error, modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite }) }
                when (tab) {
                    0 -> {
                        item { Text("上传 "+(state?.optLong("application_upload_bytes") ?: 0)+" B   下载 "+(state?.optLong("application_download_bytes") ?: 0)+" B") }
                        item { Text("活动连接 "+(state?.optJSONArray("flows")?.length() ?: 0)) }
                        item { Button(onClick = {
                            if (TunnelService.handle > 0) startService(Intent(this@MainActivity, TunnelService::class.java).setAction("stop"))
                            else { val intent = VpnService.prepare(this@MainActivity); if (intent != null) permission.launch(intent) else startForegroundService(Intent(this@MainActivity, TunnelService::class.java)) }
                        }, enabled = service != "正在连接") { Text(if (TunnelService.handle > 0) "断开" else "连接") } }
                    }
                    1 -> {
                        item { Text("协议策略："+(state?.optString("protocol_strategy") ?: "未连接")) }
                        items(listOf("selector", "fallback", "urltest", "auto")) { strategy ->
                            OutlinedButton(onClick = { send("select", mapOf("protocol" to (state?.optJSONArray("protocol_order")?.optString(0) ?: "anchor"), "strategy" to strategy)) }, enabled = state != null && !pending) { Text("协议组 · $strategy") }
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
                    }
                    2 -> {
                        item { Text("订阅更新："+(state?.optString("subscription_update_status") ?: "未连接")) }
                        item { Button(onClick = { send("update_subscription") }, enabled = state?.optBoolean("subscription_configured") == true && state?.optBoolean("subscription_update_running") != true && !pending) { Text("刷新订阅节点") } }
                        item { ProfileImport(store, enabled = TunnelService.handle == 0L && service != "正在连接") }
                        item { ProfileEditor(store, enabled = TunnelService.handle == 0L && service != "正在连接") }
                        item { RuleEditor(store, enabled = TunnelService.handle == 0L && service != "正在连接") }
                        item { Text("凭据格式：JSON 对象，键与配置中的 token_env 对应。保存在系统密钥库加密文件中。") }
                        item { OutlinedTextField(value = credentials, onValueChange = { if (it.length <= 16384) credentials = it }, label = { Text("凭据 JSON") }, visualTransformation = PasswordVisualTransformation(), modifier = Modifier.fillMaxWidth()) }
                        item { Button(onClick = { scope.launch { try { withContext(Dispatchers.IO) { store.saveSecrets(credentials) }; credentials = ""; error = "凭据已保存" } catch (_: Exception) { error = "凭据格式无效" } } }, enabled = TunnelService.handle == 0L) { Text("保存凭据") } }
                    }
                    3 -> {
                        item { Text("到节点地址族："+(state?.optString("node_family") ?: "未连接")) }
                        items(listOf("auto", "ipv4-only", "ipv6-only")) { family -> OutlinedButton(onClick = { send("family", mapOf("family" to family)) }, enabled = state != null && !pending) { Text(family) } }
                        item { Text("出口模式："+(state?.optString("outbound_mode") ?: "未连接")) }
                        items(listOf("rule", "global", "direct")) { mode -> OutlinedButton(onClick = { send("outbound_mode", mapOf("mode" to mode)) }, enabled = state != null && !pending) { Text(mode) } }
                        item { Text("活动连接", style = MaterialTheme.typography.titleMedium) }
                        val flows = state?.optJSONArray("flows")
                        items(flows?.length() ?: 0) { i -> val flow = flows!!.getJSONObject(i)
                            Text(flow.optString("node")+" / "+flow.optString("protocol")+" / "+flow.optString("carrier"))
                            Text(flow.optString("node_family")+" → "+flow.optString("target_family"))
                            TextButton(onClick = { send("close_flow", mapOf("flow_id" to flow.getLong("id"))) }, enabled = !pending,
                                modifier = Modifier.semantics { contentDescription = "关闭 ${flow.optString("node")} 的 ${flow.optString("protocol")} 连接 ${flow.optLong("id")}" }) { Text("关闭连接") }
                        }
                    }
                }
            }
        }
    }
}

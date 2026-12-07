package org.passgo.app

import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import androidx.lifecycle.viewmodel.compose.viewModel
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.*
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import kotlinx.coroutines.*
import org.json.JSONObject
import java.security.MessageDigest

/** The UI renders the shared editor schema. No TOML parser or routing logic lives here. */
@Composable
internal fun ProfileEditor(store: ProfileStore, enabled: Boolean) {
    val context = LocalContext.current.applicationContext
    val session = viewModel<NetworkEditorState>(); val scope = session.viewModelScope
    var visible by session.visible
    var profile by session.profile
    val values = session.values
    var busy by session.busy
    var status by session.status
    var node by session.node
    var certificate by session.certificate
    var removing by session.removing
    var removeSections by session.removeSections
    var staged by session.staged
    var preview by session.preview
    fun request(action: JSONObject) {
        if (busy || !enabled) return
        busy = true
        scope.launch {
            try {
                val next = ProfileApi.request(store, action).getJSONObject("profile")
                profile = next; values.clear()
                val fields = next.getJSONArray("fields")
                for (i in 0 until fields.length()) { val f = fields.getJSONObject(i); values[f.getString("key")] = f.getString("value") }
                status = if (action.getString("type") == "inspect") "读取完成。保存后下次连接生效。" else "配置已保存，下次连接生效。"
            } catch (e: Exception) {
                status = "配置操作：${e.message ?: "未确认，请重新读取"}。版本冲突时请重新读取。"
            } finally { busy = false }
        }
    }
    fun save(confirmed: List<String> = emptyList()) {
        if (busy || !enabled) return
        val action = JSONObject().put("type", "save").put("revision", profile!!.getString("revision"))
            .put("values", JSONObject(values.filter { (key, value) ->
                val fields = profile!!.getJSONArray("fields")
                (0 until fields.length()).any { val field = fields.getJSONObject(it); field.getString("key") == key && field.getString("value") != value }
            })).put("confirm_remove", org.json.JSONArray(confirmed))
        busy = true
        scope.launch {
            try {
                preview = ProfileApi.request(store, JSONObject(action.toString()).put("type", "preview")).getJSONObject("explanation")
                staged = action
            } catch (e: Exception) { status = "预览失败：${e.message ?: "请检查配置"}" }
            finally { busy = false }
        }
    }
    val picker = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
        if (uri != null && enabled && !busy) {
            busy = true
            scope.launch {
                try { certificate = withContext(Dispatchers.IO) { context.contentResolver.openInputStream(uri)!!.use { it.readLimited(16384) } } }
                catch (_: Exception) { status = "证书读取失败，文件需为不超过 16 KiB 的 PEM 或 DER" }
                finally { busy = false }
            }
        }
    }
    Button(onClick = { visible = true; request(JSONObject().put("type", "inspect")) }, enabled = enabled && !busy) {
        Text("节点、网络配置与私有 CA")
    }
    if (visible) Dialog(onDismissRequest = { if (!busy) visible = false }, properties = DialogProperties(usePlatformDefaultWidth = false)) {
        Surface(Modifier.fillMaxSize().safeDrawingPadding()) {
            Column(Modifier.padding(16.dp)) {
                Text("高级配置", style = MaterialTheme.typography.headlineSmall, modifier = Modifier.semantics { heading() })
                Text(status, modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite })
                if (!enabled) Text("请先断开。活动配置受核心文件锁保护。")
                LazyColumn(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(10.dp)) {
                    val fields = profile?.getJSONArray("fields")
                    items(fields?.length() ?: 0) { index ->
                        val f = fields!!.getJSONObject(index)
                        val key = f.getString("key"); val label = f.getString("label")
                        if (index == 0 || f.getString("group") != fields.getJSONObject(index - 1).getString("group"))
                            Text(f.getString("group"), style = MaterialTheme.typography.titleMedium, modifier = Modifier.semantics { heading() })
                        if (f.getBoolean("boolean")) Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
                            Text(label, Modifier.weight(1f))
                            Switch(values[key] == "true", onCheckedChange = { values[key] = it.toString() }, enabled = enabled && !busy,
                                modifier = Modifier.semantics { contentDescription = label })
                        } else OutlinedTextField(value = values[key] ?: "", onValueChange = { if (it.length <= 8192) values[key] = it },
                            label = { Text(label) }, enabled = enabled && !busy, modifier = Modifier.fillMaxWidth(),
                            singleLine = !key.contains("real_ip_"), maxLines = if (key.contains("real_ip_")) 5 else 1)
                        if (key == "tun.enabled") Text(f.optString("hint"), style = MaterialTheme.typography.bodySmall)
                    }
                    item { Text("节点私有 CA", style = MaterialTheme.typography.titleMedium, modifier = Modifier.semantics { heading() }) }
                    item { Text("证书仅供所选节点验证 TLS；不会安装到系统信任库。请先保存字段草稿，再导入证书。") }
                    val nodes = profile?.getJSONArray("nodes")
                    items(nodes?.length() ?: 0) { index ->
                        val n = nodes!!.getJSONObject(index); val name = n.getString("name")
                        Text(name + if (n.getBoolean("private_ca")) " · 私有 CA" else " · 公共信任库")
                        OutlinedButton(onClick = { node = name; picker.launch(arrayOf("*/*")) }, enabled = enabled && !busy &&
                            (0 until (fields?.length() ?: 0)).all { val f = fields!!.getJSONObject(it); values[f.getString("key")] == f.getString("value") }) {
                            Text("为 $name 导入证书")
                        }
                        if (n.getBoolean("private_ca")) TextButton(onClick = { removing = name }, enabled = enabled && !busy &&
                            (0 until (fields?.length() ?: 0)).all { val f = fields!!.getJSONObject(it); values[f.getString("key")] == f.getString("value") }) {
                            Text("移除 $name 的私有 CA")
                        }
                    }
                }
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    Button(onClick = {
                        val original = profile!!.getJSONArray("fields")
                        val sections = listOf("dns", "tun", "url_test").filter { section ->
                            val key = "$section.enabled"
                            values[key] == "false" && (0 until original.length()).any { val f=original.getJSONObject(it); f.getString("key")==key && f.getString("value")=="true" }
                        }
                        if(sections.isEmpty()) save() else removeSections=sections
                    }, enabled = enabled && !busy && profile != null) { Text("保存") }
                    TextButton(onClick = { request(JSONObject().put("type", "inspect")) }, enabled = enabled && !busy) { Text("重新读取") }
                    TextButton(onClick = { visible = false }, enabled = !busy) { Text("关闭") }
                }
            }
        }
    }
    if(removeSections.isNotEmpty()) AlertDialog(onDismissRequest={removeSections=emptyList()},title={Text("确认移除配置段")},text={Text("关闭 ${removeSections.joinToString()} 会删除对应整段配置及其规则。此操作在保存成功后生效。")},confirmButton={TextButton(onClick={val sections=removeSections;removeSections=emptyList();save(sections)},enabled=enabled && !busy){Text("确认删除并保存")}},dismissButton={TextButton(onClick={removeSections=emptyList()}){Text("取消")}})
    preview?.let { p ->
        val changes = p.getJSONArray("changes")
        AlertDialog(onDismissRequest = { preview = null; staged = null }, title = { Text("确认配置变更") },
            text = { LazyColumn { item { Text("来源：当前本地配置 + 字段草稿\n" + p.getString("impact")) }
                items(changes.length()) { i -> val c = changes.getJSONObject(i); Text("${c.getString("label")}：${c.getString("before")} → ${c.getString("after")}") } } },
            confirmButton = { TextButton(onClick = { val action = staged; preview = null; staged = null; if (action != null) request(action) }, enabled = enabled && !busy) { Text("确认保存") } },
            dismissButton = { TextButton(onClick = { preview = null; staged = null }) { Text("取消") } })
    }
    certificate?.let { bytes ->
        val fingerprint = MessageDigest.getInstance("SHA-256").digest(bytes).joinToString("") { "%02x".format(it) }
        AlertDialog(onDismissRequest = { certificate = null }, title = { Text("为 $node 导入信任证书") },
            text = { Text("文件 SHA-256：\n$fingerprint\n\n核心会验证 PEM/DER 格式并拒绝私钥。TLS 名称与有效期验证继续生效。") },
            confirmButton = { TextButton(onClick = {
                certificate = null
                request(JSONObject().put("type", "import_ca").put("revision", profile!!.getString("revision")).put("node", node)
                    .put("certificate", bytes.joinToString("") { "%02x".format(it) }))
            }, enabled = enabled && !busy) { Text("导入所选节点") } },
            dismissButton = { TextButton(onClick = { certificate = null }) { Text("取消") } })
    }
    if (removing.isNotEmpty()) AlertDialog(onDismissRequest = { removing = "" }, title = { Text("移除 $removing 的私有 CA") },
        text = { Text("此节点将改用公共根证书验证 TLS。其他节点与证书文件保留。") },
        confirmButton = { TextButton(onClick = {
            val name = removing; removing = ""
            request(JSONObject().put("type", "clear_ca").put("revision", profile!!.getString("revision")).put("node", name))
        }, enabled = enabled && !busy) { Text("确认移除关联") } },
        dismissButton = { TextButton(onClick = { removing = "" }) { Text("取消") } })
}

/** Bounded in-memory drafts survive Activity recreation; nothing is written to SavedState or disk. */
internal class NetworkEditorState : ViewModel() {
    val visible = mutableStateOf(false)
    val profile = mutableStateOf<JSONObject?>(null)
    val busy = mutableStateOf(false)
    val status = mutableStateOf("")
    val node = mutableStateOf("")
    val certificate = mutableStateOf<ByteArray?>(null)
    val removing = mutableStateOf("")
    val removeSections = mutableStateOf<List<String>>(emptyList())
    val values = mutableStateMapOf<String, String>()
    val staged = mutableStateOf<JSONObject?>(null)
    val preview = mutableStateOf<JSONObject?>(null)
}

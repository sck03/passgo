package org.passgo.app

import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import androidx.lifecycle.viewmodel.compose.viewModel
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.*
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.input.VisualTransformation
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import kotlinx.coroutines.*
import kotlinx.coroutines.flow.collect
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
    var pendingDraft by session.pendingDraft
    var draftStatus by session.draftStatus
    var errorField by session.errorField
    var reloading by remember { mutableStateOf(false) }
    var category by remember { mutableStateOf("DNS") }
    var selectedNode by remember { mutableStateOf(0) }
    var clearingCache by remember { mutableStateOf(false) }
    val categories=ProfileFields.categories
    fun shown(field:JSONObject) = ProfileFields.category(field.getString("section")) == category &&
        (category != "节点" || field.getString("key").split('.')[1] == selectedNode.toString())
    fun overlay() = ProfileFields.overlay(profile, values)
    LaunchedEffect(Unit) {
        snapshotFlow { Triple(profile?.optString("revision"), values.toMap(), busy) }.collect {
            delay(600)
            val revision = profile?.optString("revision")
            val changed = overlay()
            if (!busy && revision != null && changed.isNotEmpty()) {
                try { ProfileApi.request(store, JSONObject().put("type","save_draft").put("revision",revision).put("values",JSONObject(changed))); draftStatus="私有草稿已保留 24 小时（最多 48 KiB），重启后须手动恢复" }
                catch (e: Exception) { draftStatus="草稿未落盘：${e.message}" }
            }
        }
    }
    fun verify() {
        if (busy) return
        busy=true
        scope.launch {
            try { val current=ProfileApi.request(store,JSONObject().put("type","inspect")).getJSONObject("profile")
                status=if(current.getString("revision")==profile?.optString("revision")) "只读核对：文件版本未改变，草稿保留" else "只读核对：文件版本已改变；草稿保留，请重新读取并核对差异，勿重复保存"
            } catch(e: Exception) { status="只读核对失败：${e.message}" }
            finally { busy=false }
        }
    }
    fun request(action: JSONObject) {
        if (busy || !enabled) return
        busy = true
        scope.launch {
            try {
                val response = ProfileApi.request(store, action)
                val next = response.getJSONObject("profile")
                profile = next; values.clear()
                val fields = next.getJSONArray("fields")
                for (i in 0 until fields.length()) { val f = fields.getJSONObject(i); values[f.getString("key")] = f.getString("value") }
                errorField=null
                if(action.getString("type")=="inspect") {
                    status="读取完成；本地文件已核对，核心应用与系统接管状态请在连接页查看"
                    pendingDraft=ProfileApi.request(store,JSONObject().put("type","read_draft")).optJSONObject("explanation")?.takeIf { it.optString("state")=="available" }
                } else {
                    status=response.optString("notice", "文件已保存；核心尚未应用；系统接管须另行确认。下次连接生效。")
                    try { ProfileApi.request(store,JSONObject().put("type","clear_draft")); draftStatus="" } catch(_:Exception) { draftStatus="保存成功；旧草稿未清理，请手动丢弃" }
                }
            } catch (e: Exception) {
                errorField=(e as? ProfileFailure)?.field
                status = "${e.message ?: "结果未知待核对"}。草稿保留，可只读核对。"
            } finally { busy = false }
        }
    }
    fun save(confirmed: List<String> = emptyList()) {
        if (busy || !enabled) return
        val action = JSONObject().put("type", "save").put("revision", profile!!.getString("revision"))
            .put("values", JSONObject(ProfileFields.overlay(profile,values,true))).put("confirm_remove", org.json.JSONArray(confirmed))
        busy = true
        scope.launch {
            try {
                preview = ProfileApi.request(store, JSONObject(action.toString()).put("type", "preview")).getJSONObject("explanation")
                errorField=preview?.optString("error_field")?.takeUnless { it == "null" || it.isEmpty() }
                staged = if(preview?.optBoolean("valid",true)==true) action else null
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
    Button(onClick = { visible = true; if(profile == null) request(JSONObject().put("type", "inspect")) }, enabled = enabled && !busy) {
        Text("配置设置")
    }
    if (visible) Dialog(onDismissRequest = { if (!busy) visible = false }, properties = DialogProperties(usePlatformDefaultWidth = false)) {
        Surface(Modifier.fillMaxSize().safeDrawingPadding()) {
            Column(Modifier.padding(16.dp)) {
                Text("配置设置", style = MaterialTheme.typography.headlineSmall, modifier = Modifier.semantics { heading() })
                ScrollableTabRow(selectedTabIndex=categories.indexOf(category)) {
                    categories.forEach { name -> Tab(selected=category==name,onClick={category=name},text={Text(name)}) }
                }
                if(category=="节点") {
                    val nodes=profile?.optJSONArray("nodes")
                    Row {
                        for(index in 0 until (nodes?.length() ?: 0)) TextButton(onClick={selectedNode=index}) {
                            Text(nodes!!.getJSONObject(index).getString("name"))
                        }
                        if((nodes?.length() ?: 0)<16) TextButton(onClick={selectedNode=nodes?.length() ?: 0}) {Text("添加节点")}
                    }
                }
                Text(status, modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite })
                Text(draftStatus, style=MaterialTheme.typography.bodySmall)
                Text("字段 1–${profile?.getJSONArray("fields")?.length() ?: 0} / ${profile?.optInt("total") ?: 0}（完整分页已拼装）")
                Row { TextButton(onClick={verify()},enabled=!busy){Text("只读核对")}
                    TextButton(onClick={busy=true;scope.launch { try { ProfileApi.request(store,JSONObject().put("type","clear_draft"));pendingDraft=null;draftStatus="磁盘草稿已丢弃" } catch(e:Exception){status=e.message ?: "草稿清理失败"} finally{busy=false} }},enabled=!busy){Text("丢弃磁盘草稿")} }
                if (!enabled) Text("请先断开。活动配置受核心文件锁保护。")
                if(category=="DNS") TextButton(onClick={clearingCache=true},enabled=enabled && !busy && profile!=null){Text("清理 Fake-IP 缓存")}
                LazyColumn(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(10.dp)) {
                    val fields = profile?.getJSONArray("fields")
                    items((0 until (fields?.length() ?: 0)).filter { shown(fields!!.getJSONObject(it)) }) { index ->
                        val f = fields!!.getJSONObject(index)
                        val key = f.getString("key"); val label = f.getString("label")
                        if (index == 0 || f.getString("group") != fields.getJSONObject(index - 1).getString("group"))
                            Text(f.getString("group"), style = MaterialTheme.typography.titleMedium, modifier = Modifier.semantics { heading() })
                        if (f.getBoolean("boolean")) Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
                            Text(label, Modifier.weight(1f))
                            Switch(values[key] == "true", onCheckedChange = { values[key] = it.toString() }, enabled = enabled && !busy,
                                modifier = Modifier.semantics { contentDescription = label })
                        } else if ((f.optJSONArray("choices")?.length() ?: 0) > 0) {
                            val choices=f.getJSONArray("choices")
                            Choice(label,values[key].orEmpty(),List(choices.length()){choices.getString(it)},enabled && !busy) {values[key]=it}
                        } else OutlinedTextField(value = values[key] ?: "", onValueChange = { if (it.length <= 8192) values[key] = it },
                            keyboardOptions = KeyboardOptions(keyboardType = when (f.optString("input")) {
                                "number" -> KeyboardType.Number
                                "password" -> KeyboardType.Password
                                else -> KeyboardType.Text
                            }),
                            visualTransformation = if (f.optString("input") == "password") PasswordVisualTransformation() else VisualTransformation.None,
                            label = { Text(label) }, isError=errorField==key, supportingText={if(errorField==key) Text("请按字段约束修正；配置未提交")}, enabled = enabled && !busy, modifier = Modifier.fillMaxWidth(),
                            singleLine = f.optString("input") != "lines", maxLines = if (f.optString("input") == "lines") 5 else 1)
                        if (f.optString("hint").isNotEmpty()) Text(f.optString("hint"), style = MaterialTheme.typography.bodySmall)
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
                        val sections = ProfileFields.removals(profile,values)
                        if(sections.isEmpty()) save() else removeSections=sections
                    }, enabled = enabled && !busy && profile != null) { Text("保存") }
                    TextButton(onClick = { reloading=true }, enabled = enabled && !busy) { Text("重新读取") }
                    TextButton(onClick = { visible = false }, enabled = !busy) { Text("关闭") }
                }
            }
        }
    }
    if(clearingCache) AlertDialog(onDismissRequest={clearingCache=false},title={Text("清理 Fake-IP 缓存")},text={Text("请先停止核心并结束旧连接。清理后设备需要重新解析域名；当前表单草稿保留。")},confirmButton={TextButton(onClick={
        clearingCache=false;busy=true;scope.launch { try { val result=ProfileApi.request(store,JSONObject().put("type","clear_fake_ip_cache").put("revision",profile!!.getString("revision")));status=result.getString("notice") } catch(e:Exception){status=e.message ?: "缓存清理未确认"} finally{busy=false} }
    },enabled=enabled && !busy && profile!=null){Text("确认清理")}},dismissButton={TextButton(onClick={clearingCache=false}){Text("取消")}})
    if(removeSections.isNotEmpty()) AlertDialog(onDismissRequest={removeSections=emptyList()},title={Text("确认移除配置段")},text={Text("关闭 ${removeSections.joinToString()} 会删除对应整段配置及其规则。此操作在保存成功后生效。")},confirmButton={TextButton(onClick={val sections=removeSections;removeSections=emptyList();save(sections)},enabled=enabled && !busy){Text("确认删除并保存")}},dismissButton={TextButton(onClick={removeSections=emptyList()}){Text("取消")}})
    preview?.let { p ->
        val changes = p.getJSONArray("changes")
        AlertDialog(onDismissRequest = { preview = null; staged = null }, title = { Text("确认配置变更") },
            text = { LazyColumn { item { Text("来源：当前本地配置 + 字段草稿\n" + p.getString("impact")) }
                items(changes.length()) { i -> val c = changes.getJSONObject(i); Text("${c.getString("label")}：${c.getString("before")} → ${c.getString("after")}") } } },
            confirmButton = { TextButton(onClick = { val action = staged; preview = null; staged = null; if (action != null) request(action) }, enabled = enabled && !busy && p.optBoolean("valid",true)) { Text("确认保存") } },
            dismissButton = { TextButton(onClick = { preview = null; staged = null }) { Text("取消") } })
    }
    if(reloading) AlertDialog(onDismissRequest={reloading=false},title={Text("读取文件将替换表单草稿")},text={Text("磁盘草稿保留；只读核对不会替换表单。")},confirmButton={TextButton(onClick={reloading=false;request(JSONObject().put("type","inspect"))}){Text("重新读取")}},dismissButton={TextButton(onClick={reloading=false}){Text("取消")}})
    pendingDraft?.let { draft ->
        AlertDialog(onDismissRequest={pendingDraft=null},title={Text("发现进程退出前的私有草稿")},
            text={Text(if(draft.optBoolean("stale")) "文件版本已改变。草稿仍保留，不能自动套用；请先核对已保存配置。" else "草稿不会自动提交或连接。是否恢复到表单继续编辑？")},
            confirmButton={TextButton(onClick={ val overlay=draft.getJSONObject("values");overlay.keys().forEach { key-> if(values.containsKey(key)) values[key]=overlay.getString(key) };pendingDraft=null;status="已恢复草稿，尚未提交" },enabled=!draft.optBoolean("stale")){Text("恢复到表单")}},
            dismissButton={TextButton(onClick={pendingDraft=null}){Text("暂不恢复")}})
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

/** Activity state plus core-owned, bounded private draft recovery; certificates remain memory-only. */
internal class NetworkEditorState : ViewModel() {
    val visible = mutableStateOf(false)
    val profile = mutableStateOf<JSONObject?>(null)
    val busy = mutableStateOf(false)
    val status = mutableStateOf("")
    val draftStatus=mutableStateOf("")
    val pendingDraft=mutableStateOf<JSONObject?>(null)
    val errorField=mutableStateOf<String?>(null)
    val node = mutableStateOf("")
    val certificate = mutableStateOf<ByteArray?>(null)
    val removing = mutableStateOf("")
    val removeSections = mutableStateOf<List<String>>(emptyList())
    val values = mutableStateMapOf<String, String>()
    val staged = mutableStateOf<JSONObject?>(null)
    val preview = mutableStateOf<JSONObject?>(null)
}

package org.passgo.app

import android.Manifest
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import androidx.lifecycle.viewmodel.compose.viewModel
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import kotlinx.coroutines.*
import org.json.JSONObject

@Composable
internal fun ProfileImport(store: ProfileStore, enabled: Boolean) {
    val context=LocalContext.current.applicationContext; val session = viewModel<ImportEditorState>(); val scope=session.viewModelScope
    var busy by session.busy; var status by session.status
    var data by session.data; var preview by session.preview
    var url by session.url; var urlDialog by session.urlDialog; var camera by session.camera
    var history by session.history
    var restoring by session.restoring
    LaunchedEffect(store.profile.absolutePath) {
        val before=url
        try {
            val fields=ProfileApi.request(store,JSONObject().put("type","inspect")).getJSONObject("profile").getJSONArray("fields")
            val source=(0 until fields.length()).map {fields.getJSONObject(it)}.firstOrNull {it.optString("key")=="profile_source.url"}?.optString("value").orEmpty()
            if(url==before && before.isBlank())url=source
        } catch(_:Exception) { }
    }
    val backup=rememberLauncherForActivityResult(ActivityResultContracts.CreateDocument("application/yaml")) { uri ->
        val bytes=session.backup.value
        session.backup.value=null
        if(uri==null || bytes==null) { busy=false }
        else scope.launch {
            try {
                withContext(Dispatchers.IO) {
                    requireNotNull(context.contentResolver.openOutputStream(uri,"wt")) { "无法创建备份文件" }.use { it.write(bytes) }
                }
                status="配置备份已导出；恢复时使用导入预览，配置内认证信息已保留；外部文件依赖请另行核对。"
            } catch(e:Exception) { status="备份未完成：${e.message ?: "写入失败"}" }
            finally { busy=false }
        }
    }
    fun prepare(read: suspend () -> ByteArray) {
        if(busy || !enabled) return
        busy=true
        scope.launch {
            try { val bytes=read(); val p=ProfileApi.importProfile(store,bytes); data=bytes; preview=p }
            catch(e:Exception){status="未导入：${e.message ?: "配置读取失败"}"}
            finally{busy=false}
        }
    }
    val file=rememberLauncherForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
        if(uri!=null) prepare { withContext(Dispatchers.IO) { context.contentResolver.openInputStream(uri)!!.use { it.readLimited(1048576) } } }
    }
    val image=rememberLauncherForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
        if(uri!=null && enabled && !busy) { busy=true; scope.launch {
            try { url=withContext(Dispatchers.IO) { context.contentResolver.openInputStream(uri)!!.use { imageQr(it.readLimited(8388608)) } }; urlDialog=true }
            catch(e:Exception){status=e.message ?: "二维码识别失败"} finally{busy=false}
        } }
    }
    val permission=rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
        if(granted && enabled) camera=true else status="未获得摄像头权限；可使用图片或粘贴 URL。"
    }
    Column {
        OutlinedButton(onClick={busy=true;scope.launch {
            try {
                val exported=ProfileApi.request(store,JSONObject().put("type","backup")).getJSONObject("explanation")
                session.backup.value=exported.getString("text").toByteArray(Charsets.UTF_8)
                status=exported.getString("note")
                backup.launch("passgo-backup.yaml")
            } catch(e:Exception) { session.backup.value=null;busy=false;status=e.message ?: "备份读取失败" }
        }},enabled=!busy){Text("导出私密配置备份")}
        Text("备份可能含节点认证信息、订阅地址和本机路径，请私下保存。独立凭据库和外部文件不随配置导出。恢复使用下方导入预览。")
        OutlinedButton(onClick={busy=true;scope.launch {try{history=ProfileApi.request(store,JSONObject().put("type","history")).getJSONArray("explanation")}catch(e:Exception){status=e.message ?: "历史读取失败"}finally{busy=false}}},enabled=enabled && !busy){Text("配置历史与恢复（最多 8 份）")}
        history?.let { entries -> for(i in 0 until entries.length()) {
            val id=entries.getJSONObject(i).getString("revision")
            TextButton(onClick={busy=true;scope.launch {try{val p=ProfileApi.request(store,JSONObject().put("type","restore").put("revision",id)).getJSONObject("explanation");restoring=p.put("history_revision",id)}catch(e:Exception){status=e.message ?: "恢复预览失败"}finally{busy=false}}},enabled=enabled && !busy){Text("预览历史 "+id.take(12))}
        } }
        Button(onClick={file.launch(arrayOf("*/*"))},enabled=enabled && !busy){Text("导入 YAML / TOML 配置")}
        OutlinedButton(onClick={urlDialog=true},enabled=enabled && !busy){Text("订阅管理 / 更新配置")}
        OutlinedButton(onClick={
            val before=url;busy=true;scope.launch {
                try {
                    val fields=ProfileApi.request(store,JSONObject().put("type","inspect")).getJSONObject("profile").getJSONArray("fields")
                    val source=(0 until fields.length()).map { fields.getJSONObject(it) }.firstOrNull { it.optString("key")=="profile_source.url" }?.optString("value").orEmpty()
                    if(url!=before)status="在线地址草稿已改变，保留新输入。"
                    else if(source.isBlank())status="尚未保存完整配置在线来源；可从 HTTPS URL 导入。"
                    else {url=source;urlDialog=true}
                } catch(e:Exception){status=e.message ?: "读取在线来源失败"} finally {busy=false}
            }
        },enabled=enabled && !busy){Text("从已保存在线来源更新")}
        Row {
            TextButton(onClick={permission.launch(Manifest.permission.CAMERA)},enabled=enabled && !busy){Text("摄像头扫码")}
            TextButton(onClick={image.launch(arrayOf("image/*"))},enabled=enabled && !busy){Text("二维码图片")}
        }
        if(busy) LinearProgressIndicator(Modifier.fillMaxWidth())
        if(status.isNotEmpty()) Text(status)
    }
    restoring?.let { p -> AlertDialog(onDismissRequest={if(!busy)restoring=null},title={Text("确认恢复历史配置")},text={Text("恢复仍校验文件版本与所有权。配置内认证信息会恢复，独立凭据库保持当前内容。\n"+p.getJSONObject("impact").getString("note"))},confirmButton={TextButton(onClick={busy=true;scope.launch {try{ProfileApi.request(store,JSONObject().put("type","restore").put("revision",p.getString("history_revision")).put("expected_revision",p.getString("revision")));restoring=null;history=null;status="历史配置已恢复，下次连接生效"}catch(e:Exception){status=e.message ?: "恢复失败"}finally{busy=false}}},enabled=enabled && !busy && p.optBoolean("valid",true)){Text("恢复")}},dismissButton={TextButton(onClick={restoring=null}){Text("取消")}}) }
    if(camera && enabled) QrScanner(onResult={url=it;camera=false;urlDialog=true},onClose={camera=false})
    if(urlDialog) AlertDialog(onDismissRequest={urlDialog=false},title={Text("确认下载来源")},text={Column {
        Text("使用系统网络下载完整 PassGo YAML / TOML，最多 1 MiB、15 秒；不跟随跳转。下载后先预览，确认保存时记住此在线来源，不会自动连接或自动替换运行配置。地址可能包含令牌，请勿分享。")
        OutlinedTextField(url, { if (it.toByteArray().size <= 4096) url = it }, label = { Text("HTTPS URL") },
            singleLine = true, keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Password),
            visualTransformation = PasswordVisualTransformation())
    }},confirmButton={TextButton(onClick={val source=url.trim();urlDialog=false;prepare { withContext(Dispatchers.IO){ Native.fetchProfile(source.toByteArray()) } }},enabled=enabled && !busy && url.isNotBlank()){Text("下载并预览")}},dismissButton={TextButton(onClick={urlDialog=false}){Text("取消")}})
    preview?.let { p -> AlertDialog(onDismissRequest={if(!busy){preview=null;data=null}},title={Text("确认替换完整配置")},text={Text(
        "节点 ${p.getJSONArray("nodes").length()} · 路由规则 ${p.getInt("rules")} · DNS 规则 ${p.getInt("dns_rules")}\nDNS ${p.getBoolean("dns")} · TUN ${p.getBoolean("tun")}\nSHA-256：${p.getString("candidate_sha256")}\n\n旧配置会被替换。${p.getJSONObject("impact").getString("note")}。完整订阅可包含认证信息；外部 CA 文件请另行核对，保存后启动生效。"
    )},confirmButton={TextButton(onClick={
        val bytes=data ?: return@TextButton; busy=true
        scope.launch {try{ProfileApi.importProfile(store,bytes,p);preview=null;data=null;status="配置已保存；下次连接使用。"}catch(e:Exception){status="未替换：${e.message}"}finally{busy=false}}
    },enabled=enabled && !busy && p.optBoolean("valid",true)){Text("确认替换")}},dismissButton={TextButton(onClick={preview=null;data=null},enabled=!busy){Text("取消")}}) }
}

/** Bounded in-memory drafts survive Activity recreation; nothing is written to SavedState or disk. */
internal class ImportEditorState : ViewModel() {
    val backup = mutableStateOf<ByteArray?>(null)
    val history = mutableStateOf<org.json.JSONArray?>(null)
    val restoring = mutableStateOf<JSONObject?>(null)
    val busy = mutableStateOf(false)
    val status = mutableStateOf("")
    val data = mutableStateOf<ByteArray?>(null)
    val preview = mutableStateOf<JSONObject?>(null)
    val url = mutableStateOf("")
    val urlDialog = mutableStateOf(false)
    val camera = mutableStateOf(false)
}

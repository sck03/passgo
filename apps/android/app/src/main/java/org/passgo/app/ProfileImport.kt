package org.passgo.app

import android.Manifest
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import kotlinx.coroutines.*
import org.json.JSONObject

@Composable
internal fun ProfileImport(store: ProfileStore, enabled: Boolean) {
    val context=LocalContext.current; val scope=rememberCoroutineScope()
    var busy by remember { mutableStateOf(false) }; var status by remember { mutableStateOf("") }
    var data by remember { mutableStateOf<ByteArray?>(null) }; var preview by remember { mutableStateOf<JSONObject?>(null) }
    var url by remember { mutableStateOf("") }; var urlDialog by remember { mutableStateOf(false) }; var camera by remember { mutableStateOf(false) }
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
        Button(onClick={file.launch(arrayOf("*/*"))},enabled=enabled && !busy){Text("导入 TOML 配置")}
        OutlinedButton(onClick={urlDialog=true},enabled=enabled && !busy){Text("从 HTTPS URL 导入")}
        Row {
            TextButton(onClick={permission.launch(Manifest.permission.CAMERA)},enabled=enabled && !busy){Text("摄像头扫码")}
            TextButton(onClick={image.launch(arrayOf("image/*"))},enabled=enabled && !busy){Text("二维码图片")}
        }
        if(busy) LinearProgressIndicator(Modifier.fillMaxWidth())
        if(status.isNotEmpty()) Text(status)
    }
    if(camera && enabled) QrScanner(onResult={url=it;camera=false;urlDialog=true},onClose={camera=false})
    if(urlDialog) AlertDialog(onDismissRequest={urlDialog=false},title={Text("确认下载来源")},text={Column {
        Text("使用系统网络下载完整 PassGo TOML，最多 1 MiB、15 秒；不跟随跳转。下载后先预览，不会自动连接。订阅地址可能包含令牌，请勿分享。")
        OutlinedTextField(url,{if(it.toByteArray().size<=4096)url=it},label={Text("HTTPS URL")},maxLines=4)
    }},confirmButton={TextButton(onClick={urlDialog=false;prepare { withContext(Dispatchers.IO){ Native.fetchProfile(url.trim().toByteArray()) } }},enabled=enabled && !busy){Text("下载并预览")}},dismissButton={TextButton(onClick={urlDialog=false}){Text("取消")}})
    preview?.let { p -> AlertDialog(onDismissRequest={if(!busy){preview=null;data=null}},title={Text("确认替换完整配置")},text={Text(
        "节点 ${p.getJSONArray("nodes").length()} · 路由规则 ${p.getInt("rules")} · DNS 规则 ${p.getInt("dns_rules")}\nDNS ${p.getBoolean("dns")} · TUN ${p.getBoolean("tun")}\nSHA-256：${p.getString("candidate_sha256")}\n\n旧配置会被替换。凭据和 CA 文件需单独准备；确认成功也不表示已连接。"
    )},confirmButton={TextButton(onClick={
        val bytes=data ?: return@TextButton; busy=true
        scope.launch {try{ProfileApi.importProfile(store,bytes,p);preview=null;data=null;status="配置已保存；下次连接使用。"}catch(e:Exception){status="未替换：${e.message}"}finally{busy=false}}
    },enabled=enabled && !busy){Text("确认替换")}},dismissButton={TextButton(onClick={preview=null;data=null},enabled=!busy){Text("取消")}}) }
}

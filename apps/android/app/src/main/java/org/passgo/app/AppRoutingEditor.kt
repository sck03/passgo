package org.passgo.app

import android.content.Intent
import androidx.compose.foundation.layout.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.*
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.*
import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import androidx.lifecycle.viewmodel.compose.viewModel

@Composable internal fun AppRoutingEditor(enabled: Boolean) {
    val context = LocalContext.current
    val store = remember { AppRoutingStore(context.applicationContext) }
    val session = viewModel<AppRoutingState>(); val scope = session.viewModelScope
    var expanded by session.expanded
    var mode by session.mode
    var selected by session.selected
    var applications by session.applications
    var search by session.search
    var manual by session.manual
    var notice by session.notice
    var loaded by session.loaded
    var busy by session.busy
    LaunchedEffect(expanded) {
        if (!expanded || loaded) return@LaunchedEffect
        try {
            val result = withContext(Dispatchers.IO) {
                val value = store.load()
                @Suppress("DEPRECATION")
                val apps = context.packageManager.queryIntentActivities(Intent(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_LAUNCHER), 0)
                    .asSequence().filter { it.activityInfo.applicationInfo.uid != context.applicationInfo.uid }
                    .map { it.activityInfo.packageName to it.loadLabel(context.packageManager).toString().take(128) }
                    .distinctBy { it.first }.take(1024).sortedBy { it.second }.toList()
                value to apps
            }
            mode = result.first.mode; selected = result.first.packages; applications = result.second; loaded = true
        } catch (e: CancellationException) { throw e }
        catch (_: Exception) { notice = "读取失败，应用接管设置未改变" }
    }
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        OutlinedButton(onClick = { expanded = !expanded }) { Text("应用接管范围") }
        if (expanded) {
            Text("决定哪些应用进入系统 VPN；核心内的应用/进程分流身份仍未采集。PassGo 自身始终排除。保存后下次连接生效。", modifier = Modifier.semantics { heading() })
            listOf("all" to "接管全部应用", "include" to "仅接管所选应用", "exclude" to "排除所选应用").forEach { (key, label) ->
                Row { RadioButton(selected = mode == key, onClick = { mode = key }, enabled = enabled && loaded && !busy, modifier = Modifier.semantics { contentDescription = label }); Text(label) }
            }
            Text("已选 ${selected.size}/128；列表仅显示系统允许查询的启动应用。卸载或不可查询的所选应用会阻止启动，请移除后重试。")
            OutlinedTextField(search, { search = it.take(128) }, label = { Text("搜索名称或包名") }, modifier = Modifier.fillMaxWidth())
            val filtered = remember(applications, search) { applications.filter { it.first.contains(search, true) || it.second.contains(search, true) } }
            filtered.take(24).forEach { (name, label) ->
                Row {
                    Checkbox(checked = name in selected, onCheckedChange = { checked -> if (!checked) selected = selected - name else if (selected.size < 128) selected = selected + name }, enabled = enabled && !busy && mode != "all", modifier = Modifier.semantics { contentDescription = "$label $name" })
                    Text("$label\n$name", style = MaterialTheme.typography.bodySmall)
                }
            }
            if (filtered.size > 24) Text("还有 ${filtered.size - 24} 项，请缩小搜索范围。")
            OutlinedTextField(manual, { manual = it.take(255) }, label = { Text("手动添加包名") }, enabled = enabled && !busy && mode != "all")
            TextButton(onClick = {
                runCatching { AppRouting(mode, selected + manual.trim()).validate(context.packageName) }
                    .onSuccess { selected = it.packages; manual = "" }.onFailure { notice = it.message ?: "包名无效" }
            }, enabled = enabled && loaded && !busy && mode != "all" && manual.isNotBlank()) { Text("加入所选") }
            selected.sorted().filter { name -> applications.none { it.first == name } }.forEach { name ->
                TextButton(onClick = { selected = selected - name }, enabled = enabled && !busy) { Text("移除不可见应用：$name") }
            }
            Button(onClick = {
                busy = true
                val candidate = AppRouting(mode, selected)
                scope.launch {
                    try { withContext(Dispatchers.IO) { store.save(candidate) }; notice = "应用范围已保存，下次连接生效" }
                    catch (e: CancellationException) { throw e }
                    catch (_: Exception) { notice = "保存未确认；请检查应用是否已安装、可查询，并先断开 VPN" }
                    finally { busy = false }
                }
            }, enabled = enabled && loaded && !busy && (mode != "include" || selected.isNotEmpty())) { Text("保存应用范围") }
            TextButton(onClick = {
                busy = true
                val candidate = AppRouting(mode, selected)
                scope.launch {
                    try {
                        val saved = withContext(Dispatchers.IO) { store.load() }
                        notice = if (saved == candidate) "只读核对：文件与当前草稿一致；下次连接生效，系统接管另行确认"
                            else "只读核对：文件与草稿不同；草稿和焦点保留，勿重复提交"
                    } catch (e: CancellationException) { throw e }
                    catch (_: Exception) { notice = "只读核对失败；草稿与已确认状态保留" }
                    finally { busy = false }
                }
            }, enabled = loaded && !busy) { Text("只读核对应用范围") }
            Text(notice, modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite })
        }
    }
}

internal class AppRoutingState : ViewModel() {
    val expanded = mutableStateOf(false)
    val mode = mutableStateOf("all")
    val selected = mutableStateOf(setOf<String>())
    val applications = mutableStateOf(listOf<Pair<String, String>>())
    val search = mutableStateOf("")
    val manual = mutableStateOf("")
    val notice = mutableStateOf("")
    val loaded = mutableStateOf(false)
    val busy = mutableStateOf(false)
}

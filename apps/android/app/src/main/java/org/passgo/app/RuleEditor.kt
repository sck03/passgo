package org.passgo.app

import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import androidx.lifecycle.viewmodel.compose.viewModel
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import kotlinx.coroutines.launch
import org.json.JSONArray
import org.json.JSONObject

@Composable
internal fun RuleEditor(store: ProfileStore, enabled: Boolean) {
    val session = viewModel<RuleEditorState>(); val scope=session.viewModelScope
    var visible by session.visible; var busy by session.busy
    var kind by session.kind; var status by session.status
    var page by session.page; var draft by session.draft
    var discard by session.discard; var deletion by session.deletion
    var host by session.host; var previewType by session.previewType
    var port by session.port
    val dns = previewType == "A" || previewType == "AAAA"
    val targetPort = if (dns) 53 else port.toIntOrNull()?.takeIf { it in 1..65535 }
    var explanation by remember(host, port, previewType, page) { mutableStateOf<JSONObject?>(null) }
    val values = session.values
    val undo = session.undo; val redo = session.redo
    var recovery by remember { mutableStateOf<JSONObject?>(null) }
    val writer = session.writer
    fun persist() {
        val current = draft ?: return
        writer.schedule(scope, store) {
            val rule = JSONObject().put("kind", current.getString("kind"))
                .put("index", current.opt("index") ?: JSONObject.NULL)
                .put("document", current.getJSONObject("document"))
                .put("selection", current.getJSONArray("selection"))
            JSONObject().put("type", "save_rule_draft").put("revision", current.getString("revision"))
                .put("rule", rule).put("values", JSONObject(values.toMap()))
        }
    }
    fun change(key: String, value: String) {
        values[key] = value
        persist()
    }
    fun adopt(d: JSONObject) {
        draft=d; values.clear(); val fields=d.getJSONArray("fields")
        for(i in 0 until fields.length()) {val f=fields.getJSONObject(i);values[f.getString("key")]=f.getString("value")}
    }
    fun work(block: suspend () -> Unit) {
        if(busy || !enabled) return
        busy=true; scope.launch { try {block()} catch(e:Exception){status="配置操作：${e.message ?: "结果未知待核对"}。草稿保留。"} finally{busy=false} }
    }
    suspend fun load(offset: Int=0) {
        page=ProfileApi.request(store,JSONObject().put("type","rules").put("kind",kind).put("offset",offset)).getJSONObject("rules")
        draft=null;undo.clear();redo.clear();status="按显示顺序匹配；保存后下次连接使用。"
    }
    suspend fun transform(edit: JSONObject?=null, selection: JSONArray?=null): JSONObject {
        val original=draft ?: error("请选择规则")
        var d=original
        suspend fun present(e:JSONObject?,s:JSONArray):JSONObject {
            return ProfileApi.request(store,JSONObject().put("type","draft").put("kind",kind)
                .put("revision",original.getString("revision")).put("index",original.opt("index") ?: JSONObject.NULL)
                .put("document",d.getJSONObject("document")).put("selection",s).put("edit",e ?: JSONObject.NULL)).getJSONObject("rule")
        }
        val changed=JSONObject(); val fields=original.getJSONArray("fields")
        for(i in 0 until fields.length()){val f=fields.getJSONObject(i);val key=f.getString("key"); if(values[key]!=f.getString("value"))changed.put(key,values[key] ?: "")}
        if(changed.length()>0)d=present(JSONObject().put("type","fields").put("values",changed),d.getJSONArray("selection"))
        if(edit!=null || selection!=null)d=present(edit,selection ?: d.getJSONArray("selection"))
        if(d.getJSONObject("document").toString()!=original.getJSONObject("document").toString()){
            if(undo.size==16)undo.removeAt(0);undo.add(original.toString());redo.clear()
        }
        adopt(d); return d
    }
    fun mutate(edit: JSONObject?=null, selection: JSONArray?=null)=work {transform(edit,selection);persist();status="草稿已更新，尚未保存。"}
    OutlinedButton(onClick={visible=true;work{load()}},enabled=enabled){Text("路由 / DNS 嵌套规则")}
    if(visible) Dialog(onDismissRequest={if(!busy){if(draft!=null)discard=true else visible=false}},properties=DialogProperties(usePlatformDefaultWidth=false)) {
        Surface(Modifier.fillMaxSize().safeDrawingPadding().imePadding()) {
        Box(contentAlignment = androidx.compose.ui.Alignment.TopCenter) {
        Column(Modifier.widthIn(max = 760.dp).fillMaxHeight().padding(horizontal = 16.dp)) {
            if (busy) LinearProgressIndicator(Modifier.fillMaxWidth())
            LazyColumn(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            item {
            Text(status)
            if(writer.status.isNotEmpty()) Text(writer.status)
            Row(Modifier.horizontalScroll(rememberScrollState())) {
                TextButton(onClick={work{recovery=ProfileApi.request(store,JSONObject().put("type","read_rule_draft")).optJSONObject("explanation");if(recovery?.optString("state")!="available"){recovery=null;status="没有有效磁盘草稿（最多 24 小时）"}}},enabled=!busy && draft==null){Text("恢复磁盘草稿")}
                TextButton(onClick={work{writer.clear(store,"磁盘草稿已丢弃")}},enabled=!busy && draft==null){Text("丢弃磁盘草稿")}
                TextButton(onClick={work{val revision=draft?.optString("revision") ?: page?.optString("revision") ?: "absent";status=ProfileApi.request(store,JSONObject().put("type","verify").put("revision",revision)).getJSONObject("explanation").getString("note")}},enabled=!busy){Text("只读核对")}
            }
            }
                if(draft==null){
                    item {Row {listOf("route" to "路由","dns" to "DNS").forEach { (value,label) ->
                        FilterChip(selected=kind==value,onClick={kind=value;work{load()}},label={Text(label)},enabled=!busy && enabled)
                    }}}
                    item {Button(onClick={work{adopt(ProfileApi.request(store,JSONObject().put("type","rule").put("kind",kind).put("index",JSONObject.NULL)).getJSONObject("rule"))}},enabled=!busy && enabled){Text("新建规则")}}
                    val entries=page?.getJSONArray("items")
                    items(entries?.length() ?: 0){i->val item=entries!!.getJSONObject(i);val index=item.getInt("index")
                        OutlinedButton(onClick={work{adopt(ProfileApi.request(store,JSONObject().put("type","rule").put("kind",kind).put("index",index)).getJSONObject("rule"))}},enabled=!busy && enabled){Text("${index+1}. ${item.getString("name")}")}
                        Row {listOf(-1 to "上移",1 to "下移").forEach{(delta,label)->TextButton(onClick={work{
                            ProfileApi.request(store,JSONObject().put("type","move_rule").put("kind",kind).put("revision",page!!.getString("revision")).put("from",index).put("to",index+delta));load(page!!.getInt("offset"))
                        }},enabled=!busy && enabled && index+delta in 0 until (page?.getInt("total") ?: 0)){Text("$label ${index+1}")}}
                            TextButton(onClick={deletion=index},enabled=!busy && enabled){Text("删除 ${index+1}")}
                        }
                    }
                    item {Row(Modifier.horizontalScroll(rememberScrollState())) {TextButton(onClick={work{load((page!!.getInt("offset")-32).coerceAtLeast(0))}},enabled=!busy && page!=null && page!!.getInt("offset")>0){Text("上一页")}
                        Text("${if((page?.optInt("total") ?: 0)>0)(page?.optInt("offset") ?: 0)+1 else 0}–${(page?.optInt("offset") ?: 0)+(page?.optJSONArray("items")?.length() ?: 0)} / ${page?.optInt("total") ?: 0} 条；其余见分页")
                        TextButton(onClick={work{load(page!!.getInt("offset")+32)}},enabled=!busy && page!=null && page!!.getInt("offset")+32<page!!.getInt("total")){Text("下一页")}}}
                } else {
                    item {Text("选择条件后编辑字段。同字段 OR，不同字段 AND；未知值取反仍未知。最多 8 层、128 条件。")}
                    val d=draft!!; val rows=d.getJSONArray("rows")
                    items(rows.length()){i->val row=rows.getJSONObject(i);val path=row.getJSONArray("path")
                        TextButton(onClick={mutate(selection=path)},enabled=!busy && enabled,modifier=Modifier.padding(start=(row.getInt("depth")*12).dp)){
                            Text((if(path.toString()==d.getJSONArray("selection").toString())"● " else "○ ")+row.getString("label"))
                        }
                    }
                    val fields=d.getJSONArray("fields")
                    items(fields.length()){i->val f=fields.getJSONObject(i);val key=f.getString("key")
                        if(f.getBoolean("boolean")) Row(Modifier.fillMaxWidth(),horizontalArrangement=Arrangement.SpaceBetween){Text(f.getString("label"),Modifier.weight(1f));Switch(values[key]=="true",{change(key,it.toString())},enabled=!busy && enabled)}
                        else OutlinedTextField(values[key] ?: "",{if(it.toByteArray().size<=8192)change(key,it)},label={Text(f.getString("label"))},enabled=!busy && enabled,modifier=Modifier.fillMaxWidth(),singleLine=f.optString("input") !in listOf("lines","numbers"),maxLines=5)
                        if(f.optString("hint").isNotEmpty()) Text(f.getString("hint"),style=MaterialTheme.typography.bodySmall)
                    }
                    item {TextButton(onClick={mutate()},enabled=!busy && enabled){Text("写入字段草稿")}}
                    item {Row(Modifier.horizontalScroll(rememberScrollState())) {listOf("all" to "AND","any" to "OR","not" to "NOT").forEach{(branch,label)->TextButton(onClick={mutate(JSONObject().put("type","add").put("branch",branch))},enabled=!busy && enabled){Text("添加 $label")}}}}
                    item {Row(Modifier.horizontalScroll(rememberScrollState())) {listOf("all" to "AND","any" to "OR","not" to "NOT").forEach{(branch,label)->TextButton(onClick={mutate(JSONObject().put("type","wrap").put("branch",branch))},enabled=!busy && enabled){Text("包裹 $label")}}}}
                    item {Row(Modifier.horizontalScroll(rememberScrollState())) {listOf("copy" to "复制条件","remove" to "删除条件").forEach{(type,label)->TextButton(onClick={mutate(JSONObject().put("type",type))},enabled=!busy && enabled){Text(label)}}}}
                    item {Row(Modifier.horizontalScroll(rememberScrollState())) {listOf(-1 to "条件上移",1 to "条件下移").forEach{(direction,label)->TextButton(onClick={mutate(JSONObject().put("type","move").put("direction",direction))},enabled=!busy && enabled){Text(label)}}}}
                    item {Row(Modifier.horizontalScroll(rememberScrollState())) {
                        TextButton(onClick={redo.add(d.toString());adopt(JSONObject(undo.removeAt(undo.lastIndex)));persist()},enabled=!busy && undo.isNotEmpty()){Text("撤销")}
                        TextButton(onClick={undo.add(d.toString());adopt(JSONObject(redo.removeAt(redo.lastIndex)));persist()},enabled=!busy && redo.isNotEmpty()){Text("重做")}
                    }}
                }
                item {HorizontalDivider();Text("离线预览已保存配置（不会解析 DNS 或连接）")}
                item { OutlinedTextField(host,{if(it.length<=253)host=it},label={Text("域名或 IP")},enabled=!busy,modifier=Modifier.fillMaxWidth()) }
                item { Choice("匹配类型", previewType, listOf("tcp","udp","A","AAAA"), !busy) { previewType = it } }
                if (!dns) item {
                    OutlinedTextField(port, { if (it.length <= 5 && it.all { c -> c in '0'..'9' }) port = it },
                        label = { Text("端口 1–65535") }, isError = targetPort == null,
                        enabled = !busy, singleLine = true, modifier = Modifier.fillMaxWidth())
                }
                item { TextButton(onClick={ work {
                    explanation = null
                    explanation = ProfileApi.request(store, JSONObject().put("type","explain").put("host",host.trim())
                        .put("port",targetPort).put("network",if(previewType=="udp")"udp" else "tcp")
                        .put("query_type",if(dns)previewType else JSONObject.NULL)).getJSONObject("explanation")
                } },enabled=!busy && enabled && targetPort != null && host.isNotBlank()){Text("解释匹配结果")} }
                explanation?.let { e ->
                    item { Text(e.getString("summary")); Text(e.getString("note")) }
                    item { DiagnosticGroup(if(e.optBoolean("trace_truncated")) "匹配路径（部分）" else "匹配路径") {
                        val rows = e.getJSONArray("trace")
                        (0 until rows.length()).joinToString("\n") { i ->
                            val row = rows.getJSONObject(i)
                            "${row.getString("path")} · ${row.getString("result")}"
                        }
                    } }
                }
            }
            Row(Modifier.horizontalScroll(rememberScrollState())) {
                if(draft!=null) Button(onClick={work{
                    val d=transform(); ProfileApi.request(store,JSONObject().put("type","put_rule").put("kind",kind).put("revision",d.getString("revision")).put("index",d.opt("index") ?: JSONObject.NULL).put("document",d.getJSONObject("document")));try { draft=null;writer.clear(store);load();status="本地规则已保存，核心尚未应用，下次连接生效。" } catch(e:Exception){status="规则保存已确认，后续读取或草稿清理失败；只读核对，勿重复保存：${e.message}"}
                }},enabled=!busy && enabled){Text("保存规则")}
                TextButton(onClick={if(draft!=null)discard=true else visible=false},enabled=!busy){Text(if(draft!=null)"返回列表" else "关闭")}
            }
        } }
        }
    }
    recovery?.let { saved -> AlertDialog(onDismissRequest={recovery=null},title={Text("恢复规则草稿")},text={Text(if(saved.optBoolean("stale")) "文件版本已改变，草稿保留，请先只读核对。" else "恢复不会自动保存或连接；撤销历史不恢复。")},confirmButton={TextButton(onClick={recovery=null;work{val rule=saved.getJSONObject("rule");kind=rule.getString("kind");val restored=ProfileApi.request(store,JSONObject().put("type","draft").put("kind",kind).put("revision",saved.getString("revision")).put("index",rule.opt("index") ?: JSONObject.NULL).put("document",rule.getJSONObject("document")).put("selection",rule.getJSONArray("selection"))).getJSONObject("rule");adopt(restored);writer.recovered();val fields=saved.getJSONObject("values");fields.keys().forEach { if(values.containsKey(it)) values[it]=fields.getString(it) };undo.clear();redo.clear();status="已恢复规则草稿，尚未提交"}},enabled=!saved.optBoolean("stale")){Text("恢复到表单")}},dismissButton={TextButton(onClick={recovery=null}){Text("取消")}}) }
    if(discard) AlertDialog(onDismissRequest={discard=false},title={Text("放弃未保存的草稿？")},confirmButton={TextButton(onClick={discard=false;work{writer.discardChanges(store);load()}}){Text("放弃并返回")}},dismissButton={TextButton(onClick={discard=false}){Text("继续编辑")}})
    deletion?.let { index->AlertDialog(onDismissRequest={deletion=null},title={Text("删除第 ${index+1} 条规则？")},confirmButton={TextButton(onClick={deletion=null;work{ProfileApi.request(store,JSONObject().put("type","remove_rule").put("kind",kind).put("revision",page!!.getString("revision")).put("index",index));load()}}){Text("确认删除")}},dismissButton={TextButton(onClick={deletion=null}){Text("取消")}}) }
}

/** Bounded UI history; core persists only the current inert rule draft, never undo or credentials. */
internal class RuleEditorState : ViewModel() {
    val visible = mutableStateOf(false)
    val busy = mutableStateOf(false)
    val kind = mutableStateOf("route")
    val status = mutableStateOf("")
    val page = mutableStateOf<JSONObject?>(null)
    val writer = DraftWriter(rule = true)
    val draft = mutableStateOf<JSONObject?>(null)
    val discard = mutableStateOf(false)
    val deletion = mutableStateOf<Int?>(null)
    val host = mutableStateOf("example.invalid")
    val port = mutableStateOf("443")
    val previewType = mutableStateOf("tcp")
    val values = mutableStateMapOf<String,String>()
    val undo = mutableStateListOf<String>()
    val redo = mutableStateListOf<String>()
}

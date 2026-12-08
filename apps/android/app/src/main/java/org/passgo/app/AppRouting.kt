package org.passgo.app

import android.content.Context
import android.net.VpnService
import android.util.AtomicFile
import org.json.JSONArray
import org.json.JSONObject
import java.io.File

/** VPN inclusion only; it does not assign application identity to core flows. */
internal data class AppRouting(val mode: String = "all", val packages: Set<String> = emptySet()) {
    fun validate(ownPackage: String): AppRouting {
        require(mode in setOf("all", "include", "exclude")) { "应用接管模式无效" }
        require(packages.size <= 128) { "最多选择 128 个应用" }
        require(packages.all { it.length in 1..255 && it.matches(Regex("[A-Za-z0-9_]+(\\.[A-Za-z0-9_]+)+")) && it != ownPackage }) { "包名无效，或包含 PassGo 自身" }
        require(mode != "include" || packages.isNotEmpty()) { "仅接管所选应用时至少选择一个应用" }
        return this
    }
    fun apply(ownPackage: String, allow: (String) -> Unit, deny: (String) -> Unit) {
        validate(ownPackage)
        if (mode == "include") packages.sorted().forEach(allow)
        else {
            deny(ownPackage)
            if (mode == "exclude") packages.sorted().forEach(deny)
        }
    }
}

internal class AppRoutingStore(private val context: Context) {
    companion object { private val lock = Any() }
    private val file = AtomicFile(File(context.filesDir, "vpn-apps.json"))
    fun load(): AppRouting = synchronized(lock) {
        if (!file.baseFile.exists() && !File(file.baseFile.path + ".bak").exists()) return@synchronized AppRouting()
        val json = file.openRead().use { JSONObject(String(it.readLimited(65536), Charsets.UTF_8)) }
        require(json.getInt("version") == 1) { "应用设置版本不兼容" }
        val names = json.getJSONArray("packages")
        require(names.length() <= 128)
        AppRouting(json.getString("mode"), (0 until names.length()).map { names.getString(it) }.toSet()).validate(context.packageName)
    }
    fun save(value: AppRouting) = synchronized(lock) {
        check(TunnelService.handle == 0L && TunnelService.state.value !in setOf("正在连接", "正在断开")) { "请先断开 VPN" }
        value.validate(context.packageName)
        validateInstalled(value)
        val data = JSONObject().put("version", 1).put("mode", value.mode)
            .put("packages", JSONArray(value.packages.sorted())).toString().toByteArray(Charsets.UTF_8)
        val stream = file.startWrite()
        try { stream.write(data); file.finishWrite(stream) }
        catch (e: Exception) { file.failWrite(stream); throw e }
    }
    private fun validateInstalled(value: AppRouting) {
        if (value.mode == "all") return
        for (name in value.packages) {
            @Suppress("DEPRECATION")
            val info = context.packageManager.getApplicationInfo(name, 0)
            check(info.uid != context.applicationInfo.uid) { "不能接管与 PassGo 共用身份的应用" }
        }
    }
    fun configure(builder: VpnService.Builder) {
        val value = load()
        validateInstalled(value)
        value.apply(context.packageName, { builder.addAllowedApplication(it) }, { builder.addDisallowedApplication(it) })
    }
}

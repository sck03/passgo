package org.passgo.app

import android.content.Intent
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import android.net.VpnService
import androidx.test.core.app.ActivityScenario
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test
import org.junit.runner.RunWith
import java.net.InetSocketAddress
import java.net.ServerSocket
import java.net.Socket

@RunWith(AndroidJUnit4::class)
class TunnelLifecycleTest {
    @Test fun permissionReturnRequiresAStillCurrentGrant() {
        assertFalse(vpnPermissionCurrent(false) { error("cancel must not request authorization") })
        assertFalse(vpnPermissionCurrent(true) { android.content.Intent() })
        assertTrue(vpnPermissionCurrent(true) { null })
    }

    @Test fun controlReplyVersionMismatchFailsClosed() {
        val request = CoreControl.encode(JSONObject().put("type", "snapshot"))
        val reply = JSONObject().put("version", CoreControl.VERSION)
            .put("snapshot", JSONObject.NULL).put("error", "fixture")
        assertTrue(Native.validateControl(request, reply.toString().toByteArray()).isEmpty())
        reply.put("version", CoreControl.VERSION - 1)
        assertFalse(Native.validateControl(request, reply.toString().toByteArray()).isEmpty())
    }

    @Test fun failedStartHasReadableBoundedDiagnosticsWithoutAnEngine() {
        val attempt = Native.lifecycleBegin()
        assertTrue(attempt > 0)
        assertEquals(-1L, Native.start(attempt, "/private-diagnostic-test-path", "private-diagnostic-test-secret".toByteArray()))
        val bytes = Native.lifecycleDiagnostics()
        assertTrue(bytes.size <= 32768)
        val text = bytes.toString(Charsets.UTF_8)
        assertFalse(text.contains("private-diagnostic-test"))
        val data = JSONObject(text)
        assertEquals(1, data.getInt("version"))
        val rows = data.getJSONArray("records")
        assertTrue(rows.length() <= 64)
        assertTrue((0 until rows.length()).any {
            val row = rows.getJSONObject(it)
            row.getLong("attempt") == attempt && row.getString("code") == "CREDENTIALS_FAILED"
        })
    }

    private fun until(label: String, condition: () -> Boolean) {
        val end = System.nanoTime() + 10_000_000_000L
        while (!condition()) {
            check(System.nanoTime() < end) { "lifecycle deadline: $label; handle=" + TunnelService.handle + "; state=" + TunnelService.state.value }
            Thread.sleep(50)
        }
    }
    @Test fun vpnUsesOneCoreAndSurvivesActivityExit() {
        val context = InstrumentationRegistry.getInstrumentation().targetContext
        val store = ProfileStore(context)
        val port = ServerSocket(0).use { it.localPort }
        val profile = """
            listen=["127.0.0.1:$port"]
            [[nodes]]
            name="fixture"
            host="192.0.2.1"
            port=443
            server_name="example.com"
            token_env="TOKEN"
            [dns]
            listen="127.0.0.1:1053"
            direct_resolver="192.0.2.1:53"
            proxy_resolver="192.0.2.1:53"
            [tun]
            name="passgo"
            ipv4="198.19.255.1/30"
            ipv6="fd00:7061:7373::1/126"
            dns_hijack=true
        """.trimIndent()
        val bytes = profile.toByteArray()
        val preview = org.json.JSONObject(Native.importProfile(store.profile.path.toByteArray(), bytes, byteArrayOf(), byteArrayOf()).toString(Charsets.UTF_8))
        val importedProfile = org.json.JSONObject(Native.importProfile(store.profile.path.toByteArray(), bytes, preview.getString("revision").toByteArray(), preview.getString("candidate_sha256").toByteArray()).toString(Charsets.UTF_8))
        assertTrue(importedProfile.isNull("error"))
        fun edit(action: JSONObject): JSONObject {
            val request = JSONObject().put("version", 1).put("action", action)
            return JSONObject(String(Native.profile(store.profile.path.toByteArray(), request.toString().toByteArray())))
        }
        val draft = edit(JSONObject().put("type", "inspect")).getJSONObject("profile")
        assertTrue(draft.toString().contains("token_env"))
        assertFalse(draft.toString().contains("ab".repeat(32)))
        val fields = draft.getJSONArray("fields")
        val values = JSONObject()
        for (i in 0 until fields.length()) { val f = fields.getJSONObject(i); values.put(f.getString("key"), f.getString("value")) }
        values.put("dns.cache_capacity", "32")
        val save = JSONObject().put("type", "save").put("revision", draft.getString("revision")).put("values", values).put("output", JSONObject.NULL)
        assertTrue(edit(save).isNull("error"))
        assertEquals("PROFILE_CONFLICT", edit(save).getString("error"))
        // Public, synthetic localhost trust fixture; no private key is packaged.
        val certificate = InstrumentationRegistry.getInstrumentation().context.assets.open("localhost-test.crt").use { it.readLimited(16384) }
        val trust = JSONObject().put("type", "import_ca").put("node", "fixture")
            .put("revision", edit(JSONObject().put("type", "inspect")).getJSONObject("profile").getString("revision"))
            .put("certificate", certificate.joinToString("") { "%02x".format(it) })
        val imported = edit(trust)
        assertTrue(imported.isNull("error"))
        assertTrue(imported.getJSONObject("profile").getJSONArray("nodes").getJSONObject(0).getBoolean("private_ca"))
        trust.put("revision", imported.getJSONObject("profile").getString("revision")).put("certificate", "00")
        assertFalse(edit(trust).isNull("error"))
        val cleared = edit(JSONObject().put("type", "clear_ca").put("node", "fixture")
            .put("revision", imported.getJSONObject("profile").getString("revision")))
        assertFalse(cleared.getJSONObject("profile").getJSONArray("nodes").getJSONObject(0).getBoolean("private_ca"))
        store.saveSecrets(JSONObject().put("TOKEN", "ab".repeat(32)).toString())
        assertNull("CI emulator must authorize VPN before the test", VpnService.prepare(context))
        val networks = context.getSystemService(ConnectivityManager::class.java)
        fun vpn() = networks.allNetworks.firstOrNull {
            networks.getNetworkCapabilities(it)?.hasTransport(NetworkCapabilities.TRANSPORT_VPN) == true
        }
        fun snapshot() = JSONObject(String(Native.command(TunnelService.handle,
            CoreControl.encode(JSONObject().put("type", "snapshot"))))).getJSONObject("snapshot")
        var first = 0L
        var originalFailure: Throwable? = null
        try {
            ActivityScenario.launch(MainActivity::class.java).use {
                context.startForegroundService(Intent(context, TunnelService::class.java))
                until("first start") { TunnelService.handle > 0 && TunnelService.state.value == "运行中" }
                first = TunnelService.handle
                val current = edit(JSONObject().put("type", "inspect")).getJSONObject("profile")
                assertFalse(edit(save.put("revision", current.getString("revision"))).isNull("error"))
                assertTrue(snapshot().getBoolean("running"))
                until("VPN network exposed") { vpn() != null }
                val link = networks.getLinkProperties(vpn()!!)!!
                assertTrue(link.routes.any { it.isDefaultRoute && it.destination.address is java.net.Inet4Address })
                assertTrue(link.routes.any { it.isDefaultRoute && it.destination.address is java.net.Inet6Address })
                assertEquals(2, link.dnsServers.size)
            }
            assertEquals("Activity exit must not stop the daemon", first, TunnelService.handle)
            Socket().use {
                it.connect(InetSocketAddress("127.0.0.1", port), 2000); it.soTimeout = 2000
                it.getOutputStream().write(byteArrayOf(5, 1, 0))
                assertEquals(5, it.getInputStream().read()); assertEquals(0, it.getInputStream().read())
            }
            assertEquals(0, Native.networkChanged(first))
            context.startService(Intent(context, TunnelService::class.java).setAction("stop"))
            until("first stop releases VPN") { TunnelService.handle == 0L && vpn() == null && TunnelService.state.value == "已断开" }
            val stoppedLog = JSONObject(Native.lifecycleDiagnostics().toString(Charsets.UTF_8)).getJSONArray("records")
            assertEquals("STOPPED", stoppedLog.getJSONObject(stoppedLog.length() - 1).getString("code"))
            // A live VPN may produce packets at any time. Exercise JNI output on
            // an idle, independent core instead of competing with its reader.
            val secrets = store.secrets()
            val isolated = try { Native.start(Native.lifecycleBegin(), store.profile.path, secrets) } finally { secrets.fill(0) }
            assertTrue(isolated > 0)
            try {
                val reused = ByteArray(65536)
                repeat(2) { assertEquals(0, Native.outputBatch(isolated, reused)) }
                assertTrue(Native.outputBatch(isolated, ByteArray(1)) < 0)
            } finally { Native.stop(isolated) }
            context.startForegroundService(Intent(context, TunnelService::class.java))
            until("restart") { TunnelService.handle > 0 && TunnelService.state.value == "运行中" }
            assertNotEquals(first, TunnelService.handle)
            assertTrue(snapshot().getBoolean("running"))
            for (attempt in 0 until 3) {
                context.startService(Intent(context, TunnelService::class.java).setAction("stop"))
                until("churn stop $attempt") { TunnelService.handle == 0L && vpn() == null && TunnelService.state.value == "已断开" }
                context.startForegroundService(Intent(context, TunnelService::class.java))
                until("cancel start entered $attempt") { TunnelService.state.value != "已断开" }
                context.startService(Intent(context, TunnelService::class.java).setAction("stop"))
                until("cancel start $attempt") { TunnelService.handle == 0L && vpn() == null && TunnelService.state.value == "已断开" }
                context.startForegroundService(Intent(context, TunnelService::class.java))
                until("churn restart $attempt") { TunnelService.handle > 0 && TunnelService.state.value == "运行中" }
                assertTrue(snapshot().getBoolean("running"))
            }
        } catch (error: Throwable) { originalFailure = error; throw error }
        finally {
            context.startService(Intent(context, TunnelService::class.java).setAction("stop"))
            try { until("final stop releases VPN") { TunnelService.handle == 0L && vpn() == null } }
            catch (error: Throwable) { if (originalFailure != null) originalFailure.addSuppressed(error) else throw error }
            store.profile.delete()
        }
    }
}

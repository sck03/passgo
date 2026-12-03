package org.passgo.app

import android.app.*
import android.content.Intent
import android.net.*
import android.os.*
import android.system.ErrnoException
import android.system.Os
import android.system.OsConstants
import android.system.StructPollfd
import kotlinx.coroutines.flow.MutableStateFlow
import java.util.concurrent.Executors
import org.json.JSONObject

class TunnelService : VpnService() {
    companion object {
        @Volatile var handle = 0L; private set
        val state = MutableStateFlow("已断开")
        // A replacement Service must wait for the previous core's stop to finish.
        private val lifecycle = Executors.newSingleThreadExecutor()
    }
    private var tunnel: ParcelFileDescriptor? = null
    private var ownedHandle = 0L
    @Volatile private var lastStartId = 0
    private var packets = Executors.newFixedThreadPool(2)
    private val main = Handler(Looper.getMainLooper())
    private val changed = Runnable { val h = handle; if (h > 0) lifecycle.execute { Native.networkChanged(h) } }
    private val callback = object : ConnectivityManager.NetworkCallback() {
        override fun onAvailable(network: Network) = notifyChange()
        override fun onLost(network: Network) = notifyChange()
        override fun onLinkPropertiesChanged(network: Network, properties: LinkProperties) = notifyChange()
    }
    private var monitoring = false
    private fun notifyChange() { main.removeCallbacks(changed); main.postDelayed(changed, 300) }
    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        lastStartId = startId
        if (intent?.action == "stop") { stopCore(); return START_NOT_STICKY }
        val notifications = getSystemService(NotificationManager::class.java)
        notifications.createNotificationChannel(NotificationChannel("tunnel", "连接状态", NotificationManager.IMPORTANCE_LOW))
        val pending = PendingIntent.getActivity(this, 0, Intent(this, MainActivity::class.java), PendingIntent.FLAG_IMMUTABLE)
        startForeground(1, Notification.Builder(this, "tunnel").setContentTitle("PassGo").setContentText("连接服务运行中")
            .setSmallIcon(android.R.drawable.stat_sys_upload_done).setContentIntent(pending).build())
        lifecycle.execute {
            if (handle != 0L) return@execute
            state.value = "正在连接"
            if (packets.isShutdown) packets = Executors.newFixedThreadPool(2)
            var id = 0L
            try {
                val store = ProfileStore(this)
                val secrets = store.secrets()
                try { id = Native.start(store.profile.absolutePath, secrets) } finally { secrets.fill(0) }
                check(id > 0)
                val settings = JSONObject(String(Native.settings(id)))
                val builder = Builder().setSession("PassGo").setMtu(settings.getInt("mtu"))
                    .addAddress(settings.getString("ipv4"), settings.getInt("ipv4_prefix"))
                    .addAddress(settings.getString("ipv6"), settings.getInt("ipv6_prefix"))
                    .addRoute("0.0.0.0", 0).addRoute("::", 0)
                    .addDnsServer(settings.getString("dns4")).addDnsServer(settings.getString("dns6"))
                    .setBlocking(false)
                // Exclude the service UID before establishing the tunnel. This covers
                // core TCP, QUIC, direct DNS, bootstrap and rule-update sockets alike.
                builder.addDisallowedApplication(packageName)
                tunnel = builder.establish() ?: error("VPN permission revoked")
                handle = id
                ownedHandle = id
                getSystemService(ConnectivityManager::class.java).registerNetworkCallback(
                    NetworkRequest.Builder().addCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
                        .addCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN).build(), callback)
                monitoring = true
                val descriptor = tunnel!!.fileDescriptor
                val inputPoll = arrayOf(StructPollfd().apply { fd = descriptor; events = OsConstants.POLLIN.toShort() })
                val outputPoll = arrayOf(StructPollfd().apply { fd = descriptor; events = OsConstants.POLLOUT.toShort() })
                fun retry(error: ErrnoException) = error.errno == OsConstants.EAGAIN || error.errno == OsConstants.EINTR
                val mtu = settings.getInt("mtu")
                packets.execute {
                    try { val data = ByteArray(mtu + 1); while (handle == id) {
                        if (Os.poll(inputPoll, 250) == 0) continue
                        val n = try { Os.read(descriptor, data, 0, data.size) }
                            catch (error: ErrnoException) { if (retry(error)) continue else throw error }
                        if (n <= 0) break
                        if (n <= mtu && Native.input(id, data, n) == -1) break
                    } } catch (_: Exception) {} finally { if (handle == id) stopCore() }
                }
                packets.execute {
                    try { while (handle == id) {
                        val data = Native.output(id)
                        if (data.isEmpty()) continue
                        while (handle == id) {
                            if (Os.poll(outputPoll, 250) == 0) continue
                            try { check(Os.write(descriptor, data, 0, data.size) == data.size); break }
                            catch (error: ErrnoException) { if (!retry(error)) throw error }
                        }
                    } }
                    catch (_: Exception) { if (handle == id) stopCore() }
                }
                state.value = "运行中"
            } catch (_: Exception) {
                handle = 0; ownedHandle = 0; tunnel?.close(); tunnel = null
                if (id > 0) Native.stop(id)
                state.value = "连接失败，请检查配置、凭据和 VPN 授权"
                stopSelf()
            }
        }
        return START_NOT_STICKY
    }
    override fun onRevoke() { state.value = "VPN 授权已撤销"; stopCore() }
    private fun stopCore() {
        val requestStart = lastStartId
        main.removeCallbacks(changed)
        lifecycle.execute {
            if (monitoring) runCatching { getSystemService(ConnectivityManager::class.java).unregisterNetworkCallback(callback) }
            monitoring = false
            val id = ownedHandle; ownedHandle = 0
            if (handle == id) handle = 0
            runCatching { tunnel?.close() }; tunnel = null
            packets.shutdownNow()
            if (id > 0) Native.stop(id)
            if (handle == 0L && (state.value == "运行中" || state.value == "正在连接")) state.value = "已断开"
            main.post { if (lastStartId == requestStart && ownedHandle == 0L) {
                stopForeground(STOP_FOREGROUND_REMOVE); stopSelfResult(requestStart)
            } }
        }
    }
    override fun onDestroy() {
        stopCore()
        super.onDestroy()
    }
}

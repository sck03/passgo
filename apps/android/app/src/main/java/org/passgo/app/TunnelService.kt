package org.passgo.app

import android.app.*
import android.content.Intent
import android.net.*
import android.os.*
import kotlinx.coroutines.flow.MutableStateFlow
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicLong
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicReference
import org.json.JSONObject

class TunnelService : VpnService() {
    companion object {
        @Volatile var handle = 0L; private set
        val state = MutableStateFlow("已断开")
        // A replacement Service must wait for the previous core's stop to finish.
        private val lifecycle = Executors.newSingleThreadExecutor()
        private val maintenance = Executors.newSingleThreadExecutor()
        private val networkChanges = Executors.newSingleThreadExecutor()
        @Volatile private var owner: TunnelService? = null
    }
    private var tunnel: ParcelFileDescriptor? = null
    @Volatile private var ownedHandle = 0L
    @Volatile private var ownedGeneration = 0L
    @Volatile private var ownedAttempt = 0L
    private val generation = AtomicLong()
    private data class Pressure(val handle:Long,val generation:Long,val level:Int)
    private val pendingPressure=AtomicReference<Pressure?>()
    private val pressureQueued=AtomicBoolean()
    private data class NetworkSignal(val handle:Long,val generation:Long)
    private val pendingNetwork=AtomicReference<NetworkSignal?>()
    private val networkQueued=AtomicBoolean()
    @Volatile private var lastStartId = 0
    private var packets = Executors.newFixedThreadPool(2)
    // Only the lifecycle executor updates this, even when a start is cancelled.
    private var releaseNotice: String? = null
    private val main = Handler(Looper.getMainLooper())
    private val changed = Runnable {
        val id=ownedHandle
        if(id>0 && owner===this) {pendingNetwork.set(NetworkSignal(id,ownedGeneration));scheduleNetworkChange()}
    }
    private fun scheduleNetworkChange() {
        if(!networkQueued.compareAndSet(false,true))return
        networkChanges.execute {
            try {
                val signal=pendingNetwork.getAndSet(null)
                if(signal!=null && owner===this && ownedHandle==signal.handle && generation.get()==signal.generation) Native.networkChanged(signal.handle)
            } finally {networkQueued.set(false);if(pendingNetwork.get()!=null)scheduleNetworkChange()}
        }
    }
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
        if (owner === this && (state.value == "正在连接" ||
                (handle != 0L && state.value != "正在断开"))) return START_NOT_STICKY
        owner = this
        val request = generation.incrementAndGet()
        state.value = "正在连接"
        val attempt = Native.lifecycleBegin()
        try {
            val notifications = getSystemService(NotificationManager::class.java)
            notifications.createNotificationChannel(NotificationChannel("tunnel", "连接状态", NotificationManager.IMPORTANCE_LOW))
            val pending = PendingIntent.getActivity(this, 0, Intent(this, MainActivity::class.java), PendingIntent.FLAG_IMMUTABLE)
            startForeground(1, Notification.Builder(this, "tunnel").setContentTitle("PassGo").setContentText("连接服务运行中")
                .setSmallIcon(android.R.drawable.stat_sys_upload_done).setContentIntent(pending).build())
        } catch (error: Exception) {
            LifecycleDiagnostics.record(attempt, LifecycleDiagnostics.VPN_LAUNCH_FAILED, error)
            finishService("连接失败，请在工具的日志中查看具体原因")
            return START_NOT_STICKY
        }
        lifecycle.execute {
            if (generation.get() != request || handle != 0L || owner !== this) {
                LifecycleDiagnostics.record(attempt, LifecycleDiagnostics.START_CANCELLED)
                return@execute
            }
            releaseNotice = null
            if (packets.isShutdown) packets = Executors.newFixedThreadPool(2)
            var id = 0L
            ownedAttempt = attempt
            var failureStage = LifecycleDiagnostics.CREDENTIALS_FAILED
            try {
                val store = ProfileStore(this)
                val secrets = store.secrets()
                failureStage = 0 // The native startup records its own precise stage.
                try { id = Native.start(attempt, store.profile.absolutePath, secrets) } finally { secrets.fill(0) }
                check(id > 0)
                check(generation.get() == request && owner === this)
                failureStage = LifecycleDiagnostics.VPN_SETTINGS_FAILED
                LifecycleDiagnostics.record(attempt, LifecycleDiagnostics.VPN_SETTINGS_READING)
                val settings = JSONObject(String(Native.settings(id)))
                LifecycleDiagnostics.record(attempt, LifecycleDiagnostics.VPN_CONFIGURING)
                val builder = Builder().setSession("PassGo").setMtu(settings.getInt("mtu"))
                    .addAddress(settings.getString("ipv4"), settings.getInt("ipv4_prefix"))
                    .addAddress(settings.getString("ipv6"), settings.getInt("ipv6_prefix"))
                    .addRoute("0.0.0.0", 0).addRoute("::", 0)
                    .addDnsServer(settings.getString("dns4")).addDnsServer(settings.getString("dns6"))
                    .setBlocking(false)
                // Exclude the service UID before establishing the tunnel. This covers
                // core TCP, QUIC, direct DNS, bootstrap and rule-update sockets alike.
                AppRoutingStore(this).configure(builder)
                check(generation.get() == request && owner === this)
                failureStage = LifecycleDiagnostics.VPN_PERMISSION_DENIED
                tunnel = builder.establish() ?: error("VPN permission revoked")
                failureStage = LifecycleDiagnostics.VPN_SETTINGS_FAILED
                check(generation.get() == request && owner === this)
                handle = id
                ownedHandle = id
                ownedGeneration = request
                getSystemService(ConnectivityManager::class.java).registerNetworkCallback(
                    NetworkRequest.Builder().addCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
                        .addCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN).build(), callback)
                monitoring = true
                val descriptor = tunnel!!.fileDescriptor
                val mtu = settings.getInt("mtu")
                packets.execute {
                    try { PacketPump.input(descriptor,id,mtu) {handle==id} }
                    catch (error:Exception) {
                        if (handle==id && generation.get()==request) LifecycleDiagnostics.record(attempt, LifecycleDiagnostics.PACKET_INPUT_FAILED, error)
                    } finally {stopCore(id)}
                }
                packets.execute {
                    try { PacketPump.output(descriptor,id) {handle==id} }
                    catch (error: Exception) {
                        if (handle==id && generation.get()==request) LifecycleDiagnostics.record(attempt, LifecycleDiagnostics.PACKET_OUTPUT_FAILED, error)
                        stopCore(id)
                    }
                }
                LifecycleDiagnostics.record(attempt, LifecycleDiagnostics.VPN_READY)
                main.post { if (generation.get() == request && owner === this) state.value = "运行中" }
            } catch (error: Exception) {
                if (generation.get() != request || owner !== this) LifecycleDiagnostics.record(attempt, LifecycleDiagnostics.START_CANCELLED)
                else if (failureStage != 0) LifecycleDiagnostics.record(attempt, failureStage, error)
                releaseCore(id)
                val failure = releaseNotice ?: if (id == -2L) "上一个核心仍在释放资源，请稍后重试"
                    else "连接失败，请在工具的日志中查看具体原因"
                main.post { if (generation.get() == request && owner === this) finishService(failure) }
            }
        }
        return START_NOT_STICKY
    }
    override fun onRevoke() {
        if (ownedAttempt > 0) LifecycleDiagnostics.record(ownedAttempt, LifecycleDiagnostics.VPN_PERMISSION_DENIED)
        stopCore(reason = "VPN 授权已撤销")
    }
    override fun onTrimMemory(level: Int) {
        super.onTrimMemory(level)
        val pressure=when(level) {
            TRIM_MEMORY_RUNNING_MODERATE,TRIM_MEMORY_RUNNING_LOW,TRIM_MEMORY_BACKGROUND -> 1
            TRIM_MEMORY_RUNNING_CRITICAL,TRIM_MEMORY_MODERATE,TRIM_MEMORY_COMPLETE -> 2
            else -> return
        }
        val id=ownedHandle;val observed=ownedGeneration
        if(id<=0 || owner!==this)return
        pendingPressure.updateAndGet { old -> if(old!=null && old.handle==id && old.generation==observed) old.copy(level=maxOf(old.level,pressure)) else Pressure(id,observed,pressure) }
        schedulePressure()
    }
    private fun schedulePressure() {
        if(!pressureQueued.compareAndSet(false,true))return
        maintenance.execute {
            try {val signal=pendingPressure.getAndSet(null)
                if(signal!=null && owner===this && ownedHandle==signal.handle && generation.get()==signal.generation) Native.memoryPressure(signal.handle,signal.level)
            } finally {pressureQueued.set(false);if(pendingPressure.get()!=null)schedulePressure()}
        }
    }
    override fun onLowMemory() { super.onLowMemory();onTrimMemory(TRIM_MEMORY_COMPLETE) }
    private fun releaseCore(id: Long) {
        ownedHandle = 0
        if (id > 0 && handle == id) handle = 0
        val unregistered = !monitoring || runCatching {
            getSystemService(ConnectivityManager::class.java).unregisterNetworkCallback(callback)
        }.isSuccess
        monitoring = false
        val closed = runCatching { tunnel?.close() }.isSuccess
        tunnel = null
        packets.shutdownNow()
        // BUSY transfers cleanup to the last in-flight native call. Never retry stop.
        val stopped = if (id > 0) Native.stop(id) else 0
        if ((!closed || !unregistered) && ownedAttempt > 0) LifecycleDiagnostics.record(ownedAttempt, LifecycleDiagnostics.VPN_RELEASE_FAILED)
        ownedAttempt = 0
        releaseNotice = when {
            !closed || !unregistered -> "VPN 或网络监听释放结果待核对"
            stopped == -2 -> "VPN 已关闭，核心仍在释放资源"
            stopped != 0 -> "VPN 已关闭，核心停止状态待核对"
            else -> releaseNotice
        }
    }

    private fun finishService(status: String) {
        if (owner === this) {
            state.value = status
            owner = null
        }
        stopForeground(STOP_FOREGROUND_REMOVE)
        stopSelfResult(lastStartId)
    }

    private fun stopCore(expected: Long? = null, reason: String = "已断开") {
        // Packet readers can fail together. Serialize their generation checks
        // with Service commands so only the current lifecycle can request stop.
        if (Looper.myLooper() != main.looper) { main.post { stopCore(expected, reason) }; return }
        if (expected != null && (ownedHandle != expected || ownedGeneration != generation.get())) return
        if (owner === this && state.value == "正在断开") return
        val request = generation.incrementAndGet()
        if (owner === this) state.value = "正在断开"
        main.removeCallbacks(changed)
        pendingNetwork.set(null);pendingPressure.set(null)
        lifecycle.execute {
            releaseCore(ownedHandle)
            val status = releaseNotice ?: reason
            main.post { if (generation.get() == request) finishService(status) }
        }
    }
    override fun onDestroy() {
        if (owner === this || ownedHandle > 0) stopCore()
        super.onDestroy()
    }
}

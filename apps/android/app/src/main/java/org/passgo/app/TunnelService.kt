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
    private val generation = AtomicLong()
    private data class Pressure(val handle:Long,val generation:Long,val level:Int)
    private val pendingPressure=AtomicReference<Pressure?>()
    private val pressureQueued=AtomicBoolean()
    private data class NetworkSignal(val handle:Long,val generation:Long)
    private val pendingNetwork=AtomicReference<NetworkSignal?>()
    private val networkQueued=AtomicBoolean()
    @Volatile private var lastStartId = 0
    private var packets = Executors.newFixedThreadPool(2)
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
        owner = this
        if (handle != 0L && state.value != "正在断开") return START_NOT_STICKY
        val request = generation.incrementAndGet()
        state.value = "正在连接"
        val notifications = getSystemService(NotificationManager::class.java)
        notifications.createNotificationChannel(NotificationChannel("tunnel", "连接状态", NotificationManager.IMPORTANCE_LOW))
        val pending = PendingIntent.getActivity(this, 0, Intent(this, MainActivity::class.java), PendingIntent.FLAG_IMMUTABLE)
        startForeground(1, Notification.Builder(this, "tunnel").setContentTitle("PassGo").setContentText("连接服务运行中")
            .setSmallIcon(android.R.drawable.stat_sys_upload_done).setContentIntent(pending).build())
        lifecycle.execute {
            if (generation.get() != request || handle != 0L || owner !== this) return@execute
            if (packets.isShutdown) packets = Executors.newFixedThreadPool(2)
            var id = 0L
            try {
                val store = ProfileStore(this)
                val secrets = store.secrets()
                try { id = Native.start(store.profile.absolutePath, secrets) } finally { secrets.fill(0) }
                check(id > 0)
                check(generation.get() == request && owner === this)
                val settings = JSONObject(String(Native.settings(id)))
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
                tunnel = builder.establish() ?: error("VPN permission revoked")
                check(generation.get() == request && owner === this)
                handle = id
                ownedHandle = id
                ownedGeneration = request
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
                    } } catch (_: Exception) {} finally { stopCore(id) }
                }
                packets.execute {
                    try { val data = ByteArray(mtu); while (handle == id) {
                        val size = Native.output(id, data)
                        check(size >= 0)
                        if (size == 0) continue
                        while (handle == id) {
                            if (Os.poll(outputPoll, 250) == 0) continue
                            try { check(Os.write(descriptor, data, 0, size) == size); break }
                            catch (error: ErrnoException) { if (!retry(error)) throw error }
                        }
                    } }
                    catch (_: Exception) { stopCore(id) }
                }
                main.post { if (generation.get() == request && owner === this) state.value = "运行中" }
            } catch (_: Exception) {
                if (handle == id) handle = 0
                ownedHandle = 0; runCatching { tunnel?.close() }; tunnel = null
                if (monitoring) runCatching { getSystemService(ConnectivityManager::class.java).unregisterNetworkCallback(callback) }
                monitoring = false
                packets.shutdownNow()
                if (id > 0) Native.stop(id)
                main.post { if (generation.get() == request && owner === this) {
                    state.value = "连接失败，请检查配置、凭据和 VPN 授权"
                    stopSelfResult(startId)
                } }
            }
        }
        return START_NOT_STICKY
    }
    override fun onRevoke() { state.value = "VPN 授权已撤销"; stopCore() }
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
    private fun stopCore(expected: Long? = null) {
        // Packet readers can fail together. Serialize their generation checks
        // with Service commands so only the current lifecycle can request stop.
        if (Looper.myLooper() != main.looper) { main.post { stopCore(expected) }; return }
        if (expected != null && (ownedHandle != expected || ownedGeneration != generation.get())) return
        val requestStart = lastStartId
        val request = generation.incrementAndGet()
        if (owner === this) state.value = "正在断开"
        main.removeCallbacks(changed)
        pendingNetwork.set(null);pendingPressure.set(null)
        lifecycle.execute {
            if (expected != null && ownedHandle != expected) return@execute
            if (monitoring) runCatching { getSystemService(ConnectivityManager::class.java).unregisterNetworkCallback(callback) }
            monitoring = false
            val id = ownedHandle; ownedHandle = 0
            if (handle == id) handle = 0
            runCatching { tunnel?.close() }; tunnel = null
            packets.shutdownNow()
            if (id > 0) Native.stop(id)
            main.post { if (lastStartId == requestStart && generation.get() == request && ownedHandle == 0L) {
                if (owner === this) { state.value = "已断开"; owner = null }
                stopForeground(STOP_FOREGROUND_REMOVE); stopSelfResult(requestStart)
            } }
        }
    }
    override fun onDestroy() {
        stopCore()
        super.onDestroy()
    }
}

import NetworkExtension
import Network
import Dispatch

final class PacketTunnelProvider: NEPacketTunnelProvider {
    private let lifecycle = DispatchQueue(label: "org.passgo.lifecycle")
    private let maintenance = DispatchQueue(label: "org.passgo.maintenance")
    private let networkChanges = DispatchQueue(label: "org.passgo.network-changes")
    private let networkSlots = DispatchSemaphore(value: 1)
    private let output = DispatchQueue(label: "org.passgo.output")
    private let commands = DispatchQueue(label: "org.passgo.commands")
    private let commandSlots = DispatchSemaphore(value: 2)
    private let reads = DispatchQueue(label: "org.passgo.reads")
    private let readSlots = DispatchSemaphore(value: 1)
    private let measurements = DispatchQueue(label: "org.passgo.measurements")
    private let measurementSlots = DispatchSemaphore(value: 1)
    private let lock = NSLock()
    private var core: Core?
    private var monitor: NWPathMonitor?
    private var pathWork: DispatchWorkItem?
    private var memorySource: DispatchSourceMemoryPressure?

    private func current() -> Core? { lock.lock(); defer { lock.unlock() }; return core }
    private func setCore(_ value: Core?) { lock.lock(); core = value; lock.unlock() }
    private func setMemorySource(_ value:DispatchSourceMemoryPressure?) {lock.lock();memorySource=value;lock.unlock()}
    private func takeMemorySource()->DispatchSourceMemoryPressure? {lock.lock();defer {lock.unlock()};let source=memorySource;memorySource=nil;return source}
    private func memoryEvent(ownedBy expected:Core) {
        lock.lock();let event=core === expected ? memorySource?.data : nil;lock.unlock()
        if let event {expected.memoryPressure(event.contains(.critical) ? 2 : event.contains(.warning) ? 1 : 0)}
    }

    override func startTunnel(options: [String: NSObject]?, completionHandler: @escaping (Error?) -> Void) {
        lifecycle.async {
            guard self.current() == nil else {
                completionHandler(ProfileStore.failure("隧道已运行")); return
            }
            var started: Core?
            do {
                let core = try Core()
                started = core
                self.setCore(core)
                core.record(36)
                let values = try core.settings()
                guard let ipv4 = values["ipv4"] as? String, let ipv6 = values["ipv6"] as? String,
                      let prefix4 = values["ipv4_prefix"] as? Int, let prefix6 = values["ipv6_prefix"] as? Int,
                      let mtu = values["mtu"] as? Int,
                      let dns4 = values["dns4"] as? String, let dns6 = values["dns6"] as? String else { throw ProfileStore.failure("双栈设置缺失") }
                let settings = NEPacketTunnelNetworkSettings(tunnelRemoteAddress: "127.0.0.1")
                core.record(20)
                let mask = prefix4 == 0 ? UInt32(0) : UInt32.max << (32 - prefix4)
                let netmask = [24, 16, 8, 0].map { String((mask >> $0) & 255) }.joined(separator: ".")
                settings.ipv4Settings = NEIPv4Settings(addresses: [ipv4], subnetMasks: [netmask])
                settings.ipv4Settings?.includedRoutes = [.default()]
                settings.ipv6Settings = NEIPv6Settings(addresses: [ipv6], networkPrefixLengths: [NSNumber(value: prefix6)])
                settings.ipv6Settings?.includedRoutes = [.default()]
                settings.dnsSettings = NEDNSSettings(servers: [dns4, dns6])
                settings.dnsSettings?.matchDomains = [""]
                settings.mtu = NSNumber(value: mtu)
                self.setTunnelNetworkSettings(settings) { error in
                    self.lifecycle.async {
                        guard self.current() === core else { completionHandler(ProfileStore.failure("连接已取消")); return }
                        if let error { core.record(21, error: error); self.stopCore(ownedBy: core); completionHandler(error); return }
                        self.readPackets(core)
                        self.output.async { self.writePackets(core) }
                        let monitor = NWPathMonitor()
                        var first = true
                        monitor.pathUpdateHandler = { _ in
                            if first { first = false; return }
                            self.pathWork?.cancel()
                            let task = DispatchWorkItem {self.networkChanged(ownedBy:core)}
                            self.pathWork = task
                            self.lifecycle.asyncAfter(deadline: .now() + 0.3, execute: task)
                        }
                        self.monitor = monitor
                        monitor.start(queue: self.lifecycle)
                        let pressure=DispatchSource.makeMemoryPressureSource(eventMask:[.normal,.warning,.critical],queue:self.maintenance)
                        pressure.setEventHandler { [weak self,weak core] in
                            guard let self,let core else {return}
                            self.memoryEvent(ownedBy:core)
                        }
                        self.setMemorySource(pressure);pressure.resume()
                        core.record(23)
                        completionHandler(nil)
                    }
                }
            } catch {
                if let started { started.record(21, error: error); self.stopCore(ownedBy: started) }
                completionHandler(error)
            }
        }
    }
    private func readPackets(_ core: Core) {
        packetFlow.readPackets { packets, _ in
            guard self.current() === core else { return }
            if core.input(packets) == -1 {
                core.record(24)
                self.fail(core, ProfileStore.failure("核心包入口已关闭")); return
            }
            self.readPackets(core)
        }
    }
    private func writePackets(_ core: Core) {
        var buffer = [UInt8](repeating: 0, count: 65536)
        do {
            while current() === core {
                let packets = try core.output(into: &buffer)
                if !packets.isEmpty {
                    let families=packets.map {NSNumber(value: $0.first! >> 4 == 6 ? AF_INET6 : AF_INET)}
                    guard packetFlow.writePackets(packets, withProtocols: families) else { throw ProfileStore.failure("系统包出口失败") }
                }
            }
        } catch {
            if current() === core { core.record(25, error: error); fail(core, error) }
        }
    }
    private func fail(_ core: Core, _ error: Error) {
        lifecycle.async {
            guard self.current() === core else { return }
            self.cancelTunnelWithError(error)
        }
    }
    private func stopCore(ownedBy expected: Core? = nil) {
        if let expected, current() !== expected { return }
        monitor?.cancel(); monitor = nil
        pathWork?.cancel(); pathWork = nil
        let source=takeMemorySource();source?.cancel()
        let old = current(); setCore(nil); old?.stop()
    }
    override func stopTunnel(with reason: NEProviderStopReason, completionHandler: @escaping () -> Void) {
        lifecycle.async { self.stopCore(); completionHandler() }
    }
    override func handleAppMessage(_ messageData: Data, completionHandler: ((Data?) -> Void)?) {
        guard messageData.count <= 65536,
              let request = try? JSONSerialization.jsonObject(with: messageData) as? [String: Any],
              let command = request["command"] as? [String: Any], let type = command["type"] as? String else {
            completionHandler?(nil); return
        }
        let kind = ControlContract.kind(type)
        let read = kind == 1
        let measurement = kind == 2
        let slots = read ? readSlots : (measurement ? measurementSlots : commandSlots)
        let queue = read ? reads : (measurement ? measurements : commands)
        guard slots.wait(timeout: .now()) == .success else { completionHandler?(nil); return }
        let observed = current()
        queue.async {
            defer { slots.signal() }
            guard let core = observed, self.current() === core else { completionHandler?(nil); return }
            let reply = core.command(messageData)
            completionHandler?(self.current() === core ? reply : nil)
        }
    }
    private func networkChanged(ownedBy expected:Core) {
        guard networkSlots.wait(timeout:.now()) == .success else {return}
        networkChanges.async {
            defer {self.networkSlots.signal()}
            if self.current()===expected {expected.changed()}
        }
    }
    override func wake() {if let core=current() {networkChanged(ownedBy:core)}}
    func memoryPressure(ownedBy expected: Core,level:UInt8) {
        maintenance.async {if self.current()===expected {expected.memoryPressure(level)}}
    }
}

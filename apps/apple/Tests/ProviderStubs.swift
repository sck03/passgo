// Test-only stand-ins exercise the actual provider with delayed OS callbacks.
import Foundation
enum ControlContract {
    static func kind(_ name: String) -> Int {
        ["snapshot", "watch", "health", "verify_saved_config", "diagnostics", "flow_page"].contains(name) ? 1 : name == "test_node" ? 2 : 0
    }
}
final class Core {
    static var created: [Core] = []
    static var invalidSettings = false
    var stopped = false
    private var recordedPressure:[UInt8]=[]
    private let pressureLock=NSLock()
    var pressureLevels:[UInt8] {pressureLock.lock();defer {pressureLock.unlock()};return recordedPressure}
    let pressureReceived=DispatchSemaphore(value:0)
    init() throws { Self.created.append(self) }
    func settings() throws -> [String: Any] {
        if Self.invalidSettings { throw ProfileStore.failure("settings failed") }
        return ["ipv4":"10.0.0.1", "ipv6":"fd00::1", "ipv4_prefix":24, "ipv6_prefix":64,
                "mtu":1280, "dns4":"10.0.0.2", "dns6":"fd00::2"]
    }
    func stop() { stopped = true }
    private(set) var recordedEvents: [UInt32] = []
    func record(_ code: UInt32, error: Error? = nil) { recordedEvents.append(code) }
    func input(_ packets: [Data]) -> Int { 0 }
    func output(into buffer: inout [UInt8]) throws -> [Data] { Thread.sleep(forTimeInterval: 0.01); return [] }
    func changed() {}
    func memoryPressure(_ level:UInt8) { pressureLock.lock();recordedPressure.append(level);pressureLock.unlock();pressureReceived.signal() }
    func command(_ data: Data) -> Data? { data }
}
enum ProfileStore {
    static func failure(_ message: String) -> Error { NSError(domain: message, code: 1) }
}
class NEPacketTunnelProvider {
    enum NEProviderStopReason { case userInitiated }
    var settingsRequests: [((Error?) -> Void)] = []
    let requested = DispatchSemaphore(value: 0)
    let packetFlow = PacketFlow()
    func startTunnel(options: [String: NSObject]?, completionHandler: @escaping (Error?) -> Void) {}
    func stopTunnel(with reason: NEProviderStopReason, completionHandler: @escaping () -> Void) {}
    func handleAppMessage(_ data: Data, completionHandler: ((Data?) -> Void)?) {}
    func wake() {}
    func cancelTunnelWithError(_ error: Error) { fatalError("unexpected cancellation: \(error)") }
    func setTunnelNetworkSettings(_ settings: NEPacketTunnelNetworkSettings, completionHandler: @escaping (Error?) -> Void) {
        settingsRequests.append(completionHandler); requested.signal()
    }
}
final class PacketFlow {
    func readPackets(completionHandler: @escaping ([Data], [NSNumber]) -> Void) {}
    func writePackets(_ packets: [Data], withProtocols: [NSNumber]) -> Bool { true }
}
final class NEPacketTunnelNetworkSettings {
    init(tunnelRemoteAddress: String) {}
    var ipv4Settings: NEIPv4Settings?
    var ipv6Settings: NEIPv6Settings?
    var dnsSettings: NEDNSSettings?
    var mtu: NSNumber?
}
struct Route { static func `default`() -> Route { Route() } }
final class NEIPv4Settings {
    init(addresses: [String], subnetMasks: [String]) {}
    var includedRoutes: [Route] = []
}
final class NEIPv6Settings {
    init(addresses: [String], networkPrefixLengths: [NSNumber]) {}
    var includedRoutes: [Route] = []
}
final class NEDNSSettings {
    init(servers: [String]) {}
    var matchDomains: [String] = []
}
final class NWPathMonitor {
    var pathUpdateHandler: ((Int) -> Void)?
    func start(queue: DispatchQueue) {}
    func cancel() {}
}

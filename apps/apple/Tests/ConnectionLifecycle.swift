import Foundation

// Run the app's actual Model with local substitutes for the extension and keychain.
enum ControlContract {
    static func kind(_ name: String) -> Int { name == "close_flow" ? 0 : 1 }
    static func validate(_ request: Data, _ reply: Data) throws {}
}
enum LifecycleDiagnostics {
    static func begin() -> UInt64 { 1 }
    static func record(_ attempt: UInt64, _ code: UInt32, error: Error) {}
}
enum ProfileStore {
    static func secrets() throws {}
    static func failure(_ message: String) -> Error { NSError(domain: message, code: 1) }
}
extension Notification.Name { static let NEVPNStatusDidChange = Notification.Name("fixture") }
class NEVPNConnection {
    enum Status { case invalid, disconnected, connecting, connected, reasserting, disconnecting }
    var status = Status.connected
    func stopVPNTunnel() {}
    func startVPNTunnel() throws {}
}
final class NETunnelProviderProtocol {
    var providerBundleIdentifier: String?
    var serverAddress: String?
}
final class NETunnelProviderManager {
    let peer = NETunnelProviderSession()
    var connection: NEVPNConnection { peer }
    var protocolConfiguration: Any?
    var localizedDescription: String?
    var isEnabled = false
    static func loadAllFromPreferences() async throws -> [NETunnelProviderManager] { [] }
    func saveToPreferences() async throws {}
    func loadFromPreferences() async throws {}
}
final class NETunnelProviderSession: NEVPNConnection {
    var snapshots = 0, closes = 0, network = 1
    var running = true, failPage = false, stale = false, wrongCursor = false
    var cursors: [Int?] = []
    func sendProviderMessage(_ data: Data, responseHandler: @escaping (Data?) -> Void) throws {
        let envelope = try JSONSerialization.jsonObject(with: data) as! [String: Any]
        precondition(envelope["version"] as? Int == 4)
        let command = envelope["command"] as! [String: Any]
        let type = command["type"] as! String
        switch type {
        case "close_flow":
            precondition(command["flow_id"] as? Int == 8)
            closes += 1
        case "snapshot": snapshots += 1
        case "flow_page", "health": break
        default: preconditionFailure(type)
        }
        let total = 9 - closes
        var state: [String: Any] = ["instance": "fixture", "generation": 4, "network_generation": network,
            "running": running, "sequence": snapshots + closes, "active_flows": total,
            "application_upload_bytes": 100, "application_download_bytes": 200,
            "application_upload_rate": 5, "application_download_rate": 7]
        let reply: [String: Any]
        if type == "health" {
            state["application_download_rate"] = 0
            state["application_upload_rate"] = NSNull()
            reply = ["health": state]
        } else if type == "flow_page" {
            let after = command["after"] as? Int
            cursors.append(after)
            precondition(command["expected_generation"] as? Int == 4 && command["expected_instance"] as? String == "fixture")
            if failPage { responseHandler(nil); return }
            if stale { state["sequence"] = 0 }
            let ids = after == nil ? 1...7 : (8 + closes)...9
            let rows: [[String: Any]] = ids.map { ["id": $0, "endpoints": ["ingress":"fixture"]] }
            var page: [String: Any] = ["health": state, "flows": rows, "after": command["after"] ?? NSNull(), "next": NSNull()]
            if after == nil { page["next"] = 7 }
            if wrongCursor { page["after"] = 42 }
            reply = ["flow_page": page]
        } else {
            state["catalog"] = snapshots
            state["flows"] = (1...total).map { ["id": $0] }
            reply = ["snapshot": state]
        }
        responseHandler(try JSONSerialization.data(withJSONObject: reply))
    }
}

@main enum ConnectionLifecycle {
    static func sharedEndpointPageContract() throws {
        let path = "crates/control/tests/fixtures/flow-pages.json"
        let data = try Data(contentsOf: URL(fileURLWithPath: path))
        let vectors = try JSONSerialization.jsonObject(with: data) as! [String: Any]
        let base = vectors["base"] as! [String: Any]
        let requested = vectors["requested"] as! NSNumber
        for item in vectors["cases"] as! [[String: Any]] {
            let ids = item["ids"] as! [NSNumber]
            let redacted = item["redacted"] as! Bool
            var page = item
            page["health"] = base.merging(item["health"] as! [String: Any]) { _, new in new }
            page["flows"] = ids.map { id -> [String: Any] in
                redacted ? ["id": id] : ["id": id, "endpoints": [String: Any]()]
            }
            let accepted = (try? ConnectionPage(page, base: base, requested: requested)) != nil
            precondition(accepted == (item["valid"] as! Bool), item["name"] as! String)
        }
    }

    @MainActor static func main() async throws {
        try sharedEndpointPageContract()
        let manager = NETunnelProviderManager()
        let peer = manager.peer
        var now: TimeInterval = 0
        let model = Model(manager: manager, uptime: { now })
        await model.poll(connections: true, first: true, dashboard: false)
        precondition(model.connectionPage?.rows.count == 7 && model.connectionPage?.next == 7)
        precondition(model.snapshot["application_download_rate"] == nil)
        await model.command("flow_page", values: ["after": 7])
        precondition(model.snapshot["application_download_rate"] as? Int == 7)
        for tick in 1...15 {
            now = TimeInterval(tick)
            await model.poll(connections: true, first: false, dashboard: false)
            precondition(model.connectionPage?.rows.count == 2 && model.connectionPage?.after == 7)
        }
        precondition(peer.snapshots == 4 && model.snapshot["catalog"] as? Int == 4)
        precondition(peer.cursors.dropFirst().allSatisfy { $0 == 7 })
        peer.failPage = true
        await model.command("close_flow", values: ["flow_id": 8])
        precondition(!model.confirmed && model.connectionNotice.contains("已受理"))
        precondition(model.connectionPage?.rows.count == 2)
        await model.command("close_flow", values: ["flow_id": 8])
        precondition(peer.closes == 1)
        peer.failPage = false
        await model.command("snapshot")
        precondition(model.confirmed && model.connectionPage?.rows.count == 1)
        precondition(model.connectionPage?.rows.first?["id"] as? Int == 9)
        precondition(model.connectionPage?.rows.first?["endpoints"] != nil)
        peer.stale = true
        await model.poll(connections: true, first: false, dashboard: false)
        precondition(!model.confirmed && model.connectionPage?.after == 7)
        peer.stale = false
        peer.wrongCursor = true
        await model.command("snapshot")
        precondition(!model.confirmed && model.connectionPage?.after == 7)
        peer.wrongCursor = false
        await model.command("snapshot")
        peer.network += 1
        await model.poll(connections: true, first: false, dashboard: false)
        precondition(!model.confirmed && model.connectionPage == nil)
        await model.command("snapshot")
        precondition(model.confirmed && peer.cursors.last! == nil)
        await model.command("flow_page", values: ["after": 7])
        peer.running = false
        await model.command("snapshot")
        precondition(peer.cursors.last! == nil && peer.closes == 1)
        let reads = peer.cursors.count
        await model.poll(connections: false, first: true, dashboard: true)
        precondition(model.connectionPage == nil && peer.cursors.count == reads)
        peer.running = true
        await model.poll(connections: false, first: true, dashboard: true)
        precondition(model.snapshot["application_download_rate"] == nil)
        let fullCount = peer.snapshots
        await model.poll(connections: false, first: false, dashboard: true)
        precondition(peer.snapshots == fullCount && model.snapshot["application_download_rate"] as? Int == 0)
        precondition(model.snapshot["application_upload_rate"] as? NSNumber == nil)
        print("Confirmed pages, periodic full reads, stale replies, close receipt, recovery and hidden view passed")
    }
}

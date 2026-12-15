import SwiftUI
import NetworkExtension

@MainActor final class Model: ObservableObject {
    @Published var snapshot: [String: Any] = [:]
    @Published var confirmed = false
    @Published var status = "未连接"
    @Published var error = ""
    @Published var busy = false
    @Published var measuring = false
    private var readingRevision: UInt64?
    private var writeRevision: UInt64 = 0
    @Published var probe = "未测量"
    private var manager: NETunnelProviderManager?
    private var observer: NSObjectProtocol?
    private var connectionRevision: UInt64 = 0
    var connected: Bool { manager?.connection.status == .connected }
    var active: Bool { guard let s = manager?.connection.status else { return false }; return s != .disconnected && s != .invalid }
    func load() async {
        do {
            let id = Bundle.main.object(forInfoDictionaryKey: "PassGoTunnelIdentifier") as! String
            let managers = try await NETunnelProviderManager.loadAllFromPreferences()
            let manager = managers.first { ($0.protocolConfiguration as? NETunnelProviderProtocol)?.providerBundleIdentifier == id } ?? NETunnelProviderManager()
            self.manager = manager
            if manager.protocolConfiguration == nil {
                let config = NETunnelProviderProtocol()
                config.providerBundleIdentifier = id; config.serverAddress = "PassGo"
                manager.protocolConfiguration = config; manager.localizedDescription = "PassGo"
            }
            observer = NotificationCenter.default.addObserver(forName: .NEVPNStatusDidChange, object: manager.connection, queue: .main) { [weak self] _ in
                Task { @MainActor in self?.refreshStatus() }
            }
            refreshStatus()
        } catch { self.error = "读取 VPN 配置失败" }
    }
    private func refreshStatus() {
        connectionRevision &+= 1
        confirmed = false
        switch manager?.connection.status {
        case .connected: status = "VPN 已连接，核心状态待确认"
        case .connecting, .reasserting: status = "正在连接"
        case .disconnecting: status = "正在断开"
        default: status = "已断开"; snapshot = [:]; probe = "未测量"
        }
    }
    func toggle() async {
        guard let manager else { return }
        if active { manager.connection.stopVPNTunnel(); return }
        guard !busy else { return }
        busy = true; defer { busy = false }
        do {
            if active { manager.connection.stopVPNTunnel() }
            else {
                _ = try ProfileStore.secrets()
                manager.isEnabled = true
                try await manager.saveToPreferences(); try await manager.loadFromPreferences()
                try manager.connection.startVPNTunnel()
            }
            error = ""
        } catch { self.error = "连接失败：请检查配置、签名和 VPN 授权" }
    }
    private var lastSnapshot = Date.distantPast
    func poll() async {
        let used = (snapshot["resources"] as? [String: Any])?["flows_used"] as? Int ?? 0
        await command(!confirmed || snapshot.isEmpty || used > 0 || Date().timeIntervalSince(lastSnapshot) >= 5 ? "snapshot" : "health")
    }
    func command(_ type: String, values: [String: Any] = [:]) async {
        guard let session = manager?.connection as? NETunnelProviderSession, connected else { return }
        let measurement = type == "test_node"
        let read = ["snapshot", "watch", "health"].contains(type)
        let mutation = !measurement && !read
        let reconcile = type == "snapshot" && !confirmed
        guard !busy || reconcile, !(measurement && measuring), !(read && readingRevision == writeRevision) else { return }
        if !read && (!confirmed || snapshot.isEmpty) { error = "核心状态未知待核对；表单保留，请先只读刷新"; return }
        if mutation { busy = true; writeRevision &+= 1 }
        if measurement { measuring = true }
        if read { readingRevision = writeRevision }
        let observedWrite = writeRevision
        defer {
            if mutation { busy = false }
            if measurement { measuring = false }
            if read && readingRevision == observedWrite { readingRevision = nil }
        }
        let revision = connectionRevision
        let observedSequence = (snapshot["sequence"] as? NSNumber)?.uint64Value ?? 0
        do {
            var command = values; command["type"] = type
            if !read { command["expected_generation"] = snapshot["generation"]; command["expected_instance"] = snapshot["instance"] }
            let data = try JSONSerialization.data(withJSONObject: ["version": 2, "command": command])
            let response = try await CoreControl.request(session, data: data)
            guard connected, revision == connectionRevision, observedWrite == writeRevision else { return }
            guard let response, let object = try JSONSerialization.jsonObject(with: response) as? [String: Any] else { throw ProfileStore.failure("控制通道关闭") }
            if let message = object["error"] as? String { throw ProfileStore.failure(message) }

            if type == "health", let health = object["health"] as? [String: Any] {
                let unchanged = ["instance", "generation", "network_generation", "sequence", "running"].allSatisfy {
                    guard let a = health[$0] as? NSObject, let b = snapshot[$0] as? NSObject else { return false }
                    return a == b
                }
                if !unchanged { readingRevision = nil; await self.command("snapshot") }
                return
            }

            let next = object["snapshot"] as? [String: Any] ?? [:]
            let nextSequence = (next["sequence"] as? NSNumber)?.uint64Value ?? 0
            let previousSequence = (snapshot["sequence"] as? NSNumber)?.uint64Value ?? 0
            guard next["instance"] as? String != snapshot["instance"] as? String || nextSequence >= previousSequence else { return }
            if next["instance"] as? String != snapshot["instance"] as? String ||
                next["generation"] as? NSNumber != snapshot["generation"] as? NSNumber ||
                next["network_generation"] as? NSNumber != snapshot["network_generation"] as? NSNumber {
                probe = "未测量（配置或网络已变化）"
            }
            snapshot = next
            confirmed = !next.isEmpty
            lastSnapshot = Date()
            status = next.isEmpty ? "核心状态未知" : (next["running"] as? Bool == true ? "运行中" : "已停止")
            if let measured = object["probe"] as? [String: Any] {
                let source = measured["cached"] as? Bool == true ? "缓存结果" : "本次测量"
                probe = "\(measured["node"] ?? "") / \(measured["protocol"] ?? "") / \(measured["carrier"] ?? "")：\(measured["delay_ms"] ?? 0) ms（\(source)，来源：\(measured["source"] ?? "未知")，返回时样本年龄 \(measured["age_ms"] ?? 0) ms；HTTP 响应，UDP 质量另计）"
            }
            if type != "snapshot" { error = "" }
        } catch {
            guard connected, revision == connectionRevision, observedWrite == writeRevision else { return }
            guard ((snapshot["sequence"] as? NSNumber)?.uint64Value ?? 0) <= observedSequence else { return }
            self.error = error.localizedDescription
            confirmed = false; status = "VPN 已连接，核心状态未知待核对；保留上次确认数据与草稿"
            if !read {
                // Read-only reconciliation after a missing reply or a stale precondition.
                await command("snapshot")
            }
        }
    }
}

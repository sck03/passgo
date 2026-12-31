import SwiftUI
import NetworkExtension

@MainActor final class Model: ObservableObject {
    @Published var snapshot: [String: Any] = [:]
    @Published var confirmed = false
    @Published var status = "未连接"
    @Published var error = ""
    @Published var busy = false
    @Published var measuring = false
    @Published var limitDraft = ""
    @Published var limitUnit = "Mbps"
    var rates: [[String: Any]] { snapshot["upload_rates"] as? [[String: Any]] ?? [] }
    private var rate: [String: Any]? { rates.first { $0["unit"] as? String == limitUnit } }
    var limitText: String {
        guard let value = rate?["value"] as? String else { return "未知" }
        return value == "0" ? "不限速" : value + " " + limitUnit
    }
    var limitBytes: Int64? {
        let parts = limitDraft.split(separator: ".", omittingEmptySubsequences: false)
        guard let scale = rate?["scale"] as? Int, scale > 0, (1...2).contains(parts.count),
              (1...19).contains(parts[0].count), parts.count == 1 || (1...10).contains(parts[1].count),
              let amount = Decimal(string: limitDraft, locale: Locale(identifier: "en_US_POSIX")) else { return nil }
        let bytes = amount * Decimal(scale)
        guard bytes >= 0, bytes <= Decimal(Int64.max) else { return nil }
        let exact = NSDecimalNumber(decimal: bytes).int64Value
        return Decimal(exact) == bytes ? exact : nil
    }
    private var limitBase: String?
    private var configKey: String? {
        guard let id = snapshot["instance"] as? String, let version = snapshot["generation"] as? NSNumber else { return nil }
        return id + ":" + version.stringValue
    }
    var limitConflict: Bool { !limitDraft.isEmpty && limitBase != configKey }
    func editLimit(_ text: String) {
        guard text.count <= 30, text.allSatisfy({ $0 == "." || ($0 >= "0" && $0 <= "9") }) else { return }
        if limitDraft.isEmpty { limitBase = configKey }
        limitDraft = text
    }
    func applyLimit() async {
        guard !limitConflict, let value = limitBytes else { return }
        await command("upload_limit", values: ["bytes_per_second":value])
    }
    private var readingRevision: UInt64?
    private struct RequestedRead {
        let type: String
        let values: [String:Any]
        let instance: String?
        let generation: NSNumber?
    }
    private var queuedReads: [RequestedRead] = []
    private func finishRead(_ observedWrite: UInt64) {
        guard readingRevision == observedWrite else { return }
        readingRevision = nil
        while !queuedReads.isEmpty {
            let next = queuedReads.removeFirst()
            guard next.instance == snapshot["instance"] as? String,
                  next.generation == snapshot["generation"] as? NSNumber else { continue }
            let connection = connectionRevision
            Task { @MainActor in
                guard self.writeRevision == observedWrite, self.connectionRevision == connection else { return }
                await self.command(next.type, values: next.values)
            }
            break
        }
    }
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
        queuedReads.removeAll()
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
        let attempt = LifecycleDiagnostics.begin()
        var failureCode: UInt32 = 2
        do {
            if active { manager.connection.stopVPNTunnel() }
            else {
                _ = try ProfileStore.secrets()
                failureCode = 35
                manager.isEnabled = true
                try await manager.saveToPreferences(); try await manager.loadFromPreferences()
                try manager.connection.startVPNTunnel()
            }
            error = ""
        } catch {
            LifecycleDiagnostics.record(attempt, failureCode, error: error)
            self.error = "连接失败，请在工具的日志中查看具体原因"
        }
    }
    private var lastSnapshot = Date.distantPast
    private var observeCounters = false

    /// Ignore replies started in a previous foreground session. Re-read the
    /// tunnel's actual state before enabling mutations, even after a short pause.
    func foreground() {
        refreshStatus()
        lastSnapshot = .distantPast
    }

    func poll(connections: Bool, first: Bool, dashboard: Bool) async {
        observeCounters = dashboard && !connections
        if connections && confirmed && !snapshot.isEmpty {
            let after: Any = first ? NSNull() : (snapshot["flows_after"] ?? NSNull())
            await command("flow_page", values: ["after":after], automatic: true)
        } else {
            let full = first || connections || !confirmed || snapshot.isEmpty ||
                snapshot["flows_after"] is NSNumber || Date().timeIntervalSince(lastSnapshot) >= 5
            await command(full ? "snapshot" : "health", automatic: true)
        }
    }
    func command(_ type: String, values: [String: Any] = [:], automatic: Bool = false) async {
        guard let session = manager?.connection as? NETunnelProviderSession, connected else { return }
        let kind = ControlContract.kind(type)
        let measurement = kind == 2
        let submittedLimit = (limitDraft, limitUnit)
        let read = kind == 1
        let mutation = !measurement && !read
        let reconcile = type == "snapshot" && !confirmed
        guard !busy || reconcile, !(measurement && measuring) else { return }
        if read && readingRevision == writeRevision {
            if !automatic {
                queuedReads.removeAll { $0.type == type }
                queuedReads.append(RequestedRead(type: type, values: values,
                    instance: snapshot["instance"] as? String, generation: snapshot["generation"] as? NSNumber))
            }
            return
        }
        if !read && (!confirmed || snapshot.isEmpty) { error = "核心状态未知待核对；表单保留，请先只读刷新"; return }
        if mutation { queuedReads.removeAll(); busy = true; writeRevision &+= 1 }
        if measurement { measuring = true }
        if read { readingRevision = writeRevision }
        let observedWrite = writeRevision
        defer {
            if mutation { busy = false }
            if measurement { measuring = false }
            if read { finishRead(observedWrite) }
        }
        let revision = connectionRevision
        let observedSequence = (snapshot["sequence"] as? NSNumber)?.uint64Value ?? 0
        do {
            var command = values; command["type"] = type
            if !read || type == "diagnostics" || type == "flow_page" { command["expected_generation"] = snapshot["generation"]; command["expected_instance"] = snapshot["instance"] }
            let data = try CoreControl.encode(command)
            let response = try await CoreControl.request(session, data: data)
            try Task.checkCancellation()
            guard connected, revision == connectionRevision, observedWrite == writeRevision else { return }
            guard let response else {throw ProfileStore.failure("控制通道关闭")}
            try ControlContract.validate(data,response)
            guard let object = try JSONSerialization.jsonObject(with: response) as? [String: Any] else { throw ProfileStore.failure("控制通道关闭") }
            if let message = object["error"] as? String { throw ProfileStore.failure(message) }

            if ["health", "verify_saved_config"].contains(type), let health = object["health"] as? [String: Any] {
                let unchanged = ["instance", "generation", "network_generation", "sequence", "running"].allSatisfy {
                    guard let a = health[$0] as? NSObject, let b = snapshot[$0] as? NSObject else { return false }
                    return a == b
                }
                if !unchanged {
                    readingRevision = nil
                    await self.command("snapshot", automatic: automatic)
                } else if type == "health" && observeCounters {
                    var update: [String:Any] = [:]
                    for field in ["active_flows", "application_upload_bytes", "application_download_bytes"] {
                        let key = field == "active_flows" ? "flows_total" : field
                        if let value = health[field] as? NSNumber, value != (snapshot[key] as? NSNumber) {
                            update[key] = value
                        }
                    }
                    if !update.isEmpty { snapshot.merge(update) { _, new in new } }
                }
                return
            }

            var candidate = object["snapshot"] as? [String: Any]
            if type == "flow_page" {
                guard let page = object["flow_page"] as? [String: Any], let health = page["health"] as? [String: Any],
                      ["instance", "generation", "network_generation", "running"].allSatisfy({
                          guard let a = health[$0] as? NSObject, let b = snapshot[$0] as? NSObject else { return false }
                          return a == b
                      }), let sequence = health["sequence"] as? NSNumber,
                      sequence.uint64Value >= ((snapshot["sequence"] as? NSNumber)?.uint64Value ?? 0),
                      let flows = page["flows"] as? [[String:Any]] else { throw ProfileStore.failure("连接状态已变化，请重新读取") }
                var merged = snapshot
                for field in ["sequence", "application_upload_bytes", "application_download_bytes"] { merged[field] = health[field] }
                merged["flows_total"] = health["active_flows"]
                merged["flows"] = flows
                merged["flows_after"] = page["after"] ?? NSNull()
                merged["flows_next"] = page["next"] ?? NSNull()
                candidate = merged
            }
            guard var next = candidate,
                  let instance = next["instance"] as? String, !instance.isEmpty,
                  let generation = next["generation"] as? NSNumber,
                  let nextSequence = (next["sequence"] as? NSNumber)?.uint64Value else {
                throw ProfileStore.failure("控制回执不完整，请只读核对")
            }
            if measurement && (generation != (snapshot["generation"] as? NSNumber) || (next["network_generation"] as? NSNumber) != (snapshot["network_generation"] as? NSNumber)) { return }
            let previousSequence = (snapshot["sequence"] as? NSNumber)?.uint64Value ?? 0
            guard next["instance"] as? String != snapshot["instance"] as? String || nextSequence >= previousSequence else { return }
            if next["instance"] as? String != snapshot["instance"] as? String ||
                next["generation"] as? NSNumber != snapshot["generation"] as? NSNumber ||
                next["network_generation"] as? NSNumber != snapshot["network_generation"] as? NSNumber {
                probe = "未测量（配置或网络已变化）"
            } else if next["backpressure"] == nil {
                next["backpressure"] = snapshot["backpressure"]
                if var resources = next["resources"] as? [String:Any],
                   let old = snapshot["resources"] as? [String:Any], let remote = old["remote"] {
                    resources["remote"] = remote
                    next["resources"] = resources
                }
            }
            if !(snapshot as NSDictionary).isEqual(to: next) { snapshot = next }
            if type == "upload_limit" && (limitDraft, limitUnit) == submittedLimit { limitDraft = ""; limitBase = nil }
            if !confirmed { confirmed = true }
            lastSnapshot = Date()
            let updated = next["running"] as? Bool == true ? "运行中" : "已停止"
            if status != updated { status = updated }
            if let measured = object["probe"] as? [String: Any] {
                let source = measured["cached"] as? Bool == true ? "缓存结果" : "本次测量"
                probe = "\(measured["node"] ?? "") / \(measured["protocol"] ?? "") / \(measured["carrier"] ?? "")：\(measured["delay_ms"] ?? 0) ms（\(source)，来源：\(measured["source"] ?? "未知")，返回时样本年龄 \(measured["age_ms"] ?? 0) ms；HTTP 响应，UDP 质量另计）"
            }
            if !automatic && type != "snapshot" && !error.isEmpty { error = "" }
        } catch is CancellationError {
            if mutation && connected && revision == connectionRevision && observedWrite == writeRevision {
                confirmed = false
                self.error = "操作等待已取消，结果未知；请只读核对，勿重复操作"
            }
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

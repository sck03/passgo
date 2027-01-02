import SwiftUI
import NetworkExtension

@MainActor final class Model: ObservableObject {
    @Published var snapshot: [String: Any] = [:]
    @Published private(set) var connectionPage: ConnectionPage?
    @Published private(set) var connectionNotice = ""
    private var connectionsVisible = false
    private var pageRevision: UInt64 = 0
    func showConnections(_ visible: Bool) {
        guard connectionsVisible != visible else { return }
        connectionsVisible = visible
        pageRevision &+= 1
        connectionPage = nil
        connectionNotice = ""
        queuedReads.removeAll { $0.type == "flow_page" }
    }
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
        let scope: ConnectionPage.Scope?
        let view: UInt64
    }
    private var queuedReads: [RequestedRead] = []
    private func finishRead(_ observedWrite: UInt64) {
        guard readingRevision == observedWrite else { return }
        readingRevision = nil
        while !queuedReads.isEmpty {
            let next = queuedReads.removeFirst()
            guard next.scope == ConnectionPage.Scope(snapshot), next.view == pageRevision else { continue }
            let connection = connectionRevision
            Task { @MainActor in
                guard self.writeRevision == observedWrite, self.connectionRevision == connection,
                      next.view == self.pageRevision, next.scope == ConnectionPage.Scope(self.snapshot) else { return }
                await self.command(next.type, values: next.values)
            }
            break
        }
    }
    private var writeRevision: UInt64 = 0
    @Published var probe = "未测量"
    private var manager: NETunnelProviderManager?
    private let uptime: () -> TimeInterval
    init(manager: NETunnelProviderManager? = nil, uptime: @escaping () -> TimeInterval = { ProcessInfo.processInfo.systemUptime }) {
        self.manager = manager
        self.uptime = uptime
    }
    private var observer: NSObjectProtocol?
    private var connectionRevision: UInt64 = 0
    var connected: Bool { manager?.connection.status == .connected }
    var active: Bool { guard let s = manager?.connection.status else { return false }; return s != .disconnected && s != .invalid }
    func load() async {
        do {
            guard let id = Bundle.main.object(forInfoDictionaryKey: "PassGoTunnelIdentifier") as? String else {
                throw ProfileStore.failure("缺少 VPN 扩展标识")
            }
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
        if !connected {
            connectionPage = nil
            connectionNotice = ""
        }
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
    private var lastSnapshot: TimeInterval = -.infinity
    private var observeCounters = false

    /// Ignore replies started in a previous foreground session. Re-read the
    /// tunnel's actual state before enabling mutations, even after a short pause.
    func foreground() {
        refreshStatus()
        lastSnapshot = -.infinity
    }

    func poll(connections: Bool, first: Bool, dashboard: Bool) async {
        showConnections(connections)
        observeCounters = dashboard && !connections
        let full = first || !confirmed || snapshot.isEmpty || uptime() - lastSnapshot >= 5
        if connections && !full {
            let after: Any = (connectionPage?.after as Any?) ?? NSNull()
            await command("flow_page", values: ["after": after], automatic: true)
        } else {
            await command(full ? "snapshot" : "health", automatic: true)
        }
    }

    private func exchange(_ command: [String: Any], with session: NETunnelProviderSession) async throws -> [String: Any] {
        let data = try CoreControl.encode(command)
        let response = try await CoreControl.request(session, data: data)
        try Task.checkCancellation()
        guard let response else { throw ProfileStore.failure("控制通道关闭") }
        try ControlContract.validate(data, response)
        guard let object = try JSONSerialization.jsonObject(with: response) as? [String: Any] else {
            throw ProfileStore.failure("控制回执不完整，请只读核对")
        }
        if let message = object["error"] as? String { throw ProfileStore.failure(message) }
        return object
    }

    func command(_ type: String, values: [String: Any] = [:], automatic: Bool = false) async {
        guard let session = manager?.connection as? NETunnelProviderSession, connected else { return }
        let kind = ControlContract.kind(type)
        let measurement = kind == 2
        let submittedLimit = (limitDraft, limitUnit)
        let read = kind == 1
        let mutation = !measurement && !read
        let pageRead = type == "flow_page"
        if pageRead && !connectionsVisible { return }
        if type == "close_flow" && (!connectionsVisible || connectionPage == nil) { return }
        let reconcile = type == "snapshot" && !confirmed
        guard !busy || reconcile, !(measurement && measuring) else { return }
        if read && readingRevision == writeRevision {
            if !automatic {
                queuedReads.removeAll { $0.type == type }
                queuedReads.append(RequestedRead(type: type, values: values,
                    scope: ConnectionPage.Scope(snapshot), view: pageRevision))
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
        let view = pageRevision
        let observedSequence = (snapshot["sequence"] as? NSNumber)?.uint64Value ?? 0
        var accepted = false
        var fetchingPage = pageRead
        do {
            var command = values; command["type"] = type
            if !read || type == "diagnostics" || type == "flow_page" { command["expected_generation"] = snapshot["generation"]; command["expected_instance"] = snapshot["instance"] }
            let object = try await exchange(command, with: session)
            guard connected, revision == connectionRevision, observedWrite == writeRevision else { return }
            if pageRead && view != pageRevision { return }

            if ["health", "verify_saved_config"].contains(type), let health = object["health"] as? [String: Any] {
                let unchanged = ["instance", "generation", "network_generation", "sequence", "running"].allSatisfy {
                    guard let a = health[$0] as? NSObject, let b = snapshot[$0] as? NSObject else { return false }
                    return a == b
                }
                if !unchanged {
                    readingRevision = nil
                    await self.command("snapshot", automatic: automatic)
                } else if type == "health" && observeCounters {
                    let update = ConnectionPage.counters(health, since: snapshot)
                    if !update.isEmpty { snapshot.merge(update) { _, new in new } }
                }
                return
            }

            let candidate = pageRead ? snapshot : (object["snapshot"] as? [String: Any])
            guard var next = candidate,
                  let scope = ConnectionPage.Scope(next),
                  let nextSequence = (next["sequence"] as? NSNumber)?.uint64Value else {
                throw ProfileStore.failure("控制回执不完整，请只读核对")
            }
            let previousScope = ConnectionPage.Scope(snapshot)
            if measurement && scope != previousScope { return }
            let previousSequence = (snapshot["sequence"] as? NSNumber)?.uint64Value ?? 0
            guard scope.instance != previousScope?.instance || nextSequence >= previousSequence else { return }
            accepted = mutation
            if type == "upload_limit" && (limitDraft, limitUnit) == submittedLimit { limitDraft = ""; limitBase = nil }
            if connectionsVisible {
                fetchingPage = true
                if connectionPage?.scope != scope { connectionPage = nil }
                let after = pageRead ? values["after"] as? NSNumber : connectionPage?.after
                let detail: [String: Any]
                if pageRead { detail = object }
                else { detail = try await exchange(ConnectionPage.request(next, after: after), with: session) }
                guard connected, revision == connectionRevision, observedWrite == writeRevision,
                      view == pageRevision, previousScope == ConnectionPage.Scope(snapshot),
                      previousSequence == ((snapshot["sequence"] as? NSNumber)?.uint64Value ?? 0) else { return }
                guard let page = detail["flow_page"] as? [String: Any] else { throw ProfileStore.failure("连接详情未确认") }
                if let health = page["health"] as? [String: Any], ConnectionPage.Scope(health) != scope { connectionPage = nil }
                let confirmedPage = try ConnectionPage(page, base: next, requested: after)
                confirmedPage.updateCounters(&next)
                connectionPage = confirmedPage
                connectionNotice = confirmedPage.rows.isEmpty && after != nil ? "本页连接已结束，可返回首页" :
                    (type == "close_flow" ? "关闭请求已受理，连接以最新列表为准" : "")
            }
            if scope != previousScope {
                probe = "未测量（配置或网络已变化）"
            } else if next["backpressure"] == nil || next["backpressure"] is NSNull {
                next["backpressure"] = snapshot["backpressure"]
                if var resources = next["resources"] as? [String:Any],
                   let old = snapshot["resources"] as? [String:Any], let remote = old["remote"] {
                    resources["remote"] = remote
                    next["resources"] = resources
                }
            }
            if !confirmed || scope != previousScope {
                next.removeValue(forKey: "application_upload_rate")
                next.removeValue(forKey: "application_download_rate")
            }
            if !(snapshot as NSDictionary).isEqual(to: next) { snapshot = next }
            if !confirmed { confirmed = true }
            if !pageRead { lastSnapshot = uptime() }
            let updated = "VPN 已连接"
            if status != updated { status = updated }
            if let measured = object["probe"] as? [String: Any] {
                let source = measured["cached"] as? Bool == true ? "缓存结果" : "本次测量"
                probe = "\(measured["node"] ?? "") / \(measured["protocol"] ?? "") / \(measured["carrier"] ?? "")：\(measured["delay_ms"] ?? 0) ms（\(source)，来源：\(measured["source"] ?? "未知")，返回时样本年龄 \(measured["age_ms"] ?? 0) ms；HTTP 响应，UDP 质量另计）"
            }
            if !automatic && !reconcile && !error.isEmpty { error = "" }
        } catch is CancellationError {
            if mutation && connected && revision == connectionRevision && observedWrite == writeRevision {
                confirmed = false
                self.error = accepted ? "操作已受理，请只读核对最新状态" : "操作等待已取消，结果未知；请只读核对，勿重复操作"
            }
        } catch {
            guard connected, revision == connectionRevision, observedWrite == writeRevision else { return }
            guard ((snapshot["sequence"] as? NSNumber)?.uint64Value ?? 0) <= observedSequence else { return }
            if fetchingPage && view != pageRevision { return }
            confirmed = false; status = "VPN 已连接，核心状态未知待核对；保留上次确认数据与草稿"
            if fetchingPage {
                connectionNotice = (accepted ? "操作已受理。" : "") + "连接详情未确认，请只读核对"
                return
            }
            self.error = error.localizedDescription
            if !read {
                // Read-only reconciliation after a missing reply or a stale precondition.
                await command("snapshot")
            }
        }
    }
}

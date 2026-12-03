import SwiftUI
import NetworkExtension
import UniformTypeIdentifiers

@MainActor final class Model: ObservableObject {
    @Published var snapshot: [String: Any] = [:]
    @Published var status = "未连接"
    @Published var error = ""
    @Published var busy = false
    private var manager: NETunnelProviderManager?
    private var observer: NSObjectProtocol?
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
        switch manager?.connection.status {
        case .connected: status = "运行中"
        case .connecting, .reasserting: status = "正在连接"
        case .disconnecting: status = "正在断开"
        default: status = "已断开"; snapshot = [:]
        }
    }
    func toggle() async {
        guard !busy, let manager else { return }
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
    func command(_ type: String, values: [String: Any] = [:]) async {
        guard let session = manager?.connection as? NETunnelProviderSession, connected else { return }
        do {
            var command = values; command["type"] = type
            if type != "snapshot" { command["expected_generation"] = snapshot["generation"] }
            let data = try JSONSerialization.data(withJSONObject: ["version": 1, "command": command])
            let response: Data? = try await withCheckedThrowingContinuation { continuation in
                do { try session.sendProviderMessage(data) { continuation.resume(returning: $0) } }
                catch { continuation.resume(throwing: error) }
            }
            guard let response, let object = try JSONSerialization.jsonObject(with: response) as? [String: Any] else { throw ProfileStore.failure("控制通道关闭") }
            if let message = object["error"] as? String { throw ProfileStore.failure(message) }
            snapshot = object["snapshot"] as? [String: Any] ?? [:]
            if type != "snapshot" { error = "" }
        } catch { self.error = error.localizedDescription }
    }
}

@main struct PassGoApp: App {
    var body: some Scene { WindowGroup { ContentView() } }
}

private struct ContentView: View {
    @StateObject private var model = Model()
    @Environment(\.scenePhase) private var scene
    @State private var importing = false
    @State private var secrets = ""
    var body: some View {
        TabView {
            DashboardView(model: model).tabItem { Label("仪表盘", systemImage: "gauge") }
            ProxiesView(model: model).tabItem { Label("代理", systemImage: "network") }
            profiles.tabItem { Label("配置", systemImage: "doc") }
            ToolsView(model: model).tabItem { Label("工具", systemImage: "wrench") }
        }
        .frame(minWidth: 320, minHeight: 440)
        .fileImporter(isPresented: $importing, allowedContentTypes: [.data]) { result in
            do { try ProfileStore.saveProfile(result.get()); model.error = "配置已导入" }
            catch { model.error = "配置导入失败" }
        }
        .task { await model.load() }
        .task(id: scene) {
            while !Task.isCancelled && scene == .active {
                await model.command("snapshot")
                try? await Task.sleep(nanoseconds: 1_000_000_000)
            }
        }
    }
    private var profiles: some View {
        Form {
            Button("导入 TOML 配置") { importing = true }
            SecureField("凭据 JSON", text: $secrets)
            Button("保存凭据") {
                do { try ProfileStore.saveSecrets(secrets); secrets = ""; model.error = "凭据已保存" }
                catch { model.error = error.localizedDescription }
            }
            Text(model.error)
        }.disabled(model.active)
    }
}

private struct DashboardView: View {
    @ObservedObject var model: Model
    var body: some View {
        Form {
            Text(model.status)
            Text("上传 " + String(describing: model.snapshot["application_upload_bytes"] ?? 0) + " B")
            Text("下载 " + String(describing: model.snapshot["application_download_bytes"] ?? 0) + " B")
            Button(model.active ? "断开" : "连接") { Task { await model.toggle() } }.disabled(model.busy)
            if !model.error.isEmpty { Text(model.error).foregroundColor(.red) }
        }
    }
}

private struct ProxiesView: View {
    @ObservedObject var model: Model
    private var nodes: [String] { model.snapshot["nodes"] as? [String] ?? [] }
    var body: some View {
        Form {
            Text("协议策略：" + (model.snapshot["protocol_strategy"] as? String ?? "未连接"))
            ForEach(["anchor", "quota", "folio"], id: \.self) { name in
                Button(name) { Task { await model.command("select", values: ["protocol": name, "strategy": "selector"]) } }
            }
            Button("自动选择协议") { Task { await model.command("select", values: ["protocol": "anchor", "strategy": "auto"]) } }
            ForEach(nodes, id: \.self) { name in
                Button(name) { Task { await model.command("select_node", values: ["name": name, "strategy": "selector"]) } }
            }
        }.disabled(!model.connected)
    }
}

private struct ToolsView: View {
    @ObservedObject var model: Model
    private var flows: [[String: Any]] { model.snapshot["flows"] as? [[String: Any]] ?? [] }
    private func description(_ flow: [String: Any]) -> String {
        let protocolName = flow["protocol"] as? String ?? ""
        let node = flow["node_family"] as? String ?? ""
        let target = flow["target_family"] as? String ?? "未验证"
        return protocolName + " / " + node + " → " + target
    }
    var body: some View {
        Form {
            Text("到节点地址族：" + (model.snapshot["node_family"] as? String ?? "未连接"))
            ForEach(["auto", "ipv4-only", "ipv6-only"], id: \.self) { family in
                Button(family) { Task { await model.command("family", values: ["family": family]) } }
            }
            Text("出口模式：" + (model.snapshot["outbound_mode"] as? String ?? "未连接"))
            ForEach(["rule", "global", "direct"], id: \.self) { mode in
                Button(mode) { Task { await model.command("outbound_mode", values: ["mode": mode]) } }
            }
            ForEach(flows.indices, id: \.self) { index in
                Text(description(flows[index]))
                Button("关闭连接") { Task { await model.command("close_flow", values: ["flow_id": flows[index]["id"] ?? 0]) } }
            }
        }.disabled(!model.connected)
    }
}

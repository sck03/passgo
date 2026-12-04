import SwiftUI
import NetworkExtension
import UniformTypeIdentifiers


@main struct PassGoApp: App {
    var body: some Scene { WindowGroup { ContentView() } }
}

private struct ContentView: View {
    @StateObject private var model = Model()
    @Environment(\.scenePhase) private var scene
    @State private var secrets = ""
    var body: some View {
        TabView {
            DashboardView(model: model).tabItem { Label("仪表盘", systemImage: "gauge") }
            ProxiesView(model: model).tabItem { Label("代理", systemImage: "network") }
            profiles.tabItem { Label("配置", systemImage: "doc") }
            ToolsView(model: model).tabItem { Label("工具", systemImage: "wrench") }
        }
        .frame(minWidth: 320, minHeight: 440)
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
            Text("订阅更新：" + (model.snapshot["subscription_update_status"] as? String ?? "未连接"))
            Button("刷新订阅节点") { Task { await model.command("update_subscription") } }
                .disabled(!model.connected || model.snapshot["subscription_configured"] as? Bool != true || model.snapshot["subscription_update_running"] as? Bool == true)
            ProfileImport(active: model.active)
            ProfileEditor(active: model.active)
            RuleEditor(active: model.active)
            SecureField("凭据 JSON", text: $secrets).disabled(model.active)
            Button("保存凭据") {
                do { try ProfileStore.saveSecrets(secrets); secrets = ""; model.error = "凭据已保存" }
                catch { model.error = error.localizedDescription }
            }.disabled(model.active)
            Text(model.error)
        }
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
            ForEach(["selector", "fallback", "urltest", "auto"], id: \.self) { strategy in
                Button("协议组 · " + strategy) { Task { await model.command("select", values: ["protocol": (model.snapshot["protocol_order"] as? [String])?.first ?? "anchor", "strategy": strategy]) } }
            }
            Text("节点策略：" + (model.snapshot["node_strategy"] as? String ?? "未连接"))
            ForEach(["selector", "fallback", "urltest", "auto"], id: \.self) { strategy in
                Button("节点组 · " + strategy) { if let name = nodes.first { Task { await model.command("select_node", values: ["name": name, "strategy": strategy]) } } }.disabled(nodes.isEmpty)
            }
            ForEach(nodes, id: \.self) { name in
                Button(name) { Task { await model.command("select_node", values: ["name": name, "strategy": "selector"]) } }
            }
        }.disabled(!model.connected || model.busy)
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
                    .accessibilityLabel("关闭连接 \(flows[index]["id"] ?? 0)：" + description(flows[index]))
            }
        }.disabled(!model.connected)
    }
}

import SwiftUI
import NetworkExtension
import UniformTypeIdentifiers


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
            Text("订阅更新：" + (model.snapshot["subscription_update_status"] as? String ?? "未连接"))
            Button("刷新订阅节点") { Task { await model.command("update_subscription") } }
                .disabled(!model.connected || model.snapshot["subscription_configured"] as? Bool != true || model.snapshot["subscription_update_running"] as? Bool == true)
            Button("导入 TOML 配置") { importing = true }.disabled(model.active)
            ProfileEditor(active: model.active)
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
                    .accessibilityLabel("关闭连接 \(flows[index]["id"] ?? 0)：" + description(flows[index]))
            }
        }.disabled(!model.connected)
    }
}

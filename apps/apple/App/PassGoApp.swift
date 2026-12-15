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
                await model.poll()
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
            Text("本地文件：\((try? ProfileStore.directory.appendingPathComponent("client.toml")).map { FileManager.default.fileExists(atPath:$0.path) } == true ? "已保存" : "未保存")；核心应用：\(model.snapshot["generation"] ?? "未确认")；系统 VPN 接管：\(model.connected ? "已确认" : "未确认")")
            Text("上传 " + String(describing: model.snapshot["application_upload_bytes"] ?? 0) + " B")
            Text("下载 " + String(describing: model.snapshot["application_download_bytes"] ?? 0) + " B")
            Text("应用速率 ↑ \((model.snapshot["application_upload_rate"] as? NSNumber)?.stringValue ?? "待采样") / ↓ \((model.snapshot["application_download_rate"] as? NSNumber)?.stringValue ?? "待采样") B/s")
            if let fake = model.snapshot["fake_ip"] as? [String: Any] {
                Text("FakeIP \(String(describing: fake["used"] ?? "未知")) / \(String(describing: fake["capacity"] ?? "未知")) · \(String(describing: fake["state"] ?? "未知"))")
            }
            Button(model.active ? "断开" : "连接") { Task { await model.toggle() } }.disabled(model.busy && !model.active)
            if !model.error.isEmpty { Text(model.error).foregroundColor(.red) }
        }
    }
}

private struct ProxiesView: View {
    @ObservedObject var model: Model
    private var nodes: [String] { model.snapshot["nodes"] as? [String] ?? [] }

    private var groups: [[String:Any]] { model.snapshot["proxy_groups"] as? [[String:Any]] ?? [] }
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
            ForEach(Array(groups.enumerated()), id: \.offset) { _, group in
                let name = group["name"] as? String ?? ""
                let strategy = group["strategy"] as? String ?? ""
                Section(name + " · " + strategy) {
                    ForEach(group["member_indices"] as? [Int] ?? [], id: \.self) { index in
                        if nodes.indices.contains(index) {
                            let member = nodes[index]
                            let selected = group["selected_index"] as? Int == index
                            if strategy == "manual" {
                                Button(member + (selected ? "（已确认）" : "")) { Task { await model.command("select_group", values:["group":name,"member":member]) } }.disabled(selected)
                            } else { Text(member) }
                        }
                    }
                }
            }
        }.disabled(!model.connected || model.busy)
    }
}

private struct ToolsView: View {
    @State private var uploadLimit = ""
    @State private var testNode = ""
    @State private var testProtocol = ""
    @State private var flowFilter = ""
    @ObservedObject var model: Model
    private var nodes: [String] { model.snapshot["nodes"] as? [String] ?? [] }
    private var protocols: [String] { (model.snapshot["protocol_order"] as? [String] ?? []).map { $0.lowercased() } }
    private struct Connection: Identifiable {
        let instance: String
        let number: UInt64
        let flow: [String: Any]
        var id: String { "\(instance):\(number)" }
    }
    private var flows: [Connection] {
        guard let instance = model.snapshot["instance"] as? String else { return [] }
        let records = model.snapshot["flows"] as? [[String: Any]] ?? []
        return records.compactMap { flow in
            guard let number = (flow["id"] as? NSNumber)?.uint64Value else { return nil }
            let path = flow["selection_reason"] as? String == "DIRECT_RULE" ? "直连 direct" : "代理 proxy"
            let fields = ["node", "protocol", "carrier", "mode", "node_family", "target_family"].compactMap { flow[$0] as? String }
            guard flowFilter.isEmpty || ([path, String(number)] + fields).contains(where: { $0.localizedCaseInsensitiveContains(flowFilter) }) else { return nil }
            return Connection(instance: instance, number: number, flow: flow)
        }
    }
    private func selection(_ flow: [String:Any]) -> String {
        let labels=model.snapshot["selection_reasons"] as? [String:String] ?? [:]
        return (flow["selection_reason"] as? String ?? "").split(separator:";").prefix(2).map { part in
            let code=String(part.split(separator:":").last ?? part)
            let prefix=part.hasPrefix("node:") ? "节点：" : part.hasPrefix("path:") ? "协议：" : ""
            return prefix+(labels[code] ?? "选择依据未知")
        }.joined(separator:"；")
    }
    private func description(_ flow: [String: Any]) -> String {
        let protocolName = flow["protocol"] as? String ?? ""
        let node = flow["node_family"] as? String ?? ""
        let target = flow["target_family"] as? String ?? "未验证"
        let carrier = flow["carrier"] as? String ?? "未知"
        return "\(protocolName) / \(carrier) · \(node) → \(target)"
    }
    @ViewBuilder private func connectionRow(_ item: Connection) -> some View {
        let flow = item.flow
        Text(description(flow))
        Text(selection(flow))
        if let payload = flow["negotiated_payload"] as? Int {
            Text("\(flow["mode"] ?? "未知") 协商载荷上限 \(payload) B")
        }
        if let d = flow["datagrams"] as? [String: Any] {
            Text("提交 \(d["sent"] ?? 0) · 匹配 \(d["received"] ?? 0) · 激活前丢弃 \(d["inactive_dropped"] ?? "未知")")
            Text("队列丢弃 \(d["queue_dropped"] ?? 0) · 应用丢弃 \(d["application_dropped"] ?? 0)")
        }
        Button("关闭连接") { Task {
            guard model.snapshot["instance"] as? String == item.instance else { return }
            await model.command("close_flow", values: ["flow_id": item.number])
        }}.disabled(!model.confirmed).accessibilityLabel("关闭连接 \(item.number)：" + description(flow))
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
            Text("共享上限：\(model.snapshot["upload_bytes_per_second"] ?? 0) B/s；预算：\(model.snapshot["upload_bytes"] ?? 0) B。WAN 未测量。")
            TextField("共享上限 B/s", text: $uploadLimit)
            Button("应用共享上限") { if let value = UInt64(uploadLimit) { Task { await model.command("upload_limit", values: ["bytes_per_second":value]) } } }.disabled(!(1024...1000000000).contains(UInt64(uploadLimit) ?? 0))
            Button(model.snapshot["adaptive_upload"] as? Bool == true ? "关闭大流退让" : "开启大流退让") { Task { await model.command("adaptive_upload", values:["enabled": !(model.snapshot["adaptive_upload"] as? Bool ?? false)]) } }
            Button("更新规则") { Task { await model.command("update_rules") } }
            Text("规则更新：" + (model.snapshot["rule_update_status"] as? String ?? "未知"))
            Picker("测试节点", selection: $testNode) {
                Text("请选择节点").tag("")
                ForEach(nodes, id: \.self) { Text($0).tag($0) }
            }
            Picker("测试协议", selection: $testProtocol) {
                Text("请选择协议").tag("")
                ForEach(protocols, id: \.self) { Text($0).tag($0) }
            }
            Button(model.measuring ? "正在测量，仍可断开" : "测试所选节点与协议") {
                Task { await model.command("test_node", values:["name":testNode, "protocol":testProtocol]) }
            }.disabled(model.measuring || model.snapshot["url_test"] as? [String: Any] == nil || !nodes.contains(testNode) || !protocols.contains(testProtocol))
            if model.snapshot["url_test"] as? [String: Any] == nil { Text("测速不可用：请先在配置编辑器启用 URLTest 并设置测试地址。") }
            Text(model.snapshot["selection_policy"] as? String ?? "请刷新核心以查看选路说明")
            Text("测量不修改策略；活动连接的实际路径在连接详情中显示。")
            Text(model.probe)
            if let r = model.snapshot["resources"] as? [String: Any] {
                Text(r["limits"] as? String ?? "")
                if let capabilities = r["capabilities"] as? [String: String] {
                    ForEach(capabilities.keys.sorted(), id: \.self) { key in Text(capabilities[key] ?? "") }
                }
                if let d = r["udp_ingress"] as? [String: Any] {
                    Text("包入口拒绝分类：\(String(describing: d["packet_rejections"] ?? "无"))")
                    Text("本机 UDP 入口丢弃 \(d["packets"] ?? 0) 包 / \(d["bytes"] ?? 0) B；队列满 \(d["queue_full"] ?? 0)，队列关闭 \(d["queue_closed"] ?? 0)，关联上限 \(d["flow_limit"] ?? 0)，DNS 名额 \(d["dns_limit"] ?? 0)")
                }
                Text("资源占用：业务 \(r["flows_used"] ?? 0)/\(r["flows_limit"] ?? 0)（含建连），测速 \(r["measurements_used"] ?? 0)/\(r["measurements_limit"] ?? 0)，配置操作 \(r["commands_used"] ?? 0)/\(r["commands_limit"] ?? 0)")
            }
            if let measurements = model.snapshot["url_test"] as? [String: Any] {
                Text("按需测量有效期 \(measurements["interval_secs"] ?? 0) 秒，容差 \(measurements["tolerance_ms"] ?? 0) ms。仅影响新连接；空闲时不探测，已有连接保持原路径。")
                let samples = measurements["samples"] as? [[String: Any]] ?? []
                Text("测量摘要显示 \(samples.count)/\(measurements["total"] ?? 0)；其余节点可单独测量。")
                ForEach(samples.indices, id: \.self) { index in
                    let sample = samples[index]
                    Text("\(sample["node"] ?? "") / \(sample["protocol"] ?? "") / \(sample["carrier"] ?? "") · \(sample["delay_ms"] ?? "未知") ms · \(sample["age_ms"] ?? "未知") ms 前 · \(sample["fresh"] as? Bool == true ? "有效" : "已过期或未测量") · \(sample["reason"] ?? "") · 来源：\(sample["source"] ?? "未知")")
                }
            }
            ForEach((model.snapshot["paths"] as? [[String: Any]] ?? []).indices, id: \.self) { index in
                let path = (model.snapshot["paths"] as? [[String: Any]] ?? [])[index]
                Text("\(path["node"] ?? "") / \(path["carrier"] ?? "")：\(path["reason"] ?? "未知")")
                Text("原生载荷上限 \((path["native_payload"] as? Int).map(String.init) ?? "未知") B；可靠载包本地上限 \((path["reliable_payload"] as? Int).map(String.init) ?? "未知") B（未知/过期见原因，关联以协商值为准）；\(path["udp_reason"] ?? "未测量")")
                Text("对端协议 \((path["protocols"] as? [String] ?? []).joined(separator: " / "))；原生 UDP \((path["native_udp"] as? Bool).map { $0 ? "支持" : "不支持" } ?? "未验证")，修复 \((path["folio_repair"] as? Bool).map { $0 ? "支持" : "不支持" } ?? "未验证")，续接 \((path["anchor_resume"] as? Bool).map { $0 ? "支持" : "不支持" } ?? "未验证")")
            }
            ForEach((model.snapshot["cooldowns"] as? [[String: Any]] ?? []).indices, id: \.self) { index in
                let item = (model.snapshot["cooldowns"] as? [[String: Any]] ?? [])[index]
                Text("\(item["layer"] ?? "")：冷却 \(item["cooling_scopes"] ?? 0) 个业务作用域，等待确认 \(item["awaiting_confirmation_scopes"] ?? 0)；不代表节点整体不可用")
            }
            ForEach((model.snapshot["events"] as? [[String: Any]] ?? []).indices, id: \.self) { index in
                Text(((model.snapshot["events"] as? [[String: Any]] ?? [])[index]["reason"] as? String) ?? "未知")
            }
            TextField("筛选路径、节点、协议或地址族", text: $flowFilter)
            ForEach(flows) { item in connectionRow(item) }
        }.disabled(!model.connected || model.snapshot.isEmpty || model.busy)
    }
}

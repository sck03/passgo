import SwiftUI
import NetworkExtension
import UniformTypeIdentifiers


let strategyLabels = ["manual":"手动选择", "fallback":"顺序回退", "urltest":"响应延迟优选", "auto":"自动"]

@main struct PassGoApp: App {
    var body: some Scene { WindowGroup { ContentView() } }
}

private struct ContentView: View {
    @StateObject private var model = Model()
    @Environment(\.scenePhase) private var scene
    @State private var secrets = ""
    @State private var savingSecrets = false
    @State private var secretsStatus = ""
    @State private var selection = 0
    @State private var showConnections = false
    @State private var flowFilter = ""
    @State private var inspectedNode = ""
    @State private var inspectedFlow: String?
    @State private var tools = ToolSelection()
    private let titles = ["仪表盘", "代理", "配置", "工具"]
    private let symbols = ["gauge", "network", "doc.text", "wrench.and.screwdriver"]
    @Environment(\.horizontalSizeClass) private var sizeClass
    private var wide: Bool { sizeClass == .regular }
    @ViewBuilder private func page(_ index: Int) -> some View {
        switch index {
        case 0: DashboardView(model: model, openConnections: { showConnections = true })
        case 1: ProxiesView(model: model, inspectedNode: $inspectedNode)
        case 2: profiles
        default: ToolsView(selection: $tools, model: model, openConnections: { showConnections = true })
        }
    }
    var body: some View {
        Group {
            if wide {
                NavigationSplitView {
                    List(titles.indices, id: \.self, selection: Binding<Int?>(get: { selection }, set: { selection = $0 ?? selection })) { index in
                        Label(titles[index], systemImage: symbols[index]).tag(index)
                            .accessibilityIdentifier("navigation-\(index)")
                    }.navigationTitle("PassGo")
                } detail: {
                    page(selection).frame(maxWidth: .infinity, alignment: .topLeading).navigationTitle(titles[selection])
                }
            } else {
                TabView(selection: $selection) {
                    ForEach(titles.indices, id: \.self) { index in
                        NavigationStack {
                            page(index).navigationTitle(index == 0 ? "PassGo" : titles[index])
                        }.tabItem { Label(titles[index], systemImage: symbols[index]) }.tag(index)
                    }
                }
            }
        }
        .fullScreenCover(isPresented: $showConnections) {
            ConnectionsView(model: model, flowFilter: $flowFilter, inspectedFlow: $inspectedFlow)
        }
        .onChange(of: showConnections) { visible in
            model.showConnections(visible)
            if !visible { inspectedFlow = nil }
        }
        .formStyle(.grouped)
        .tint(.indigo)
        .task { await model.load() }
        .onChange(of: scene) { phase in
            if phase == .active { model.foreground() }
        }
        .task(id: scene == .active ? (showConnections ? 5 : selection + 1) : 0) {
            var first = true
            while !Task.isCancelled && scene == .active {
                await model.poll(connections: showConnections, first: first, dashboard: selection == 0)
                first = false
                try? await Task.sleep(nanoseconds: 1_000_000_000)
            }
        }
    }
    private var profiles: some View {
        Form {
            Section("订阅") {
                LabeledContent("更新状态", value: model.snapshot["subscription_update_status"] as? String ?? "未连接")
                Button("刷新订阅节点") { Task { await model.command("update_subscription") } }
                    .accessibilityIdentifier("subscription-update")
                    .disabled(!model.confirmed || model.busy || model.snapshot["subscription_configured"] as? Bool != true || model.snapshot["subscription_update_running"] as? Bool == true)
            }
            Section("配置文件与备份") { ProfileImport(active: model.active) }
            ProfileEditor(active: model.active)
            Section("路由规则") {
                RuleEditor(active: model.active)
                let resources = model.snapshot["resources"] as? [String: Any]
                let capabilities = resources?["capabilities"] as? [String: String]
                Text(capabilities?["process_identity"] ?? "进程规则可编辑，当前核心的进程识别能力待确认")
                    .font(.footnote).foregroundStyle(.secondary)
            }
            Section("节点凭据") {
                SecureField("节点认证信息（JSON）", text: Binding(get: { secrets }, set: {
                    if ProfileStore.acceptsSecrets($0) { secrets = $0 }
                }))
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                Text("完整 VPS 订阅已包含认证信息，无需另填。仅自建配置需要此项，名称须与节点的凭据标识一致。")
                    .font(.caption)
                Button(savingSecrets ? "正在保存凭据" : "保存凭据", action: saveSecrets)
                    .disabled(secrets.isEmpty || savingSecrets)
                if !secretsStatus.isEmpty { Text(secretsStatus).font(.footnote) }
            }.disabled(model.active)
            if !model.error.isEmpty { Text(model.error) }
        }.formStyle(.grouped)
    }
    @MainActor private func saveSecrets() {
        guard !model.active, !savingSecrets, !secrets.isEmpty else { return }
        let submitted = secrets
        savingSecrets = true
        secretsStatus = ""
        Task {
            defer { savingSecrets = false }
            do {
                try await Task.detached(priority: .userInitiated) { try ProfileStore.saveSecrets(submitted) }.value
                if secrets == submitted { secrets = "" }
                secretsStatus = "凭据已保存"
            } catch { secretsStatus = error.localizedDescription }
        }
    }
}


private struct ProxiesView: View {
    @ObservedObject var model: Model
    @Binding var inspectedNode: String
    @Environment(\.dynamicTypeSize) private var typeSize
    private var selected: String? { nodes.contains(inspectedNode) ? inspectedNode : nodes.first }
    private var catalog: [LiveDiagnostics.ProtocolOption] { LiveDiagnostics.protocols(model.snapshot) }
    private var nodes: [String] { model.snapshot["nodes"] as? [String] ?? [] }

    private struct Member: Identifiable {
        let id: Int
        let name: String
        let selected: Bool
    }
    private struct Group: Identifiable {
        let id: Int
        let name: String
        let strategy: String
        let members: [Member]
    }
    private var groups: [Group] {
        let available = nodes
        let records = model.snapshot["proxy_groups"] as? [[String: Any]] ?? []
        return records.enumerated().map { index, record in
            let selected = record["selected_index"] as? Int
            let members = (record["member_indices"] as? [Int] ?? []).compactMap { member -> Member? in
                guard available.indices.contains(member) else { return nil }
                return Member(id: member, name: available[member], selected: selected == member)
            }
            return Group(id: index, name: record["name"] as? String ?? "", strategy: record["strategy"] as? String ?? "", members: members)
        }
    }
    private var firstProtocol: String? { (model.snapshot["protocol_order"] as? [String])?.first }
    private struct StrategyOption: Identifiable {
        let id: String
        let label: String
        let reason: String?
    }
    private var choices: [StrategyOption] {
        (model.snapshot["strategy_catalog"] as? [[String: Any]] ?? []).compactMap { entry in
            guard let key = entry["key"] as? String, let label = entry["label"] as? String else { return nil }
            return StrategyOption(id: key, label: label, reason: entry["unavailable"] as? String)
        }
    }
    private func strategyMenu(_ key: String, title: String, member: String?) -> some View {
        let strategy = model.snapshot[key + "_strategy"] as? String ?? ""
        return Menu(title + " · " + (choices.first { $0.id == strategy }?.label ?? "未知")) {
            ForEach(choices) { entry in
                Button(entry.label) {
                    let choice = entry.id
                    guard let member else { return }
                    Task {
                        if key == "node" { await model.command("select_node", values: ["name":member, "strategy":choice]) }
                        else { await model.command("select", values: ["protocol":member, "strategy":choice]) }
                    }
                }.disabled(entry.reason != nil)
            }
        }.disabled(member == nil)
    }
    var body: some View {
        GeometryReader { bounds in
            let split = bounds.size.width >= 680 && !typeSize.isAccessibilitySize
            HStack(spacing: 0) {
                if split {
                    List {
                        Section("查看节点") {
                            ForEach(nodes, id: \.self) { name in
                                Button { inspectedNode = name } label: {
                                    HStack {
                                        Text(name).fixedSize(horizontal: false, vertical: true)
                                        Spacer()
                                        if selected == name { Image(systemName: "checkmark") }
                                    }
                                }.accessibilityAddTraits(selected == name ? .isSelected : [])
                            }
                        }
                    }.frame(width: bounds.size.width * 0.36)
                }
                Form {
                    Section("默认节点") {
                        strategyMenu("node", title: "节点策略", member: nodes.first)
                        LabeledContent("当前首选", value: nodes.first ?? "未配置")
                            .accessibilityIdentifier("proxy-current-node")
                        if !split {
                            Menu("查看节点 · " + (selected ?? "未知")) {
                                ForEach(nodes, id: \.self) { name in
                                    Button(name) { inspectedNode = name }
                                }
                            }
                        }
                    }
                    if let selected { nodeDetails(selected) }
                    protocolSection
                    ForEach(choices) { entry in
                        if let reason = entry.reason { Text(entry.label + " · " + reason).font(.footnote) }
                    }
                    ForEach(groups) { group in groupSection(group) }
                    if !model.error.isEmpty { Text(model.error).foregroundStyle(.red) }
                }.formStyle(.grouped).disabled(!model.connected || !model.confirmed || model.busy)
            }
        }
    }
    private func nodeDetails(_ name: String) -> some View {
        let pinned = model.snapshot["node_strategy"] as? String == "manual" && nodes.first == name
        let paths = (model.snapshot["paths"] as? [[String: Any]] ?? []).filter { $0["node"] as? String == name }
        return Section("节点详情") {
            Text(name).font(.headline).textSelection(.enabled)
            Button(pinned ? "已固定此节点" : "固定为默认节点") {
                Task { await model.command("select_node", values: ["name": name, "strategy": "manual"]) }
            }.disabled(pinned)
            if paths.isEmpty { Text("尚无路径观测").foregroundStyle(.secondary) }
            ForEach(paths.indices, id: \.self) { index in
                let path = paths[index]
                Text("\(path["carrier"] ?? "未知") · \(LiveDiagnostics.delivery(path)) · \(path["reason"] ?? "未知")")
                    .font(.footnote)
            }
        }
    }
    private var protocolSection: some View {
        Section("默认协议") {
            strategyMenu("protocol", title: "协议策略", member: firstProtocol)
            Menu("手动协议 · " + ControlContract.protocolLabel(firstProtocol ?? "未知")) {
                ForEach(catalog) { entry in
                    Button(entry.label + " · " + entry.status) {
                        Task { await model.command("select", values: ["protocol": entry.id, "strategy": "manual"]) }
                    }.disabled(!entry.selectable)
                }
            }.disabled(catalog.isEmpty)
            DisclosureGroup("协议能力说明") {
                ForEach(catalog) { entry in
                    Text(entry.label + " · " + entry.status).font(.headline)
                    Text(entry.description).font(.footnote).foregroundStyle(.secondary)
                }
            }
        }
    }
    private func groupSection(_ group: Group) -> some View {
        Section(group.name + " · " + (strategyLabels[group.strategy] ?? group.strategy)) {
            ForEach(group.members) { member in
                if group.strategy == "manual" {
                    Button(member.name + (member.selected ? "（已确认）" : "")) {
                        Task { await model.command("select_group", values: ["group": group.name, "member": member.name]) }
                    }.disabled(member.selected)
                } else { Text(member.name) }
            }
        }
    }
}

private struct ToolSelection {
    var panel = 0
    var testNode = ""
    var testProtocol = ""
}

private struct ToolsView: View {
    @Binding var selection: ToolSelection
    @ObservedObject var model: Model
    let openConnections: () -> Void
    @Environment(\.dynamicTypeSize) private var typeSize
    private var category: some View {
        Picker("工具分类", selection: $selection.panel) {
            Text("网络").tag(0)
            Text("测量").tag(1)
            Text("诊断").tag(2)
            Text("日志").tag(3)
        }.accessibilityIdentifier("tools-category")
    }
    private var nodes: [String] { model.snapshot["nodes"] as? [String] ?? [] }
    private var protocols: [String] { (model.snapshot["protocol_order"] as? [String] ?? []).map { $0.lowercased() } }
    var body: some View {
        Form {
            if typeSize.isAccessibilitySize { category.pickerStyle(.menu) }
            else { category.pickerStyle(.segmented) }
            switch selection.panel {
            case 0: network
            case 1: Section("按需测量") { measurement }.disabled(!model.confirmed || model.busy)
            case 3: LifecycleLogView()
            default:
                Button("活动连接", action: openConnections)
                Section("资源与诊断") { diagnostics }
            }
            if !model.error.isEmpty { Text(model.error).foregroundColor(.red) }
        }.formStyle(.grouped)
    }
    private var network: some View {
        Section("网络与带宽") {
            let profiles=["bypass-cn":"大陆直连","proxy-all":"全部代理","balanced":"默认规则"]
            let profile=model.snapshot["routing_profile"] as? String ?? ""
            Menu("中国大陆流量 · " + (profiles[profile] ?? "未知")) {
                ForEach(["bypass-cn","proxy-all","balanced"],id:\.self) {value in
                    Button(profiles[value] ?? value) {Task {await model.command("routing",values:["profile":value])}}
                }
            }.disabled(model.snapshot["routing_profile"] == nil)
            let families = ["auto": "自动", "ipv4-only": "仅 IPv4", "ipv6-only": "仅 IPv6"]
            let current = model.snapshot["node_family"] as? String ?? ""
            Menu("到节点地址族 · " + (families[current] ?? "未知")) {
                ForEach(["auto", "ipv4-only", "ipv6-only"], id: \.self) { family in
                    Button(families[family] ?? family) { Task { await model.command("family", values: ["family": family]) } }
                }
            }
            LabeledContent("共享上限", value: model.limitText)
            LabeledContent("大流有效上限", value: trafficText(model.snapshot, "bulk_bytes_per_second", rate: true))
            LabeledContent("网络监视", value: (model.snapshot["network_monitor_active"] as? Bool).map { $0 ? "运行中" : "未启用" } ?? "未知")
            LabeledContent("已计预算", value: trafficText(model.snapshot, "upload_bytes"))
            let units = model.rates.compactMap { $0["unit"] as? String }
            if !units.isEmpty {
                Picker("限速单位", selection: $model.limitUnit) {
                    ForEach(units, id: \.self) { Text($0) }
                }.disabled(!model.limitDraft.isEmpty)
            }
            TextField("新共享上限 " + model.limitUnit, text: Binding(get: { model.limitDraft }, set: model.editLimit))
            Text("0 不限速，须可换算为整数 B/s；清空后可切换单位").font(.footnote)
            if model.limitConflict { Button("版本已变化，放弃草稿") { model.editLimit("") } }
            Button("应用共享上限") { Task { await model.applyLimit() } }
                .disabled(model.limitConflict || model.limitBytes == nil)
            if let enabled = model.snapshot["adaptive_upload"] as? Bool {
                Toggle("大流退让", isOn: Binding(get: { enabled }, set: { value in
                    Task { await model.command("adaptive_upload", values: ["enabled": value]) }
                }))
            }
            Button("更新规则") { Task { await model.command("update_rules") } }
                .disabled(model.snapshot["rule_update_running"] as? Bool == true)
            LabeledContent("规则更新", value: model.snapshot["rule_update_status"] as? String ?? "未知")
        }.disabled(!model.confirmed || model.busy)
    }
}


private struct ConnectionsView: View {
    @ObservedObject var model: Model
    @Binding var flowFilter: String
    @Binding var inspectedFlow: String?
    @Environment(\.dismiss) private var dismiss
    @Environment(\.dynamicTypeSize) private var typeSize

    var body: some View {
        NavigationStack {
            GeometryReader { bounds in
                let split = bounds.size.width >= 680 && !typeSize.isAccessibilitySize
                let visible = flows
                HStack(spacing: 0) {
                    connectionList(visible, split: split)
                        .frame(width: split ? bounds.size.width * 0.45 : nil)
                    if split {
                        Form {
                            if let item = visible.first(where: { $0.id == inspectedFlow }) {
                                Section("连接详情") {
                                    connectionLabel(item)
                                    connectionRow(item)
                                }
                            } else {
                                Text("选择左侧连接查看详情").foregroundStyle(.secondary)
                            }
                        }
                    }
                }
            }
            .searchable(text: $flowFilter, prompt: "目标、来源、节点或协议")
            .navigationTitle("活动连接")
            .toolbar { ToolbarItem(placement: .confirmationAction) { Button("完成") { dismiss() } } }
        }
    }

    private func connectionList(_ visible: [Connection], split: Bool) -> some View {
        List {
            if !model.connectionNotice.isEmpty { Text(model.connectionNotice) }
            if !model.error.isEmpty { Text(model.error).foregroundColor(.red) }
            if !model.confirmed || model.connectionPage == nil {
                Text(model.connectionPage == nil ? "连接详情待核对" : "上次确认的连接详情，操作已暂停")
                Button("只读核对") { Task { await model.command("snapshot") } }.disabled(model.busy)
            }
            if let page = model.connectionPage {
                Text("本页 \(page.rows.count) 条，匹配 \(visible.count) 条，共 \(model.snapshot["flows_total"] ?? "未知") 条")
                    .monospacedDigit()
            }
            HStack {
                Button("首页") { Task { await model.command("flow_page", values: ["after": NSNull()]) } }
                Button("下一页") {
                    guard let cursor = model.connectionPage?.next else { return }
                    Task { await model.command("flow_page", values: ["after": cursor]) }
                }.disabled(model.connectionPage?.next == nil)
            }.buttonStyle(.borderless).disabled(!model.confirmed || model.busy || model.connectionPage == nil)
            if model.confirmed && model.connectionPage != nil && visible.isEmpty {
                Text(flowFilter.isEmpty ? "本页暂无活动连接" : "本页没有匹配的连接")
            }
            ForEach(visible) { item in
                if split {
                    Button { inspectedFlow = item.id } label: {
                        HStack {
                            connectionLabel(item)
                            if inspectedFlow == item.id { Image(systemName: "checkmark") }
                        }
                    }.accessibilityAddTraits(inspectedFlow == item.id ? .isSelected : [])
                } else {
                    DisclosureGroup(isExpanded: Binding(
                        get: { inspectedFlow == item.id },
                        set: { expanded in
                            if expanded { inspectedFlow = item.id }
                            else if inspectedFlow == item.id { inspectedFlow = nil }
                        }
                    )) { connectionRow(item) } label: { connectionLabel(item) }
                }
            }
        }
    }

    private func connectionLabel(_ item: Connection) -> some View {
        VStack(alignment: .leading) {
            Text("#\(item.number) · \(target(item.flow))").font(.headline)
            Text("来源 \(source(item.flow))").font(.subheadline).foregroundStyle(.secondary)
            Text("\(item.flow["node"] ?? "未知") · \(item.flow["protocol"] ?? "未知") / \(item.flow["carrier"] ?? "未知")")
                .font(.caption).foregroundStyle(.secondary)
            Text("↑ \(trafficText(item.flow, "application_upload_bytes"))   ↓ \(trafficText(item.flow, "application_download_bytes"))")
                .monospacedDigit()
        }.fixedSize(horizontal: false, vertical: true)
    }

    private struct Connection: Identifiable {
        let scope: ConnectionPage.Scope
        let number: UInt64
        let flow: [String: Any]
        var id: String { "\(scope.instance):\(scope.generation):\(scope.network):\(scope.running):\(number)" }
    }
    private var flows: [Connection] {
        guard let page = model.connectionPage else { return [] }
        return page.rows.compactMap { flow in
            guard let number = (flow["id"] as? NSNumber)?.uint64Value else { return nil }
            let path = flow["selection_reason"] as? String == "DIRECT_RULE" ? "直连 direct" : "代理 proxy"
            let fields = ["node", "protocol", "carrier", "mode", "node_family", "target_family"].compactMap { flow[$0] as? String }
            let endpoints = flow["endpoints"] as? [String: Any]
            let addresses = [target(flow), source(flow), endpoints?["connected_peer"] as? String ?? ""]
            guard flowFilter.isEmpty || ([path, String(number)] + fields + addresses).contains(where: { $0.localizedCaseInsensitiveContains(flowFilter) }) else { return nil }
            return Connection(scope: page.scope, number: number, flow: flow)
        }
    }
    private func endpoint(_ value: Any?) -> String? {
        guard let value = value as? [String: Any], let host = value["host"] as? String,
              !host.isEmpty, let port = value["port"] as? NSNumber else { return nil }
        return (host.contains(":") ? "[\(host)]" : host) + ":" + port.stringValue
    }
    private func target(_ flow: [String: Any]) -> String {
        endpoint((flow["endpoints"] as? [String: Any])?["target"]) ?? "目标未提供"
    }
    private func source(_ flow: [String: Any]) -> String {
        endpoint((flow["endpoints"] as? [String: Any])?["source"]) ?? "来源未提供"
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
        if let endpoints = flow["endpoints"] as? [String: Any] {
            Text("\((endpoints["network"] as? String ?? "").uppercased()) · \(endpoints["ingress"] as? String ?? "入口未提供")")
            if let peer = endpoints["connected_peer"] as? String { Text("实际连接 IP " + peer) }
        }
        Text(description(flow))
        Text("配置版本 \(flow["configuration_generation"] ?? "未知") · 网络版本 \(flow["network_generation"] ?? "未知")")
        if let port=flow["node_port"] as? NSNumber {Text("入口端口 \(port) · 下行端口 \(flow["download_port"] ?? "未知")")}
        if let window=flow["negotiated_window"] as? NSNumber {Text("协商窗口上界 \(window) B（按进展增长）")}
        if let carrier=flow["download_carrier"] as? String, !carrier.isEmpty {Text("下行承载 \(carrier)")}
        if let family=flow["download_family"] as? String, !family.isEmpty {Text("下行到节点 \(family)")}
        if let q=flow["download_quality"] as? [String:Any] {Text("下行 QUIC RTT \(q["rtt_ms"] ?? "未知") ms · 累计丢失/发送 \(q["lost_packets"] ?? "未知")/\(q["sent_packets"] ?? "未知") · 载荷 MTU \(q["datagram_mtu"] ?? "未知") B")}
        if let profile=flow["profile"] as? String, !profile.isEmpty {Text("交付配置 \(profile)")}
        Text(selection(flow))
        if let payload = flow["negotiated_payload"] as? Int {
            Text("\(flow["mode"] ?? "未知") 协商载荷上限 \(payload) B")
        }
        let rows = LiveDiagnostics.packets(flow)
        ForEach(rows.indices, id: \.self) { index in Text(rows[index]).monospacedDigit() }
        Button("关闭连接") { Task {
            guard let page = model.connectionPage, page.scope == item.scope,
                  page.rows.contains(where: { ($0["id"] as? NSNumber)?.uint64Value == item.number }) else { return }
            await model.command("close_flow", values: ["flow_id": item.number])
        }}.disabled(!model.confirmed || model.busy).accessibilityLabel("关闭连接 \(item.number)：" + description(flow))
    }
}

private extension ToolsView {
    @ViewBuilder var measurement: some View {
        let measurements = model.snapshot["url_test"] as? [String: Any]
        Picker("测试节点", selection: $selection.testNode) {
            Text("请选择节点").tag("")
            ForEach(nodes, id: \.self) { Text($0).tag($0) }
        }
        Picker("测试协议", selection: $selection.testProtocol) {
            Text("请选择协议").tag("")
            ForEach(protocols, id: \.self) { Text(ControlContract.protocolLabel($0)).tag($0) }
        }
        Button(model.measuring ? "正在测量" : "测试所选节点与协议") {
            let target = selection
            Task { await model.command("test_node", values: ["name": target.testNode, "protocol": target.testProtocol]) }
        }.disabled(model.measuring || model.snapshot["running"] as? Bool != true || measurements == nil || !nodes.contains(selection.testNode) || !protocols.contains(selection.testProtocol))
        Text(model.probe)
        if let measurements {
            let samples = measurements["samples"] as? [[String: Any]] ?? []
            DisclosureGroup("测量记录 · \(samples.count)/\(measurements["total"] ?? 0)") {
                Text("有效期 \(measurements["interval_secs"] ?? 0) 秒 · 容差 \(measurements["tolerance_ms"] ?? 0) ms")
                ForEach(samples.indices, id: \.self) { index in
                    let sample = samples[index]
                    VStack(alignment: .leading, spacing: 4) {
                        Text("\(sample["node"] ?? "") / \(sample["protocol"] ?? "") / \(sample["carrier"] ?? "")")
                        Text("\(sample["delay_ms"] ?? "未知") ms · \(sample["age_ms"] ?? "未知") ms 前 · \(sample["fresh"] as? Bool == true ? "有效" : "已过期或未测量")").monospacedDigit()
                        Text("\(sample["reason"] ?? "") · 来源：\(sample["source"] ?? "未知")").font(.caption).foregroundStyle(.secondary)
                    }
                }
            }
        } else { Text(model.confirmed ? "URLTest 未配置" : "核心状态待核对") }
        if let policy = model.snapshot["selection_policy"] as? String { Text(policy).font(.footnote) }
    }

    @ViewBuilder var diagnostics: some View {
        if !model.confirmed { Text("核心状态待核对") }
        Button("释放空闲内存") {Task {await model.command("release_memory")}}.disabled(!model.confirmed || model.busy)
        Button("清理 DNS 缓存") {Task {await model.command("clear_dns_cache")}}.disabled(!model.confirmed || model.busy)
        Text("清理 DNS 正回答缓存，保留稳定 Fake-IP 映射和现有连接。").font(.caption)
        Text("释放可重建缓存，正在使用的连接和稳定 Fake-IP 映射保留。").font(.caption)
        if let budget=model.snapshot["budget"] as? [String:Any] {
            DisclosureGroup("共享预算") {
                ForEach(["encoded_data_bytes","control_bytes","repair_bytes","redundancy_bytes","recovery_control_bytes"],id:\.self) {key in
                    let labels=["encoded_data_bytes":"编码数据","control_bytes":"控制","repair_bytes":"可靠补洞","redundancy_bytes":"校验","recovery_control_bytes":"恢复控制"]
                    LabeledContent(labels[key] ?? key,value:trafficText(budget,key))
                }
                Text("发送前过期 UDP \(budget["udp_expired_before_send"] ?? "未知")；可选发送未确认 \(budget["optional_send_unconfirmed"] ?? "未知")；等待任务 \(budget["pending_jobs"] ?? "未知")")
                Text("提交与预算计费不代表 WAN 字节或对端交付。").font(.caption)
            }
        }
        Button("读取背压和远端容量") {Task {await model.command("diagnostics")}}.disabled(!model.confirmed || model.busy)
        if let pressure=model.snapshot["backpressure"] as? [String:Any] {
            Text("背压采样时间：\(pressure["sampled_at"] ?? "未知")").font(.caption).foregroundStyle(.secondary)
            Text("进程驻留内存：\(trafficText(pressure,"resident_bytes"))（独立于受控预留）").font(.caption)
            DisclosureGroup("上次主动读取的背压累计") {
                ForEach(["budget_wait_micros","transport_send_wait_micros","tcp_window_blocked_micros","tcp_write_pending_micros"],id:\.self) {key in
                    let labels=["budget_wait_micros":"预算等待","transport_send_wait_micros":"承载提交等待","tcp_window_blocked_micros":"TCP 窗口等待","tcp_write_pending_micros":"本地待写时间"]
                    LabeledContent(labels[key] ?? key,value:"\(pressure[key] ?? "未知") μs")
                }
                Text("实际写入 \(trafficText(pressure,"tcp_socket_written_bytes"))；待写高水位 \(trafficText(pressure,"tcp_pending_peak_bytes"))")
                Text("累计等待可能重叠，不能相加；只代表上次主动读取。").font(.caption)
            }
        }
        if let r = model.snapshot["resources"] as? [String: Any] {
            DisclosureGroup("资源占用") {
                Text("等待连接 \(r["pending_used"] ?? "未知")/\(r["pending_limit"] ?? "未知")；底层承载 \(r["connections_used"] ?? "未知") 条（含建立中），单条复用 \((r["streams_per_connection"] as? Int).map { "\($0) 条业务" } ?? "协商额度")")
                if let remote = r["remote"] as? [String:Any], let c = remote["capacity"] as? [String:Any] {
                    let pressure = model.snapshot["backpressure"] as? [String:Any]
                    Text("上次诊断 · \(pressure?["sampled_at"] ?? "未知")").font(.caption)
                    Text("远端 \(remote["node"] ?? "未知") / \(remote["carrier"] ?? "未知")")
                    Text(LiveDiagnostics.capacity(c))
                    Text("缓冲预留 \(trafficText(c,"buffer_used")) / \(trafficText(c,"buffer_limit"))，其中承载 \(trafficText(c,"connection_buffer_used"))（读取时样本年龄 \(remote["age_ms"] ?? "未知") ms，非实时）")
                } else { Text("远端容量尚未采样") }
                if let memory=r["memory"] as? [String:Any] {
                    Text("缓冲缓存 \(trafficText(memory,"cached_bytes")) / \(trafficText(memory,"cache_limit_bytes"))；使用中 \(trafficText(memory,"in_use_bytes"))（独立于 RSS）")
                    Text("缓存保留：\((memory["retention_suppressed"] as? Bool).map { $0 ? "暂缓" : "允许" } ?? "未知")")
                }
                Text(r["limits"] as? String ?? "")
                if let capabilities = r["capabilities"] as? [String: String] {
                    ForEach(capabilities.keys.sorted(), id: \.self) { key in Text(capabilities[key] ?? "") }
                }
                if let d = r["udp_ingress"] as? [String: Any] {
                    Text("入口丢弃合计 \(d["packets"] ?? "未知") 次 / \(d["bytes"] ?? "未知") B")
                    Text("队列满 \(d["queue_full"] ?? "未知")，队列关闭 \(d["queue_closed"] ?? "未知")，关联缓冲不足 \(d["flow_limit"] ?? "未知")，DNS 名额 \(d["dns_limit"] ?? "未知")")
                    Text("入口解析拒绝（传输层可能未知）· \(LiveDiagnostics.rejections(d["packet_rejections"]))")
                }
                let flowQuota = r["flows_limit"] as? Int ?? 0
                Text("资源占用：业务 \(r["flows_used"] ?? 0) 条（含建连，可选配额 \(flowQuota > 0 ? String(flowQuota) : "未设置")），缓冲预留 \(trafficText(r,"flow_buffer_used")) / \(trafficText(r,"flow_buffer_limit"))（独立于 RSS），测速 \(r["measurements_used"] ?? 0)/\(r["measurements_limit"] ?? 0)，配置操作 \(r["commands_used"] ?? 0)/\(r["commands_limit"] ?? 0)")
            }
        }
        let paths = model.snapshot["paths"] as? [[String: Any]] ?? []
        DisclosureGroup("路径能力 · \(paths.count)") {
            ForEach(paths.indices, id: \.self) { index in
                let path = paths[index]
                Text("\(path["node"] ?? "") / \(path["carrier"] ?? "")：\(path["reason"] ?? "未知")")
                Text("原生载荷上限 \((path["native_payload"] as? Int).map(String.init) ?? "未知") B；可靠载包本地上限 \((path["reliable_payload"] as? Int).map(String.init) ?? "未知") B（未知/过期见原因，关联以协商值为准）；\(path["udp_reason"] ?? "未测量")")
                Text("对端协议 \((path["protocols"] as? [String] ?? []).joined(separator: " / "))；\(LiveDiagnostics.delivery(path))，续接 \((path["anchor_resume"] as? Bool).map { $0 ? "支持" : "不支持" } ?? "未验证")")
                if let quality = path["quality"] as? [String: Any] {
                    Text("QUIC RTT \(quality["rtt_ms"] ?? "未知") ms，累计丢失/发送 \(quality["lost_packets"] ?? "未知")/\(quality["sent_packets"] ?? "未知")，UDP 载荷 MTU \(quality["datagram_mtu"] ?? "未知") B；不等于业务数据报丢包率")
                }
            }
        }.disabled(paths.isEmpty)
        let cooldowns = model.snapshot["cooldowns"] as? [[String: Any]] ?? []
        DisclosureGroup("作用域冷却 · \(cooldowns.count)") {
            ForEach(cooldowns.indices, id: \.self) { index in
                let item = cooldowns[index]
                Text("\(item["layer"] ?? "")：冷却 \(item["cooling_scopes"] ?? 0) 个业务作用域，等待确认 \(item["awaiting_confirmation_scopes"] ?? 0)；不代表节点整体不可用")
            }
        }.disabled(cooldowns.isEmpty)
        let events = LiveDiagnostics.events(model.snapshot)
        DisclosureGroup("最近原因码 · \(events.count)") {
            ForEach(events.indices, id: \.self) { index in
                Text(events[index]).textSelection(.enabled)
            }
        }.disabled(events.isEmpty)
    }
}

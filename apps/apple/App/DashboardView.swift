import SwiftUI
import Foundation

struct DashboardView: View {
    @ObservedObject var model: Model
    let openConnections: () -> Void
    private let modes = ["rule", "global", "direct"]
    private var mode: Binding<String> {
        Binding(get: { model.snapshot["outbound_mode"] as? String ?? "" }, set: { value in
            guard modes.contains(value), value != model.snapshot["outbound_mode"] as? String else { return }
            Task { await model.command("outbound_mode", values: ["mode": value]) }
        })
    }
    @Environment(\.dynamicTypeSize) private var typeSize
    @Environment(\.horizontalSizeClass) private var sizeClass
    @Environment(\.verticalSizeClass) private var heightClass
    @State private var saved: Bool?
    private var traffic: some View {
        let layout = typeSize.isAccessibilitySize ? AnyLayout(VStackLayout(spacing: 12)) : AnyLayout(HStackLayout(spacing: 16))
        return layout {
            metric("应用下载", key: "download", symbol: "arrow.down")
            metric("应用上传", key: "upload", symbol: "arrow.up")
        }.padding(.vertical, heightClass == .compact ? 0 : 5)
    }
    private func metric(_ title: String, key: String, symbol: String) -> some View {
        VStack(alignment: .leading, spacing: 5) {
            Label(title, systemImage: symbol).font(.subheadline).foregroundStyle(.secondary)
            Text(trafficText(model.confirmed ? model.snapshot : [:], "application_" + key + "_rate", rate: true))
                .font(.title3.bold()).monospacedDigit()
            Text("累计 " + trafficText(model.snapshot, "application_" + key + "_bytes")).font(.caption).monospacedDigit()
        }.monospacedDigit().frame(maxWidth: .infinity, alignment: .leading).accessibilityElement(children: .combine)
            .padding(12).background(RoundedRectangle(cornerRadius: 14).fill(Color.indigo.opacity(0.07)))
    }
    var body: some View {
        Form {
            Section {
                let header = typeSize.isAccessibilitySize ? AnyLayout(VStackLayout(alignment: .leading)) : AnyLayout(HStackLayout())
                header {
                    VStack(alignment: .leading, spacing: 4) {
                        Text("系统 VPN").font(.caption).foregroundStyle(.secondary)
                        Text(model.status).font(.title3.bold())
                        Label(model.confirmed ? (model.snapshot["running"] as? Bool == true ? "核心运行中" : "核心已停止") : "核心状态待核对", systemImage: model.confirmed ? "checkmark.shield" : "questionmark.circle")
                            .font(.caption).foregroundStyle(model.confirmed ? Color.green : Color.secondary)
                    }
                    if !typeSize.isAccessibilitySize { Spacer() }
                    Button(model.active ? "断开" : "连接") { Task { await model.toggle() } }
                        .buttonStyle(.borderedProminent).disabled(model.busy && !model.active)
                }
                Text("客户端版本：" + (Bundle.main.object(forInfoDictionaryKey: "PassGoBuildLabel") as? String ?? "未知"))
                    .font(.caption).foregroundStyle(.secondary).textSelection(.enabled)
                    .accessibilityIdentifier("build-version")
                if model.connected && !model.confirmed { Button("只读核对") { Task { await model.command("snapshot") } } }
                if modes.contains(mode.wrappedValue) {
                    Picker("出站模式", selection: mode) {
                        Text("规则").tag("rule")
                        Text("全局").tag("global")
                        Text("直连").tag("direct")
                    }.pickerStyle(.segmented).disabled(!model.confirmed || model.busy)
                } else { LabeledContent("出站模式", value: "未确认") }
            }
            Section {
                if model.confirmed {
                    LabeledContent("首选节点", value: (model.snapshot["nodes"] as? [String])?.first ?? "未配置")
                }
                traffic
                Button(action: openConnections) {
                    LabeledContent("活动连接", value: (model.snapshot["flows_total"] as? NSNumber)?.stringValue ?? "未知")
                }
            }
            Section { statusPanels }
            if !model.error.isEmpty { Text(model.error).foregroundColor(.red) }
        }.formStyle(.grouped)
        .onAppear {
            saved = (try? ProfileStore.directory.appendingPathComponent("client.toml")).map { FileManager.default.fileExists(atPath: $0.path) }
        }
    }
    private func strategy(_ field: String) -> String {
        let key = model.snapshot[field] as? String ?? ""
        return strategyLabels[key] ?? "待核对"
    }
    private var statusPanels: some View {
        let split = sizeClass == .regular && !typeSize.isAccessibilitySize
        let layout = split ? AnyLayout(HStackLayout(alignment: .top, spacing: 24)) : AnyLayout(VStackLayout(alignment: .leading, spacing: 16))
        return layout {
            VStack(alignment: .leading, spacing: 10) {
                Label("当前出站", systemImage: "network").font(.headline)
                LabeledContent("节点策略", value: strategy("node_strategy"))
                let first = (model.snapshot["protocol_order"] as? [String])?.first
                LabeledContent("首选协议", value: first.map(ControlContract.protocolLabel) ?? "待核对")
                LabeledContent("协议策略", value: strategy("protocol_strategy"))
            }.frame(maxWidth: .infinity, alignment: .leading)
            VStack(alignment: .leading, spacing: 10) {
                Label("配置状态", systemImage: "doc.text").font(.headline)
                LabeledContent("本机文件", value: saved.map { $0 ? "已保存" : "未保存" } ?? "未知")
                LabeledContent("配置版本", value: model.confirmed ? (model.snapshot["generation"] as? NSNumber)?.stringValue ?? "未确认" : "未确认")
                LabeledContent("系统 VPN", value: model.connected ? "已连接" : "未连接")
                if let fake = model.snapshot["fake_ip"] as? [String: Any] {
                    LabeledContent("FakeIP", value: "\(fake["used"] ?? "未知") / \(fake["capacity"] ?? "未知") · \(fake["state"] ?? "未知")")
                }
            }.frame(maxWidth: .infinity, alignment: .leading)
        }
    }
}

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
    private var traffic: some View {
        let layout = typeSize.isAccessibilitySize ? AnyLayout(VStackLayout(spacing: 12)) : AnyLayout(HStackLayout(spacing: 16))
        return layout {
            metric("应用上传", key: "upload", symbol: "arrow.up")
            metric("应用下载", key: "download", symbol: "arrow.down")
        }.padding(.vertical, 5)
    }
    private func metric(_ title: String, key: String, symbol: String) -> some View {
        VStack(alignment: .leading, spacing: 5) {
            Label(title, systemImage: symbol).font(.subheadline).foregroundStyle(.secondary)
            Text(trafficText(model.snapshot, "application_" + key + "_rate", rate: true)).font(.title3.bold())
            Text("累计 " + trafficText(model.snapshot, "application_" + key + "_bytes")).font(.caption)
        }.monospacedDigit().frame(maxWidth: .infinity, alignment: .leading).accessibilityElement(children: .combine)
            .padding(12).background(RoundedRectangle(cornerRadius: 14).fill(Color.indigo.opacity(0.07)))
    }
    var body: some View {
        Form {
            Section {
                HStack {
                    VStack(alignment: .leading, spacing: 4) {
                        Text("系统 VPN").font(.caption).foregroundStyle(.secondary)
                        Text(model.status).font(.headline)
                        Label(model.confirmed ? "核心状态已确认" : "核心状态待核对", systemImage: model.confirmed ? "checkmark.shield" : "questionmark.circle")
                            .font(.caption).foregroundStyle(model.confirmed ? Color.green : Color.secondary)
                    }
                    Spacer()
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
                traffic
                Button(action: openConnections) {
                    LabeledContent("活动连接", value: (model.snapshot["flows_total"] as? NSNumber)?.stringValue ?? "未知")
                }
            }
            Section("当前出站") {
                LabeledContent("首选节点", value: (model.snapshot["nodes"] as? [String])?.first ?? "未配置")
                let strategy = model.snapshot["node_strategy"] as? String
                LabeledContent("节点策略", value: ["manual":"手动选择", "fallback":"顺序回退", "urltest":"响应延迟优选", "auto":"自动"][strategy ?? ""] ?? strategy ?? "待核对")
            }
            Section("配置状态") {
                let saved = (try? ProfileStore.directory.appendingPathComponent("client.toml")).map { FileManager.default.fileExists(atPath: $0.path) }
                LabeledContent("本机文件", value: saved.map { $0 ? "已保存" : "未保存" } ?? "未知")
                LabeledContent("配置版本", value: model.confirmed ? (model.snapshot["generation"] as? NSNumber)?.stringValue ?? "未确认" : "未确认")
                LabeledContent("系统接管", value: model.connected ? "已确认" : "未确认")
                if let fake = model.snapshot["fake_ip"] as? [String: Any] {
                    LabeledContent("FakeIP", value: "\(fake["used"] ?? "未知") / \(fake["capacity"] ?? "未知") · \(fake["state"] ?? "未知")")
                }
            }
            if !model.error.isEmpty { Text(model.error).foregroundColor(.red) }
        }.formStyle(.grouped)
    }
}

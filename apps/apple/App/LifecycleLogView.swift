import SwiftUI

struct LifecycleLogView: View {
    @Environment(\.scenePhase) private var scene
    @State private var records: [LifecycleDiagnostics.Record] = []
    var body: some View {
        Section("启动与运行日志") {
            Text("连接失败或断开后仍可查看。最近记录在前。").font(.caption)
            if records.isEmpty { Text("暂无启动记录") }
            ForEach(records) { record in
                VStack(alignment: .leading, spacing: 4) {
                    Text(record.at, style: .time).font(.caption).foregroundStyle(.secondary)
                    Text(record.summary).foregroundColor(record.level == "error" ? .red : .primary)
                    DisclosureGroup("技术信息 · " + record.code) {
                        Text("来源 \(record.source == "tunnel" ? "VPN 服务" : "应用启动") · 启动编号 \(record.attempt) · 阶段 \(record.stage) · 系统代码 \(record.osCode) · 原因 \(record.reason.isEmpty ? "无" : record.reason)")
                            .font(.caption).textSelection(.enabled)
                    }
                }
            }
        }.task(id: scene) {
            while !Task.isCancelled && scene == .active {
                let next = await Task.detached(priority: .utility) { LifecycleDiagnostics.readRecords() }.value
                if records != next { records = next }
                do { try await Task.sleep(nanoseconds: 1_000_000_000) }
                catch { return }
            }
        }
    }
}

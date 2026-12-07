import SwiftUI
import UniformTypeIdentifiers
import CryptoKit
import PassGoCore
#if canImport(UIKit)
import UIKit
#endif

private struct ProfileField: Decodable, Identifiable {
    var id: String { key }
    let key: String
    let label: String
    let group: String
    let value: String
    let boolean: Bool
    let hint: String?
}
private struct ProfileNode: Decodable, Identifiable {
    var id: String { name }
    let name: String
    let private_ca: Bool
}
private struct ProfileView: Decodable {
    let revision: String
    let fields: [ProfileField]
    let nodes: [ProfileNode]
}
private struct ProfileResponse: Decodable {
    let version: Int
    let profile: ProfileView?
    let error: String?
    let explanation: FieldPreview?
}
private struct FieldChange: Decodable {
    let label: String
    let before: String
    let after: String
}
private struct FieldPreview: Decodable {
    let impact: String
    let changes: [FieldChange]
}

private enum EditorCore {
    static func preview(_ action: [String: Any]) throws -> FieldPreview {
        var action = action
        action["type"] = "preview"
        let response = try JSONDecoder().decode(ProfileResponse.self, from: ProfileAPI.assembledData(action))
        guard response.version == 1, response.error == nil, let preview = response.explanation
        else { throw ProfileStore.failure(response.error ?? "配置预览失败") }
        return preview
    }
    static func request(_ action: [String: Any]) throws -> ProfileView {
        let response = try JSONDecoder().decode(ProfileResponse.self, from: ProfileAPI.assembledData(action))
        guard response.version == 1, response.error == nil, let profile = response.profile
        else { throw ProfileStore.failure(response.error ?? "配置接口版本不兼容") }
        return profile
    }
    static func readCertificate(_ url: URL) throws -> Data {
        let access = url.startAccessingSecurityScopedResource()
        defer { if access { url.stopAccessingSecurityScopedResource() } }
        let file = try FileHandle(forReadingFrom: url)
        defer { try? file.close() }
        let bytes = try file.read(upToCount: 16385) ?? Data()
        guard !bytes.isEmpty, bytes.count <= 16384 else { throw ProfileStore.failure("证书需为不超过 16 KiB 的 PEM 或 DER") }
        return bytes
    }
}

struct ProfileEditor: View {
    let active: Bool
    @State private var visible = false
    @State private var busy = false
    @State private var profile: ProfileView?
    @State private var values: [String: String] = [:]
    @State private var status = ""
    @State private var picking = false
    @State private var node = ""
    @State private var certificate: Data?
    @State private var confirming = false
    @State private var removing = false
    @State private var removingSections = false
    @State private var previewing = false
    @State private var previewText = ""
    @State private var staged: [String: Any]?
    private var sectionsToRemove: [String] {
        ["dns", "tun", "url_test"].filter { section in
            let key = section + ".enabled"
            return values[key] == "false" && profile?.fields.contains(where: { $0.key == key && $0.value == "true" }) == true
        }
    }
    private func save() {
        guard !busy, !active else { return }
        let action: [String: Any] = ["type": "save", "revision": profile?.revision ?? "", "values": values.filter { key, value in profile?.fields.contains(where: { $0.key == key && $0.value != value }) == true }, "confirm_remove": sectionsToRemove]
        busy = true
        Task {
            do {
                let preview = try await Task.detached { try EditorCore.preview(action) }.value
                previewText = "来源：当前本地配置 + 字段草稿\n" + preview.impact + "\n" + preview.changes.map { "\($0.label)：\($0.before) → \($0.after)" }.joined(separator: "\n")
                staged = action; previewing = true
            } catch { status = "预览失败：" + error.localizedDescription }
            busy = false
        }
    }
    private var groups: [String] { (profile?.fields ?? []).reduce(into: [String]()) { result, field in if !result.contains(field.group) { result.append(field.group) } } }
    private var clean: Bool { profile?.fields.allSatisfy { values[$0.key] == $0.value } ?? false }
    var body: some View {
        Button("高级 DNS / TUN 与私有 CA") { visible = true }
            .disabled(active)
            .sheet(isPresented: $visible) { editor }
    }
    private var editor: some View {
        NavigationStack {
            Form {
                Section {
                    Text(status).accessibilityLabel("配置状态：" + status)
                    Text("保存后下次连接生效。活动配置受核心文件锁保护。")
                }
                ForEach(groups, id: \.self) { group in
                    Section(group) {
                        ForEach(profile?.fields.filter { $0.group == group } ?? []) { field in
                            if field.key == "tun.enabled", let hint = field.hint { Text(hint).font(.caption) }
                            if field.boolean {
                                Toggle(field.label, isOn: Binding(get: { values[field.key] == "true" }, set: { values[field.key] = String($0) }))
                            } else {
                                VStack(alignment: .leading) {
                                    Text(field.label)
                                    TextField(field.label, text: Binding(get: { values[field.key] ?? "" }, set: { if $0.utf8.count <= 8192 { values[field.key] = $0 } }), axis: field.key.contains("real_ip_") ? .vertical : .horizontal)
                                        .accessibilityLabel(field.label)
                                        .lineLimit(1...5)
                                }
                            }
                        }
                    }.disabled(active || busy)
                }
                Section("节点私有 CA") {
                    Text("仅供所选节点验证 TLS，不会安装到系统信任库。先保存字段草稿，再导入证书。")
                    ForEach(profile?.nodes ?? []) { item in
                        Text(item.name + (item.private_ca ? " · 私有 CA" : " · 公共信任库"))
                        Button("为 \(item.name) 导入证书") { node = item.name; picking = true }
                            .disabled(active || busy || !clean)
                        if item.private_ca {
                            Button("移除 \(item.name) 的私有 CA") { node = item.name; removing = true }
                                .disabled(active || busy || !clean)
                        }
                    }
                }
                Button("保存配置") { if sectionsToRemove.isEmpty { save() } else { removingSections = true } }
                    .disabled(active || busy || profile == nil)
                Button("重新读取") { send(["type": "inspect"]) }.disabled(busy || active)
            }
            .navigationTitle("高级配置")
            .toolbar { Button("关闭") { visible = false }.disabled(busy) }
            .frame(minWidth: 320, minHeight: 440)
            .task { if profile == nil { send(["type": "inspect"]) } }
            .interactiveDismissDisabled(busy)
            .alert("确认配置变更", isPresented: $previewing) {
                Button("确认保存") { if let action = staged { staged = nil; send(action) } }.disabled(active || busy)
                Button("取消", role: .cancel) { staged = nil }
            } message: { Text(previewText) }
            .alert("确认移除配置段", isPresented: $removingSections) {
                Button("确认删除并保存", role: .destructive) { save() }.disabled(active || busy)
                Button("取消", role: .cancel) {}
            } message: { Text("关闭 \(sectionsToRemove.joined(separator: ", ")) 会删除对应整段配置及其规则。") }
            .fileImporter(isPresented: $picking, allowedContentTypes: [.data]) { result in
                guard !active, !busy else { return }
                busy = true
                Task {
                    do { let url = try result.get(); certificate = try await Task.detached { try EditorCore.readCertificate(url) }.value; confirming = true }
                    catch { status = error.localizedDescription }
                    busy = false
                }
            }
            .alert("为 \(node) 导入信任证书", isPresented: $confirming) {
                Button("导入所选节点") {
                    if let data = certificate { send(["type": "import_ca", "revision": profile?.revision ?? "", "node": node, "certificate": data.map { String(format: "%02x", $0) }.joined()]) }
                    certificate = nil
                }.disabled(active || busy)
                Button("取消", role: .cancel) { certificate = nil }
            } message: {
                Text("文件 SHA-256：\n" + (certificate.map { SHA256.hash(data: $0).map { String(format: "%02x", $0) }.joined() } ?? "") + "\nTLS 名称和有效期验证继续生效。")
            }
            .onChange(of: status) { text in
                #if canImport(UIKit)
                if !text.isEmpty { UIAccessibility.post(notification: .announcement, argument: text) }
                #endif
            }
            .confirmationDialog("移除 \(node) 的私有 CA", isPresented: $removing, titleVisibility: .visible) {
                Button("改用公共根证书", role: .destructive) { send(["type": "clear_ca", "revision": profile?.revision ?? "", "node": node]) }
                    .disabled(active || busy)
            } message: { Text("TLS 验证继续生效。其他节点及可能仍被引用的证书文件保留。") }
        }
    }
    private func send(_ action: [String: Any]) {
        guard !busy, !active else { return }
        busy = true
        Task {
            do {
                let next = try await Task.detached { try EditorCore.request(action) }.value
                profile = next
                values = Dictionary(uniqueKeysWithValues: next.fields.map { ($0.key, $0.value) })
                status = action["type"] as? String == "inspect" ? "读取完成" : "配置已保存，下次连接生效"
            } catch { status = "配置操作：" + error.localizedDescription + "。版本冲突请重新读取。" }
            busy = false
        }
    }
}

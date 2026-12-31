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
    let input: String?
    let hint: String?
    let choices: [String]?
    let section: String
    let sensitive: Bool
    let removable: Bool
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
    struct Group: Identifiable {
        let id: String
        var fields: [ProfileField]
    }
    let byKey: [String: ProfileField]
    private let pages: [String: [Group]]
    private enum CodingKeys: String, CodingKey { case revision, fields, nodes }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        revision = try container.decode(String.self, forKey: .revision)
        let decodedFields = try container.decode([ProfileField].self, forKey: .fields)
        nodes = try container.decode([ProfileNode].self, forKey: .nodes)
        var lookup: [String: ProfileField] = [:]
        var grouped: [String: [Group]] = [:]
        var positions: [String: [String: Int]] = [:]
        for field in decodedFields {
            guard lookup.updateValue(field, forKey: field.key) == nil else {
                throw ProfileStore.failure("配置字段重复")
            }
            let page = field.section == "nodes"
                ? field.key.split(separator: ".").prefix(2).joined(separator: ".")
                : ProfileSections.category(field.section)
            let index: Int
            if let prior = positions[page]?[field.group] {
                index = prior
            } else {
                index = grouped[page]?.count ?? 0
                positions[page, default: [:]][field.group] = index
                grouped[page, default: []].append(Group(id: field.group, fields: []))
            }
            grouped[page]?[index].fields.append(field)
        }
        fields = decodedFields
        byKey = lookup
        pages = grouped
    }

    func groups(_ category: String, node: Int) -> [Group] {
        pages[category == "节点" ? "nodes.\(node)" : category] ?? []
    }

    func changes(_ values: [String: String], includeSensitive: Bool) -> [String: String] {
        values.filter { key, value in
            guard let field = byKey[key] else { return false }
            return (includeSensitive || !field.sensitive) && field.value != value
        }
    }
}
private struct ProfileResponse: Decodable {
    let version: Int
    let profile: ProfileView?
    let error: String?
    let notice: String?
    let explanation: FieldPreview?
}
private struct FieldChange: Decodable {
    let label: String
    let before: String
    let after: String
}
private struct FieldPreview: Decodable {
    let impact: String
    let valid: Bool?
    let error_field: String?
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
    static func request(_ action: [String: Any]) throws -> (ProfileView, String) {
        let response = try JSONDecoder().decode(ProfileResponse.self, from: ProfileAPI.assembledData(action))
        guard response.version == 1, response.error == nil, let profile = response.profile
        else { throw ProfileStore.failure(response.error ?? "配置接口版本不兼容") }
        return (profile, response.notice ?? "文件已保存；核心尚未应用；系统接管须另行确认。下次连接生效。")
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
    @State private var category = "网络"
    @State private var selectedNode = 0
    @State private var busy = false
    @State private var profile: ProfileView?
    @State private var values: [String: String] = [:]
    @State private var status = ""
    @State private var errorField = ""
    @State private var draftStatus = ""
    @State private var draftTask: Task<Void, Never>?
    @State private var ownsDraft = false
    @State private var pendingDraft: [String: Any]?
    @State private var recovering = false
    @State private var reloading = false
    @State private var picking = false
    @State private var node = ""
    @State private var certificate: Data?
    @State private var confirming = false
    @State private var removing = false
    @State private var removingSections = false
    @State private var previewing = false
    @State private var previewText = ""
    @State private var staged: [String: Any]?
    @State private var clearingCache = false
    private var sectionsToRemove: [String] {
        (profile?.fields ?? []).filter { $0.removable && $0.value == "true" && values[$0.key] == "false" }.map { $0.section }
    }
    private func save() {
        guard !busy, !active else { return }
        let action: [String: Any] = ["type": "save", "revision": profile?.revision ?? "", "values": profile?.changes(values, includeSensitive: true) ?? [:], "confirm_remove": sectionsToRemove]
        busy = true
        Task {
            do {
                let preview = try await Task.detached { try EditorCore.preview(action) }.value
                previewText = "来源：当前本地配置 + 字段草稿\n" + preview.impact + "\n" + preview.changes.map { "\($0.label)：\($0.before) → \($0.after)" }.joined(separator: "\n")
                errorField = preview.error_field ?? ""
                staged = preview.valid == false ? nil : action; previewing = true
            } catch { status = "预览失败：" + error.localizedDescription }
            busy = false
        }
    }
    private var clean: Bool { profile?.fields.allSatisfy { values[$0.key] == $0.value } ?? false }
    var body: some View {
        Button("配置设置") { visible = true }
            .disabled(active)
            .sheet(isPresented: $visible) { editor }
    }
    private var editor: some View {
        NavigationStack {
            Form {
                Picker("设置分类", selection: $category) {
                    Section("常用") {
                        ForEach(ProfileSections.common, id: \.self) { Text($0).tag($0) }
                    }
                    Section("高级") {
                        ForEach(ProfileSections.advanced, id: \.self) { Text($0).tag($0) }
                    }
                }
                if category == "节点" {
                    Picker("当前节点", selection: $selectedNode) {
                        ForEach(Array((profile?.nodes ?? []).enumerated()), id: \.offset) { index, item in
                            Text(item.name).tag(index)
                        }
                        if (profile?.nodes.count ?? 0) < 16 { Text("添加节点").tag(profile?.nodes.count ?? 0) }
                    }
                }
                Section {
                    Text(status).accessibilityLabel("配置状态：" + status)
                    Text("本地保存、核心应用和系统接管分别确认；保存后下次连接生效。")
                    Text(draftStatus).font(.caption)
                    Button("只读核对，保留草稿") { verify() }.disabled(busy)
                    Button("丢弃磁盘草稿") { clearDraft() }.disabled(busy)
                }
                if category == "DNS" {
                    Button("清理 Fake-IP 缓存") { clearingCache = true }.disabled(active || busy || profile == nil)
                }
                ForEach(profile?.groups(category, node: selectedNode) ?? []) { group in
                    Section(group.id) {
                        ForEach(group.fields) { field in
                            if errorField == field.key { Text("此字段校验失败，请按约束修正；未提交").foregroundStyle(.red) }
                            if field.boolean {
                                Toggle(field.label, isOn: Binding(get: { values[field.key] == "true" }, set: { values[field.key] = String($0) }))
                            } else if let choices=field.choices, !choices.isEmpty {
                                Picker(field.label,selection:Binding(get:{values[field.key] ?? field.value},set:{values[field.key]=$0})) {
                                    ForEach(choices,id:\.self) {Text($0).tag($0)}
                                }
                            } else {
                                VStack(alignment: .leading) {
                                    Text(field.label)
                                    if field.input == "password" {
                                        let maxBytes = field.key.hasSuffix(".token") ? 64 : 4096
                                        SecureField(field.label, text: Binding(get: { values[field.key] ?? "" }, set: { if $0.utf8.count <= maxBytes { values[field.key] = $0 } }))
                                            .accessibilityLabel(field.label)
                                    } else {
                                        TextField(field.label, text: Binding(get: { values[field.key] ?? "" }, set: { if $0.utf8.count <= 8192 { values[field.key] = $0 } }), axis: field.input == "lines" ? .vertical : .horizontal)
                                            .accessibilityLabel(field.label)
                                            .lineLimit(1...5)
                                    }
                                }
                            }
                            if let hint = field.hint, !hint.isEmpty {
                                Text(hint).font(.caption).foregroundStyle(.secondary)
                            }
                        }
                    }.disabled(active || busy)
                }
                if category == "节点", let nodes = profile?.nodes, nodes.indices.contains(selectedNode) {
                Section("节点私有 CA") {
                    Text("仅供所选节点验证 TLS，不会安装到系统信任库。先保存字段草稿，再导入证书。")
                    let item = nodes[selectedNode]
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
                Button("重新读取") { reloading = true }.disabled(busy || active)
            }
            .navigationTitle("配置设置")
            .toolbar { Button("关闭") { visible = false }.disabled(busy) }
            .task { if profile == nil { send(["type": "inspect"]) } }
            .interactiveDismissDisabled(busy)
            .onChange(of: values) { _ in persistDraft() }
            .alert("读取文件将替换表单草稿", isPresented: $reloading) {
                Button("重新读取") { send(["type":"inspect"]) }
                Button("取消", role:.cancel) {}
            } message: { Text("磁盘草稿保留；只读核对不会替换表单。") }
            .alert("恢复进程退出前的私有草稿", isPresented: $recovering) {
                Button("恢复到表单") {
                    if let draft = pendingDraft, draft["stale"] as? Bool != true, draft["revision"] as? String == profile?.revision, let overlay = draft["values"] as? [String:String] {
                        ownsDraft = true
                        for (key,value) in overlay where values[key] != nil { values[key] = value }
                        status="已恢复草稿，尚未提交"
                    }
                    pendingDraft=nil
                }.disabled(pendingDraft?["stale"] as? Bool == true)
                Button("暂不恢复",role:.cancel) { pendingDraft=nil }
            } message: { Text(pendingDraft?["stale"] as? Bool == true ? "文件版本已改变；草稿仍保留，请先核对差异。" : "草稿最多 48 KiB、保留 24 小时；恢复不会保存配置或连接。") }
            .alert("确认配置变更", isPresented: $previewing) {
                Button("确认保存") { if let action = staged { staged = nil; send(action) } }.disabled(active || busy || staged == nil)
                Button("取消", role: .cancel) { staged = nil }
            } message: { Text(previewText) }
            .alert("确认移除配置段", isPresented: $removingSections) {
                Button("确认删除并保存", role: .destructive) { save() }.disabled(active || busy)
                Button("取消", role: .cancel) {}
            } message: { Text("关闭 \(sectionsToRemove.joined(separator: ", ")) 会删除对应整段配置及其规则。") }
            .alert("清理 Fake-IP 缓存", isPresented: $clearingCache) {
                Button("确认清理", role: .destructive) { clearFakeIpCache() }.disabled(active || busy || profile == nil)
                Button("取消", role: .cancel) {}
            } message: { Text("请先停止核心并结束旧连接。清理后设备需要重新解析域名；当前表单草稿保留。") }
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
    private func persistDraft() {
        draftTask?.cancel()
        guard let profile = profile, !busy else { return }
        let overlay = profile.changes(values, includeSensitive: false)
        guard !overlay.isEmpty || ownsDraft else { return }
        draftTask = Task {
            do {
                try await Task.sleep(nanoseconds:600_000_000)
                try Task.checkCancellation()
                if overlay.isEmpty {
                    _ = try await ProfileDraftWriter.shared.request(["type":"clear_draft"])
                    try Task.checkCancellation()
                    ownsDraft = false
                    draftStatus = ""
                } else {
                    ownsDraft = true
                    _ = try await ProfileDraftWriter.shared.request(["type":"save_draft","revision":profile.revision,"values":overlay])
                    try Task.checkCancellation()
                    draftStatus = "私有草稿已落盘，24 小时内可手动恢复"
                }
            } catch is CancellationError {} catch {
                if !Task.isCancelled { draftStatus="草稿未落盘："+error.localizedDescription }
            }
        }
    }
    private func verify() {
        guard !busy else { return }; busy=true
        Task {
            do { let (next, _)=try await Task.detached { try EditorCore.request(["type":"inspect"]) }.value
                status = next.revision == profile?.revision ? "只读核对：文件版本未改变，草稿保留" : "只读核对：文件已改变，草稿保留；请重新读取后核对，勿重复保存"
            } catch { status="只读核对失败："+error.localizedDescription }; busy=false
        }
    }
    private func clearDraft() {
        draftTask?.cancel(); busy=true
        Task { do { _ = try await ProfileDraftWriter.shared.request(["type":"clear_draft"]); draftStatus="磁盘草稿已丢弃";pendingDraft=nil;ownsDraft=false } catch { draftStatus=error.localizedDescription };busy=false }
    }
    private func clearFakeIpCache() {
        guard !active, !busy, let revision = profile?.revision else { return }
        busy = true
        Task {
            do { let result = try await Task.detached { try ProfileAPI.request(["type":"clear_fake_ip_cache", "revision":revision]) }.value
                status = result["notice"] as? String ?? "缓存清理已确认"
            } catch { status = error.localizedDescription }
            busy = false
        }
    }
    private func send(_ action: [String: Any]) {
        guard !busy, !active else { return }
        busy = true
        let pendingWrite = draftTask
        Task {
            do {
                await pendingWrite?.value
                let (next, notice) = try await Task.detached { try EditorCore.request(action) }.value
                profile = next
                ownsDraft = false
                selectedNode = min(selectedNode, min(15, next.nodes.count))
                values = next.byKey.mapValues(\.value)
                errorField=""
                if action["type"] as? String == "inspect" {
                    status="文件已读取；核心应用与系统接管状态请在连接页核对"
                    if let draft = try await ProfileDraftWriter.shared.request(["type":"read_draft"])["explanation"] as? [String:Any], draft["state"] as? String == "available" { pendingDraft=draft; recovering=true }
                } else {
                    status=notice
                    do { _ = try await ProfileDraftWriter.shared.request(["type":"clear_draft"]); draftStatus="" } catch { draftStatus="已保存；旧草稿未清理，请手动丢弃" }
                }
            } catch { errorField=(error as NSError).userInfo["field"] as? String ?? ""; status = error.localizedDescription + "。草稿保留，可只读核对。" }
            busy = false
        }
    }
}

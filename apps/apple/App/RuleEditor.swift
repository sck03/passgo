import SwiftUI

private struct RuleRow: Identifiable {
    let path: [String], label: String, depth: Int
    var id: String { path.joined(separator: "/") }
}
private struct RuleField: Identifiable {
    let key: String, label: String, input: String, boolean: Bool, hint: String
    var id: String { key }
}
private struct RuleEntry: Identifiable {
    let index: Int, name: String
    var id: Int { index }
}
@MainActor private final class RuleModel: ObservableObject {
    @Published var kind = "route"
    @Published var status = ""
    @Published var draftStatus = ""
    @Published var recovery: [String:Any]?
    @Published var recovering = false
    private var draftTask: Task<Void,Never>?
    private var ownsDraft = false
    @Published var host = "example.invalid" { didSet { explanation = nil } }
    @Published var previewType = "tcp" { didSet { explanation = nil } }
    @Published var port = "443" { didSet { explanation = nil } }
    @Published var explanation: [String:Any]?
    var isDNS: Bool { ["A", "AAAA"].contains(previewType) }
    var targetPort: Int? {
        if isDNS { return 53 }
        guard port.count <= 5, port.allSatisfy({ $0 >= "0" && $0 <= "9" }),
              let number = Int(port), (1...65535).contains(number) else { return nil }
        return number
    }
    @Published var busy = false
    @Published var page: [String: Any] = [:]
    @Published var draft: [String: Any]?
    @Published var values: [String: String] = [:]
    @Published var undo: [Data] = []
    @Published var redo: [Data] = []
    var entries: [RuleEntry] { (page["items"] as? [[String: Any]] ?? []).compactMap { i in guard let index = i["index"] as? Int, let name = i["name"] as? String else { return nil }; return RuleEntry(index: index, name: name) } }
    var rows: [RuleRow] { (draft?["rows"] as? [[String: Any]] ?? []).map { RuleRow(path: $0["path"] as? [String] ?? [], label: $0["label"] as? String ?? "", depth: $0["depth"] as? Int ?? 0) } }
    var fields: [RuleField] { (draft?["fields"] as? [[String: Any]] ?? []).map { RuleField(key: $0["key"] as? String ?? "", label: $0["label"] as? String ?? "", input: $0["input"] as? String ?? "", boolean: $0["boolean"] as? Bool ?? false, hint: $0["hint"] as? String ?? "") } }
    var offset: Int { page["offset"] as? Int ?? 0 }
    var total: Int { page["total"] as? Int ?? 0 }
    func work(_ block: @escaping () async throws -> Void) {
        guard !busy else { return }; busy = true
        Task { do { try await block() } catch { status = "配置操作：" + error.localizedDescription + "。草稿保留。" }; busy = false }
    }
    private func call(_ action: [String: Any]) async throws -> [String: Any] { try await Task.detached { try ProfileAPI.request(action) }.value }
    func load(_ offset: Int = 0) async throws {
        page = try await call(["type": "rules", "kind": kind, "offset": offset])["rules"] as? [String: Any] ?? [:]
        draft = nil; undo = []; redo = []; status = "按显示顺序匹配；保存后下次连接使用。"
    }
    func select(_ index: Int?) async throws {
        guard let d = try await call(["type": "rule", "kind": kind, "index": index.map { $0 as Any } ?? NSNull()])["rule"] as? [String: Any] else { throw ProfileStore.failure("规则响应无效") }
        adopt(d); undo = []; redo = []
    }
    private func adopt(_ d: [String: Any]) {
        draft = d
        values = Dictionary(uniqueKeysWithValues: (d["fields"] as? [[String: Any]] ?? []).map { ($0["key"] as? String ?? "", $0["value"] as? String ?? "") })
    }
    @discardableResult func transform(_ edit: [String: Any]? = nil, selection: [String]? = nil) async throws -> [String: Any] {
        guard let original = draft else { throw ProfileStore.failure("请选择规则") }
        var d = original
        func present(_ edit: [String: Any]?, _ selection: [String]) async throws -> [String: Any] {
            guard let next = try await call(["type": "draft", "revision": original["revision"] ?? "", "index": original["index"] ?? NSNull(), "kind": kind, "document": d["document"] ?? [:], "selection": selection, "edit": edit.map { $0 as Any } ?? NSNull()])["rule"] as? [String: Any] else { throw ProfileStore.failure("草稿响应无效") }
            return next
        }
        let oldFields = original["fields"] as? [[String: Any]] ?? []
        var changed: [String: String] = [:]
        for f in oldFields { if let key = f["key"] as? String, values[key] != f["value"] as? String { changed[key] = values[key] ?? "" } }
        if !changed.isEmpty { d = try await present(["type": "fields", "values": changed], d["selection"] as? [String] ?? []) }
        if edit != nil || selection != nil { d = try await present(edit, selection ?? d["selection"] as? [String] ?? []) }
        let oldData = try JSONSerialization.data(withJSONObject: original["document"] ?? [:], options: .sortedKeys)
        let newData = try JSONSerialization.data(withJSONObject: d["document"] ?? [:], options: .sortedKeys)
        if oldData != newData { if undo.count == 16 { undo.removeFirst() }; undo.append(try JSONSerialization.data(withJSONObject: original)); redo = [] }
        adopt(d); return d
    }
    func edit(_ action: [String: Any]? = nil, selection: [String]? = nil) { work { try await self.transform(action, selection: selection); self.persist(); self.status = "草稿已更新，尚未保存。" } }
    func history(_ forward: Bool) {
        guard let d = draft, let current = try? JSONSerialization.data(withJSONObject: d) else { return }
        let data = forward ? redo.popLast() : undo.popLast()
        guard let data, let next = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else { return }
        if forward { undo.append(current) } else { redo.append(current) }; adopt(next); persist()
    }
    func save() { work {
        let d = try await self.transform()
        _ = try await self.call(["type": "put_rule", "kind": self.kind, "revision": d["revision"] ?? "", "index": d["index"] ?? NSNull(), "document": d["document"] ?? [:]])
        self.draftTask?.cancel()
        self.draft = nil
        do {
            _ = try await ProfileDraftWriter.shared.request(["type":"clear_rule_draft"])
            self.ownsDraft = false
            self.draftStatus = ""
            try await self.load()
            self.status = "本地规则已保存，核心尚未应用，下次连接生效。"
        }
        catch { self.status="规则保存已确认；读取或草稿清理失败，请只读核对，勿重复保存："+error.localizedDescription }
    } }
    func reorder(_ from: Int, _ to: Int) { work { _ = try await self.call(["type": "move_rule", "kind": self.kind, "revision": self.page["revision"] ?? "", "from": from, "to": to]); try await self.load(self.offset) } }
    func remove(_ index: Int) { work { _ = try await self.call(["type": "remove_rule", "kind": self.kind, "revision": self.page["revision"] ?? "", "index": index]); try await self.load() } }
    func persist() {
        draftTask?.cancel(); guard let d=draft else {return}
        let rule:[String:Any] = ["kind":kind,"index":d["index"] ?? NSNull(),"document":d["document"] ?? [:],"selection":d["selection"] ?? []]
        let action:[String:Any] = ["type":"save_rule_draft","revision":d["revision"] ?? "","rule":rule,"values":values]
        draftTask = Task {
            do {
                try await Task.sleep(nanoseconds: 600_000_000)
                try Task.checkCancellation()
                ownsDraft = true
                _ = try await ProfileDraftWriter.shared.request(action)
                try Task.checkCancellation()
                draftStatus = "规则草稿已私有保存，24 小时内可恢复"
            } catch is CancellationError {} catch {
                if !Task.isCancelled { draftStatus = "规则草稿未落盘：" + error.localizedDescription }
            }
        }
    }
    func readDraft() { work { self.recovery=try await ProfileDraftWriter.shared.request(["type":"read_rule_draft"])["explanation"] as? [String:Any];self.recovering=self.recovery?["state"] as? String == "available";if !self.recovering {self.status="没有有效磁盘草稿（最多 24 小时）"} } }
    func restoreDraft() { work {
        guard let saved=self.recovery,saved["stale"] as? Bool != true,let rule=saved["rule"] as? [String:Any] else {return}
        self.kind=rule["kind"] as? String ?? "route"
        guard let d=try await self.call(["type":"draft","revision":saved["revision"] ?? "","index":rule["index"] ?? NSNull(),"kind":self.kind,"document":rule["document"] ?? [:],"selection":rule["selection"] ?? []])["rule"] as? [String:Any] else {throw ProfileStore.failure("草稿读取失败")}
        self.adopt(d)
        self.ownsDraft = true
        for (key,value) in saved["values"] as? [String:String] ?? [:] where self.values[key] != nil {self.values[key]=value}
        self.undo=[];self.redo=[];self.recovery=nil;self.status="已恢复规则草稿，尚未提交"
    } }
    func clearDraft(returnToList: Bool = false) {
        work {
            self.draftTask?.cancel()
            if !returnToList || self.ownsDraft {
                _ = try await ProfileDraftWriter.shared.request(["type":"clear_rule_draft"])
                self.ownsDraft = false
                self.draftStatus = "磁盘草稿已丢弃"
            }
            if returnToList { try await self.load() }
        }
    }
    func verify() { work { let r=try await self.call(["type":"verify","revision":self.draft?["revision"] ?? self.page["revision"] ?? "absent"]);self.status=(r["explanation"] as? [String:Any])?["note"] as? String ?? "核对未完成" } }
    func explain() { work {
        guard let port = self.targetPort else { return }
        self.explanation = nil
        let response = try await self.call(["type": "explain", "host": self.host.trimmingCharacters(in: .whitespacesAndNewlines), "port": port, "network": self.previewType == "udp" ? "udp" : "tcp", "query_type": self.isDNS ? self.previewType as Any : NSNull()])
        self.explanation = response["explanation"] as? [String: Any]
    } }
}

struct RuleEditor: View {
    let active: Bool
    @StateObject private var model = RuleModel()
    @State private var visible = false
    @State private var discard = false
    @Environment(\.dynamicTypeSize) private var typeSize
    @Environment(\.horizontalSizeClass) private var width
    private var actions: AnyLayout {
        if typeSize.isAccessibilitySize || (width == .compact && typeSize >= .xLarge) {
            return AnyLayout(VStackLayout(alignment: .leading, spacing: 12))
        }
        return AnyLayout(HStackLayout(spacing: 12))
    }
    @State private var deleting: Int?
    var body: some View {
        Button("路由 / DNS 嵌套规则") { visible = true; model.work { try await model.load() } }.disabled(active)
            .sheet(isPresented: $visible) { editor }
    }
    private var editor: some View {
        NavigationStack {
            Form {
                Section { Text(model.status); Text(model.draftStatus); if model.busy { ProgressView() }
                    Button("恢复磁盘草稿") { model.readDraft() }.disabled(model.busy || model.draft != nil)
                    Button("丢弃磁盘草稿") { model.clearDraft() }.disabled(model.busy || model.draft != nil)
                    Button("只读核对，保留草稿") { model.verify() }.disabled(model.busy)
                }
                if model.draft == nil { list } else { conditions; fieldValues; operations }
                Section("离线预览已保存配置") {
                TextField("域名或 IP", text: $model.host)
                if !model.isDNS { TextField("端口 1–65535", text: $model.port).keyboardType(.numberPad) }
                    Picker("输入类型", selection: $model.previewType) { ForEach(["tcp", "udp", "A", "AAAA"], id: \.self) { Text($0).tag($0) } }
                Button("解释匹配结果") { model.explain() }.disabled(model.targetPort == nil || model.host.isEmpty)
                if let explanation = model.explanation {
                    Text(explanation["summary"] as? String ?? "未取得匹配详情")
                    let rows = explanation["trace"] as? [[String: Any]] ?? []
                    DisclosureGroup(explanation["trace_truncated"] as? Bool == true ? "匹配路径（部分）" : "匹配路径") {
                        ForEach(rows.indices, id: \.self) { i in
                            Text("\(rows[i]["path"] ?? "") · \(rows[i]["result"] ?? "")")
                        }
                    }
                    Text(explanation["note"] as? String ?? "").font(.footnote)
                } else {
                    Text("只使用给定元数据，不解析 DNS、不验证实际出口。")
                }
                }.disabled(active || model.busy)
                if model.draft != nil { Button("保存规则") { model.save() }.disabled(active || model.busy) }
            }
            .navigationTitle("嵌套规则编辑")
            .buttonStyle(.borderless)
            .alert("恢复规则草稿",isPresented:$model.recovering) {
                Button("恢复到表单") { model.restoreDraft() }.disabled(model.recovery?["stale"] as? Bool == true)
                Button("取消",role:.cancel) {}
            } message: { Text(model.recovery?["stale"] as? Bool == true ? "文件版本已改变；请先只读核对，草稿保留。" : "恢复不自动提交；撤销历史不恢复。") }
            .toolbar { Button(model.draft == nil ? "关闭" : "返回列表") { if model.draft == nil { visible = false } else { discard = true } }.disabled(model.busy) }
            .interactiveDismissDisabled(model.busy || model.draft != nil)
            .alert("放弃未保存的草稿？", isPresented: $discard) {
                Button("放弃并返回", role: .destructive) { model.clearDraft(returnToList: true) }
                Button("继续编辑", role: .cancel) {}
            }
            .alert("删除所选规则？", isPresented: Binding(get: { deleting != nil }, set: { if !$0 { deleting = nil } })) {
                Button("确认删除", role: .destructive) { if let index = deleting { model.remove(index) }; deleting = nil }
                Button("取消", role: .cancel) { deleting = nil }
            }
        }
    }
    private var list: some View {
        Section("规则顺序") {
            actions { ForEach(["route", "dns"], id: \.self) { kind in Button(kind == "route" ? "路由规则" : "DNS 规则") { model.kind = kind; model.work { try await model.load() } } } }
            Button("新建规则") { model.work { try await model.select(nil) } }
            ForEach(model.entries) { item in
                Button("\(item.index + 1). \(item.name)") { model.work { try await model.select(item.index) } }
                actions {
                    Button("上移 \(item.index + 1)") { model.reorder(item.index, item.index - 1) }.disabled(item.index == 0)
                    Button("下移 \(item.index + 1)") { model.reorder(item.index, item.index + 1) }.disabled(item.index + 1 >= model.total)
                    Button("删除 \(item.index + 1)", role: .destructive) { deleting = item.index }
                }
            }
            actions {
                Button("上一页") { model.work { try await model.load(max(0, model.offset - 32)) } }.disabled(model.offset == 0)
                Text("当前 \(model.total>0 ? model.offset+1 : 0)–\(model.offset+model.entries.count) / \(model.total) 条；其余见分页")
                Button("下一页") { model.work { try await model.load(model.offset + 32) } }.disabled(model.offset + 32 >= model.total)
            }
        }.disabled(active || model.busy)
    }
    private var conditions: some View {
        Section("条件树") {
            Text("最多 8 层、128 条件。同字段 OR，不同字段 AND；未知值取反仍未知。")
            ForEach(model.rows) { row in
                Button((row.path == model.draft?["selection"] as? [String] ? "● " : "○ ") + row.label) { model.edit(selection: row.path) }.padding(.leading, CGFloat(row.depth * 12))
            }
        }.disabled(active || model.busy)
    }
    private var fieldValues: some View {
        Section("所选条件字段") {
            ForEach(model.fields) { f in
                if f.boolean { Toggle(f.label, isOn: Binding(get: { model.values[f.key] == "true" }, set: { model.values[f.key] = String($0); model.persist() })) }
                else { TextField(f.label, text: Binding(get: { model.values[f.key] ?? "" }, set: { if $0.utf8.count <= 8192 { model.values[f.key] = $0; model.persist() } }), axis: ["lines", "numbers"].contains(f.input) ? .vertical : .horizontal).lineLimit(1...5) }
                if !f.hint.isEmpty { Text(f.hint).font(.caption).foregroundStyle(.secondary) }
            }
            Button("写入字段草稿") { model.edit() }
        }.disabled(active || model.busy)
    }
    private var operations: some View {
        Section("结构操作") {
            ForEach(["all", "any", "not"], id: \.self) { branch in
                actions {
                    Button("添加 \(branch.uppercased())") { model.edit(["type": "add", "branch": branch]) }
                    Button("包裹 \(branch.uppercased())") { model.edit(["type": "wrap", "branch": branch]) }
                }
            }
            actions { Button("复制条件") { model.edit(["type": "copy"]) }; Button("删除条件", role: .destructive) { model.edit(["type": "remove"]) } }
            actions { Button("条件上移") { model.edit(["type": "move", "direction": -1]) }; Button("条件下移") { model.edit(["type": "move", "direction": 1]) } }
            actions { Button("撤销") { model.history(false) }.disabled(model.undo.isEmpty); Button("重做") { model.history(true) }.disabled(model.redo.isEmpty) }
        }.disabled(active || model.busy)
    }
}

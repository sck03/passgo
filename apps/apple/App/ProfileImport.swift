import SwiftUI
import UniformTypeIdentifiers

private struct ProfileBackup: FileDocument {
    static var readableContentTypes: [UTType] { [.data] }
    var data: Data
    init(data: Data) { self.data=data }
    init(configuration: ReadConfiguration) throws {
        guard let bytes=configuration.file.regularFileContents, (1...1048576).contains(bytes.count) else { throw ProfileStore.failure("备份为空或过大") }
        data=bytes
    }
    func fileWrapper(configuration: WriteConfiguration) throws -> FileWrapper { FileWrapper(regularFileWithContents:data) }
}

struct ProfileImport: View {
    let active: Bool
    @State private var history: [[String: Any]] = []
    @State private var historyPreview: [String: Any] = [:]
    @State private var restoring = false
    @State private var picking = false
    @State private var image = false
    @State private var camera = false
    @State private var urlDialog = false
    @State private var confirming = false
    @State private var busy = false
    @State private var url = ""
    @State private var status = ""
    @State private var bytes: Data?
    @State private var preview: [String: Any] = [:]
    @State private var exporting = false
    @State private var backup: ProfileBackup?
    var body: some View {
        Group {
            Button("导出私密配置备份") { exportBackup() }.disabled(busy)
            Text("备份可能含订阅地址和本机路径；不包含凭据库、证书、规则包和运行数据库。恢复使用下方导入预览。")
            Button("配置历史与恢复（最多 8 份）") { historyAction(["type":"history"]) }.disabled(active || busy)
            ForEach(history.indices, id: \.self) { index in
                let id = history[index]["revision"] as? String ?? ""
                Button("预览历史 " + String(id.prefix(12))) { historyAction(["type":"restore","revision":id]) }.disabled(active || busy)
            }
            Button("导入 YAML / TOML 配置") { image = false; picking = true }.disabled(active || busy)
            Button("从 HTTPS URL 导入") { urlDialog = true }.disabled(active || busy)
            Button("从已保存在线来源更新") { loadOnlineSource() }.disabled(active || busy)
            Button("摄像头扫码") { camera = true }.disabled(active || busy)
            Button("二维码图片") { image = true; picking = true }.disabled(active || busy)
            if busy { ProgressView() }
            if !status.isEmpty { Text(status).accessibilityLabel("导入状态：" + status) }
        }
        .fileExporter(isPresented: $exporting, document: backup, contentType: .data, defaultFilename: "passgo-backup.yaml") { result in
            if case .success = result { status="配置备份已导出；凭据和外部文件须单独准备。" }
            else if case .failure(let error) = result { status="备份未完成："+error.localizedDescription }
            backup=nil;busy=false
        }
        .onChange(of: exporting) { presented in
            if !presented { busy=false }
        }
        .sheet(isPresented: $restoring) {
            Form {
                Text("确认恢复历史配置").font(.headline)
                Text((historyPreview["impact"] as? [String:Any])?["note"] as? String ?? "恢复后下次连接生效")
                Text("凭据不随历史恢复。文件版本冲突或被核心使用时拒绝。")
                Button("恢复") { historyAction(["type":"restore","revision":historyPreview["candidate_sha256"] ?? "","expected_revision":historyPreview["revision"] ?? ""]) }.disabled(active || busy || historyPreview["valid"] as? Bool == false)
                Button("取消") { restoring=false }.disabled(busy)
            }.padding().frame(minWidth:320,minHeight:300).interactiveDismissDisabled(busy)
        }
        .fileImporter(isPresented: $picking, allowedContentTypes: image ? [.image] : [.data]) { result in
            guard !active, !busy else { return }
            do {
                let source = try result.get()
                if image {
                    busy = true
                    Task { do { url = try await Task.detached { try QrImage.read(source) }.value; urlDialog = true } catch { status = error.localizedDescription }; busy = false }
                } else { prepare { try ProfileAPI.read(source, limit: 1048576) } }
            } catch { status = error.localizedDescription }
        }
        .sheet(isPresented: $camera) { QrScanner(found: { text in url = text; camera = false; urlDialog = true }, close: { camera = false }) }
        .sheet(isPresented: $urlDialog) {
            Form {
                Text("确认下载来源").font(.headline)
                Text("使用系统网络下载完整 PassGo YAML / TOML，最多 1 MiB、15 秒，不跟随跳转。确认保存时记住此在线来源，不会自动连接或自动覆盖运行配置。地址可能含令牌，请勿分享。")
                TextField("HTTPS URL", text: $url, axis: .vertical).lineLimit(1...5)
                Button("下载并预览") { let source = url; urlDialog = false; prepare { try ProfileAPI.fetch(source) } }.disabled(active || busy)
                Button("取消") { urlDialog = false }
            }.padding().frame(minWidth: 320, minHeight: 320)
        }
        .sheet(isPresented: $confirming, onDismiss: { bytes = nil; preview = [:] }) {
            Form {
                Text("确认替换完整配置").font(.headline)
                Text("节点 \((preview["nodes"] as? [String])?.count ?? 0) · 路由规则 \(preview["rules"] as? Int ?? 0) · DNS 规则 \(preview["dns_rules"] as? Int ?? 0)")
                Text("DNS \(preview["dns"] as? Bool ?? false) · TUN \(preview["tun"] as? Bool ?? false)")
                Text("SHA-256：" + (preview["candidate_sha256"] as? String ?? "" )).textSelection(.enabled)
                Text((preview["impact"] as? [String:Any])?["note"] as? String ?? "确认后替换旧配置")
                Text("凭据和 CA 文件需单独准备；保存成功不表示已连接。")
                Text(status)
                Button("确认替换", role: .destructive) { commit() }.disabled(active || busy || preview["valid"] as? Bool == false)
                Button("取消") { confirming = false }.disabled(busy)
            }.padding().frame(minWidth: 320, minHeight: 400).interactiveDismissDisabled(busy)
        }
    }
    private func exportBackup() {
        guard !busy else { return };busy=true
        Task {
            do {
                let result=try await Task.detached { try ProfileAPI.request(["type":"export"]) }.value
                guard let value=result["explanation"] as? [String:Any], let text=value["text"] as? String else { throw ProfileStore.failure("备份未确认") }
                backup=ProfileBackup(data:Data(text.utf8));status=value["note"] as? String ?? "";exporting=true
            } catch { status=error.localizedDescription;busy=false }
        }
    }
    private func loadOnlineSource() {
        guard !active, !busy else { return }; busy = true
        let before = url
        Task {
            do {
                let result = try await Task.detached { try ProfileAPI.request(["type":"inspect"]) }.value
                let profile = result["profile"] as? [String:Any]
                let fields = profile?["fields"] as? [[String:Any]] ?? []
                let source = fields.first { $0["key"] as? String == "profile_source.url" }?["value"] as? String ?? ""
                if url != before { status = "在线地址草稿已改变，保留新输入。" }
                else if source.isEmpty { status = "尚未保存完整配置在线来源；可从 HTTPS URL 导入。" }
                else { url = source; urlDialog = true }
            } catch { status = error.localizedDescription }
            busy = false
        }
    }
    private func historyAction(_ action: [String:Any]) {
        guard !active, !busy else { return }; busy=true
        Task {
            do {
                let result = try await Task.detached { try JSONSerialization.jsonObject(with: ProfileAPI.data(action)) as? [String:Any] ?? [:] }.value
                if let error=result["error"] as? String { throw ProfileStore.failure(error) }
                if action["type"] as? String == "history" { history=result["explanation"] as? [[String:Any]] ?? [] }
                else if action["expected_revision"] == nil { historyPreview=result["explanation"] as? [String:Any] ?? [:];restoring=true }
                else { restoring=false;history=[];status="历史配置已恢复，下次连接生效" }
            } catch { status=error.localizedDescription }
            busy=false
        }
    }
    private func prepare(_ read: @escaping () throws -> Data) {
        guard !active, !busy else { return }; busy = true
        Task {
            do { let (data, result) = try await Task.detached { let d = try read(); return (d, try ProfileAPI.importProfile(d)) }.value; bytes = data; preview = result; status = "预览通过，尚未保存。"; confirming = true }
            catch { status = "未导入：" + error.localizedDescription }
            busy = false
        }
    }
    private func commit() {
        guard !active, !busy, let data = bytes else { return }; busy = true; let expected = preview
        Task {
            do { _ = try await Task.detached { try ProfileAPI.importProfile(data, preview: expected) }.value; status = "配置已保存，下次连接使用。"; confirming = false }
            catch { status = "未替换：" + error.localizedDescription }
            busy = false
        }
    }
}

import SwiftUI
import UniformTypeIdentifiers

struct ProfileImport: View {
    let active: Bool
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
    var body: some View {
        Group {
            Button("导入 TOML 配置") { image = false; picking = true }.disabled(active || busy)
            Button("从 HTTPS URL 导入") { urlDialog = true }.disabled(active || busy)
            Button("摄像头扫码") { camera = true }.disabled(active || busy)
            Button("二维码图片") { image = true; picking = true }.disabled(active || busy)
            if busy { ProgressView() }
            if !status.isEmpty { Text(status).accessibilityLabel("导入状态：" + status) }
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
                Text("使用系统网络下载完整 PassGo TOML，最多 1 MiB、15 秒，不跟随跳转。下载后预览，不会自动连接。地址可能含令牌，请勿分享。")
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
                Text("确认后替换旧配置。凭据和 CA 文件需单独准备；保存成功不表示已连接。")
                Text(status)
                Button("确认替换", role: .destructive) { commit() }.disabled(active || busy)
                Button("取消") { confirming = false }.disabled(busy)
            }.padding().frame(minWidth: 320, minHeight: 400).interactiveDismissDisabled(busy)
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

import Foundation
import CryptoKit
import PassGoCore

/// All profile interpretation and validation stays in core. Call on a worker.
enum ProfileAPI {
    static func decode(_ data: Data) throws -> [String: Any] {
        guard let value = try JSONSerialization.jsonObject(with: data) as? [String: Any] else { throw ProfileStore.failure("配置响应无效") }
        if let error = value["error"] as? String {
            let outcome = value["outcome"] as? String ?? "unknown"
            let label = outcome == "not_committed" ? "未提交" : outcome == "read_failed" ? "读取失败" : "结果未知待核对"
            throw NSError(domain:"PassGo.Profile", code:1, userInfo:[NSLocalizedDescriptionKey:label + "：" + error, "field":value["error_field"] as? String ?? "", "outcome":outcome])
        }
        guard value["version"] as? Int == 1 else { throw ProfileStore.failure("配置接口版本不兼容") }
        return value
    }
    static func path() throws -> Data { Data(try ProfileStore.directory.appendingPathComponent("client.toml").path.utf8) }
    static func data(_ action: [String: Any]) throws -> Data {
        let path = try path()
        let request = try JSONSerialization.data(withJSONObject: ["version": 1, "action": action])
        guard request.count <= 65536 else { throw ProfileStore.failure("单条规则文档超过 64 KiB") }
        var output = [UInt8](repeating: 0, count: 65536)
        let n = path.withUnsafeBytes { p in request.withUnsafeBytes { r in output.withUnsafeMutableBufferPointer { o in
            pg_profile(p.bindMemory(to: UInt8.self).baseAddress, path.count, r.bindMemory(to: UInt8.self).baseAddress, request.count, o.baseAddress, o.count)
        } } }
        guard n > 0 else { throw ProfileStore.failure("配置操作未确认") }
        return Data(output.prefix(n))
    }
    static func request(_ action: [String: Any]) throws -> [String: Any] {
        let deadline = Date().addingTimeInterval(60)
        func read(_ action: [String: Any]) throws -> [String: Any] {
            guard Date() < deadline else { throw ProfileStore.failure("配置读取超时") }
            return try decode(data(action))
        }
        if action["type"] as? String == "export" {
            var text = Data(), revision: String?, digest: String?, expected: Int?
            for _ in 0..<256 {
                var response = try read(["type":"export_chunk", "revision": revision as Any? ?? NSNull(), "offset":text.count])
                guard var part = response["explanation"] as? [String: Any], let chunk = part["text"] as? String,
                      let total = part["total"] as? Int, let next = part["next"] as? Int, let offset = part["offset"] as? Int,
                      let rev = part["revision"] as? String, let sha = part["sha256"] as? String,
                      (1...1048576).contains(total), offset == text.count, next == offset + chunk.utf8.count, next > offset, next <= total,
                      expected == nil || expected == total, revision == nil || revision == rev, digest == nil || digest == sha else { throw ProfileStore.failure("配置分块无效") }
                revision = rev; digest = sha; expected = total; text.append(contentsOf: chunk.utf8)
                if next == total {
                    guard SHA256.hash(data: text).map({ String(format: "%02x", $0) }).joined() == sha else { throw ProfileStore.failure("配置备份摘要不匹配") }
                    part["text"] = String(decoding: text, as: UTF8.self); response["explanation"] = part; return response
                }
            }
            throw ProfileStore.failure("配置分块不完整")
        }
        var response = try read(action)
        if var profile = response["profile"] as? [String: Any], var fields = profile["fields"] as? [[String: Any]], let revision = profile["revision"] as? String {
            do {
                let total = profile["total"] as? Int ?? fields.count
                guard total >= fields.count && total <= 1024 else { throw ProfileStore.failure("配置字段过多") }
                while fields.count < total {
                    let page = try read(["type":"inspect_page", "revision":revision, "offset":fields.count])
                    guard let next = page["profile"] as? [String: Any], let part = next["fields"] as? [[String: Any]],
                          next["revision"] as? String == revision, next["total"] as? Int == total, next["offset"] as? Int == fields.count,
                          !part.isEmpty, part.count <= total - fields.count else { throw ProfileStore.failure("配置分页无效") }
                    fields.append(contentsOf: part)
                }
                profile["fields"] = fields; response["profile"] = profile
            } catch {
                if ["save","import_ca","clear_ca"].contains(action["type"] as? String ?? "") { throw ProfileStore.failure("保存已确认，但读取新配置未完成；请重新读取，勿重复保存：" + error.localizedDescription) }
                throw error
            }
        }
        return response
    }
    static func assembledData(_ action: [String: Any]) throws -> Data { try JSONSerialization.data(withJSONObject: request(action)) }
    static func importProfile(_ bytes: Data, preview: [String: Any]? = nil) throws -> [String: Any] {
        guard (1...1048576).contains(bytes.count) else { throw ProfileStore.failure("配置为空或超过 1 MiB") }
        let path = try path(), revision = Data((preview?["revision"] as? String ?? "").utf8), candidate = Data((preview?["candidate_sha256"] as? String ?? "").utf8)
        var output = [UInt8](repeating: 0, count: 65536)
        let n = path.withUnsafeBytes { p in bytes.withUnsafeBytes { b in revision.withUnsafeBytes { r in candidate.withUnsafeBytes { c in output.withUnsafeMutableBufferPointer { o in
            pg_import_profile(p.bindMemory(to: UInt8.self).baseAddress, path.count, b.bindMemory(to: UInt8.self).baseAddress, bytes.count, r.bindMemory(to: UInt8.self).baseAddress, revision.count, c.bindMemory(to: UInt8.self).baseAddress, candidate.count, o.baseAddress, o.count)
        } } } } }
        guard n > 0 else { throw ProfileStore.failure("配置导入未确认") }
        return try decode(Data(output.prefix(n)))
    }
    static func fetch(_ url: String) throws -> Data {
        let input = Data(url.trimmingCharacters(in: .whitespacesAndNewlines).utf8)
        guard (1...4096).contains(input.count) else { throw ProfileStore.failure("URL 为空或过长") }
        var output = [UInt8](repeating: 0, count: 1048576)
        let n = input.withUnsafeBytes { p in output.withUnsafeMutableBufferPointer { o in pg_fetch_profile(p.bindMemory(to: UInt8.self).baseAddress, input.count, o.baseAddress, o.count) } }
        guard n > 0 else { throw ProfileStore.failure("HTTPS 下载失败，已拒绝跳转、超时或过大响应") }
        return Data(output.prefix(n))
    }
    static func read(_ url: URL, limit: Int) throws -> Data {
        let access = url.startAccessingSecurityScopedResource()
        defer { if access { url.stopAccessingSecurityScopedResource() } }
        let file = try FileHandle(forReadingFrom: url)
        defer { try? file.close() }
        let data = try file.read(upToCount: limit + 1) ?? Data()
        guard !data.isEmpty, data.count <= limit else { throw ProfileStore.failure("文件为空或超过大小限制") }
        return data
    }
}

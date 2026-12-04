import Foundation
import PassGoCore

/// All profile interpretation and validation stays in core. Call on a worker.
enum ProfileAPI {
    static func decode(_ data: Data) throws -> [String: Any] {
        guard let value = try JSONSerialization.jsonObject(with: data) as? [String: Any] else { throw ProfileStore.failure("配置响应无效") }
        if let error = value["error"] as? String { throw ProfileStore.failure(error) }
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
    static func request(_ action: [String: Any]) throws -> [String: Any] { try decode(data(action)) }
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

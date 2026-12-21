import Foundation
import PassGoCore

final class Core {
    let id: UInt64
    init() throws {
        let path = Data(try ProfileStore.directory.appendingPathComponent("client.toml").path.utf8)
        var credentials = try ProfileStore.secrets()
        defer { credentials.resetBytes(in: 0..<credentials.count) }
        let result = path.withUnsafeBytes { p in credentials.withUnsafeBytes { c in
            pg_start(p.bindMemory(to: UInt8.self).baseAddress, path.count, c.bindMemory(to: UInt8.self).baseAddress, credentials.count)
        } }
        guard result > 0 else { throw ProfileStore.failure("核心启动失败，请检查配置和凭据") }
        id = UInt64(result)
    }
    func settings() throws -> [String: Any] {
        var buffer = [UInt8](repeating: 0, count: 65536)
        let n = buffer.withUnsafeMutableBufferPointer { pg_settings(id, $0.baseAddress, $0.count) }
        guard n > 0, let settings = try JSONSerialization.jsonObject(with: Data(buffer.prefix(n))) as? [String: Any]
        else { throw ProfileStore.failure("无效的平台设置") }
        return settings
    }
    func input(_ data: Data) -> Int {
        data.withUnsafeBytes { pg_input(id, $0.bindMemory(to: UInt8.self).baseAddress, data.count) }
    }
    func output(into buffer: inout [UInt8]) throws -> Data {
        let n = buffer.withUnsafeMutableBufferPointer { pg_output(id, $0.baseAddress, $0.count) }
        guard n >= 0 else { throw ProfileStore.failure("包通道已关闭") }
        return Data(buffer.prefix(n))
    }
    func command(_ request: Data) -> Data? {
        guard request.count <= 65536 else { return nil }
        var buffer = [UInt8](repeating: 0, count: 65536)
        let n = request.withUnsafeBytes { input in buffer.withUnsafeMutableBufferPointer { output in
            pg_command(id, input.bindMemory(to: UInt8.self).baseAddress, request.count, output.baseAddress, output.count)
        } }
        return n >= 0 ? Data(buffer.prefix(n)) : nil
    }
    func changed() { _ = pg_network_changed(id) }
    func memoryPressure(_ level: UInt8) { _ = pg_memory_pressure(id,level) }
    func stop() { _ = pg_stop(id) }
}

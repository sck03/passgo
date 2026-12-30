import Foundation
import PassGoCore

final class Core {
    let id: UInt64
    let attempt: UInt64
    init() throws {
        let attempt = LifecycleDiagnostics.begin()
        self.attempt = attempt
        let path: Data
        do { path = Data(try ProfileStore.directory.appendingPathComponent("client.toml").path.utf8) }
        catch { LifecycleDiagnostics.record(attempt, 6, error: error); throw error }
        var credentials: Data
        do { credentials = try ProfileStore.secrets() }
        catch { LifecycleDiagnostics.record(attempt, 2, error: error); throw error }
        defer { credentials.resetBytes(in: 0..<credentials.count) }
        let result = path.withUnsafeBytes { p in credentials.withUnsafeBytes { c in
            pg_start(attempt, p.bindMemory(to: UInt8.self).baseAddress, path.count, c.bindMemory(to: UInt8.self).baseAddress, credentials.count)
        } }
        LifecycleDiagnostics.capture()
        guard result > 0 else { throw ProfileStore.failure("核心启动失败，请在工具的日志中查看具体原因") }
        id = UInt64(result)
    }
    func record(_ code: UInt32, error: Error? = nil) { LifecycleDiagnostics.record(attempt, code, error: error) }
    func settings() throws -> [String: Any] {
        var buffer = [UInt8](repeating: 0, count: 65536)
        let n = buffer.withUnsafeMutableBufferPointer { pg_settings(id, $0.baseAddress, $0.count) }
        guard n > 0, let settings = try JSONSerialization.jsonObject(with: Data(buffer.prefix(n))) as? [String: Any]
        else { throw ProfileStore.failure("无效的平台设置") }
        return settings
    }
    func input(_ packets: [Data]) -> Int {
        var batch=Data();batch.reserveCapacity(65536)
        var count=0
        func flush() -> Bool {
            let consumed=batch.withUnsafeBytes {pg_input_batch(id,$0.bindMemory(to:UInt8.self).baseAddress,batch.count)}
            return consumed==batch.count
        }
        for packet in packets {
            guard !packet.isEmpty,packet.count<=9000 else {return -1}
            if count==16 || batch.count+packet.count+2>65536 {
                guard flush() else {return -1}
                batch.removeAll(keepingCapacity:true);count=0
            }
            batch.append(UInt8(packet.count>>8));batch.append(UInt8(packet.count&255));batch.append(packet);count+=1
        }
        return batch.isEmpty || flush() ? 0 : -1
    }
    func output(into buffer: inout [UInt8]) throws -> [Data] {
        let n = buffer.withUnsafeMutableBufferPointer { pg_output_batch(id, $0.baseAddress, $0.count) }
        guard n >= 0 else { throw ProfileStore.failure("包通道已关闭") }
        var packets:[Data]=[];packets.reserveCapacity(16)
        var offset=0
        while offset<n {
            guard offset+2<=n,packets.count<16 else {throw ProfileStore.failure("包批次不完整")}
            let size=Int(buffer[offset])<<8 | Int(buffer[offset+1]);offset+=2
            guard size>0,size<=9000,offset+size<=n else {throw ProfileStore.failure("包批次无效")}
            packets.append(Data(buffer[offset..<offset+size]));offset+=size
        }
        return packets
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
    func stop() { _ = pg_stop(id); LifecycleDiagnostics.capture() }
}

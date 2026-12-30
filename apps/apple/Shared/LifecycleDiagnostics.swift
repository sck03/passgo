import Foundation
import PassGoCore

/// Fixed native catalogue records; no exception messages or configuration enter this file.
enum LifecycleDiagnostics {
    static let capacity = 32768
    private static let lock = NSLock()
    // App and extension have separate native journals and must never overwrite each other.
    private static let source = Bundle.main.object(forInfoDictionaryKey: "NSExtension") == nil ? "app" : "tunnel"
    struct Record: Identifiable, Equatable {
        let source: String
        let attempt: UInt64
        let sequence: UInt64
        let at: Date
        let code: String
        let stage: String
        let level: String
        let summary: String
        let osCode: Int
        let reason: String
        var id: String { "\(source):\(attempt):\(sequence)" }
    }
    private static func file(_ source: String) -> URL? {
        guard let directory = try? ProfileStore.directory else { return nil }
        return directory.appendingPathComponent(source == "tunnel" ? "tunnel-lifecycle-diagnostics.json" : "app-launch-diagnostics.json")
    }
    private static func snapshot() -> Data? {
        var buffer = [UInt8](repeating: 0, count: capacity)
        let n = buffer.withUnsafeMutableBufferPointer { pg_lifecycle_diagnostics($0.baseAddress, $0.count) }
        return n > 0 && n <= capacity ? Data(buffer.prefix(n)) : nil
    }
    private static func save(_ data: Data?) {
        guard let data, data.count <= capacity, let file = file(source) else { return }
        do {
            try data.write(to: file, options: .atomic)
            try FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: file.path)
        } catch { /* Diagnostics never prevent releasing the tunnel. */ }
    }
    static func begin() -> UInt64 {
        lock.lock(); defer { lock.unlock() }
        let attempt = pg_lifecycle_begin()
        save(snapshot())
        return attempt
    }
    static func record(_ attempt: UInt64, _ code: UInt32, error: Error? = nil) {
        lock.lock(); defer { lock.unlock() }
        let osCode = error.map { Int32(clamping: ($0 as NSError).code) } ?? 0
        guard pg_lifecycle_record(attempt, code, osCode) == 0 else { return }
        save(snapshot())
    }
    @discardableResult static func capture() -> Data? {
        lock.lock(); defer { lock.unlock() }
        let data = snapshot(); save(data); return data
    }
    private static func read(_ source: String) -> Data? {
        guard let file = file(source), let handle = try? FileHandle(forReadingFrom: file) else { return nil }
        defer { try? handle.close() }
        guard let data = try? handle.read(upToCount: capacity + 1), data.count <= capacity else { return nil }
        return data
    }
    static func readRecords() -> [Record] {
        let rows = records(read("app"), source: "app") + records(read("tunnel"), source: "tunnel")
        return Array(rows.sorted {
            if $0.at != $1.at { return $0.at > $1.at }
            if $0.source != $1.source { return $0.source < $1.source }
            return $0.sequence > $1.sequence
        }.prefix(64))
    }
    static func records(_ data: Data?, source: String) -> [Record] {
        guard let data, data.count <= capacity,
              let object = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              object["version"] as? Int == 1,
              let rows = object["records"] as? [[String: Any]], rows.count <= 64 else { return [] }
        return rows.compactMap { row in
            guard let attempt = row["attempt"] as? UInt64, let sequence = row["sequence"] as? UInt64,
                  let at = row["at_ms"] as? Double, let code = row["code"] as? String, code.count <= 64,
                  let stage = row["stage"] as? String, stage.count <= 32,
                  let level = row["level"] as? String, ["info", "warning", "error"].contains(level),
                  let summary = row["summary"] as? String, summary.count <= 256,
                  let osCode = row["os_code"] as? Int, let reason = row["reason"] as? String, reason.count <= 64 else { return nil }
            return Record(source: source, attempt: attempt, sequence: sequence, at: Date(timeIntervalSince1970: at / 1000),
                          code: code, stage: stage, level: level, summary: summary, osCode: osCode, reason: reason)
        }
    }
}

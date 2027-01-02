import Foundation

/// A bounded endpoint page is only valid in the scope that supplied it.
/// The ordinary snapshot remains redacted, including after a close request.
struct ConnectionPage {
    private static let pageSize = 7

    struct Scope: Equatable {
        let instance: String
        let generation: UInt64
        let network: UInt64
        let running: Bool

        init?(_ value: [String: Any]) {
            guard let instance = value["instance"] as? String, !instance.isEmpty,
                  let generation = value["generation"] as? NSNumber,
                  let network = value["network_generation"] as? NSNumber,
                  let running = value["running"] as? Bool else { return nil }
            self.instance = instance
            self.generation = generation.uint64Value
            self.network = network.uint64Value
            self.running = running
        }
    }

    let scope: Scope
    let rows: [[String: Any]]
    let after: NSNumber?
    let next: NSNumber?
    private let health: [String: Any]

    static func request(_ base: [String: Any], after: NSNumber?) -> [String: Any] {
        var command: [String: Any] = ["type": "flow_page", "after": (after as Any?) ?? NSNull()]
        command["expected_instance"] = base["instance"]
        command["expected_generation"] = base["generation"]
        return command
    }

    private static func cursor(_ value: Any?) throws -> NSNumber? {
        if value == nil || value is NSNull { return nil }
        guard let number = value as? NSNumber, number == NSNumber(value: number.uint64Value) else {
            throw ProfileStore.failure("连接分页游标无效，请只读核对")
        }
        return number
    }

    init(_ page: [String: Any], base: [String: Any], requested: NSNumber?) throws {
        guard let health = page["health"] as? [String: Any],
              let scope = Scope(health), scope == Scope(base),
              let sequence = health["sequence"] as? NSNumber,
              let previous = base["sequence"] as? NSNumber, sequence.uint64Value >= previous.uint64Value,
              try Self.cursor(page["after"]) == requested,
              let rows = page["flows"] as? [[String: Any]],
              let total = health["active_flows"] as? NSNumber,
              rows.count <= Self.pageSize, rows.count <= total.intValue,
              health["application_upload_bytes"] is NSNumber, health["application_download_bytes"] is NSNumber
        else { throw ProfileStore.failure("连接状态已变化，请只读核对") }
        var previous = requested?.uint64Value ?? 0
        for row in rows {
            guard let id = try Self.cursor(row["id"]), id.uint64Value > previous,
                  row["endpoints"] is [String: Any] else {
                throw ProfileStore.failure("连接分页内容无效，请只读核对")
            }
            previous = id.uint64Value
        }
        let next = try Self.cursor(page["next"])
        if let next, rows.isEmpty || next.uint64Value != previous {
            throw ProfileStore.failure("连接分页游标无效，请只读核对")
        }
        self.scope = scope
        self.rows = rows
        self.after = requested
        self.next = next
        self.health = health
    }

    static func counters(_ health: [String:Any], since snapshot: [String:Any]) -> [String:Any] {
        var update: [String:Any] = [:]
        for field in ["active_flows", "application_upload_bytes", "application_download_bytes",
                      "application_upload_rate", "application_download_rate"] {
            let key = field == "active_flows" ? "flows_total" : field
            let value = health[field] as? NSNumber
            if value != snapshot[key] as? NSNumber {
                if let value { update[key] = value }
                else if field.hasSuffix("_rate") { update[key] = NSNull() }
            }
        }
        return update
    }

    func updateCounters(_ snapshot: inout [String: Any]) {
        snapshot["sequence"] = health["sequence"]
        let update = Self.counters(health, since: snapshot)
        snapshot.merge(update) { _, new in new }
    }
}

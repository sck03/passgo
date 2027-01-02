import Foundation

/// Display the core's observations without making local routing decisions.
enum LiveDiagnostics {
    typealias Record = [String: Any]

    struct ProtocolOption: Identifiable {
        let id: String
        let label: String
        let description: String
        let selectable: Bool
        let status: String

        init?(_ record: Record) {
            guard let key = record["key"] as? String, !key.isEmpty,
                  let selection = record["selection"] as? Record,
                  let allowed = selection["selectable"] as? Bool,
                  let enabled = selection["enabled"] as? Bool else { return nil }
            id = key
            label = record["label"] as? String ?? key
            description = record["description"] as? String ?? ""
            selectable = allowed
            if allowed {
                status = enabled ? "已启用" : "可添加并启用"
            } else {
                status = selection["reason"] as? String == "PROTOCOL_PORTS_REQUIRED"
                    ? "不可选，需先补全节点专用端口" : "当前不可选，请检查配置"
            }
        }
    }

    static func protocols(_ snapshot: Record) -> [ProtocolOption] {
        (snapshot["protocol_catalog"] as? [Record] ?? []).compactMap(ProtocolOption.init)
    }

    static func delivery(_ path: Record) -> String {
        switch (path["carrier"] as? String)?.uppercased() {
        case "H2": return "H2 流内封装"
        case "H3" where path["native_udp"] as? Bool == true:
            return path["folio_repair"] as? Bool == true
                ? "已协商 H3 数据报，支持 Folio 修复" : "已协商 H3 数据报"
        default: return "原生 UDP 未确认"
        }
    }

    private static func count(_ record: Record, _ key: String) -> String {
        (record[key] as? NSNumber)?.stringValue ?? "未知"
    }

    static func capacity(_ record: Record) -> String {
        func limit(_ key: String, zero: String) -> String {
            guard let value = record[key] as? NSNumber else { return "未知" }
            return value.uint64Value == 0 ? zero : value.stringValue
        }
        let device = record["device_limit"] is NSNull ? "共享" : count(record, "device_limit")
        return [
            "业务 \(count(record,"global_used")) 条（配额 \(limit("global_limit", zero: "未设置"))），当前身份 \(count(record,"device_used")) 条（配额 \(device)）",
            "本设备 · 建立中 \(count(record,"opening")) · TCP \(count(record,"tcp")) · UDP \(count(record,"udp")) · 分离 \(count(record,"detached"))",
            "远端待处理 · 全局 \(count(record,"pending_used")) / \(limit("pending_limit", zero: "不排队")) · 本设备 \(count(record,"device_pending_used")) / \(limit("device_pending_limit", zero: "不排队"))"
        ].joined(separator: "\n")
    }

    static func rejections(_ value: Any?) -> String {
        guard let reasons = value as? Record else { return "未采集" }
        if reasons.isEmpty { return "暂无记录" }
        return reasons.keys.sorted().map { "\($0) \(count(reasons, $0)) 次" }.joined(separator: "，")
    }

    static func packets(_ flow: Record) -> [String] {
        var rows: [String] = []
        if let u = flow["udp"] as? Record {
            rows.append("UDP 业务包 · 提交 \(count(u, "sent")) · 回包入队 \(count(u, "received")) · 回包丢弃 \(count(u, "dropped"))（含公平份额 \(count(u, "fair_share_dropped"))）· 旧路径丢弃 \(count(u, "stale_dropped"))")
            rows.append("出站等待 \(count(u, "send_waits")) 次 · 出站 / 回包占用 \(count(u, "send_queue_bytes")) / \(count(u, "reply_queue_bytes")) B · 峰值 \(count(u, "send_peak_bytes")) / \(count(u, "reply_peak_bytes")) B")
        } else if ((flow["endpoints"] as? Record)?["network"] as? String)?.lowercased() == "udp" {
            rows.append("UDP 业务包统计未采集")
        }
        switch (flow["carrier"] as? String)?.uppercased() {
        case "H2":
            if flow["mode"] as? String == "stream-dgram" { rows.append("H2 流内封装") }
        case "H3":
            guard let d = flow["datagrams"] as? Record, let t = d["detail"] as? Record else {
                return rows + ["H3 传输记录未采集"]
            }
            rows.append("H3 传输记录 · 提交 \(count(d, "sent")) · 匹配 \(count(d, "received")) · 激活前丢弃 \(count(d, "inactive_dropped")) · 队列丢弃 \(count(d, "queue_dropped"))")
            rows.append("超长 \(count(d, "too_large")) · 发送失败 \(count(d, "send_failed")) · 等待 \(count(d, "send_wait_micros")) μs")
            rows.append("入队 \(count(t, "enqueued")) · 字节不足 \(count(t, "byte_dropped")) · 公平份额 \(count(t, "fair_dropped")) · 请求关闭 \(count(t, "closed_dropped")) · 修复存储不足 \(count(t, "repair_dropped"))")
            rows.append("占用 \(count(t, "queued_bytes")) B · 峰值 \(count(t, "peak_bytes")) B · 最长排队 \(count(t, "max_queue_micros")) μs")
            if (t["needs"] as? UInt64 ?? 0) > 0 || (t["repair_peak_bytes"] as? UInt64 ?? 0) > 0 {
                rows.append("NEED \(count(t, "needs")) 次 / \(count(t, "need_bytes")) B · 修复占用 \(count(t, "repair_bytes")) B · 峰值 \(count(t, "repair_peak_bytes")) B")
            }
        default: break
        }
        return rows
    }

    private static let outcomes: Set<String> = [
        "EXPIRED", "TIMEOUT", "CANCELLED", "DIAL", "COMPLETED", "TRANSPORT_CLOSED",
        "TRANSPORT_IO", "FORWARD_IO", "TRANSPORT_FAILED", "ANCHOR_REATTACHED", "AUTH", "DENIED", "LIMIT"
    ]
    private static func title(_ code: String, _ fields: Set<Substring>) -> String {
        switch code {
        case "SETUP_TIMEOUT", "SETUP_UNAVAILABLE": return "节点准备失败，后续结果未知 · "
        case "TRANSPORT_IO", "TRANSPORT_FAILED", "TRANSPORT_CLOSED": return "转发承载中断 · "
        case "FORWARD_IO", "DIAL": return "转发读写失败 · "
        case "EXPIRED", "OPEN_EXPIRED": break
        default: return ""
        }
        if !fields.isDisjoint(with: ["cause=cancelled", "stage=cancel", "stage=cancelled"]) { return "请求已取消 · " }
        if fields.contains("stage=recovery") { return "连接恢复期限已过 · " }
        if !fields.isDisjoint(with: ["stage=probe", "stage=url-test"]) { return "探测期限已过 · " }
        if code == "OPEN_EXPIRED" || !fields.isDisjoint(with: [
            "stage=open", "stage=target-open", "stage=direct-connect", "stage=node-connect", "stage=handshake"
        ]) { return "建立连接的期限已过 · " }
        return "请求期限已过 · "
    }

    static func events(_ snapshot: Record) -> [String] {
        var rows: [String] = []
        var outcome: [UInt64: Int] = [:]
        for event in (snapshot["events"] as? [Record] ?? []).reversed() {
            guard let reason = event["reason"] as? String else { continue }
            let fields = reason.split(separator: " ")
            guard let first = fields.first else { continue }
            let code = String(first)
            let id = (event["flow_id"] as? NSNumber)?.uint64Value
            if let id, code.hasPrefix("ANCHOR_RECOVERY_"), let row = outcome.removeValue(forKey: id) {
                rows[row] += " · 含恢复告警 " + reason
                continue
            }
            if let id, outcomes.contains(code) { outcome[id] = rows.count }
            rows.append((id.map { "#\($0) · " } ?? "") + title(code, Set(fields)) + reason)
        }
        return rows
    }
}

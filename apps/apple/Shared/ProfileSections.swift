import Foundation

/// Stable schema sections drive navigation; localized labels remain presentation.
enum ProfileSections {
    static let common = ["网络", "节点", "节点组"]
    static let advanced = ["DNS", "传输与资源", "TUN", "订阅", "数据集", "其他"]
    static func category(_ section: String) -> String {
        switch section {
        case "inbound": return "网络"
        case "dns": return "DNS"
        case "nodes": return "节点"
        case "proxy_groups": return "节点组"
        case "transport", "resources", "url_test": return "传输与资源"
        case "tun": return "TUN"
        case "subscription", "profile_source": return "订阅"
        case "updates": return "数据集"
        default: return "其他"
        }
    }
}

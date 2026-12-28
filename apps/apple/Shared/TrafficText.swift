import Foundation

func trafficText(_ snapshot: [String: Any], _ field: String, rate: Bool = false) -> String {
    guard let value = snapshot[field] as? NSNumber else { return rate ? "待采样" : "未知" }
    if (field == "upload_bytes_per_second" || field == "bulk_bytes_per_second") && value.uint64Value == 0 {return "未设置固定限速"}
    let units = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"]
    var amount = value.doubleValue, index = 0
    while amount >= 1024 && index < units.count - 1 { amount /= 1024; index += 1 }
    let number = index == 0 ? value.stringValue : String(format: "%.1f", amount)
    return number + " " + units[index] + (rate ? "/s" : "")
}

//! Static adapter capability descriptions, shared with snapshot size checks.

pub fn ingress_capabilities() -> crate::SharedLabels {
    static LABELS: std::sync::LazyLock<crate::SharedLabels> = std::sync::LazyLock::new(|| {
        std::sync::Arc::new(
    [
                    ("tcp_udp", "已实现：三协议共用 TCP/UDP 核心；实际载荷受协商限制"),
                    ("icmp", "部分：仅本地 MTU 错误反馈；不支持通用 ICMP 转发或远端 ping"),
                    ("fragments", "受限：基础 IPv4/IPv6 TCP/UDP 入站重组；全局 16 组、每来源 4 组（含完成/拒绝记录），每组 32 片、9000 B、15 秒；无输出分片"),
                    ("ipv6_hop_by_hop", "仅解析并移除 Pad1/零值 PadN，必须紧随基础头；与 Destination 合计最多两个头、256 B；其他选项拒绝"),
                    ("ipv6_destination", "仅解析并移除 Pad1/零值 PadN；与 HBH 合计最多两个头、256 B；其他选项拒绝"),
                    ("ipv6_fragment", "仅紧随基础头的 TCP/UDP 分片；有界重组，原子分片独立；与其他扩展头组合拒绝"),
                    ("ipv6_routing", "拒绝：不处理 Routing 头，不按其中地址转发"),
                    ("ipv6_ah_esp", "分别拒绝 AH 和 ESP；不跳过认证头、不解密载荷"),
                    ("ipv6_other", "拒绝：No Next Header、Mobility 及其他不支持的 Next Header；不猜测载荷类型"),
                    ("process_identity", if cfg!(windows) { "受限：仅 Windows TUN TCP 按需采集完整进程路径；100 ms、并发 2、无 PID 缓存；核对完整元组和进程生存期；UDP/应用身份及其他平台未实现" } else { "未实现：本平台的系统进程/应用身份采集；未知身份不命中应用规则，VPN 应用接管设置独立" }),
                ].into_iter().map(|(key, text)| (key.into(), text.into())).collect())
    });
    LABELS.clone()
}

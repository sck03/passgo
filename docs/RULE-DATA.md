# 原生规则数据与更新

2026-12-04 补充：服务端也使用此发布体系，替代此前独立的 MaxMind MMDB。服务端配置为 [egress] rule_cache / update_interval_hours；首次需普通 `passgo rules update --cache-dir ...` 初始化。公开发布下载额外保存 publication.json 来源/时间回执；它是缓存元数据，不是新的规则数据格式或独立数字签名。按同一发布的 manifest 验证 sites.pgr 与 ip.pgr；跨代拒绝时间回退，失败准备不改现行回执。客户端离线分流可继续使用已校验旧包，服务端则每次最终数值 IP 授权都检查 183 天期限与未来容差，不静默回退到 previous。国家 IP 分类的 CN 优先拒绝，未知公网、品牌/ASN 别名不能授予非 CN 通行权；IPv4/IPv6 都必须具备国家分类。以下“更新与回退”段描述客户端行为，不能套用为服务端授权回退。配置步骤见 ../.local/docs/订阅与端口配置指南.md。

日期：2026-12-01。客户端使用两个原生分类包：`sites.pgr`（域名与服务）和 `ip.pgr`（IPv4／IPv6 网段、国家／地区、已收录 ASN）。内置快照可离线使用。标准更新不下载原始上游库、不在客户端编译；独立仓库 `sck03/pgr` 负责每日转换及 Release 发布。

## 分类与匹配

| 引用 | 含义 |
| --- | --- |
| `site:microsoft`、`site:apple`、`site:tencent` | 对应的域名分类 |
| `site:whatsapp`、`site:openai`、`site:instagram` | WhatsApp、OpenAI、Instagram 域名分类 |
| `site:google`、`site:youtube`、`site:telegram` | 其他示例；目录包含更多分类 |
| `ip:cn`、`ip:us`、`ip:jp` | 相应地区 IPv4／IPv6 CIDR |
| `ip:apple` / `ip:asn-714` | Apple 已收录的 AS714 网段 |
| `ip:microsoft` / `ip:asn-8075` | Microsoft 已收录的 AS8075 网段 |
| `ip:tencent` / `ip:asn-45090` | Tencent 已收录的 AS45090 网段 |
| `cn` | 内置组合：`site:cn` 与 `ip:cn`，用于绕过中国模板 |

`rule_set` 是单个分类引用；规则还可带端口、域名、CIDR 条件，条件之间取交集。自定义规则按顺序首条匹配，在默认模板之前。未命中规则的业务进入代理选择。`node` 已有字段可固定候选节点，固定节点失败不会改走其他节点。

```toml
[routing]
profile = "balanced"

[[rules]]
name = "openai"
rule_set = "site:openai"
action = "proxy"
```

三个模板：`balanced` 默认局域网直连、其他代理；`proxy-all` 不加局域网默认直连；`bypass-cn` 在局域网基础上直连已收录的 CN 域名／网段。三者都先执行自定义规则。选择模板不能绕过服务端 CN／未知公网地址拒绝策略。

路由匹配本身不查询 DNS。域名按照域名规则匹配，数值地址按照网段规则匹配；不会为了匹配 `ip:us` 而把待代理域名提交本地 DNS。FakeIP 可恢复域名再决策；只有 Real-IP 数值目标时，不猜测共享 IP 对应的服务。DNS 的真实／伪造回答与直连／代理解析仍独立。

IP 服务分类目前只有三个选定 ASN 的别名，不等于企业全部网络。`whatsapp`、`openai`、`instagram` 当前只在域名包中有对应分类。地区数据主要来自注册／分配资料，不保证实际地理位置。全球数据不代表所有域名或所有 IP 都被准确分类。

## 更新与回退

Windows 的“更新规则”和 `control update-rules` 调用同一个核心操作。核心运行且 SOCKS 入口可用时，通过本机 `socks5h` 连接获取发布包；代理失败不会改用直连。界面仅显示后台确认的结果。

```toml
[routing.updates]
cache_dir = ".local/rules"
interval_hours = 24
```

默认 `interval_hours = 0`，不自动联网；启用范围为 6–8760 小时。配置内相对路径以配置文件目录为准。自动更新调度属于守护进程，不依赖界面保持打开。

1. 读取一次 GitHub 最新 Release 标签，再按同一标签下载 `manifest.json`、`sites.pgr`、`ip.pgr`。
2. 检查清单版本、长度和 SHA-256，验证容器结构，预加载当前规则需要的分类。
3. 写入临时版本目录并同步文件，发布完整版本目录；在配置代数仍一致时原子替换 `current` 指针。
4. 保留当前和上一有效版本；跨进程文件锁防止两个更新器同时写缓存。校验失败／配置冲突不改变活动规则。
5. 启动时验证整对摘要。当前磁盘副本损坏则尝试 `previous`，再使用内置快照；重试可修复已损坏的同名版本。旧连接继续使用原决策，新连接使用新规则。

缓存目录中的指针、锁和回退副本属于本地管理元数据，不增加第三种规则包。当前实现未宣称能够抵御存储设备不遵守同步语义或整盘损坏。SHA-256 检测损坏，不是独立的发布签名；来源信任依赖 GitHub HTTPS 与仓库发布权限。

CLI 的独立下载入口默认直接 HTTPS（明确指定 `--proxy socks5h://...` 可改为代理），适用于部署时预先准备规则。

```text
passgo rules update --cache-dir .local/rules
passgo rules update --cache-dir .local/rules --proxy socks5h://127.0.0.1:1080
passgo control --endpoint <本机控制端点> update-rules
passgo rules inspect assets/rules/sites.pgr --list
passgo rules inspect assets/rules/sites.pgr --category openai
passgo rules export assets/rules/ip.pgr --category us --output .local/us.toml
```

高级本地转换：`rules update --upstream` 从审核过的上游获取最新原始数据；`--pinned` 按本地来源锁文件校验所有输入以重现内置包。来源许可证文本变化立即失败，必须人工审核。`rules compile` 支持 TOML、域名列表、CIDR、dnsmasq 的 `server=/domain/numeric-resolver` 数据；只导入域名，不采用上游解析器或执行指令。

## 格式、开销与来源

`passgo-rules` 无异步运行时、套接字或 UI 依赖。PGC1 外层保存类别目录和引用，内部 PGR1 使用反向域名前缀压缩、去重和 CIDR 聚合。普通 include 不复制整个列表。仅索引被规则引用的分类；弱引用缓存不长期保留已停用的索引。每份配置最多 64 个引用类别与自定义规则集合计，索引数组载荷上限 32 MiB；正则还有独立编译上限。`index_bytes` 仅计连续索引数组，不含元数据、关键词、正则、分配器和进程其他内存。

每个容器上限 32 MiB、8192 分类、引用深度 64；分类段上限 8 MiB、262144 条记录。前缀和摘要失败、截断、未知格式、循环／缺失引用均拒绝。详细布局见独立仓库的 FORMAT.md。

当前确定快照：`sites.pgr` 1,720,229 字节／2024 分类，`ip.pgr` 2,378,728 字节／244 分类；两者合计 4,098,957 字节。并未与 sing-box／Mihomo 做相同来源与语义的体积、RSS 或吞吐对照，不能声称性能领先。

来源锁为 `assets/rules/catalog-sources.lock.json`，完整许可文本在 `assets/rules/licenses/`。域名来源为 v2fly/domain-list-community（MIT）和 dnsmasq-china-list（WTFPL-2.0），IP 来源为 ipverse/country-ip-blocks、ipverse/as-ip-blocks（CC0-1.0）。MIT 版权声明需随数据保留。独立发布附带 LICENSES.tar.gz 与来源摘要。

OpenWrt 可复用核心的读取、更新和控制能力，尚未实现／验收 LuCI、ubus、procd 插件，不应将 CLI 更新功能当成已交付的路由器插件。

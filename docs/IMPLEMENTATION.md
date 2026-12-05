# 实现状态与验收证据

修订：2026-12-05。本轮从 `642f91c` 继续完善，实现与平台产物对应 `de3cece7b85f7b85a2cecc907f01480952c73928`；后续收尾提交只更新本文验收记录。仍为开发预览。设计要求、实现行为和验收分别描述；此前完整记录及失败证据归档至 [DESIGN-HISTORY](DESIGN-HISTORY.md)。真实主机、凭据及原始远端日志仅保存在忽略的 `.local`。

## 当前交付

| 范围 | 行为与边界 | 回归证据 |
|---|---|---|
| HTTP 混合入口 | 同端口 SOCKS5/CONNECT/普通 HTTP，OPEN 后才确认，流式限缓冲、去逐跳头/代理凭据、取消升级隧道；拒绝异常 authority/端口 | http_ingress 四项真实回环，含提前字节、半关闭、无拨号、停止释放 |
| Windows 系统代理 | 独立平台模块及 daemon 拥有者子进程，先持久日志，管道断开恢复、外部改动不覆盖、未知不显示关闭、显式恢复残留 | 纯所有权恢复测试；本轮不修改宿主系统代理，真实 WinINet/崩溃竞争仍未验收 |
| DNS/FakeIP | 耗尽和写失败返回 SERVFAIL，原映射保留、不消耗失败 ID、非阻塞容量/状态诊断 | 满容量 UDP/TCP 查询、写失败与日志锁注入 |
| UDP 准入 | 显式模式/最低容量、首包约束，三协议 1200 字节在 OPEN 前选可靠载包；原生保守上限仍 1000 | lifecycle、session；native-only 失败且目标未收包，不代表真实 QUIC/PMTU 通过 |
| 测量/性能 | TLS 准备缓存 32 项/5 秒；URLTest 总 15 秒截止，32 条样本/新鲜度/原因；共享应用速率 | URLTest 过期/无空闲探测/终态、速率重置、最大有界快照小于 60,000 字节 |
| 原生前端/配置 | Win32 动作与渲染分离、失败保草稿、独立容量 1 下载队列；Apple 控制最多 2 个、输出复用；四端共享字段预览 | forms、profile_editor、LuCI 取消预览零写入；移动编译与设备证据看本提交 Actions |
| OpenWrt | 补齐 firewall4 包依赖/启动检查，升级前恢复、升级后按 enabled 校验，巡检两条 fw4 规则及捕获归属；LuCI 增量状态/退让/测速 | 本地脚本/DOM 回归；apk 安装升级及实机 fw4/LAN/双栈另行验收 |

当前工作区 fmt、严格 workspace/all-targets Clippy、完整 Rust 测试 **186 通过、0 失败、1 个长测默认忽略**，control 无默认特性构建通过。另显式运行该 Anchor 长测，100 次承载中断/切换通过，用时 307.40 秒。线路向量、网络 supervisor、验收脚本、LuCI 和清理守卫通过。HTTP 无效端口回归首次发现解析器将超范围端口表示为空值，导致入口采用默认 80；已增加原始 authority 的显式端口检查，保留失败日志并确认修复通过。

实现提交的 [Rust checks #47525121888](https://github.com/sck03/passgo/actions/runs/47525121888) 在 Windows、Ubuntu 均通过；[Build packages #47525122447](https://github.com/sck03/passgo/actions/runs/47525122447) 使用 `platform=all, verify=true`，Windows、Linux、Android、Apple 及 OpenWrt armv7/aarch64/x86_64 七个作业全部通过。Android 模拟器 2 项测试通过、0 失败/跳过；Linux 100 次 Anchor 中断全部通过，180 秒回环验收完成且未超过其资源限制。它们不覆盖物理换网、公网或 24 小时业务稳定性。

9 份 Actions 产物已下载至 `dist/ci/de3cece7b85f/`，其中 7 组平台包的 **1,176 项 SHA256SUMS 全部一致**，另两份为 Android/Linux 验收证据。Apple 产物未签名，Android 为 debug；不能视为正式签名设备验收。新日志使用 `.local/logs/improve-*`，摘要使用 `.local/reports/improve-*`，分别保留 CI 状态、下载校验、原生预览、回归及清理证据。

新包校验后完成清理：工作区逻辑文件字节数从 **8,086,297,395 降至 696,135,498**，删除 **7,390,161,897 字节（91.39%）**，失败项为 0。清理前数值包含本次下载的新包及其重复压缩包；这些数值是文件长度总和，不是磁盘分配块或运行内存。删除对象为构建中间产物、旧平台包、重复下载压缩包和临时测试数据；活动配置/凭据/持久 FakeIP、现用 Windows 程序、规则资源、必要失败证据、许可证和规则发布源历史保留。私密配置、assets 和两份现用 Windows 程序的清理前后指纹一致。额外删除旧本地 Linux 可执行文件及宿主 FFI DLL 的操作未获工具策略许可，合计 34,527,176 字节仍保留，不计入已释放空间。详见 `.local/reports/cleanup.json`、`improve-disk-after.json`；本地与远端均仅有 `main`，`origin/HEAD` 是其符号引用。

参考取舍：沿用 sing-box/mihomo 的容差与按需语义，增加选择解释；借鉴 Clash Verge Rev 的配置来源/覆盖预览而不执行脚本；借鉴 FlClash 的分组/原生交互与 Nikki/Momo 的平台恢复。2026-12-05 已读取其官方 URLTest 文档及项目 README，核验记录在 `improve-references.json`。没有导入外部代理内核或以 UI/缓存修改宣称公网性能提升。

本次 release 本地回归另通过独立 daemon 重启/回退以及隔离 Windows 桌面的真实 SOCKS/IPC/原生控件测试：失败草稿保留、显式重置仅影响当前页、界面退出后原 TCP 保持、停止/启动及设置持久化。单条回环的 2 秒空闲观测 RSS 为 18,333,696 字节，期间 CPU 累计量未增加；32 个 8192 字节回环样本 p50/p95 为 5.126/6.335 ms，仅为本机样本，不证明公网吞吐或弱网改进。摘要见 `improve-native-smoke.json`；此前测试说明如下。

原生配置预览另验证来源/生效范围/端口 `443 → 8443` 差异可见，取消不写入且保留草稿，确认后只生成新配置、原文件仍为 443。1280×720、200% 缩放时工具页新增操作可滚动访问。关闭窗口驻留托盘，通过“退出界面”结束 UI；清理守卫曾拒绝仍驻留的测试实例，显式退出后才执行。此流程未启动测试配置或修改系统代理。摘要见 `improve-native-preview.json`、`improve-validation.json`。

## 前序交付范围

| 轮次 | 实现 | 验证入口 |
|---|---|---|
| 一：一致性修复 | control v2 实例+配置版本；跨重启 Watch；LuCI 页面版本和稳定策略值；UDP 固定 DNS 配置；托管节点数值 IP 约束 | control_revision、control 单元回归、test_luci.js |
| 一：界面与草稿 | Win32 工作区限制和分页；Android ViewModel 保留规则/网络/导入草稿；移动失败清除旧状态并只读核对 | 原生隔离桌面、EditorLifecycleTest、TunnelLifecycleTest |
| 二：配置恢复 | 节点/URLTest 同源表单；首次配置模板；导入影响预览；8 份历史及修订恢复；daemon 监听重启与失败回退 | profile_editor、configuration、test_daemon_restart.py |
| 二：各端流程 | 移动限额/退让/更新/测量；路径能力及诊断；LuCI 配置编辑与依赖/恢复检查 | 平台构建、Android/Linux 验收及本地 LuCI 测试 |
| 三：资源维护 | Win32 纯草稿取消子进程；LuCI 增量行与隐藏暂停；最新可见性通知；有界能力/冷却/预算观测；布局/历史/诊断/影响模块拆分 | profile_latency、profile_editor_latency.py、local_smoke.py |
| 三：交付体积 | 四份规范和配置契约更新；历史归档；新产物校验后清理旧包、缓存和测试目录；main 统一交付 | Actions、SHA256SUMS、Clean-Workspace.ps1 |

已有嵌套规则、排序、扫码、私有 CA、FakeIP 持久化和两层策略组继续保留，不重复计为新功能。未增加外部代理内核，三协议仍共享核心、身份和出口预算。

## 契约和资源边界

- 在线 control v2；线路、离线 profile 和平台设置仍为 v1。旧控制客户端须同步升级。修改携带观察到的实例与代数；冲突或响应不明只读回查，不自动重放。
- 离线配置 1 MiB、消息 64 KiB、字段 8192 字节、节点 16 个、规则撤销 16 步；完整校验后才保存。显式编辑器可显示所选节点地址、凭据引用名，不读取真实令牌；常规快照脱敏。
- 历史最多 8 份 TOML，暂存同步后改名；恢复核对所有权、摘要和当前 revision。不复制凭据、证书、规则数据或 FakeIP 库，不保证外部依赖可恢复。
- 普通监听重启预校验候选并保持控制端点，失败回退上一实例；最多持有一份停止态回退配置及锁；相同持久 FakeIP 路径复用同一映射和数据库锁，避免候选预校验误报占用。TUN/托管网络交给其拥有者。关闭 UI 不停止 daemon。
- 路径观测最多 32 项、五秒过期、按配置和网络代数隔离；冷却按业务作用域汇总，忙时未知，不表示节点整体不可用。状态页不生成网络探测。
- 应用字节、预算计费、提交给承载的编码字节分别展示；WAN、底层重传和完整封装成本未测量。客户端 32、服务端 64/每设备 8 和现有 64 KiB 窗口保持不变，缺乏链路证据时不增加窗口或资源档。

## 验证与复现

前序本地工作区测试通过 173 项（另有一项显式长测未默认执行）；fmt、workspace/all-targets Clippy 严格检查和 control 无默认特性构建通过。vendor/h3 原有依赖警告仍可见，未关闭工作区告警。独立线路验证 48 合法/182 非法向量；网络 supervisor 六项、验收脚本一项、LuCI 策略/版本/行复用测试及清理脚本验证通过。

```text
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
cargo check --locked -p passgo-control --no-default-features
python -B scripts/protocol_vectors.py --check
python -B scripts/test_network_supervisor.py
python -B scripts/test_network_acceptance.py
node scripts/test_luci.js
pwsh -NoProfile -File scripts/test_cleanup.ps1
python -B scripts/test_daemon_restart.py
cargo run --locked --release -p passgo-control --no-default-features --example profile_latency
python -B scripts/profile_editor_latency.py
```

Windows local_smoke.py 在隔离桌面执行真实 SOCKS 回环、半关闭、IPC、原生界面/草稿拒绝、UI 退出后原 TCP 保持和重启持久选择；资源记录只适用于本地单连接回环。重启脚本核对新实例、旧实例请求拒绝与监听占用回退，不改宿主路由、DNS 或现有服务。有效高度不足时，主窗口滚轮/滚动条/Tab 焦点可访问底部操作，布局改变同步重绘原生子控件；编辑器按工作区分页。缩放另行验证，不代替物理跨屏或读屏。

输出位于 `.local/logs/refactor-*.log` 与 `.local/reports/refactor-*.json`。各平台以对应源码 SHA 的 GitHub `Rust checks` 和 `Build packages` 为准；后者使用 `platform=all, verify=true`，包括 Android 模拟器和 Linux 接管/恢复验收。未签名 Apple archive、Android debug、OpenWrt 交叉包分别记录，不能视为签名真机通过。SHA256SUMS 核验后新包才可替代旧包。

本轮编辑测量：同一小型嵌套草稿，纯共享逻辑 10,000 次 p50/p95/p99 为 30.1/38.4/46.1 µs；保留的 CLI 路径 30 次 p50/p95 为 21.70/24.56 ms。前者零子进程/网络请求；比较包含 CLI 启动成本，仅说明本地草稿路径，不等同整窗交互延迟或网络收益。报告为 refactor-editor-comparison.json。

本地 release 重启回归通过：新实例、旧实例拒绝、监听占用回退、共享持久 FakeIP 库；未改变宿主网络。脚本首次遇到 Windows 默认 GBK 解码 UTF-8 状态输出错误，修正测试脚本为显式 UTF-8 后通过；保留 harness 失败日志，没有通过重试业务请求掩盖程序错误。

首轮平台构建中，Android 验收源码出现同作用域重复局部名，且还断言显式编辑器不含凭据引用字段；已修正为唯一名称，并分别检查引用可见、令牌不可见。最终全平台结果须查对应提交，不能以应用 APK 的编译成功替代 instrumentation 执行。

编辑器在 1280×720 的隔离工作区验证：200% 时 6 组共 32 页、150% 时 6 组共 18 页，可见字段和保存/取消均在窗口客户区内。历史查询完成后恢复编辑；主窗口滚动与 Tab 自动显示底部焦点，200%→150% 动态切换后窗口仍限制在工作区。此项未执行物理跨屏或读屏。

## 保留的发布门槛

1. 公网 IPv6、PMTU 黑洞、物理换网/休眠、Windows/Linux 整机接管恢复与本源码实际连续 24 小时业务。本轮只运行获准的本地/隔离环境。
2. 移动签名真机、摄像头真实权限/识别率、VoiceOver/TalkBack/Narrator、高对比及物理跨屏。新草稿测试证明 Activity 重建时 ViewModel 保留，不证明系统杀进程后的恢复。
3. 历史 H3 churn 的一次可复现分支定位为 Windows 已连接 TCP 设置 TCP_NODELAY 返回 WSAEINVAL（10022），随后关闭出口并上报 DIAL；已将该选项前置到 connect 前，20 轮完整 lifecycle 回归共 1,920 次 H3 连接通过，不重试业务 OPEN。保留原始失败和诊断日志；这一证据不覆盖全部平台、物理弱网或历史中其他关闭原因。
4. Folio plain/repair 的 80 样本对照仍未达到预注册门槛；Quota 公平性和 bulk 退让需要受控长测。UI/进程开销降低不能证明线路吞吐领先或 WAN/抗检测收益，不改阈值、不提升默认 repair 优先级。

这些仍是独立的环境和发布验收要求；本轮实现和回归通过不等于这些门槛全部通过。

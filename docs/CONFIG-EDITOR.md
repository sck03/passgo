# 配置编辑与导入契约

修订日期：2026-12-05。本文描述实现行为，测试结果和设备验收见 IMPLEMENTATION.md。

## 模块与所有权

- control/profile：v1 消息、字段与规则树草稿，纯数据操作，无运行时、磁盘和匹配器。
- core/config：完整 TOML 解释、规则准备、事务、离线解释；store 统一 daemon/离线编辑/整份导入的文件锁、修订检查、同目录临时文件、同步和原子替换。
- platform：C ABI 的有界调用、离线二维码识别及用户触发的 HTTPS 下载。已有核心时复用其 runtime；未启动核心时引导下载使用短生命周期单线程执行器，不创建代理后端或监听器。
- 各端：原生控件、短期草稿、用户确认和生命周期。Windows 的纯 draft 操作直接调用共享 control/profile 逻辑，文件读取、完整校验及保存通过 edit-profile 子进程；移动端通过 pg_profile/pg_import_profile；LuCI 通过固定路径、受 ACL 限制的 ubus 转发。UI 不读取凭据来构造规则，也不实现 TOML 匹配。

## 资源与交互边界

| 项目 | 上限与处理 |
|---|---|
| 整份配置 | 1 MiB；在解析前拒绝超限 |
| 编辑 JSON 请求/响应 | 各 64 KiB；LuCI 的 JSON 包装也计入 ubus 上限 |
| 规则列表 | 每页 32 项；页内索引是原配置的绝对索引 |
| 单条条件树 | 8 层、128 个条件节点；超过限制不提交 |
| 单字段文本 | 8192 UTF-8 字节；列表每行一项 |
| 撤销/重做 | 每个编辑窗口最多 16 个有界快照，不持久化 |
| 离线追踪 | 路由/DNS 各最多前 32 条，合计最多 128 条追踪；标记截断，最终决策仍使用完整配置 |
| HTTPS 引导下载 | 4096 字节 URL、15 秒、1 MiB 响应；校验证书，不使用系统代理，不跟随跳转 |
| 二维码图片 | 移动端压缩文件最多 8 MiB；解码至约 1024 像素边长以内 |
| Rust 灰度扫码 ABI | 最大 1,048,576 像素、每边最大 2048；拒绝尺寸不一致、多重不同 URL 和非 HTTPS 内容 |

最大规模的合法配置不保证能放入单条 64 KiB 编辑消息；这时明确拒绝，保留草稿，并可使用完整配置导入。不得静默截断节点、字段或规则。引导下载只获取原生 PassGo 配置，凭据及外部信任/规则文件单独配置；导入成功不代表 VPN 已建立。

## 规则树与字段

`rules` 列表携带内容 revision；`rule` 读取/新建单条草稿；`draft` 接收 document、selection 和 edit，返回树行与当前字段。selection 只能指向核心生成的路径，例如 `["match","any","0"]`。`fields/add/wrap/remove/copy/move` 修改草稿，`put_rule/remove_rule/move_rule` 校验并事务保存；不把草稿中允许的中间空条件视为合法生效配置。

路由支持 domain、domain_suffix、domain_keyword、domain_regex、rule_set、ip_cidr、ip_version、port、port_range、network，以及 all/any/not 的嵌套和组合。动作、节点/协议固定、业务 class 和硬能力要求位于规则根；兼容原 domains/cidrs/ports/rule_set 字段。DNS 只支持域名类条件/分类引用、all/any/not，query_type 位于 DNS 规则根，同时配置 answer/resolver。空可选字段移除其值；同字段 OR，不同字段 AND；缺失的 IP/端口/网络元数据是 unknown，NOT 不把它变成命中。

`explain` 与 CLI explain 调用同一个核心函数。返回真实匹配器的最终动作、规则、固定成员、DNS 回答/解析路径，以及条件路径的 yes/no/unknown 追踪；不解析 DNS、不拨号，也不推断实际选择或最终出口。前端目前预览已保存配置；保存前的输入只在草稿中。

Windows 的布尔字段使用原生复选框。条件列表、字段和结构操作按可用工作区高度布局；窗口启动和 DPI 变化均限制在显示器工作区内。取消规则切换后恢复原选中项，无效字段阻止条件切换并保留输入。此类本地草稿操作不修改核心实际路由状态。

## 保存与确认

字段 `preview` 接收 `revision`、有界 `values`（可只包含已知字段的子集）与 `confirm_remove`。核心叠加“当前本地文件 → 字段草稿”，复用 Save 的规范化/完整校验，返回 `source`、`precedence`、`changes` 和 `impact`；不写盘、不拨号、不改变运行态。差异值最多显示 128 UTF-8 字节，`truncated` 明确标记，不截短真正保存值。Windows、Android、Apple、LuCI 在确认后提交同一完整草稿和原 revision；Save 仍重新校验，不把预览结果当作跳过检查的授权。此为单次结构化覆盖，不保存另一层隐式配置、不执行 Merge/Script。

路由硬要求新增 `udp_mode` 与 `udp_min_packet`，分别约束交付模式及最低包容量；只在 UDP 生效。与 native_udp、repair 不相容的组合被共享校验拒绝。节点名称限 64 UTF-8 字节且拒绝控制字符，避免多行标签和快照编码膨胀。

整份导入：preview 返回目标 revision（不存在时为 absent）和候选 SHA-256；commit 同时核对二者，在同一所有权锁下重新验证并替换。拒绝 symlink/非普通目标及锁文件，临时文件失败即回收。原配置损坏但大小有界时可通过该流程恢复。正文、URL、凭据不进入默认状态快照或跟踪文件。

字段保存、规则保存必须使用最初读取的 revision。活动配置由 daemon/Network Extension 独占；离线保存不能绕过。Windows 首次修改另存新文件，后续修改仍校验副本 revision，回到主界面显式应用。移动端和路由器停止服务后原位保存。关闭 DNS/TUN/URLTest 需要 confirm_remove，明确告知会删除整段及规则；凭据、证书文件、规则包、持久 FakeIP 数据不随之清除。监听/TUN 变更仍遵守核心的重启要求。

## 参考与取舍

参考 sing-box 的逻辑规则和独立 DNS 配置、Mihomo 的 AND/OR/NOT 与两层策略选择，以及现有客户端的分组编辑、预览确认；复用本项目的三值语义和单一核心，不引入第三方匹配器或另一份代理后端。OpenWrt 继续使用已实现的 UCI/ubus/procd、设备范围、IPv6 策略、90 秒确认/回滚和管理入口，不新增冲突的系统路由管理器。

一手资料：sing-box `https://sing-box.sagernet.org/configuration/route/rule/`、Mihomo `https://wiki.metacubex.one/config/rules/`、CameraX `https://developer.android.com/media/camera/camerax/analyze`、AVFoundation `https://developer.apple.com/documentation/avfoundation/avcapturemetadataoutput`。这些是设计参考，不表示支持其全部协议/字段，也不是性能领先证明。

## 结构化节点、影响预览与历史（2026-12-05）

schema 增加 URLTest 的开关/URL/间隔/容差，以及最多 16 个节点的 name/host/port/server_name/token_env/ca_file。已有节点和一个可选新节点共用字段契约，保存重新验证名称引用、端口、域名、CA 与完整配置。打开不存在的路径只生成内存模板（revision=absent），保存成功前不写盘、不创建监听、不启动核心。离线界面可看到所选文件中的地址及凭据引用名；真实令牌只保存在环境变量/平台密钥存储，不出现在 schema、历史列表或默认快照。

导入预览返回影响说明：即时/新连接生效、监听重启、TUN/控制端点/持久 FakeIP 变化及接管复核。说明不代表系统操作已完成。历史目录 `<profile>.passgo-history` 最多 8 份既有 TOML 修订；列表仅摘要及大小。历史内容保留为私有本地文件（Unix 目录 0700/文件 0600；Windows 继承同目录权限），可能包含配置中的私有地址/URL，应按配置保护，不能上传诊断日志。

写入在同一配置所有权锁下使用固定临时槽、同步后改名；下次保存可回收验证过的中断临时文件，拒绝符号链接/reparse point、越界名称、超限文件和摘要不匹配。恢复先预览，确认时核对当前 revision 并再次完整校验；活动文件仍拒绝离线恢复。历史不复制凭据库、CA 文件、规则数据或 FakeIP 库，因此不保证仅凭 TOML 能恢复外部依赖。daemon 切换配置且持久 FakeIP 路径相同时，复用同一映射与数据库锁；候选预校验不重复打开或清空活动数据库。Windows 另存新副本时原文件本身仍是回退来源。

在线命令使用 control v2 的 instance+generation，离线编辑保持 profile v1 的内容 revision；两类版本不能互换。LuCI 的 UCI 保存也校验页面文件摘要，但对不遵守同一锁的外部写入者不声称完整事务隔离。

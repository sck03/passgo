# PassGo

PassGo 是共享 Rust 核心与原生客户端：Anchor、Quota、Folio 共用一份运行态、设备身份和出口预算，使用经过验证的 TLS、HTTP/2 与 HTTP/3 承载。各协议的交付能力分别协商；H2 stream-dgram 不等同原生 UDP。

当前为开发预览。实现、定向验证、平台构建和未完成的发布门槛见 [IMPLEMENTATION](docs/IMPLEMENTATION.md)。公网双栈/PMTU、物理切网、当前提交 24 小时长稳、签名设备和无障碍验收不能用本地编译/回环结果替代；没有相对 sing-box/Mihomo 的性能领先结论。

## 架构与客户端

| 模块 | 职责 |
|---|---|
| crates/protocol | 独立、有界的线路编码及协议状态，不依赖 Tokio/平台 |
| crates/transport | TLS、H2/H3 CONNECT、请求级原生数据报 |
| crates/core | 授权、DNS、路由、共享预算、选择、连接与配置事务 |
| crates/control | 版本化控制 API、快照与离线编辑契约 |
| crates/net / network-watch | TUN 数据入口、系统网络通知；复用 core |
| crates/rules | PGC1/PGR1 原生规则编译与匹配 |
| crates/platform | 移动系统 VPN 生命周期和有界 C ABI |
| crates/system-proxy | Windows 当前用户系统代理所有权和恢复；不包含路由或代理核心 |
| apps/cli / windows | CLI、独立 daemon、Win32 原生控件与托盘 |
| apps/android / apple | Compose/VpnService、SwiftUI/Network Extension |
| platforms/openwrt | LuCI、ubus、UCI、procd 与网关回滚 |

四份规范：[核心架构](CORE-ARCHITECTURE.md)、[线路设计](PROTOCOL-DESIGN.md)、[客户端设计](CLIENT-DESIGN.md)、[双栈设计](DUAL-STACK.md)。规范与历史实测分开维护。

## 配置与导入

Windows、Android、Apple、LuCI 提供路由/DNS 嵌套规则编辑、规则排序、字段校验与离线预览。all/any/not 复用核心匹配器，最多 8 层、128 条件节点。Android/Apple 增加摄像头及图片二维码导入；Windows 支持 PNG 二维码。二维码只填入待确认的 HTTPS URL。

完整 TOML 导入先预览，再以 revision 和候选 SHA-256 确认替换；活动文件受核心锁保护。凭据与节点私有 CA 单独配置。关闭 DNS/TUN 会删除对应整段，需明确确认。运行中的“刷新订阅节点”只更新 nodes，保留本地规则、DNS、预算与信任。详见 [配置编辑契约](docs/CONFIG-EDITOR.md)。不转换外部 sing-box JSON/Mihomo YAML 出站协议。

本机控制 API 为 v2，所有修改同时校验核心实例与配置代数；旧 daemon/客户端需一起升级。线路与离线编辑 API 仍为 v1。结构化编辑覆盖节点、URLTest、DNS/TUN，提供影响预览及最多 8 份本地配置历史；凭据不随历史恢复。Windows 的普通监听变更可显式交给 daemon 重启和回退，系统接管仍由对应网络管理器负责。

## 构建与验证

使用锁定的 Cargo.lock 和 Rust 工具链。所有构建、测试及临时产物位于项目的 target/.local；前端平台脚本见 scripts/build-android.sh、build-apple.sh、build-openwrt.sh。Apple 未签名 archive 不能直接替代签名发行包。

```text
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test -p passgo-core --test profile_editor --test configuration --test rules --test dns_rules
cargo test -p passgo-control profile::rules
cargo test -p passgo-platform profile_qr_bounds
cargo build --release -p passgo -p passgo-desktop
```

以上是配置/编辑器改动的定向验证，不是完整发布验收。线路或传输变更仍按 AGENTS.md 运行相应故障测试与回环对端；完整工作区测试入口为 cargo test --workspace。

GitHub 的 Build packages 工作流默认 `verify=true`，同时运行已有 Android 模拟器与 Linux 网络/恢复验收。仅需跨平台编译打包时可显式设置 `verify=false`；构建记录会保留这些步骤的跳过状态，不能据此宣称设备或网络验收通过。

```text
passgo keygen --out-dir .local/device
passgo dev-cert --out-dir .local/certs --name localhost
passgo check client --config .local/client.toml
passgo client --config .local/client.toml
passgo explain --config .local/client.toml --host example.invalid --port 443
passgo import-profile --config .local/client.toml
```

配置由用户提供；上例最后一项从 stdin 读取完整 TOML 并只预览，确认需传入 --revision 和 --candidate。相对路径以目标配置目录为准。节点令牌保存在环境变量/平台密钥存储中；服务端只保存验证摘要。服务端出口使用有效原生规则包，CN 和未知公共分类失败关闭；不再依赖旧 MMDB 文件。

## 清理

`scripts/Clean-Workspace.ps1` 默认预览；`-Apply` 删除固定清单内可重建缓存，`-PruneOldArtifacts` 只清理已有同平台有效替代包的旧产物，`-PruneDownloadedArchives` 清理已校验解压副本的重复归档。保留源码、当前程序、有效规则、私有配置/凭据、持久 FakeIP 库和必要失败证据，拒绝工作区外路径和链接。不要按文件扩展名批量删除数据库；活跃 FakeIP 映射仍可能被应用缓存使用。后续编译会重新生成缓存。

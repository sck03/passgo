# 网络路径与 H3 诊断

测试先区分承载（H2/TCP 与 H3/UDP）、代理业务（TCP/UDP）和 DNS 查询所用承载。H3 上也可以承载 TCP 业务；H2 上可以协商可靠载包，但不算原生 UDP。

## OpenClash / mihomo

`dns.prefer-h3` 只控制 DoH 是否优先 HTTP/3，不是全局 QUIC/UDP 开关。`cache-algorithm` 选择 DNS 缓存算法。使用数值 VPS 地址连接时，节点连接不经过域名解析，因此改这两项不能解释或修复该连接的 UDP 路径。

核查点：

- 实际命中的规则和最终节点，不只看配置中的候选。`MATCH` 代理组意味着未命中前面规则的流量可能仍经旁路代理。
- 代理节点的 UDP 能力与旁路路由的 UDP 透明转发/防火墙。监听 `tproxy-port` 不等于实际转发规则已经生效。
- HTTPS URL-Test 只证明该次 HTTPS 请求可用，不证明到测试 VPS 的 UDP 端口可达。
- 将 VPS 内部回环 H3 与客户端到 VPS 的 H3 分别测试。前者成功只排除部分实现/本机服务问题，不能定位整条网络链路。
- `ipv6: false` 与 DNS 的 AAAA 行为也不是 IPv4 H3 的开关；公网 IPv6 必须单独测试。

上游说明：[mihomo DNS](https://wiki.metacubex.one/config/dns/)。2026-12-01 已核对页面中的 `prefer-h3` 定义；临时网页副本在工作区清理时移除，不保存用户配置。

## 临时指定 VPS 下一跳

后续测试统一读取忽略目录 `.local/private/network-test.json` 中的 `source_address`、`prefix_length`、`gateway`、`dns_server`、`default_gateway`。本机已保存用户在 2026-12-01 指定的测试网关与 DNS；两者使用同一指定地址。VPS 始终用数值 IP（`PASSGO_TEST_HOST`）连接，只有 VPS 的 `/32` 路由经过测试网关，其他目标继续沿用原默认网关。实际地址只写私有配置，不进入源码文档。

可直接运行 `./scripts/Test-DirectVps.ps1` 预检查；使用 `-Run` 执行测试。脚本自动查找保存的源地址对应接口，允许复用已存在且下一跳和接口完全相同的 VPS 路由；冲突时停止。新建临时路由才要求管理员权限，结束只删除自己新建的那一条，原有 VPS 路由保留。全机默认路由和系统 DNS 在前后比对。

测试 DNS 通过 `PASSGO_TEST_DNS` 传给测试子进程；需要验证域名解析时使用 `-DnsProbeName <测试域名>`，脚本明确向配置的 DNS 查询，不使用系统解析器回退。纯 IP 的代理回声测试不产生域名查询，结果必须标注“DNS 未执行”，不能凭保存了 DNS 地址就写为通过。该设置仅用于测试解析，不改变核心的代理 DNS 不得本地回退规则。

Windows 上只为单个 VPS 添加 `/32` 路由。脚本先检查源地址、子网、原默认网关和现有目标路由，默认只预检查；`-Run` 才执行，创建路由需要管理员 PowerShell，复用完全匹配的原有路由不要求提权。新建路由仅写 ActiveStore，在 finally 中删除；原有路由保持原状。强制终止进程或断电可能跳过 finally；脚本新建的路由不持久化到下次启动。

```powershell
# 先从私有环境加载 PASSGO_TEST_*；网络参数默认读取私有 network-test.json。
./scripts/Test-DirectVps.ps1
./scripts/Test-DirectVps.ps1 -Run
# 需要检验 DNS 时显式增加 -DnsProbeName <获准的测试域名>。
```

脚本不覆盖冲突路由，不改默认路由、系统 DNS、防火墙或远端现有服务。后续本机到 VPS 的测试统一从这个入口启动，避免直接运行底层 Python 工具时漏掉路径核查。测试程序和路径证据分别写 `.local/remote-tests/`、`.local/route-tests/`。路径证据只证明本机选择的下一跳；还要确认该网关不会再次送入代理，才可标“已核实直连”。不要仅凭测速变快判断。

真实网关、接口、VPS 地址、SSH 主机密钥与凭据只保存在忽略的私有目录/进程环境，公开文档不包含这些值。

## 已执行的路径对照

2026-12-01 前一会话保留证据：原默认下一跳下 H3 六项均连接失败；临时指定网关后 H3 TCP 三协议均通过，UDP 首轮 1/3、追加三轮 7/9 通过。当时两次由脚本创建的临时路由均已删除并复核恢复，不能据此推断当前没有用户另行配置的 VPS 路由。该结果说明指定路径具备 H3 连通性，但存在间歇失败；不同轮次/端口不是严格同时 A/B，不能据此断言是哪条旁路规则或上游环节丢包。本次修改只补充测试约定与脚本，没有执行新的宿主路由／DNS 变更或 VPS 试验。详细测试、资源样本及未完成门槛见 IMPLEMENTATION.md。

# 数据来源与许可证

本仓库转换器代码采用 MIT 许可证。数据包保留各上游数据的许可证与来源信息；代码许可证不会替代数据许可证。

| 来源 | 内容 | 许可证 | 完整文本 |
| --- | --- | --- | --- |
| [v2fly/domain-list-community](https://github.com/v2fly/domain-list-community) | 域名、服务分类及包含关系 | MIT | [domain-list-community.txt](licenses/domain-list-community.txt) |
| [felixonmars/dnsmasq-china-list](https://github.com/felixonmars/dnsmasq-china-list) | `cn` 域名补充；不导入 DNS 服务器配置 | WTFPL-2.0 | [dnsmasq-china-list.txt](licenses/dnsmasq-china-list.txt) |
| [ipverse/country-ip-blocks](https://github.com/ipverse/country-ip-blocks) | 国家／地区 IPv4、IPv6 网段 | CC0-1.0 | [country-ip-blocks.txt](licenses/country-ip-blocks.txt) |
| [ipverse/as-ip-blocks](https://github.com/ipverse/as-ip-blocks) | AS714、AS8075、AS45090 网段 | CC0-1.0 | [asn-ip.txt](licenses/asn-ip.txt) |

上述许可证允许免费使用与再分发。MIT 数据再分发需要保留版权及许可声明。发布包附带 `LICENSES.tar.gz`；将数据再次分发时应一并保留相关文本与来源记录。

本地转换以 `catalog-sources.lock.json` 中审核过的 LICENSE 文本 SHA-256 为准。任何上游许可证文字变化均停止本次转换，需要维护者重新审核并明确修改锁文件和许可文本，脚本不会自动接受新的许可证。

`manifest.json` 和数据包内部元数据记录实际下载地址、提交 ID、SHA-256 和许可证标识。`sources.lock.json` 记录本次全部输入的确切版本。地区归属、域名分类与 ASN 来源可能有遗漏或变化，不构成所有权、服务可达性或地理位置保证。

# cpr-carpool-plus

面向 [`codex-proxy-rs`](https://github.com/zyycn/codex-proxy-rs)（`>= 3.70.0, < 4.0.0`）的独立进程 Rust 插件（`trustedProcess`，零 SQLite），用于管理拼车池额度分配、成员按池独立计量、入站加速线路鉴权及热敏小票风自助用量查询页。

## 核心功能

- **成员与按池独立余量**：成员配置采用扁平 `pool_allocations` + 顶层 `is_owner` 角色（无跨池总计），限额池逐池显示份额、已用与剩余进度条，不限额池仅记录近 7 天实际消费；同提供方支持多池按序调度且已有会话严格锁池。
- **拼车池管理**：对接 CPR 实时分组与官方周额度观测，支持换号重置周期与快速调整份额。
- **加速线路与 CC Switch 一键导入**：内置 `/internal/edge-auth` 鉴权接口（适配边缘 Caddy `forward_auth`），配合自定义域名线路注册与 `expires_at_ms` 到期控制，与 CPR 原生出站代理互不冲突；自助页支持生成 `ccswitch://` 深链与复制配置。
- **自助小票页（`/carpool-usage`）**：热敏小票视觉（内嵌 Iosevka 子集 `"KP Receipt"` 双字重字体，独立 `font/woff2` 插件资源），支持按需限时 Fast（30 / 60 / 120 分钟）与右侧三栏历史（用量统计 / 每日账本 + 热力图 / 消费明细，直读 CPR `host.scan_usage_records`）。
- **原生 CPR 定价与未计价提醒**。插件沿用 CPR 原生定价，管理页汇总近 7 天未计价的成功请求，不阻断正常请求。请在 CPR「系统设置 → 模型定价」补充对应模型价格。

## 拼车额度与对账

自助页将账号的官方周额度和成员的可用预算分开展示。官方百分比由上游提供。成员预算以池容量估算，受个人份额、池内剩余、待对账费用和临时预留共同限制。页面单列自己的临时预留，这笔金额已从可用预算中扣除。首次对账尚未完成或超过五分钟未成功时，限额池会提示对账延迟。

v0.8.4 的周额度模式区分以下金额。

- **整周估值与周上限**。各账号的参考容量相加得到整周估值。乘以成员配置的份额得到周上限，随估值更新。车主可用全池，份额不为成员锁定余额。
- **请求计价与额度折算已用**。请求计价累加本轮已记录的已知美元费用。插件按每段成员计价占比分摊上游百分比增量，再按当前容量折算。首个零读数对应的本轮请求也会计入。从零首次上涨时，成员分摊最多按该段请求计价计算，差额保留为未归属。含未计价请求或没有正费用的区间不分摊、不采样。上游已用百分比始终全额计入池消耗。
- **可用余额**。尚未反映在上游读数中的本人计价已计入已用。池余量还扣除最近一次对账时其他成员的待对账费用和全池临时预留。成员可用取个人余额与池余量中的较小值。其他成员刚完成的请求可能要到下一轮对账才反映在池余量里。

容量估算跳过首个有效增量，随后按每三个连续有效增量折算样本。取最近 56 天、半衰期 14 天的加权中间 60% 均值，保留参考初值一半的下限。有效样本不足 8 个时采用初值，第 8 至 13 个样本分六步过渡到实测值。相同观测重复对账不会反复平滑。升级后由首次成功对账自动重算在用周期，旧快照缺失的请求计价显示为待同步。

从 v0.7.4 起，插件继续读取旧日账本，后续记录按需分段。补账从上次扫描位置向前重叠五分钟，保留运行中的请求，按请求 ID 去重并只允许给未计价记录补价。只有所有批次和账号周期均成功后才更新扫描位置。宿主单条记录上限仍为 256 KiB，整个 `ledgers` 命名空间上限仍为 16 MiB。

升级前请备份 CPR 数据库。升级后核对扫描进度、官方周用量、已完成请求的预留和账本缺失数。旧版无法读取新增分段，回退时需保留切换后的 CPR 原始请求并处理账本兼容，避免直接回滚整库覆盖新请求。

## 在 CC Switch 中选择 Codex 模型

在自助页选择线路，点「导入 CC Switch (Codex)」，确认模型、默认模型和推理档。已验证的 Grok 和原有 GPT 默认勾选。其他模型提示限制，需主动勾选。没有默认选项时至少选择一个。核对 CC Switch 弹窗后切换到新卡片，完全退出并重新打开 ChatGPT，再在新对话里选模型。

插件通过同源的 `GET /carpool-usage/api/codex-models` 核对会话和访问密钥，在宿主内部查询 Codex 目录。确认时重新检查成员、线路、地址和模型能力。默认优先选用 `gpt-6.2-sol`。实际调用仍受账号池、额度及模型权限限制。导入链接和复制出的配置都含密钥，请勿转发。

- 选中 Grok 时推荐使用 CC Switch 直连和远程模型发现，已核验 v4.0.65 的 TOML 解析。深链保留同源的 `model_catalog_url` 及已选模型，无法替你开启全局的 `features.api_key_model_discovery`。代理接管、多卡合并和旧的 `model_catalog_json` 都可能改变目录来源。可用「复制 Codex 配置」核对本机设置。
- 只选 GPT 时保留原有静态导入方式。关闭模型发现的用户可以手动选择静态目录并重新勾选 Grok。此方式不能完整保留专用补丁、工具搜索、最大窗口和压缩阈值。服务器不会改写已有卡片。旧静态卡片要获得这些能力，需重新导入并启用模型发现。

## Grok 工具与模型能力

使用 v0.8.3 或更新版本。v0.8.3 修复完整历史重发时推理内容为 `null` 引发的 422，以及多次网页搜索后推理条目标识重复引发的流中断。v0.8.2 已修复 Codex 输出回放选项 `output.encrypted_content` 引发的 400。v0.8.0 还可能因推理摘要索引缺失而中断，已撤出稳定发布。

在同一启用实例上保留原有四个绑定，另外绑定 `carpool.carpool-plus.middleware` 的 `attempt` 阶段，失败策略 `reject`，供应商 `xai`，模型范围为 `grok-4.5`、`grok-4.6`、`grok-4.7` 和 `grok-4.7-build-fast`。必须保留 `request`。只在 `request` 省略正文。只更新软件包而不挂载新阶段，工具适配不会运行。

后台「模型能力」显示已采集的 CPR 目录、按线路生效的数值和验证状态。成员查询目录时触发同步。管理员可以缩小 Grok 窗口、调整压缩阈值和默认推理档、关闭专用补丁或工具搜索，点「全部恢复自动」后保存即可取消该线路覆盖。改动影响后续目录读取，不能用作请求级权限控制。详细行为和回退方法见[验证说明](docs/grok-codex.md)。

## 安装与自动检测更新

### 方式一：CPR 原生 GitHub Release 更新源（推荐）

在 CPR 管理端 → 插件管理中将 `carpool.carpool-plus` 更新来源绑定为：

- 仓库：`konbakuyomu/cpr-carpool-plus`
- 策略：`stable`（仅检测正式版 Release，由管理员确认后手动升级，不自动重启）

### 方式二：本地构建 Linux amd64 安装包

需要 Docker（构建镜像为 `rust:1.99.1-bookworm`）：

```bash
bash packaging/build-linux.sh
```

产物输出至 `target/linux/cpr-carpool-plus-<version>-x86_64-unknown-linux-gnu.tar.gz` 及 `.sha256`。

## 插件配置字段

| 字段 | 说明 |
| --- | --- |
| `edgeAuthSecret` | 边缘入口调用 `/internal/edge-auth` 的共享密钥（敏感字段） |
| `sessionCookieSecret` | 自助页 `/carpool-usage` HMAC 会话签名密钥（敏感字段） |
| `trustedInternalSources` | 允许访问 `/internal/edge-auth` 的可信内网源 IP 列表 |
| `optionalNewApiBudgetViewPath` | 可选的独立预算只读视图文件路径 |
| `defaultPriorProUsd` | Pro 账号周容量先验默认 USD（默认 `1766.0`） |
| `defaultPriorPlusUsd` | Plus 账号周容量先验默认 USD（默认 `104.0`） |

## 本地检查

```bash
cargo fmt --check
cargo clippy --all-targets
cargo test
for f in web/admin/*.js web/portal/*.js; do node --check "$f"; done
node --test tests/portal.test.mjs
```

## 开源协议

- 代码协议：[Apache License 2.0](LICENSE)
- 内嵌数字字体（`web/admin/kp-receipt-*.woff2` 及自助页同名子集）：Iosevka，遵循 SIL Open Font License 1.1

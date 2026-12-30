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

从 v0.7.4 起，插件继续读取旧日账本，后续记录按需分段。补账从上次扫描位置向前重叠五分钟，保留运行中的请求，按请求 ID 去重并只允许给未计价记录补价。只有所有批次和账号周期均成功后才更新扫描位置。宿主单条记录上限仍为 256 KiB，整个 `ledgers` 命名空间上限仍为 16 MiB。

升级前请备份 CPR 数据库。升级后核对扫描进度、官方周用量、已完成请求的预留和账本缺失数。旧版无法读取新增分段，回退时需保留切换后的 CPR 原始请求并处理账本兼容，避免直接回滚整库覆盖新请求。

## 在 CC Switch 中选择 Codex 模型

使用 CC Switch v4.0.64 或更高版本。在自助页选择线路，点「导入 CC Switch」，在确认框核对模型列表并切换到新卡片。完全退出并重新打开 ChatGPT，在 Codex 新对话中选择模型。旧卡片需要重新导入。

插件通过同源的 `GET /carpool-usage/api/codex-models` 核对会话和访问密钥，在宿主内部查询 Codex 目录。导入只包含该密钥在目录中可见的模型和 CC Switch 接受的能力字段。默认选用 `gpt-6.2-sol`，不可见时使用列表第一项。实际调用仍受账号池、额度及模型权限限制。导入链接和复制出的配置都含密钥，请勿转发。

CC Switch 生成的本地列表优先于远程目录。模型或权限调整后请重新导入。如需自动跟随远程目录、使用旧版客户端，或浏览器无法拉起 CC Switch，请改用「复制 Codex 配置」，并确认没有旧的 `model_catalog_json` 覆盖远程目录。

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

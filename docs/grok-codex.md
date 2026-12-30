# 在 Codex 中使用 Grok

## 适用范围

核验基线为 CPR 3.70.0、Codex app-server 0.180.0-alpha.5.1、CC Switch 4.0.65 直连、xAI OAuth 和 Responses 协议。[逐模型记录](grok-validation.json)区分本机模拟和真实上游。其他接入方式、未来模型和其他协议不继承验证标记。GPT 走原有处理。

上游曾拒绝工具声明中的 `custom`。只取消目录中的 `freeform` 会失去专用补丁。仅使用旧静态目录还可能在首轮或工具搜索后出现 `namespace`。因此保留客户端工具，在宿主选好实际供应商后转换。

| 阶段 | 处理 |
| --- | --- |
| HTTP | 用当前密钥查询 CPR 的 Codex 目录。成员可见范围与选择项取交集，禁止用历史快照补充模型 |
| request | 执行原有鉴权和限额策略，按请求与密钥标识关联本轮，回程还原已编码的 JSON 或 SSE 事件 |
| attempt | 只转换四个 Grok 的 Responses 请求。重试替换本轮映射，沿用原鉴权和结算 |
| 输出回放 | v0.8.2 起仅从顶层 `include` 数组移除 xAI 拒绝的 `output.encrypted_content`，若因此变空则省略该参数。保留 `reasoning.encrypted_content`、其他选择项和历史中的加密内容。Grok 无法提供该可选的逐 token 输出回放。 |
| 历史重发 | 上游找不到上一轮响应时，[CPR 会要求客户端重发完整历史](https://github.com/zyycn/codex-proxy-rs/blob/e110812fe1b6726459ce709ec11e7cb4f59c9643/backend/crates/providers/xai/src/provider/failure.rs#L253-L289)。v0.8.3 只把历史中推理条目的显式 `content: null` 转成空数组，保留摘要和加密内容。 |
| 搜索后的推理条目 | xAI 可能在新的输出位置复用之前的推理 ID。v0.8.3 仅为同一响应内重复的推理 ID 分配别名，按输出位置关联后续事件和终态。工具调用 ID 不变。 |
| 工具 | 自由格式输入包装为字符串参数，分组和同名函数使用稳定别名，客户端搜索结果转为本轮可见函数。调用 ID、工具结果和历史一并处理 |
| 网页搜索 | 上游拒绝 `external_web_access`。不把仅缓存搜索提升为联网搜索。目录、导入页和响应头提示限制。只有缓存搜索或强制指定缓存搜索时拒绝请求 |

插件不会执行工具。普通函数、搜索和补丁的执行仍由客户端负责。服务端实测并行返回了两项调用，原有目录中的并行声明保持不变。多个参数分片的补丁先收齐 JSON，再发出完整的输入增量。

v0.8.0 的首次真实 WebSocket 工具复核在推理摘要事件中断。xAI 发出的摘要使用 `summary_index`，CPR 3.70.0 的 [DeliveryState](https://github.com/zyycn/codex-proxy-rs/blob/e110812fe1b6726459ce709ec11e7cb4f59c9643/backend/crates/gateway-api/src/data_plane/responses/validation.rs#L445-L565) 对改写后的响应额外要求 `content_index`。v0.8.1 保留前者并在缺失时补后者。用脱敏事件回放时，修复前两个入口均在第 4 个事件失败，修复后两条路径均通过事件关联和终态校验。

## 能力和导入

管理员看见的是宿主向当前客户端声明的能力，可能与厂商其他产品不同。标准窗口 256,000，最大窗口声明 500,000，有效占比 95% 时标准有效窗口 243,200，按标准窗口 90% 计算的压缩上限为 230,400。没有进行长上下文填充或图片实测。四个模型均保留目录中的文本输入。没有把公开产品支持的图片能力添加到当前线路。

同一供应商、接入方式、模型和协议复用一份声明，线路覆盖单独存储。模型列表始终来自当前请求。管理员不能手动标记验证成功。上游变化使覆盖失效时，回到自动值并显示提醒。使用版本号检测并发编辑。静态卡片只携带 CC Switch 接受的字段，其最大窗口、压缩和工具声明可能由客户端重建。

推荐直连的远程发现模式。深链使用同源目录参数 `carpool_models` 保留选择，服务器剥离该参数后查询宿主目录。查询参数只作筛选，不能授予授权。普通旧远程配置继续可用，旧静态配置不会被服务器更改。

## 逐模型验收

| 模型 | 真实工具会话推理档 | 真实 HTTP 流 | 本机 Codex 两种目录 |
| --- | --- | --- | --- |
| grok-4.5 | high | 对话、两组工具调用、历史通过 | SSE 和 WS 通过 |
| grok-4.6 | xhigh | 同上 | SSE 和 WS 通过 |
| grok-4.7 | xhigh | 同上 | SSE 和 WS 通过 |
| grok-4.7-build-fast | xhigh | 同上，另有 WS 对话 | SSE 和 WS 通过 |
| gpt-6.3-astra | xhigh | 未用于这组真实合成测试 | SSE 和 WS 目录与对话对照通过 |

每个 Grok 的真实合成测试先通过本地 Rust 转换器再发给 CPA。第一轮调用普通函数和客户端工具搜索，第二轮修改临时文件并选择正确的同名分组函数，第三轮核对两个测试码和修改后的文件颜色。只允许预定补丁，使用真实 Codex 补丁程序核对内容。普通对话另测。修复前的一次缓存搜索字段拒绝单独计入请求次数。

本机测试使用真实 app-server、隔离主目录和模拟上游。CC Switch 深链测试执行固定版本的直连解析代码。桌面 GUI 的持久化、手动确认和多卡代理接管不在自动化范围内。SDK 测试模拟一次失败重试并检查挂载、作用域、调用 ID、用量和原有 GPT 路径。账本测试独立覆盖去重与失败重放。

## 重跑本机检查

先运行 README 中的项目检查。以下离线测试需要 Python 3.11+、websockets 15、Codex 可执行文件和包含上述模型的 Codex 目录 JSON。临时文件保留在系统临时目录。可选的 `CC_DIRECT_PROBE` 指向读取 TOML 并输出 CC Switch 投影结果的本地程序，`CC_FIXTURE_OUTPUT` 指向其 JSON 结果。未指定时，Node 会跳过外部解析器测试，Python 会用固定的同源筛选地址。

```powershell
cargo build --locked --example grok_wire
node --test tests/portal.test.mjs
python -X utf8 tests/codex_loopback.py --wire target/debug/examples/grok_wire.exe --codex codex.exe --catalog "$HOME/.codex/models_cache.json" --output "$env:TEMP/grok-validation.json"
```

有外部解析结果时，为最后一条命令追加 `--rendered $env:CC_FIXTURE_OUTPUT`。调用真实推理服务需要单独约定用量，以上命令不会发起真实模型请求。

还要追加 `--output-token-replay` 并换一个输出文件再跑一轮。该用例把隔离供应商命名为 `OpenAI`，开启输出回放，断言[对应版本的 Codex](https://github.com/openai/codex/blob/rust-v0.180.0-alpha.5.1/codex-rs/core/src/client.rs#L1478-L1481)确实发出两个选择项，再检查转换结果。仅用默认测试供应商会漏掉这个条件。真实上游复测同样要在客户端请求中包含两个选择项，并区分本地预转换和生产插件直连。

v0.8.2 发布前复测覆盖两个模式，各 20 组桌面端隔离测试。开启回放时，四款 Grok 的 80 个生成请求在入口均携带两个选择项，出口均保留推理项。另用本地适配器和真实 xAI 上游完成 13 次合成请求，四款均完成函数、搜索、分组、文件修改和历史结果核对。4.6 将首轮的两个工具调用拆为两轮。这里的验收不要求模型总是并行调用。

v0.8.3 的复测同时追加 `--output-token-replay --replay-history`。在 WebSocket 补丁与分组工具完成后分别模拟一次 `previous_response_not_found`，让真实桌面后端按默认策略恢复，核对重发的推理历史、工具配对和实际文件。普通 HTTP 流同样校验完整历史。关闭重试的探针不能替代此用例。两次网页搜索的脱敏事件回放还覆盖了不同位置共用推理 ID 的情形。

## 发布与回退

1. 先备份数据库并检查备份完整性。核对包的 SHA-256、版本、清单、静态资源和宿主兼容提示。
2. 在原实例预览目标版本。保留原配置、密钥字段及原四个挂载。将新增 attempt 限定为 xAI 和这四个模型，用原实例的当前修订提交。核对已发布和运行修订、回退目标、目录、鉴权和实际请求。
3. 已写入能力目录后，CPR 会拒绝切换到未声明该命名空间的 v0.7.4，即使回退候选中仍能看到它。兼容回退包 v0.7.6 保留 v0.7.4 的业务代码并声明同一命名空间。优先核对 v0.7.6 快照和摘要，以当前修订回退。没有快照时先核对版本预览并恢复原四个绑定。保留能力记录和切换后的请求，复核页面和账本。不要用升级前的整库覆盖新请求。回退后旧版兼容问题会恢复，需暂停使用 Grok 的 Codex 工具。

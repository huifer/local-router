# Changelog

本项目的所有显著变更都会记录在这个文件里。
格式基于 [Keep a Changelog](https://keepachangelog.com/zh-CN/1.1.0/)，
版本遵循 [Semantic Versioning](https://semver.org/lang/zh-CN/)。

## [Unreleased]

### Added

## [0.1.2] - 2026-12-11

### Added

- 控制台首屏截图（演示配置）：README 与 README.zh-CN 在标题下直接展示路由组页截图，展示
  供应商卡片、模型列表、路由策略与故障转移成员；截图使用脱敏演示数据（`example.invalid`
  端点、虚构模型名、占位密钥），不含任何真实凭据或路径。

- `assets/console-routing-groups.png`：1440×987 PNG，经压缩后约 196KB，包含在发布包与
  Cargo 打包文件列表中。

### Added

- **单把上游 API key 的并发与分钟级限流**：`ProviderKey` 新增
  `max_concurrency` / `rpm` / `tpm`，可按凭据独立设置最大同时请求数、
  每分钟请求数与每分钟 token 数。并发超限在该 key 前排队；RPM/TPM 超限只
  跳过这把 key，继续尝试同 provider 的下一把 key，不误触发上游 429 冷却。
  provider 级与 key 级准入会一起判定，不会出现 key 被拒但 provider 计数
  已被误加。并发上限热更新立即生效，降低上限不会取消已在途请求，但不会再
  放入新请求。入口：控制台 Provider 抽屉的每把 key 行、CLI
  `provider limit <id> --key-id <id> --rpm/--tpm`、
  `PATCH /api/providers/{id}/keys/{key_id}`；流式、非流式与媒体上游调用
  都执行同一并发闸门。

- **`scripts/probe_providers.py`**：批量探测上游可用性——对每个启用的
  provider 发一个最小对话，把「可用 / 4xx 上游拒绝 / 5xx 与超时」分开列出；
  支持 `--provider` 过滤、`--cascade` 探测 magpie 级联的每个上游前缀、
  `--header` 附加请求头。读 `/api/config`（密钥已掩码），不打印密钥、不改配置。
- **每个供应商 × 每把 API key / 每个账号的 token 消耗额度统计**：
  - 新增 `credentials[]`（`/api/usage`）与 `per_credential[]`
    （`/v1/local-router/usage`）：按 `(provider, key_id)` 分桶，复用同一套
    `Totals` 口径，带 token 分列、费用、成功率、TTFT avg/p50/p95、`tok/s`、
    占该供应商比例与最近使用；**空闲凭据也列出**，账本里已删除的 key 也保留，
    已整体移除的供应商合并成一行，所以每个供应商都有账可查且表格不被
    历史测试桩淹没。登录态供应商按账号池 slot 拆行并挂厂商额度窗口。
  - 控制台新增 **Usage → 凭据** 页：按供应商分组、token 构成条、每日 token
    额度与厂商额度进度条、搜索/排序/隐藏空闲。
  - `Provider.daily_tokens`：每日 token 额度（UTC 翻日，PATCH / CLI
    `provider limit --daily-tokens` / provider 卡片均可设），本地策略跳过目标、
    不触发 429 冷却；计数口径含缓存 token。
  - **登录态账号可归因**：WorkBuddy 轮换账号在路由时选定并写进 target，账本、
    429 冷却、并发限额、affinity 与 trace 都指向真正签名这次请求的账号；
    QwenWork / Trae CN 同样记账号 slot（昵称服务端掩码），不再一律记成
    `session`。`persist_usage` 的限流计数补齐缓存 token。

- **功能面全量补齐**（对标 LiteLLM / Portkey / OpenRouter / Envoy / new-api /
  claude-code-router 的审计落地）：
  - **同协议原样转发**：入站与出站协议相同时，直接转发调用方的请求体，
    只改 model 和可选的 trace 元数据。`response_format`/`json_schema`、
    `seed`、penalty、厂商 beta 字段、Anthropic `cache_control` 断点全部
    保真（此前被 IR 白名单静默丢弃，Claude Code 的显式缓存断点失效）。
    跨协议仍走 IR，并在 IR 层为缓存断点加了 `CacheControl` 字段与回归测试。
  - **尊重厂商 `Retry-After`**（秒数 / HTTP 日期）：冷却时长取
    `max(厂商要求, 本地指数退避)`，上限一天。流式非 2xx 也带上状态码。
  - **按 key 冷却**：一把 API key 的 429 不再连坐同一 provider 的其它
    key；控制台/CLI 的 `provider test` 同步改为按 key 检查冷却。
  - **真 smart 路由**：按每个成员的 EWMA 延迟 + 最近失败次数排序；
    `Usage` 保持「最少使用」，并修好了它一直记录请求名而非成员名的 bug。
  - **场景路由（`Group.scenarios`）**：`background` / `think` /
    `long_context` 按请求特征（无 tools + 小 max_tokens / 推理开关 /
    prompt token 阈值，默认 60k）改用其它组或模型。
  - **`Provider.model_map`**：对外名 → 上游真实 id 的重定向，直连与组成员
    都生效；控制台 PATCH 支持 `null` 清除。
  - **超时可配**：`timeout_secs` / `connect_timeout_secs` /
    `first_byte_timeout_secs`；首字节超时发生在响应提交给调用方之前，
    因此仍可 failover 到下个目标（Envoy v1.1 的语义）。
  - **纸面字段补齐**：`CallerKey.monthly_cost` 现在按月累计美元并硬 429；
    `Provider.group_only` 现在真正拒绝直连、隐藏目录，裸名也不能绕过。
  - **CallerKey 模型 ACL + 过期**：`models` 白名单（精确 / 尾通配）与
    `expires_at`（RFC 3339，非法日期 fail closed）；创建 key 时校验日期。
  - **限流响应带 `Retry-After` 与 `x-ratelimit-scope`**。
  - **状态告警 webhook**：`settings.alert_webhook`，发预算耗尽/80% 预警、
    provider 进入冷却等状态事件（**不发请求日志或 prompt**），15 分钟
    / 24 小时去重、5s 超时 fire-and-forget，兼容 ntfy / Slack / 飞书。
  - **TTFT（首 token 延迟）**：记录进 `usage.db`（自动加列迁移）、
    `UsageRecord.ttft_ms`、`/api/usage/export` CSV，以及
    `/metrics` 的 `local_router_ttft_seconds` 直方图；新增
    `local_router_cost_micro_usd_total` 成本计数（微美元，整数 counter）。
  - **数据留存**：`settings.retention_days` + 每日 `DELETE` 清理任务；
    affinity map 增加 4096 容量上限与 1 小时 TTL。
  - **`/api/usage/export`** CSV 导出与 `?from=<RFC3339>&to=` 任意区间查询。

- **供应商使用时段（Provider.schedule）**：每个上游可配每日时间窗口，
  窗口外不参与服务——典型场景是夜间包段账号「每晚 22:00–次日 08:00」。
  结束早于开始即跨午夜，相等为全天；多个窗口取并集；`tz` 指定 IANA
  时区（缺省本机），`models` 可只限部分模型（精确 id 或 `*` glob）。
  窗口外：组路由跳过该成员（**不触发 429 冷却**，trace 留 skipped 记录），
  直连请求 429 + `Retry-After`（到窗口开始的秒数）；图像/视频同样受限。
  入口：控制台 Provider 抽屉的时段编辑器（卡片实时显示服务中/时段外与
  倒计时）、`PATCH /api/providers/{id}` 的 `schedule` 字段（null 清除，
  坏窗口拒绝不落盘）、CLI `provider schedule <id> --window 22:00-08:00
  [--tz …] [--models …] [--clear]`、`GET /api/schedules` 实时状态、
  `/metrics` 新增 `local_router_schedules_closed` gauge 与
  `local_router_schedule_skipped_total` 计数。新增依赖 `chrono-tz`
  （IANA 时区）。

- **组别名（Group.alias）**：路由组现在可以有一个 `provider/model` 形态的
  对外名字（如 `local-router/auto`），与 `group/<id>` 完全等价——模型目录、
  路由、账单里的组归因都认它。`listed: true` 的组，别名同样出现在
  `/v1/models` 里，只认识 `provider/model` 的客户端 picker 也能搜到。
  校验：必须形如 `provider/model`、不能用保留的 `group/` 前缀、不能与同名
  provider 真实提供的模型撞名、组间不能重复；若别名恰好撞上真模型，
  **真模型优先**。入口：控制台 Groups 表单、`POST /api/groups`、
  `PATCH /api/groups/{id}`（`alias` 传空串清除）。

- **Usage → Token 消耗页**：专门看 token 的页签——总量六格（含缓存读写与
  推理单列）、按小时 / 按天的输入·缓存·输出堆叠图、按模型与平台的消耗排行
  （可按总量 / 输入 / 输出 / 缓存排序）、最近 200 条请求里最耗 token 的明细；
  总览的请求时间线与每日图也能在「请求数 / TOKEN」间切换。口径写死在一处：
  **总量 = 输入 + 输出 + 缓存读取 + 缓存写入**（缓存命中只是单价低，不是
  没消耗），推理 token 是输出的细分、单列不重复计入；失败请求计请求数、
  不计 token。`GET /api/usage` 的 `requests_timeline[]` 与 `by_day[]` 现在
  带完整 token 分列，`GET /v1/local-router/usage`（含 `/requests`）新增
  `total_tokens`，口径见 docs/BILLING.md。

- **从 Magpie 导入全部上游**：两个脚本把 `~/.config/magpie/providers.json`
  变成可用的 local-router 配置（两边字段语义不同，不能直接拷）：
  - `scripts/import_magpie_providers.py`：字段转换（`key`/`chat`/`off`/`baseAPI`
    → `keys`/`base_url`/`enabled`/`protocol`，`groups[].members` → `models`），
    默认只出报告，`--out` / `--merge` 才写；`--only` / `--include-off` /
    `--include-picked` / `--drop-bare-conflicts` / `--keys-from-web`。非标准
    base URL（如 `/api/coding/paas/v4`）会自动补 `chat_path`，否则 `url_for`
    会多插一层 `/v1`。配 18 个回归测试（`scripts/test_import_magpie_providers.py`）。
  - `scripts/import_magpie_all.py`：全量接入，分两层——有 URL 的走直连（可
    单独限流计费），靠插件登录会话的上游走**级联**（把 Magpie 本机网关当成
    一个普通上游，模型表取它 `/v1/models` 现况）。Magpie 侧的 `group/*` 不
    进级联表（会被解析成本地组）。详见 USAGE.md 场景 N。
  两处代价要当回事：级联 provider 吃一次上游 429 会整体冷却，连带名下
  全部模型暂停；`models` 同时是白名单，`--drop-bare-conflicts` 删重名项会丢
  直连入口（仍可经级联访问）。

- **Prometheus `/metrics` 端点（M1 遥测）**：网关现在在 `:3435/metrics` 暴露
  Prometheus 文本格式的实时指标——`local_router_requests_total`（by api /
  provider / status_class / has_key）、`local_router_tokens_total`（input /
  output / cache_read，by kind / api / provider）、`local_router_in_flight`
  gauge、`local_router_cooldowns_active` gauge、以及 `local_router_request_
  duration_seconds` 延迟摘要。**这些指标只做实时与速率，长期账本仍是
  `usage.db`**，两者不是同一套真相。label 基数刻意压低（caller_key 只出
  `has_key`，model 不做 label）。鉴权沿用现有安全模型：回环地址免鉴权，
  绑到非回环地址时 `/metrics` 与 `/api` 一样要 caller key。设计取舍见
  `docs/ROADMAP-observability-control.md`。

- **配置快照导出/导入 + 版本号（M2 遥控地基）**：`GET /api/config` 现在导出完整配置
  （默认**掩码所有 key**，`?include_keys=true` 才带出明文，防 `curl`/控制台把密钥
  漏进日志或剪贴板）；`PUT /api/config` 接受完整配置，做 schema 版本校验、结构校验
  （provider / group / caller-key id 唯一，group 成员引用的 provider 必须存在）、
  以及基于 `revision` 的乐观���发（过期写返回 409）。成功后原子落盘（`config.json`
  先写临时文件再 rename）并把 `revision` +1。**`config.json` 的每个写操作**（含
  `provider add` 等增量改动）都会自增 `revision`，所以「导出 → 改 → 导入」的冲突
  检测对任意两个写入方都成立。这是远程下发 key / 路由规则 / 限流的前置能力。

- **本地限流与预算（M3）**：每个上游和每把调用方 key 现在都能配 **RPM（每分钟
  请求数）、TPM（每分钟 token 数）与每日 token 预算**（`Provider.rpm/tpm`、
  `CallerKey.rpm/tpm/daily_tokens`，60 秒滑动窗口，按 UTC 零点翻日）：
  - **上游级限流是「跳过」而非「冷却」**：打满的目标直接跳到路由组里的下一个
    目标（trace 里记 `skipped`），不会像厂商 429 那样触发冷却；全部目标都打满
    才对调用方报 429。
  - **调用方级限流是硬 429**：请求在路由之前就被拒绝，错误信息说明是哪条
    限制（RPM/TPM/日预算）打满。
  - token 在请求完成后才真正入窗（发出前并不知道成本），所以并发在途的请求
    之间的 TPM 是事后结算的；日预算同理，超限后到 UTC 零点自动恢复。
  - 只配了限制的 scope 才会有窗口：`GET /api/rate-limits` 只列有限流的对象，
    并给出每分钟请求数 / token 数与当日 token 总量；网关 `/v1/local-router/status`
    带同样的表。
  - `/metrics` 新增 `local_router_rate_limited_total{scope}` 与
    `local_router_rate_limits_active`。
  - 配置入口：控制台 Provider 卡片直接填（PATCH `rpm/tpm`，`null` 或 `0` 清除）、
    `local-router provider limit <id> --rpm N --tpm N`（0 关闭）、配置快照
    import 同样可带。

- **OTLP 导出（M4，feature flag 默认关）**：网关的内部 span 树现在可以镜像到
  OpenTelemetry 收集器（Tempo / Jaeger / collector）——`build --features otlp`
  打开，`settings.otlp.endpoint`（如 `http://127.0.0.1:4318`）配置，即把
  `session → request → upstream` 整棵树以 OTLP/HTTP 二进制 protobuf 发出。
  实现是**手写的 protobuf 编码**（不引 OpenTelemetry SDK、不加任何依赖），默认构建
  里这个模块编译为 no-op，二进制体积与行为不变。内部字符串形式的 trace/span id
  （`trc_…` 或调用方的 `x-trace-id`）用 SHA-256 确定性映射到 OTel 的 16/8 字节
  id，父/子链接不变，原始 id 以 `local_router.trace_id` 等 attribute 随行。发送前
  零依赖（feature 关 = 完全无代码），特征开启时按批（1s 间隔 / 最多 1024 span）
  POST 到 `{endpoint}/v1/traces`。

- **运维示例与 remote CLI（M5）**：新增 `examples/monitoring/`——一键起
  Prometheus + Grafana + 网关的监控栈（含 scrape 配置和一张现成面板：请求/
  分钟、in-flight、冷却数、token 吞吐、p99 延迟、按 provider 的请求分布、429 率），
  并演示级联时多抓一份。新增 `local-router remote status|models|providers|
  rate-limits|cooldowns|config --host <url> --key <k>`——薄封装直接打远端网关自己的
  `/api`（不是新协议），让级联里的另一台机器从本机就能看状态/限流/配置。USAGE.md
  新增「远程运维」一章，覆盖导出/导入与乐观并发、限流配置、`--lan`+caller key+反代
  的遥控拓扑、可观测性出口。

- **多机级联（主网关 + 异地上游节点）**：想在美国的 IP 出到 Anthropic、而所有
  agent 都连香港的网关，现在不用改代码也不用发明节点机制——**把另一台机器上的
  local-router 当成一个普通上游加进来**就行：
  ```sh
  # 香港主网关
  local-router provider add claude-us --url https://us.example.com \
    --key <上游节点的 caller-key> --protocol anthropic
  ```
  跨机访问必须配 caller key（一把 key 都没有时网关拒绝一切请求），TLS 不内置、
  公网暴露需自备 caddy/nginx 反代或 Cloudflare Tunnel/Tailscale；冷却是每台实例
  独立的，trace id 逐层下传（两边的链路是同一条）。示例配置与一个不需要真实
  API key 的本机验证脚本见 [examples/multi-machine](examples/multi-machine/README.md)。
- **裸模型名也能路由**：模型名不带 `provider/` 前缀时，只要**有且仅有一个**上游
  提供它就直接用它（两个都提供会报 `is served by both …` 并把两家列出来）。这让
  Claude Code 这类发裸模型名的客户端不用改配置，也让级联的两台机器模型名保持
  一致就能直接跑——主网关转发时剥掉自己的前缀，对面收到的正是裸名。
- **`local-router provider add --protocol`**：自定义上游现在能直接指定协议
  （`openai_chat` / `openai_responses` / `anthropic` / `gemini`），之前只有交互式
  控制台支持这个参数，命令行会报 `unexpected argument '--protocol'`。

- **会话 ↔ 上游调用的链路追踪**：一个大任务被拆成很多次模型调用时，现在能
  回答「这次会话一共调了谁、调了几次、卡在哪一步」：
  - 每个请求开一个 **span**，每次上游尝试（成功、失败、降级都算）再开一个
    子 span，串成 `session → request → upstream` 的树；
  - **会话是完整的链路**：控制台默认「按会话」看——同一会话的请求哪怕带着
    不同的 trace id（编排层给子任务起的），也收在一棵树里；「按任务」看
    的是单条 trace。命令行 `local-router trace --session <id>` 同样给整条
    会话链路；
  - **trace id 逐层下传**：请求头发给上游时带 `x-trace-id` / `x-span-id` /
    `x-session-id` / `x-request-id` / `x-task-id`，厂商（或中转）自己的日志里
    就有这个 id，可以反查回会话；调用方自带 `x-trace-id`（或
    `metadata.trace_id`）时网关沿用它，编排层的 trace 与网关的 trace 是同一条；
  - **厂商自己的 request id 也留着**（`chatcmpl-…` / `msg_…`），厂商账单或日志
    里的一条记录能反查回是哪次会话的哪一步；
  - 落盘在 `usage.db` 的 `trace_spans` 表与同目录的 `traces.jsonl`
    （`LOCAL_ROUTER_TRACE_MAX_BYTES` 控制翻页大小）；
  - 控制台新增 **Traces 页**：默认按会话（每行一个会话，点开是完整链路），
    可切到按任务；按 trace / 会话 / agent / 上游筛选；导出 csv / jsonl；
  - 命令行新增 `local-router traces`（列表，可按 `--session` / `--provider` /
    `--agent` 过滤）与 `local-router trace <id>`（一棵树，
    `--session <id>` 看整个会话）；
  - 新增接口 `GET /api/traces`、`GET /api/traces/{id}`、
    `GET /api/traces/sessions`、`GET /api/traces/sessions/{id}`、
    `GET /api/traces/export`；
  - 新增设置 `trace_metadata`（默认关）：把 trace id 也写进请求体的
    `metadata`，给会自己留档的厂商用（OpenAI Responses）；请求头里始终带着
    trace id。

- **直接测试对话**：控制台 provider 抽屉新增「测试对话」，会发送一条最小 ping 并显示耗时；命令行使用 `local-router provider test <provider-id>`，输出耗时与上游回复。QwenWork/Trae CN 会走各自专用协议，不再被错误地当成普通 OpenAI 上游。
- **API Key 级用量统计**：Usage/HTTP API/CLI 现在分开统计上游 Provider API Key 与 local-router 调用方 API Key，包含请求数、失败数、输入/输出/缓存/推理 token、美元成本与 credits；CSV 和最近请求明细也带上 Key 标识。
- **单 Key 最大并发**：Provider API Key 可配置最大同时进行的请求数，超过限制的请求排队；支持 `provider concurrency <provider> <key-id|session> <limit>`，`0` 取消限制。会话型 provider 的 `session` 使用 provider 级兜底限制。
- **429 全局冷却**：任何上游返回 HTTP 429 后，该 provider 默认冷却 60 秒；连续 429 会指数退避，最长 10 分钟。冷却期间网关在发送前跳过它并尝试下一个路由目标，控制台/CLI 的测试也不会绕过冷却。可用 `LOCAL_ROUTER_COOLDOWN_SECS` 与 `LOCAL_ROUTER_COOLDOWN_MAX_SECS` 调整。

- **每个账号一份独立额度 + 一键签到**：会话型 provider 的账号池里，每个账号
  都有自己的额度与签到状态，现在逐账号读、逐账号领：
  - 新接口 `GET /api/providers/{id}/accounts/{name}/quota`：读**某一个**账号的
    额度（WorkBuddy 读资源包与签到状态，QwenWork 读套餐余额与钱包池，Trae CN
    没有额度可言就明说）；
  - 新接口 `POST /api/providers/{id}/accounts/{name}/checkin`：给**某一个**账号
    领当天的签到额度（只有 WorkBuddy 有签到）；厂商回答“今天已签到”不算错误；
  - 控制台 provider 抽屉的账号行里：这一行的剩余额度、资源包、签到状态，
    行尾一个 **刷新额度**；抽屉右上角一个 **刷新全部**，一次更新所有账号的
    额度与签到状态（打开抽屉时也会自动刷一遍）；
  - 总览页的 WorkBuddy 卡片上也加了一键签到与刷新额度（作用在正在用的账号上）。
- **控制台的用户名打码**：账号昵称显示成 `张*` / `嘘***`，uid 显示成 `47d4…`
  ——控制台会展示账号持有人，截图不该带出人名。
- **Trae CN（Cloud-IDE）接入**：新增 `src/trae.rs` 模块与内置预设 `trae-cn`。
  Trae 不是普通的 OpenAI 兼容上游——它要 `Cloud-IDE-JWT` 鉴权头、发自己的
  SSE 事件词汇，所以走网关里的专用通道（`Protocol::TraeCn` 的 provider 不进
  通用 HTTP 管道）：
  - 会话存成本地账号池 `trae-session.json`（多账号 + `active`），
    access token 临期自动用 refresh token 换新并回写磁盘；
  - 账号池支持列出、切换（`use_account`）、删除，网关发请求时按账号轮转，
    分摊额度；
  - 当前只支持**导入的会话**（从 Magpie 迁移过来的 Cloud-IDE 登录态），
    浏览器登录尚未接通（控制台会明确说明这一点）。
- **会话型 provider 的多账户池**（WorkBuddy / QwenWork / Trae CN 统一一套模型）：
  - **槽位在「登录开始」时选、在「登录完成」时落盘**：不给账号名就取第一个
    空闲槽（`default` → `{provider}-2` → `{provider}-3`），所以第二次登录
    不再覆盖第一个；还在途的登录也算占位，两次并发登录不会抢同一个槽；
  - **同 uid 不合并**：每次登录都存成独立槽位（浏览器登录的是谁由用户决定），
    若这次的 uid 和池里已有的某个相同，界面会提示「池里已有同一个 uid 的
    账号」（厂商登录页上点「切换账号」即可换人，不用先退出浏览器）；
  - **网关轮转**：请求按原子游标轮流用不同账号，多个账号分摊而不是一个吃满；
  - **账号管理**：控制台抽屉里可切换（`POST /api/providers/{id}/accounts/active`）
    与删除（`DELETE /api/providers/{id}/accounts/{name}`），删掉正在用的账号会
    自动切到剩下的第一个；WorkBuddy 桌面端自己的登录文件不允许删（避免把
    客户端登出）；
  - **CLI**：`qwen accounts` 列出、`qwen use <名字>` 切换、`qwen login [名字]`
    登录到指定槽位（不给名字即取第一个空闲槽）。
- **控制台可看完整密钥**：provider 详情抽屉里列出该 provider 的所有 key，
  默认打码，点「显示」才去后端取原文并可复制。新接口
  `GET /api/providers/{id}/keys/{key_id}/secret` **只允许本机访问**——绑定在
  非回环地址时，即使带着网关 key 也一律 403（网关 key 是用来调模型的，不是
  用来读供应商密钥的）。
- **`scripts/import_magpie_keys.py`**：magpie 磁盘上的密钥是不可逆的
  `{{API_KEY_xxx}}` 占位符，真实值只在运行中的 magpie 进程内存里。脚本先让
  magpie 把网页开在本机（Settings → 网页 →「此电脑」），再逐个问真实密钥并
  写进 local-router 同名 provider 的 keys。
- **压测台架与基线文档**：零依赖的两个脚本 + 一份实测记录，让「网关能扛多少」
  从猜测变成可复现的数字：
  - `scripts/benchmark.mjs` —— 多进程负载发生器（Node 单进程的事件循环会先于
    网关饱和，还会撞上 macOS 临时端口耗尽；worker 结果经临时文件回传，绕开
    IPC send+exit 截断消息的坑）；
  - `scripts/mock_vendor.mjs` —— keep-alive 高并发上游桩（backlog 8192，
    `--delay-ms` 模拟慢上游、`--fail` 模拟报错）。压大并发不要用
    `scripts/mock_vendor.py`（HTTP/1.0 + backlog=5，502 会先在桩上出现）；
  - `docs/BENCHMARK.md` —— 1 → 2000 并发阶梯、流式、慢上游、账本开关对照
    与行为验证的完整数字，结论：默认配置（record_usage 开）～2.5–3k rps 封顶，
    瓶颈是账本落库的单锁串行路径（关掉后 13–19.5k rps，5–7×）；百万请求零
    错误零警告。复现步骤见文档 §6。

### Added

- **网关自身监控：CPU / 内存 / 应答速率（持续采样 + 可视化）**：进程内
  10 秒采样器（`src/sysmon.rs`，getrusage + /proc 或 proc_pidinfo）记录
  单核百分比 CPU、RSS、线程数、进行中请求，以及每窗口的完成请求数、
  失败数、延迟 p50/p95（只计成功应答）与首 token p50。内存环形队列留
  6 小时，同时落 `usage.db` 新表 `sys_samples`（重启不清零，随
  `retention_days` 清理）。出口：控制台新增「系统」页（CPU+内存、速率+延迟
  两张图，范围 15m–24h，8 张实时卡片与 1m/5m/15m 窗口表，5s 自动刷新）；
  `GET /api/system` 与 `GET /api/system/series?minutes=…`；`/metrics` 新增
  `local_router_process_cpu_percent` / `local_router_process_resident_bytes` /
  `local_router_process_threads` / `local_router_requests_per_minute`。
  流式成功路径也喂了采样器（与上一条 metrics 分裂修复同根）。
- **每供应商 × 每 API key 的 token 速率**：两个口径随每个维度一起返回——
  `tokens_per_sec`（总 token ÷ 请求耗时合计，并发按串行计以便横向比较）
  与 `output_tokens_per_sec`（输出 ÷ 生成耗时，生成耗时 = 请求耗时 −
  首 token 等待，仅流式样本）。控制台 Token 页新增「每供应商 × 每 API
  密钥的 token 速率」表（`/api/usage` 的 `by_key_speed[]`，网关侧
  `/v1/local-router/usage` 的 `per_key[]`）；口径见 docs/BILLING.md。
- **额度耗尽自动停用**：打开 `hold_when_exhausted` 后，后台每 10 分钟
  检查一次 workbuddy 类登录态 provider 的额度：归零 → 直接
  `enabled=false`（`auto_disabled_at` 标记，webhook `quota-pause`），
  额度窗口恢复 → 自动启用（`quota-resume`）。手动停用不会被自动打开，
  手动启用会清掉标记；决策状态机有单测。
- **按供应商 token 速率进 TUI dashboard**：BY PLATFORM / BY DAY 行改为
  全口径 token（含缓存读写）并带 TTFT（`52ms/n8` 形式，样本数为分母）；
  SQL 聚合（`AggregateRow`）补 `COUNT(ttft_ms)` 与平均 TTFT，JSONL 退路
  复用同一套 `Totals` 聚合，两条路径口径一致。

### Fixed

- **`/api/usage` 的额度汇总逐账号串行抓取，页面要等约 9 秒**：
  `quota_summary` 对账号池里每个账号顺序 `await` 厂商额度接口（31 个账号
  × 每个数百毫秒），且整段网络等待期间一直持有配置读锁。现在先同步收集
  待查账号并释放配置锁，再用 `join_all` 并发抓取、按原顺序拼回——行顺序、
  字段与错误行格式都保持不变，页面不再被串行等待拖住，配置写也不再被
  这段时间阻塞。

- **账本漏账：专用通道的整段回复没有用量记录，流式回复不进额度窗口**：
  - QwenWork / Trae CN 在调用方要 `stream=false` 时只写了 trace span，
    **完全不写 usage 记录**——这两家的整段回复在 `credentials[]`、
    `usage.db`、metrics、sysmon 里凭空消失。现在两条专用通道的成功 /
    失败路径都走 `persist_usage`（含定价、HTTP 状态、账号 slot、延迟）。
  - 两条专用通道的成功记录 `status` 恒为 0，失败记录也没有状态码；
    现在成功 200、限流 429、其它上游错误 502。
  - **流式成功走 `UsageGuard::finish`，从不经过 `persist_usage`**，因此
    RPM/TPM、每日 token 额度、caller key 的月度预算从来没算过流式请求
    （而 agent 几乎全是流式）。抽出 `record_usage_windows()` 供两个账本
    出口共用：整段回复 / 失败走 `persist_usage`，流式回复走
    `UsageGuard::finish`，口径与缓存 token 计数完全一致。
  - 回归测试：`tests/qwen.rs` 验证 QwenWork 整段 + 流式两次请求都落账
    （status 200、10 token/次、预算窗口累计 20）；`tests/gateway.rs`
    验证流式回复把 8 token 写进 `provider:mock` 的当日额度窗口。

- **上游给的限流时间没有被用来停请求**：此前只认 HTTP 头 `Retry-After`
  （秒 / HTTP 日期），而 WorkBuddy 这类上游的错误体是
  `{"msg", "retry_policy", "displayMsg"}`——网关连错误文案都因为只找
  `error.message` 而丢成 `the vendor refused the request`，更没有等待时间。
  现在额外识别 `X-RateLimit-Reset` / `RateLimit-Reset`（epoch 秒或毫秒、
  相对秒数、日期）与错误体里的 `retryAfter` / `resetAt` / `resetTime` /
  `retryAt` / `nextRetryTime` / `waitSeconds`（含嵌套、ISO、
  `YYYY-MM-DD HH:MM:SS`），解析出的时长直接进入 429 冷却，冷却期间路由
  在发请求前就跳过该目标；冷却上限从 1 天放宽到 30 天（仍防畸形值），
  错误文案保留上游 `msg` / `displayMsg.zh`。实测 mock 上游回
  `retry_policy.retryAfter=120` 时冷却为 119s、第二次请求上游计数不增。
- **`hold_when_exhausted` 可用 PATCH 在线改**：额度归零期间完全不发请求
  的开关此前只能改配置文件；现在
  `PATCH /api/providers/{id} {"hold_when_exhausted": true}` 即时生效
  （热重载）。额度接口另返回周期时间（`CycleStartTime` / `CycleEndTime`），
  控制台 Quota 页显示为 `resets_at`——那是额度刷新时间，不是 429 的等待
  时间；想按它停请求就用这个开关。
- **流式成功请求整体绕过 `/metrics`**：`UsageGuard::finish()`（流式成功
  路径）直接写账本，不走 `persist_usage`，而请求 / token 计数与 TTFT
  直方图全部挂在 `persist_usage` 上——结果账本里 zhipu 804 条 2xx，
  `/metrics` 里 0 条；`local_router_ttft_seconds` 直方图挂在一条
  `ttft_ms` 恒为 None 的路径上，实际永远收不到样本。现在流式成功也
  喂 metrics（两条写库路径互斥，不会重复计数）。
- **TTFT（首 token 延迟）按维度可查**：`Totals` 新增 `ttft_samples` /
  `ttft_avg_ms` / `ttft_p50_ms` / `ttft_p95_ms`，`totals` / `group_by` /
  `by_day` 三处聚合统一走同一个折叠函数（顺带消除口径漂移）；
  `/api/usage` 与 `/v1/local-router/usage` 的每个维度都带这四个字段；
  控制台 Token 页新增「按供应商」表（请求 / token / TTFT 并列，含
  「只有流式响应才有首 token」的分母提示）。`/metrics` 的 TTFT 直方图
  补上 `provider` label（基数策略本就允许），并补齐缺失的
  `cache_write` token 计数。更新后需重启 daemon 生效。
- **按天账单漏算缓存 token**：`usage::by_day` 之前只累加输入/输出，把
  cache_read / cache_write / reasoning（及 unpriced 计数）全丢了——缓存密集
  的 agent 里按天曲线因此只有真值的一半上下，与总账对不上。现在与
  `totals` / `group_by` 累加同样字段，并有回归测试钉住两边一致。
- **PATCH `/api/groups/{id}` 缺 `name` 时静默不生效**：`GroupInput.name`
  原来是必填字段，只发 `{"alias":…}` 之类的局部更新会被 serde 拒绝，而
  错误又被默认值兜底吞掉——返回 ok 但什么都没改。`name` 改为可选
  （只有 POST 要求它）。
- **被拒绝的配置修改不再落盘**：`AppState::update` 之前对闭包返回 `Err`
  的修改照样 revision+1 并写盘，校验拒绝的非法状态会进 config.json。现在
  `Err` 时回滚内存、不写盘、把错误如实返回给调用方。

- **QwenWork 签名路径修正**（`code 101 Signature invalid` 的根因）：COSY 签名
  覆盖的是 URL 的**路径部分**，此前把 query string（`?FetchKeys=…&Encode=1`）
  一起算进去了，并且多留了一层 `/algo` 前缀——两处都会让 MD5 对不上。修完
  有自检测试钉住签名。
- **WorkBuddy / QwenWork 续期后的 token 回写磁盘**：以前刷新出来的新 token
  只在内存里用，进程一退就丢，池里的文件还写着过期的那一份。
- **daemon 不再谎报启动成功**：`daemon start` 现在检查子进程是否真的活着，
  起不来（端口被占之类）直接报错并指向日志；`daemon run` 只在 pid 文件仍然
  属于自己时才删它，不会把后来启动的 daemon 的 pid 文件带走。

### Removed

- **控制台的「账号」页（`/accounts`）下线**：账号、额度、签到都收进供应商
  provider 的抽屉里（每个账号一行），不再单独开一页；后端
  `GET /api/accounts` 与 `POST /api/checkin` 一并去掉（逐账号的新接口取代
  了它们）。

### Changed

- **配置文件与会话文件的权限放宽到 0666**：`config.json` 与
  `workbuddy-session.json` / `qwen-session.json` / `trae-session.json`
  之前是 0600。它们装的是供应商密钥与登录 token，但容器（uid 10001）与
  其它本地工具经常需要读写同一个目录（例如把 `~/.config/local-router`
  直接挂进容器），0600 会让容器读不了也写不了。现在这些文件对本机其他
  进程可读写——**注意：同一台机器上的其它用户也能读到这些密钥**。
- **预设文案**：`WorkBuddy` / `QwenWork` 的名字去掉「用本机登录态」后缀
  （现在是浏览器登录），提示文案改为「(无需 key，使用浏览器登录)」。
- **账本落库改为攒批写入**：`usage.db` 的写路径从「每请求一条 INSERT、
  共用一把互斥锁串行提交」改为**独立 writer 线程 + 有界队列攒批**（≤128
  行或每 100 ms 一批，单事务提交）。读写连接分离，WAL 下读不阻塞写。
  这是此前默认配置下吞吐封顶（~2.5–3k rps）的唯一瓶颈，落库移出请求
  热路径后预期大幅提升。读路径（控制台、CLI、测试）自带 `flush()`
  语义：读之前先等队列提交完成，写完即读的可见性不变；网关请求路径
  只入队、不等待。

## [0.1.1] - 2026-10-27

### Added

- **控制台国际化（English / 简体中文）**：所有界面文案抽到 `src/i18n/messages.ts`
  的双语词典，组件通过 `useT()` 取文案（`{name}` 变量插值）；侧边栏底部
  `EN` / `中` 一键切换，选择持久化到网关设置 `settings.locale`，未手动选择时
  按系统语言自动判定。
- **供应商详情改为右侧抽屉**（shadcn Sheet）：点击卡片从右侧滑出，展示状态、
  端点、凭据来源、对话路径、暴露模型、媒体模型与全部请求头规则。

- **上游 OAuth 浏览器登录**：provider 新增 `oauth` 配置（授权端点 / 令牌端点 /
  client_id / scopes / 交换风格），网关内置**通用 OAuth 2.0 + PKCE 引擎**：
  - 控制台「Add provider」里，带 OAuth 的厂商（OpenRouter 已内置）显示
    「Sign in with …」按钮——点一下，浏览器打开厂商登录页，签完凭证自动
    落回 provider，不用粘贴 API key；
  - 厂商回调落在网关自己的 `/oauth/callback`（与控制台同源），交换完成自动
    存 0600 配置；API 形状的路径仍返回 JSON 404，不会被 SPA 兜底吞掉；
  - 引擎配置驱动：同一引擎兼容 OAuth 2.0 标准表单交换与 OpenRouter 的
    JSON/`key` 变体；新增一家 OAuth 上游只需在预设里写几个 URL 字段。
  - 端点：`POST /api/providers/{id}/oauth`（发起）、`GET /oauth/callback`
    （回调）。
- **控制台 Add provider 搜索**：预设列表加搜索框，按名称 / id / 协议 / 地址
  过滤；带 OAuth 的厂商标 `OAUTH` 徽标。
- **路由组从已有模型里选成员**：Groups 新建面板不再要求手敲 `provider/model`，
  改为按供应商分组的复选列表（可搜索、显示所选顺序= failover 顺序）；
  没有模型时明确提示先加供应商。

- **七牛云（Qiniu AI）内置预设**：`provider add qiniu --key sk-…` 直接可用
  （base_url https://api.qnaigc.com/v1，OpenAI 兼容）。预设带
  `auto_include: ["*"]`，`provider models qiniu` 拉到的模型会**全部自动
  暴露**，厂商改模型名也不用手改配置。
- **CLI 的 `provider models` 也会应用 auto_include**（此前只有控制台的
  「刷新模型」会），并把新模型落盘。

- **登录后全自动装配（不再需要用户敲命令）**：WorkBuddy / QwenWork 的浏览器
  登录一完成，网关自动依次完成——① 创建并配置 provider、② 拉取厂商模型目录
  并并入 provider、③ 领取当日签到；控制台逐条提示（「已导入 N 个模型」
  「已自动签到 +N 额度」），CLI 的 `workbuddy login` 同样一次跑完。
  - 顺带修**账号身份没有保存**：`poll_login` 拿到 token 后没有查账号接口，
    会话文件里 `uid` / `nickname` 一直是空字符串，界面上看不到是谁登录的。
    现在登录当场补全身份并落盘；对已存在的空身份会话，`/api/accounts`
    会在读取时补拉一次并回写。
  - workbuddy / qwenwork 预设加 `auto_include: ["*"]`，厂商新增模型自动纳入。
- **WorkBuddy 登录修正（对照 magpie-community/plugins 的实现）**：
  - 登录链接补上两个必需参数——`version`（登录页读它决定走哪套流程）与
    `loginSessionId`（把这次浏览器标签与轮询绑定）；没有这两项，登录页
    能打开但流程不会完成；
  - `/v2/plugin/login/account` 现在会**重试 pending 码 12151**（token 与
    账号两个接口不同步，签完立刻查账号常收到「还没好」）；
  - 支持 **WorkBuddy AI（www.workbuddy.ai）**：与国内 CodeBuddy 同协议、
    不同站点，登录时按站点选（`platform=workbuddy` / `workbuddy-ai`）；
  - 原有的 `LOCAL_ROUTER_WORKBUDDY_ENDPOINT` 覆盖仍生效。
- **开机自启**：`local-router daemon install`（macOS 用 launchd、Linux 用
  systemd）把网关装成登录自启且崩溃自愈——实测杀掉进程 8 秒内自动拉起，页面
  照常可用；`daemon uninstall` 卸掉。新增 `daemon run`（前台运行并写 pid
  文件）供 launchd / systemd 调用。

- **WorkBuddy 多账号**：登录态文件改成账号池（`workbuddy-session.json`），
  可登录多个账号（`workbuddy login --account <名字>`）、列出
  （`workbuddy accounts`）、切换（`workbuddy use <名字>`）；网关的请求在
  多个账号之间**轮流走**，分摊额度，续期逻辑照旧。
- **登录链接可复制**：`workbuddy login` / `qwen login` 的授权链接始终打印在
  终端里（远程 shell、无桌面环境都能自己复制到浏览器打开），并新增
  `--no-open` 表示不自动唤起本机浏览器；交互模式同样支持
  `workbuddy login --no-open`。
- **交互模式增强**：`local-router console` 新增 `clear`（`clean`/`cls` 同义）
  清屏；`add` 支持 `--protocol`（openai_chat 默认 / anthropic / gemini /
  openai_responses）自定义协议；密钥与 URL 会自动去掉粘贴时带的中英文引号；
  `workbuddy` / `qwen` 支持子命令（login / status / credits / models /
  checkin / accounts / use）。

- **请求头重写**（对齐 [icebear0828/codex-proxy](https://github.com/icebear0828/codex-proxy)
  的同名能力）：provider 新增五组请求头规则——
  - `headers`：静态头注入，值支持 `{version}` / `{platform}` / `{arch}`
    模板占位符（未知占位符原样保留，JSON 花括号不误伤）；
  - `forward_headers`：把调用方发来的同名头**原样转发**给上游
    （Console Go 上游要求调用方自己的 `x-opencode-session`；没带就不造）；
  - `remove_headers`：发送前删除命名的头，最后执行、赢过其它规则
    （可删掉厂商不认识的默认头）；
  - `user_agent`：UA 模板，占位符同样展开；
  - `header_order`：上游头的发送顺序提示。
  CLI：`provider set-headers / forward-headers / remove-headers /
  header-order / user-agent / headers`；控制台 PATCH 同字段；6 个单元测试
  + 行为级冒烟（mock 记录收到的头逐一比对）。

- **使用说明 USAGE.md**：面向使用者的完整操作手册——五分钟跑起来、CLI 命令
  速查、四种入口协议的 curl 示例、11 个常见场景（自动故障转移 / 轮询分摊 /
  最闲优先 / 会话粘性 / 局域网共享 / 开机自启 / 项目计费 / 密钥遮蔽 /
  改价即时生效 / 自动纳新模型）、配置与文件清单、排障问答与卸载步骤。
  README 顶部与「参与贡献」区块均已指向它。

- **QwenWork（千问办公）登录态上游**：新增 `qwenwork` provider，走千问办公
  个人公有云的设备流登录（与桌面客户端同款 COSY 信封协议）。
  - `local-router qwen login` 打印登录链接，浏览器完成后自动存会话文件
    （0600）并配好 provider；`local-router qwen status|credits|models`
    查看登录状态、额度余额（钱包分日常/月度/长期池）与模型。
  - 每个请求由网关自行 RSA 包 AES 密钥 + MD5 签名 + 乱序 base64 编码，
    调用方看到的仍是标准入口协议；token 自动续期且不回写磁盘。
  - 仅支持个人公有云（gateway.qwenwork.cn）；企业版 VPC / PAT 有意不做。
- **会话与项目观测**：
  - 会话标题簿：每个会话 id 记住标题（首个用户消息第一行），Usage 页
    Sessions 子页按会话出账。
  - 项目注册表：按 agent 上报的工作目录分组（`x-project` / `metadata.cwd`），
    控制台可改名、配色、设预算、合并重复目录；合并会把 JSONL 与 SQLite
    里的历史记录一起重键。
  - 上下文拆解：每个请求记录系统提示 / 工具定义 / 附件 / 对话各占多少
    token，窗口填充率与缓存友好度评分，Usage 页 Context 子页可视化。
  - `/api/usage` 返回 `by_session` / `by_agent` / `by_project` / `by_key` /
    `requests_timeline` / `context` / `quota` 全量字段；前端类型同步对齐
    （含 `qwenwork` 协议与 `auth` 枚举、settings 新字段）。

### Fixed

- **WorkBuddy 桌面版的新版本把 token 加密存了**：客户端登录文件里的
  `accessToken` / `nickname` 变成 `{"$wbEncrypted": …}` 对象，旧解析直接报
  「not valid json」。现在能容错读取，并给出可行动的错误（提示改用
  `local-router workbuddy login`）。
- **中文厂商名会变成 id "custom"**：slug 只保留 ASCII 字母数字，中文名
  （如「七牛云」）被清空后全部落到 "custom" 并撞名；现在保留 Unicode 字母。
- **`local-router workbuddy login` 存了却读不到**：读取优先找桌面版客户端
  的文件，浏览器登录写进自己文件的会话因此被忽略；现在自己的文件优先。

- **`settings.masking` 一直是空配置**：README 声称「发往上游前遮蔽提示词里的
  密钥」，但网关从未读取该字段，实测 `sk-…` 明文直通上游。现已实现：开启后
  对系统/消息文本与工具参数做遮蔽（前缀型 key `sk-`/`ghp_`/`AKIA`/`AIza`/
  `xox`/JWT、长十六进制串、名字含 key/token/secret/password 的工具参数），
  并有单元测试与行为级冒烟守护。
- **`auto_include` 一直是死配置**：provider 的 glob 字段可保存但无消费点。
  现在「刷新模型」会把 vendor 新列出且匹配 glob 的模型自动并入 provider
  （落盘、无需重启），响应带 `auto_included` 说明新增了哪些。
- **`stays=turn` / `stays=strict` 语义未实现**：此前所有粘性模式都只是
  「把上次的目标提到最前」。现在 `turn` 在新对话（请求不含 assistant/tool
  历史）时清除粘性重新选；`strict` 只返回会话的目标（目标消失时报错，
  拒绝回退其它成员）。
- **QwenWork 额度未进额度视图**：`/v1/local-router/quotas` 与控制台
  Usage 页 Quota 面板此前只看 WorkBuddy；qwenwork 登录态的余额、钱包池与
  重置时间现已并入。
- **控制台「按模型」聚合一直是空的**：`usage.db` 的 by-model 查询里
  `ORDER BY requests` 引用了不存在的列别名（`COUNT(*)` 未命名），SQL 准备
  失败后被静默吞掉返回空列表；加 `AS requests` 后修复，并有聚合单元测试
  覆盖（totals / by_day / by_provider / by_model / recent）。
- **流式上游的整段回复丢了工具调用 id**：`ChatResponse::from_events` 重组
  tool_use 时未回填 call id，后续 tool_result 无法配对；已修复并有
  单元测试覆盖。
- **QwenWork 额度重置时间永远为空**：服务端答 `YYYY-MM-DD HH:MM:SS` 无时区
  的时间串，此前用要求带时区的 `DateTime::parse_from_str` 解析必然失败；
  改为按 UTC 读 `NaiveDateTime`。
- 控制台保存设置时会把后端新字段（`cors_origins`、`workbuddy_auto_checkin`）
  静默重置：前端 `Settings` 类型补齐这两个字段。
- **内置预设泄迭代入了一个密钥模板占位符**：`qwenwork` 预设的默认模型列表
  里混入了 `{{SECRET_…}}` 占位符（编辑工具的模板残留），展开到 provider
  后会成为一个不存在的模型名；已替换为真实模型 `qwen3-coder-plus`，
  并有预设清单完整性单元测试守护。

### Changed

- **网关与控制台合并为一个端口**：以前网关监听 3435、控制台另开 3426，
  现在是**同一个 HTTP 服务、同一个端口**（默认 3435）——页面、静态资源、
  控制台 `/api` 与模型端点（`/v1/*`、`/v1beta/*`、`/health`）都在一处，
  浏览器同源，不必再记第二个地址。
  - 路由按路径判定：网关端点优先，其余落到控制台；控制台的守卫
    （回环免鉴权、写请求校验 Origin）**只作用于控制台路径**，不会误伤
    模型端点（`tests/web.rs` 有对应用例）。
  - `--web-port` / `LOCAL_ROUTER_WEB_PORT` / `settings.web_port` 保留为
    兼容项（值被忽略）；只想提供 API 时用新的 `--no-console`
    （配置文件里是 `settings.console: false`）。
  - Docker 只暴露 3435；前端 dev 代理与文档同步更新。
- 测试从 79 个增加到 228 个：src/ 内新增 129 个 Rust 原生单元测试
  （`#[cfg(test)]`，覆盖协议 IR 与四协议往返、COSY 信封、配置、价目、预设、
  会话、项目、用量聚合与估算、SQLite 存储、URL/帧解析、仪表盘渲染、
  控制台守卫源校验），tests/ 内新增控制台 API 形状用例（对齐前端
  types.ts 的每个面板字段）。
- **WorkBuddy 登录态上游**：新增 `workbuddy` provider，复用本机 WorkBuddy 客户端
  的登录态作为上游凭据。
  - `local-router provider add workbuddy`（无需 key），
    `local-router workbuddy status|credits|models` 查看登录状态、积分与模型。
  - access token 只在内存中：`config.json`、日志、`usage.jsonl` 均不落盘。
  - token 快到期时自动用 refresh token 续期（`X-Refresh-Token` 头）。
  - 上游只接受流式请求，调用方要整段回复时网关会收流再拼好，四种入口协议
    都能用。
  - 控制台 Overview 新增「WorkBuddy session」面板：账号、剩余积分、签到状态、
    token 有效期与资源包明细；接口为 `GET /api/workbuddy`。
  - 新增环境变量 `LOCAL_ROUTER_WORKBUDDY_SESSION`（登录态文件路径）、
    `LOCAL_ROUTER_WORKBUDDY_ENDPOINT`（换端点）、`WORKBUDDY_HOME`（登录态目录）。
- **浏览器跨域**：`settings.cors_origins` 控制哪些源可以跨域调用网关。默认
  拒绝（网关是给本地工具用的）；填 `["*"]` 或具体 origin 后放行。
- 用量日志跟 `config.json` 同目录（此前写死在全局配置目录，多实例时会串）。

- **上游配额与路由洞察**（对齐同类网关的观察能力）：
  - `GET /v1/local-router/quotas`：每个上游的配额窗口（名称/已用/剩余/重置时间/
    是否被扣住），WorkBuddy 直接来自其账单接口。
  - `GET /v1/local-router/usage?period=` 与 `/v1/local-router/usage/requests?limit=`：
    周期汇总与逐请求明细的 HTTP API（此前只有控制台内页和 CLI）。
  - `GET /v1/local-router/route` 带 `X-Session-ID` 头可查该会话最近一次路由：
    计划、实际服务者、原因、时间。会话 ID 也接受 `X-Magpie-Session`。
  - Provider 新增 `hold_when_exhausted`：配额窗口空了就不再路由到它（默认关；
    WorkBuddy 实测 0 额度仍可用，故默认不挡）。

### Added

- **图片与视频**：新增 OpenAI 形状的媒体端点，图片生成/编辑、视频任务全生命周期
  （创建 / 状态 / 取文件 / 取消）。
  - `POST /v1/images/generations`、`POST /v1/images/edits`（multipart 编辑）。
  - `POST /v1/videos`、`GET|DELETE /v1/videos/{id}`、`GET /v1/videos/{id}/content`。
  - provider 新增 `media_models`（能做图/视频的模型）与 `media_paths`（厂商原生
    媒体路径）；`local-router provider media <id> <模型...>` 可配置。
  - `/v1/models` 增加 `modalities` 与 `native_endpoints` 元信息，客户端据此发现
    哪些模型能画图/拍视频。
  - 厂商把视频一次生成完（无任务状态接口）时，网关自己保管结果并提供状态与下载。

- **WorkBuddy 自动签到**：网关启动后每半小时检查一次签到活动，到点未签就
  代签（每日 +100 credits 自动到账）。`workbuddy_auto_checkin` 默认开；
  `local-router workbuddy checkin` 可手动领。

- **WorkBuddy 浏览器登录**：`local-router workbuddy login` 打印登录链接并
  自动打开浏览器，登录完成后 token 存入 local-router 自己的会话文件（0600）、
  provider 自动配置；无需安装 WorkBuddy 客户端，也不改动客户端的登录文件。
  登录协议与客户端一致（`/v2/plugin/auth/state` → 浏览器 → 轮询
  `auth/token` / `login/account`）。

- **每平台额度/开销统计**：每条用量记录新增 `cost_usd`（按厂商公开价目折算
  的美元成本）、`credits`（订阅制厂商如 WorkBuddy 的额度消耗估算）与
  `priced`（该模型是否有价格记录）。
  - CLI：`local-router usage` 新增按 provider / 按模型的 $ 与 credits 汇总，
    `--csv` 增加两列；`local-router prices` 查看价目表。
  - HTTP：`/v1/local-router/usage` 返回 `cost_usd` / `credits` / `unpriced`
    汇总与 `per_provider[]` 每平台账单；`/usage/requests` 同步。
  - 控制台 Usage 页新增「BY PLATFORM」面板。
  - 内置 29+ 模型价目（OpenAI / Anthropic / DeepSeek / Moonshot / Zhipu /
    MiniMax 公开价 + WorkBuddy credit 折算率）；`prices.json` 可覆盖或新增，
    无需重启。
  - 顺带修复：CLI 的 `usage` 读的是全局目录的 usage.jsonl（多实例时看不到
    本实例的记录），现与网关写入路径一致。

### Added

- **SQLite 用量存储**：新增 `usage.db`（跟 config 同目录，rusqlite bundled，
  WAL 模式），每条用量记录（含 cost_usd / credits）双写 SQLite + JSONL；
  聚合查询（总账/按天/按平台/按模型/最近请求）改走 SQL，数据量大也不卡。
  `LOCAL_ROUTER_DISABLE_SQLITE=1` 可退回纯 JSONL。数据库文件可直接用
  sqlite3 客户端查询。
- **控制台可视化**：Usage 页新增三张图（纯 SVG，零前端依赖）——按天
  请求/成本柱状图、每平台美元+credits 成本横条、模型占比甜甜圈；页面
  标明当前存储（SQLITE / JSONL）。

- **终端仪表盘**：`local-router dashboard` —— 与控制台同源的实时数据
  （providers / 7 天流量与开销 / 每平台条形 / 按天趋势 / 最近请求），ANSI
  绘制、2 秒刷新、`q` 退出，零 UI 依赖。
- **守护进程**：`local-router daemon start|stop|status|logs` —— 后台运行
  （网关 + 控制台同一进程），pid 文件管理，start 等端口就绪才返回，stop
  SIGTERM 优雅退出（卡死自动 SIGKILL），logs 即 `tail -f`。
- **端口与绑定全量可配**：`serve`/`daemon` 均支持 `--port` / `--web-port`
  （0 = 关闭页面）/ `--addr` / `--web-addr`（控制台与网关分开绑定）/
  `--lan`，环境变量与 config.json 同序。

### Fixed

- 流式请求的用量记录此前 token 恒为 0（绝大多数 agent 走流式，用量页看不到
  真实消耗）：现在从流事件里取用量。
- `local-router opencode` 此前会覆盖整个 `provider` 段，把用户自己配的其它
  provider 一起删掉；现在只替换 local-router 那一项。
- 绑在 `0.0.0.0` 时，写给 agent 的地址改为 `127.0.0.1`（之前写的是
  `0.0.0.0`）。
- `doctor` 不再把「登录态型」和「本地免 key 型」provider 误报为缺 key；并会
  报告 WorkBuddy 登录状态与 token 剩余时间。
- 控制台的「刷新模型」「测试 provider」现在支持登录态型 provider。
- `usage.jsonl` 会自动翻页（默认 8 MB），不再无限增长。

### Changed

- 测试从 47 个增加到 79 个：新增 WorkBuddy 会话、续期、agent 配置写入、用量
  日志与「流式上游 → 整段回复」的端到端用例。

## [0.1.0] - 2026-10-26

首个公开发布版本。

### Added

- 本地 AI 网关（Rust 单二进制）：一个进程提供 OpenAI Chat / OpenAI
  Responses / Anthropic / Gemini 四种入口协议，任意「入口 × 上游」互译
  （流式、工具调用、思考块含 signature、stop 原因、token 用量双向翻译）。
- 路由组：`order` / `rotate` / `usage` / `smart` / `weight` 五种策略，
  故障转移、会话粘性（`stays`）、嵌套组（带环检测）、单 provider 多 key。
- React + TypeScript 控制台：服务商 / 模型 / 路由 / 用量 / 设置 / caller
  key 管理；浏览器密钥只做掩码展示。
- CLI：`provider` / `group` / `models` / `usage` / `doctor`，以及
  `claude` / `codex` / `gemini` / `opencode` 一键改写各 agent 自己的配置。
- 用量记录：每请求一行 `usage.jsonl`（模型、provider、key、token、时延、
  状态），`UsageGuard` 保证客户端提前断开也落盘。
- 配置热重载：CLI / 其他进程改了 `config.json`，网关在下一个请求自动
  感知（mtime 探测），不用重启。
- Docker：多阶段构建（node 构建控制台 → rust 构建二进制 → alpine 运行时），
  非 root 运行、`/data` 持久化、自带 healthcheck，compose 一键起。
- 安全：
  - 网关所有端点要求 `Authorization: Bearer <key>`（或 `x-api-key` /
    `x-goog-api-key` / `api-key`）。
  - 控制台在回环地址免鉴权；绑到非回环地址时 `/api` 需要同一套 key。
  - 所有写请求校验 Origin，拒绝跨站驱动控制台。
  - `config.json` 以 0600 落盘；`LOCAL_ROUTER_DEFAULT_KEY` 只在内存。

[Unreleased]: https://github.com/huifer/local-router/compare/v0.1.1...HEAD
[0.1.1]: https://github.com/huifer/local-router/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/huifer/local-router/releases/tag/v0.1.0

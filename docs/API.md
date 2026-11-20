# 网关 API 参考

网关与控制台共用一个端口（默认 `3435`）。本页是端点与鉴权的参考；
调用示例与场景见 [USAGE.md § 2.5](../USAGE.md#25-调用-api)。

## 鉴权

网关推理端点接受四种鉴权头（任选其一）：

```
Authorization: Bearer <key>
x-api-key: <key>
x-goog-api-key: <key>
api-key: <key>
```

key 的取值顺序：`LOCAL_ROUTER_DEFAULT_KEY`（环境变量，**不落盘**）→
`settings.default_caller_key` → 任一 caller key。一把 key 都没有时，
网关**拒绝一切请求**。

- 回环地址上的控制台页面免鉴权（本机信任）；
- 绑到非回环地址（`--lan`、容器、反代）时，`/api` 与 `/metrics` 都需要
  同一套 key，写请求另校验 `Origin`（跨站写一律 403）；
- 跨域调用默认不允许，需在 `settings.cors_origins` 显式放行。

## 模型命名

| 写法 | 含义 |
| --- | --- |
| `provider/model` | 点名某个上游的某个模型 |
| `group/id` | 走一个路由组 |
| 组别名（`alias`） | `provider/model` 形态的组对外名，如 `local-router/auto` |
| 裸模型名（如 `deepseek-chat`） | **有且仅有一个**上游提供时直接路由；两个都提供则报错，一个都没有报 404 |

provider 的 `models` 列表既是对外白名单，也是转发给上游的模型 id；
完整字段见 [CONFIG.md](CONFIG.md)。

## 推理入口

四种入口协议与上游协议自由组合；调用方不传 `stream` 时拿整段回复，
上游只支持流式时网关收流后拼整段。

| 端点 | 协议 |
| --- | --- |
| `POST /v1/chat/completions` | OpenAI Chat（流式 / 非流式） |
| `POST /v1/responses` | OpenAI Responses |
| `POST /v1/messages` | Anthropic Messages |
| `POST /v1/messages/count_tokens` | Anthropic token 估算 |
| `POST /v1beta/models/{model}:generateContent` | Gemini |
| `POST /v1beta/models/{model}:streamGenerateContent` | Gemini 流式 |
| `GET /v1/models` | 模型目录（OpenAI list 形状，含能力元信息） |

翻译范围：系统提示、多模态消息、工具定义 / 调用 / 结果、思考块
（含 signature）、stop 原因、token 用量（缓存读写、思考 token）。
上游忽略 `stream=true` 返回 JSON 时，网关自动转成事件流。

## 媒体端点

图片与视频走厂商原生端点，网关做转发与统一入口。模型要先声明
（`local-router provider media <id> <模型...>`），声明后会出现在
`/v1/models` 并带 `modalities` / `native_endpoints` 元信息。

| 端点 | 用途 |
| --- | --- |
| `POST /v1/images/generations` | 图片生成 |
| `POST /v1/images/edits` | 图片编辑（multipart） |
| `POST /v1/videos` | 创建视频任务（异步） |
| `GET /v1/videos/{id}` | 查询任务状态 |
| `GET /v1/videos/{id}/content` | 取成品文件 |
| `DELETE /v1/videos/{id}` | 取消任务 |

厂商自己的媒体路径可用 provider 的 `media_paths` 覆盖（如 WorkBuddy
把媒体放在 `/v2` 且视频无任务状态接口，网关会自己兜住状态与下载）。
媒体用量不计入 chat token 统计，但计入用量请求数。

## 内部状态端点

| 端点 | 用途 |
| --- | --- |
| `GET /health` | 健康检查 |
| `GET /v1/local-router/status` | 运行状态 |
| `GET /v1/local-router/quotas` | 各上游额度窗口（路由视角） |
| `GET /v1/local-router/usage?period=today\|24h\|7d\|30d\|all` | 用量汇总（含 `by_provider_key` / `by_caller_key`；`total_tokens` 与缓存、推理 token 分列；`per_provider[]` / 顶层带 TTFT 与速率（`tokens_per_sec` / `output_tokens_per_sec`）；`per_key[]` 按供应商 × 上游 key 拆分；`per_credential[]` 列出每个配置的 key / 账号，含消耗、成功率、费用、TTFT、占比与最近使用，空闲凭据也在内。口径见 [BILLING.md](BILLING.md)） |
| `GET /v1/local-router/usage/requests?limit=N` | 逐请求明细（同样带 token 分列） |
| `GET /v1/local-router/route` | 这次会路由到哪（带 `X-Session-ID` 可看粘性） |

## 控制面（`/api/*`）

控制台页面与 CLI 共用这组 HTTP API，全部在线生效：

| 端点 | 用途 |
| --- | --- |
| `GET/PUT /api/config` | 完整配置快照（`?include_keys=true` 才带明文）；写入带 `revision` 乐观并发，过期写 409 |
| `GET/POST/PATCH/DELETE /api/providers…` | 上游 CRUD；`PATCH /api/providers/{id}/keys/{key_id}` 可单独设置一把 key 的 `max_concurrency` / `rpm` / `tpm`（缺省字段保持不变；并发 `null` 继承 provider、`0` 明确不限，RPM/TPM 的 `null` 或 `0` 清除）；`POST /api/providers/{id}/test` 直接测试对话；`POST /api/providers/{id}/refresh` 拉厂商模型目录 |
| `GET/POST/PATCH/DELETE /api/groups…` | 路由组 CRUD |
| `GET /api/models` · caller-keys · settings | 模型目录 / 调用方 key / 全局设置 |
| `GET /api/cooldowns` | 当前 429 冷却状态 |
| `GET /api/rate-limits` | 限流配置与窗口用量 |
| `GET /api/schedules` | 使用时段的实时状态：每个配了 `schedule` 的 provider，各窗口是否开放、距下次开放秒数 |
| `GET /api/usage?period=…` | 账单与明细；`requests_timeline[]` / `by_day[]` / 各维度均含完整 token 分列、TTFT 与 token/s 速率；`by_key_speed[]` 按供应商 × 上游 key 给出量与速率；`credentials[]` 按供应商 × API key / 账号给出完整账（token 分列、费用、成功率、TTFT p50/p95、`tok/s`、占该供应商比例、最近使用），并挂上厂商额度窗口 `quota` 与本地每日 token 额度 `budget`；空闲凭据也有行，所以每个供应商都有账可查。支持 `?from=<RFC3339>&to=<RFC3339>` 任意区间（见 [BILLING.md](BILLING.md)） |
| `GET /api/usage/export?format=csv` | 用量记录 CSV 导出（含 `ttft_ms`、成本、缓存分列），可用 `period` / `from` / `to` 过滤；不含 prompt |
| `GET /api/traces` · `/api/traces/{id}` · `/api/traces/sessions…` · `/api/traces/export` | 链路查询与导出（见 [TRACING.md](TRACING.md)） |
| `GET /metrics` | Prometheus 文本指标（实时状态；长期账本仍是 `usage.db`，见 [BILLING.md](BILLING.md)）。含 `local_router_ttft_seconds` 首 token 延迟直方图（`api` + `provider` label，仅流式样本）、`local_router_cost_micro_usd_total` 成本计数（微美元），以及网关自身资源 gauge：`local_router_process_cpu_percent`（单核百分比）/ `local_router_process_resident_bytes`（RSS）/ `local_router_process_threads` / `local_router_requests_per_minute` |
| `GET /api/system` | 网关进程自身的实时状态：CPU、RSS、线程、in-flight、累计请求/失败，以及 1m / 5m / 15m 滚动窗口的请求速率、延迟 p50/p95 与首 token p50（只统计成功应答） |
| `GET /api/system/series?minutes=60` | 进程采样时间序列（来自 `usage.db` 的 `sys_samples`，重启不清零；10s 采样、按区间聚合到约 180 个点，`minutes` 上限 1440） |

**PATCH `/api/providers/{id}` 新增字段**：`timeout_secs` / `connect_timeout_secs` /
`first_byte_timeout_secs`（秒，`null` 或 `0` 清除）、`model_map`
（`{"对外名":"上游真实id"}`，`null` 清空）。**PATCH `/api/providers/{id}/keys/{key_id}`**
支持 `max_concurrency` / `rpm` / `tpm`；字段缺省时保持原值。并发 `null` 表示
继承 provider 上限、`0` 表示这把 key 明确不限；RPM/TPM 的 `null` 或 `0` 清除，
因此只改 RPM 不会误清并发或 TPM。`POST /api/caller-keys`
支持 `models`（白名单）与 `expires_at`（RFC 3339，非法日期 400）。
`POST/PATCH /api/groups` 支持 `scenarios` 场景路由对象。

**429 响应**：调用方本地限流被拒时带 `Retry-After`（秒）与
`x-ratelimit-scope`；厂商返回 `Retry-After` 时冷却时长按该值执行。

## 相关文档

- 调用示例与 agent 接入：[USAGE.md](../USAGE.md)
- 配置字段：[CONFIG.md](CONFIG.md)
- 链路模型：[TRACING.md](TRACING.md) · 账单口径：[BILLING.md](BILLING.md)

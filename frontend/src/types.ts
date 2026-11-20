export type Protocol = "openai_chat" | "openai_responses" | "anthropic" | "gemini" | "qwenwork";

export interface Settings {
  gateway_port: number;
  web_port: number;
  lan: boolean;
  gateway_addr: string;
  web_addr: string;
  default_caller_key: string;
  send_agent_user_agent: boolean;
  masking: boolean;
  record_usage: boolean;
  /** Write the trace ids into the request body, for vendors that keep it. */
  trace_metadata: boolean;
  locale: string;
  /** Origins a browser may call the gateway from. Empty means none. */
  cors_origins: string[];
  /** Claim the WorkBuddy account's daily check-in automatically. */
  workbuddy_auto_checkin: boolean;
  /** Days of usage/trace records to keep; unset = keep forever. */
  retention_days?: number | null;
  /** Webhook for state alerts (budget / cooldown); never request logs. */
  alert_webhook?: string | null;
  /** OTLP collector settings, when the optional feature is built in. */
  otlp?: { endpoint: string; service_name: string } | null;
}

export interface Status {
  version: string;
  providers: number;
  groups: number;
  models: number;
  settings: Settings;
}

export interface ProviderKey {
  id: string;
  key: string;
  enabled: boolean;
  label?: string;
  max_concurrency?: number | null;
  /** 这把 key 自己的本地限流：每分钟请求数；空为不限。 */
  rpm?: number | null;
  /** 这把 key 自己的本地限流：每分钟 token 数；空为不限。 */
  tpm?: number | null;
}

export interface ProviderAccount {
  name: string;
  nickname?: string;
  uid?: string;
  type?: string;
  email?: string;
  active?: boolean;
  expires_at?: number | null;
}

export interface Provider {
  id: string;
  name: string;
  kind: string;
  enabled: boolean;
  protocol: Protocol;
  base_url?: string;
  anthropic_base_url?: string;
  responses_base_url?: string;
  gemini_base_url?: string;
  keys: ProviderKey[];
  models: string[];
  auto_include: string[];
  catalog?: string;
  group_only: boolean;
  /** 每个请求都带的静态头；{version}/{platform}/{arch} 会展开。 */
  headers?: Record<string, string>;
  user_agent?: string;
  /** 把调用方发来的同名头原样转发给上游。 */
  forward_headers?: string[];
  /** 发送前删除的头。 */
  remove_headers?: string[];
  /** 上游头的发送顺序（提示性的）。 */
  header_order?: string[];
  /** Where the credential comes from; a local app's login session. */
  auth?: "workbuddy" | "qwenwork" | "trae_cn";
  chat_path?: string;
  /** The upstream only answers streaming requests. */
  stream_only?: boolean;
  /** The upstream is held back while its quota window is empty. */
  hold_when_exhausted?: boolean;
  /** Provider-level in-flight request limit; API keys can override it. */
  max_concurrency?: number | null;
  /** 本地限流：每分钟最多请求数；空为不限。 */
  rpm?: number | null;
  /** 本地限流：每分钟最多 token 数；空为不限。 */
  tpm?: number | null;
  /** 每日 token 额度（UTC 零点翻日）；空为不限。 */
  daily_tokens?: number | null;
  /** 上游总超时 / 连接超时 / 流式首字节超时（秒）；空为内置默认。 */
  timeout_secs?: number | null;
  connect_timeout_secs?: number | null;
  first_byte_timeout_secs?: number | null;
  /** {"对外名": "上游真实 id"}，只对发送时的 model 生效。 */
  model_map?: Record<string, string>;
  /** 使用时段：每日时间窗口（如 22:00-08:00，跨午夜）；空为全天可用。 */
  schedule?: ScheduleWindow[];
  /** The models this provider offers for image and video work. */
  media_models?: string[];
  /** For a session-backed provider: who is signed in. */
  account?: ProviderAccount;
}

export type Routing = "smart" | "order" | "rotate" | "usage" | "weight";
export type Stays = "auto" | "session" | "turn" | "off" | "strict";

/** 供应商的一个每日使用时段窗口。 */
export interface ScheduleWindow {
  /** 开始时间 HH:MM（按 tz 的墙钟）。 */
  start: string;
  /** 结束时间 HH:MM；早于开始表示跨午夜，相等表示全天。 */
  end: string;
  /** IANA 时区名；缺省为本机时区。 */
  tz?: string | null;
  /** 限制的模型（精确 id 或 * glob）；空为全部模型。 */
  models: string[];
}

/** GET /api/schedules 的一行：某供应商的窗口与实时状态。 */
export interface ScheduleRow {
  provider: string;
  windows: (ScheduleWindow & { open: boolean; seconds_until_open?: number })[];
  active: boolean;
}

export interface Group {
  id: string;
  name: string;
  models: string[];
  routing: Routing;
  stays: Stays;
  listed: boolean;
  /** 对外别名（provider/model 形态，如 local-router/auto）。 */
  alias?: string;
  note?: string;
  /** 场景路由：按请求特征改用其他组/模型。 */
  scenarios?: {
    background?: string | null;
    think?: string | null;
    long_context?: string | null;
    long_context_tokens?: number | null;
  };
}

export interface ModelItem {
  id: string;
  provider: string;
  provider_name: string;
  model: string;
  enabled: boolean;
  group?: boolean;
}

export interface Preset {
  id: string;
  name: string;
  protocol: Protocol;
  base_url?: string;
  catalog?: string;
  default_models: string[];
  key_hint?: string;
  docs?: string;
  /** The vendor supports a browser sign-in (OAuth), so no key is needed. */
  oauth?: boolean;
  /**
   * The vendor keeps its own browser session instead of a key:
   * `workbuddy` | `qwenwork`.
   */
  session_login?: "workbuddy" | "qwenwork";
}

export interface PresetGroup {
  group: string;
  presets: Preset[];
}

export interface UsageTotals {
  requests: number;
  failed: number;
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
  cache_write_tokens: number;
  reasoning_tokens: number;
  cost_usd: number;
  credits: number;
  unpriced: number;
  /** Streaming replies with a measured first token — the TTFT denominator. */
  ttft_samples: number;
  /** Mean TTFT in ms (0 when no samples). */
  ttft_avg_ms: number;
  ttft_p50_ms?: number | null;
  ttft_p95_ms?: number | null;
  /** Total tokens per second of request time. */
  tokens_per_sec: number;
  /** Output tokens per second of generation time (streaming samples only). */
  output_tokens_per_sec: number;
}

export interface KeySpeedRow {
  provider: string;
  key_id: string;
  key_label?: string;
  requests: number;
  failed: number;
  total_tokens: number;
  tokens_per_sec: number;
  output_tokens_per_sec: number;
  ttft_samples: number;
  ttft_avg_ms: number;
}

/** One upstream API key or session account, with its consumption and quota. */
export interface CredentialRow {
  provider: string;
  credential: string;
  label: string;
  /** `"key"` (stored API key) or `"account"` (browser-login session). */
  kind: string;
  enabled: boolean;
  /** Was there traffic in the selected period? */
  seen: boolean;
  requests: number;
  failed: number;
  success_rate: number;
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
  cache_write_tokens: number;
  reasoning_tokens: number;
  total_tokens: number;
  cost_usd: number;
  credits: number;
  ttft_samples: number;
  ttft_avg_ms: number;
  ttft_p50_ms?: number | null;
  ttft_p95_ms?: number | null;
  tokens_per_sec: number;
  output_tokens_per_sec: number;
  last_seen?: string | null;
  share_of_provider: number;
  provider_name?: string;
  provider_enabled?: boolean;
  /** Provider-level daily token budget, when configured. */
  budget?: {
    limit: number;
    used: number;
    remaining: number;
    used_pct: number;
    exhausted: boolean;
  } | null;
  /** Vendor quota window, when this account reports one. */
  quota?: {
    used: number;
    remaining: number;
    capacity: number;
    unit: string;
    display: string;
    window: string;
    windows: number;
    resets_at?: string | null;
    error?: string | null;
  } | null;
}

export interface UsageRecord {
  time: string;
  model: string;
  provider: string;
  key_id?: string;
  key_label?: string;
  caller_key_id?: string;
  caller_key_label?: string;
  group?: string;
  protocol: string;
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
  cache_write_tokens: number;
  reasoning_tokens: number;
  latency_ms: number;
  status: number;
  ok: boolean;
  /** The attempt was never made: the provider was skipped. */
  skipped?: boolean;
  error?: string;
  agent?: string;
  session_id?: string;
  project?: string;
  cost_usd?: number | null;
  credits?: number | null;
  priced?: boolean;
}

export type UsageStorage = "sqlite" | "jsonl";

export interface SessionRow {
  id: string;
  title: string;
  requests: number;
  input_tokens: number;
  output_tokens: number;
  cost_usd: number;
  credits: number;
  failed: number;
  last_seen: string;
}

export interface ProjectRow {
  id: string;
  name: string;
  color: string;
  created_at: string;
  budget_tokens?: number | null;
  budget_cost?: number | null;
  requests: number;
  failed: number;
  input_tokens: number;
  output_tokens: number;
  cost_usd: number;
  credits: number;
  last_seen: string;
}

export interface TimelinePoint {
  hour: string;
  requests: number;
  /** Token volume in this hour; `total_tokens` is the billable sum
   * (input + output + cache read + cache write). Reasoning tokens are a
   * break-out of output and are not added again. */
  input_tokens?: number;
  output_tokens?: number;
  cache_read_tokens?: number;
  cache_write_tokens?: number;
  reasoning_tokens?: number;
  total_tokens?: number;
}

export interface ContextProviderRow {
  provider: string;
  requests: number;
  avg_fill: number;
  system_tokens: number;
  tool_tokens: number;
  file_tokens: number;
  conversation_tokens: number;
  cache_read_tokens: number;
}

export interface QuotaWindow {
  name: string;
  used: number;
  remaining: number;
  resets_at: string | null;
  display: string;
  unit: string;
  unlimited: boolean;
  holds_why?: string | null;
}

export interface QuotaAccount {
  provider: string;
  name: string;
  /** The pool slot this row is about, when the provider keeps a pool. */
  account?: string;
  kind: string;
  user?: string;
  windows: QuotaWindow[];
  unlimited: boolean;
  error?: string;
  read_at?: string;
}

export interface UsageData {
  storage?: UsageStorage;
  currency?: string;
  totals: UsageTotals;
  by_model: [string, UsageTotals][];
  by_provider_costs: Record<string, UsageTotals>;
  by_provider: [string, UsageTotals][];
  by_day: [string, UsageTotals][];
  by_agent: [string, UsageTotals][];
  by_key: [string, UsageTotals][];
  by_provider_key: [string, UsageTotals][];
  by_key_speed?: KeySpeedRow[];
  /** Every configured key/account, including idle ones. */
  credentials?: CredentialRow[];
  by_caller_key: [string, UsageTotals][];
  by_project: [string, UsageTotals][];
  by_session: SessionRow[];
  requests_timeline: TimelinePoint[];
  context: {
    by_provider: ContextProviderRow[];
    totals: { system_tokens: number; tool_tokens: number; file_tokens: number; conversation_tokens: number };
    captured: boolean;
  };
  quota: QuotaAccount[];
  recent: UsageRecord[];
}

export interface CallerKey {
  id: string;
  name: string;
  key: string;
  enabled: boolean;
  daily_tokens?: number;
  monthly_cost?: number;
  /** 模型白名单（精确 id 或尾通配符）；空为不限。 */
  models?: string[];
  /** RFC 3339 过期时间；空为永不过期。 */
  expires_at?: string | null;
}

export interface WorkBuddyCredits {
  remaining: number;
  capacity: number;
  packages: {
    package_name: string;
    capacity: number;
    used: number;
    remaining: number;
    unit: string;
    expires_at: number | null;
  }[];
  checkin: {
    checked_in_today: boolean;
    streak_days: number;
    daily_credit: number;
    today_credit: number;
  } | null;
}

export interface AccountView {
  provider: string;
  vendor: string;
  kind: string;
  signed_in?: boolean;
  account?: { nickname?: string; uid?: string; type?: string; email?: string };
  token_expires_at?: number | null;
  plan?: string;
  balance?: string;
  resets_at?: string | null;
  pools?: { name: string; balance: number }[];
  credits?: WorkBuddyCredits;
  error?: string;
}

export interface WorkBuddyStatus {
  signed_in: boolean;
  account: { uid: string; nickname: string; type: string } | null;
  /** The pool slot of the account in use (the one the buttons act on). */
  account_name?: string;
  token_expires_at: number | null;
  credits: WorkBuddyCredits | null;
  note: string | null;
}

/** QwenWork's plan balance and wallet pools, as the dashboard reads it. */
export interface QwenAccountQuota {
  plan: string;
  balance: string;
  resets_at?: string | null;
  pools: { name: string; balance: number }[];
  display: string;
  empty: boolean;
}

/** The live quota of one saved account, keyed by provider kind. */
export interface ProviderAccountQuota {
  kind: "workbuddy" | "qwenwork" | "trae-cn";
  credits?: WorkBuddyCredits;
  quota?: QwenAccountQuota;
}

/** One trace: a task, and the vendor calls it made. */
export interface TraceSummary {
  trace_id: string;
  sessions: string[];
  agents: string[];
  projects: string[];
  models: string[];
  providers: string[];
  requests: number;
  upstream_calls: number;
  failed: number;
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
  cost_usd: number;
  credits: number;
  latency_ms: number;
  duration_ms: number;
  started_at: string;
  ended_at: string;
  ok: boolean;
}

/** One node of the trace tree. */
export interface TraceSpan {
  trace_id: string;
  span_id: string;
  parent_span_id?: string;
  kind: "session" | "request" | "upstream";
  name: string;
  session_id?: string;
  task_id?: string;
  agent?: string;
  project?: string;
  caller_key_id?: string;
  model: string;
  provider?: string;
  provider_key_id?: string;
  protocol?: string;
  attempt?: number;
  requests: number;
  status: number;
  ok: boolean;
  /** The attempt was never made: the provider was skipped. */
  skipped?: boolean;
  error?: string;
  latency_ms: number;
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
  cache_write_tokens: number;
  reasoning_tokens: number;
  cost_usd?: number;
  credits?: number;
  started_at: string;
  ended_at?: string;
  upstream_request_id?: string;
  messages: number;
  preview?: string;
}

/** A span and the spans under it. */
export interface TraceNode {
  span: TraceSpan;
  children: TraceNode[];
}

export interface TracesData {
  traces: TraceSummary[];
  spans: number;
  cutoff: string;
}

/** One session, with the whole chain of requests and vendor calls. */
export interface SessionSummary {
  session_id: string;
  title?: string;
  traces: string[];
  agents: string[];
  projects: string[];
  models: string[];
  providers: string[];
  requests: number;
  upstream_calls: number;
  failed: number;
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
  cost_usd: number;
  credits: number;
  latency_ms: number;
  duration_ms: number;
  started_at: string;
  ended_at: string;
  ok: boolean;
}

export interface TraceSessionsData {
  sessions: SessionSummary[];
  spans: number;
}

export interface TraceSessionDetail {
  session_id: string;
  title?: string;
  spans: TraceSpan[];
  tree: TraceNode | null;
  summary: SessionSummary[];
}

export interface TraceDetail {
  trace_id: string;
  spans: TraceSpan[];
  tree: TraceNode[];
  summary: TraceSummary[];
}

// ---- system vitals -------------------------------------------------------

/** The gateway's own CPU / memory / answer-rate picture, right now. */
export interface SystemSummary {
  label: string;
  seconds: number;
  requests: number;
  errors: number;
  rps: number;
  latency_p50_ms: number | null;
  latency_p95_ms: number | null;
  latency_avg_ms: number | null;
  ttft_p50_ms: number | null;
}

export interface SystemSnapshot {
  now: number;
  started: string;
  uptime_secs: number;
  interval_secs: number;
  sampling: boolean;
  cores: number;
  cpu_pct: number;
  rss_bytes: number;
  threads: number;
  in_flight: number;
  total_requests: number;
  total_errors: number;
  windows: SystemSummary[];
}

/** One bucket of the vitals series, ready for a chart. */
export interface SystemPoint {
  t: number;
  cpu_pct: number;
  rss_bytes: number;
  threads: number;
  in_flight: number;
  requests: number;
  errors: number;
  rps: number;
  latency_p50_ms: number | null;
  latency_p95_ms: number | null;
  ttft_p50_ms: number | null;
}

export interface SystemSeries {
  minutes: number;
  bucket_secs: number;
  interval_secs: number;
  sampling: boolean;
  points: SystemPoint[];
}

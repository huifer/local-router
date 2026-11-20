//! Talking to the vendors.

use std::collections::BTreeMap;
use std::pin::Pin;
use std::time::Duration;

use futures_util::StreamExt;
use serde_json::Value;

use crate::config::Provider;
use crate::protocol::ir::{Protocol, StreamEvent};

/// The bytes of a vendor's reply, as they arrive.
pub type ByteStream =
    Pin<Box<dyn futures_util::Stream<Item = reqwest::Result<bytes::Bytes>> + Send>>;

/// Reads a vendor's stream into the canonical event vocabulary.
pub trait StreamCollector: Send {
    /// Take one chunk of the vendor's stream and produce canonical events.
    fn push(&mut self, chunk: &Value, out: &mut Vec<StreamEvent>);
    /// Close the stream: flush whatever is left.
    fn finish(&mut self, out: &mut Vec<StreamEvent>);
}

/// The version local-router reports to vendors.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The total time one upstream call may take, when the provider does not
/// say otherwise.
pub const DEFAULT_TIMEOUT_SECS: u64 = 600;

/// The TCP connection timeout, when the provider does not say otherwise.
pub const DEFAULT_CONNECT_TIMEOUT_SECS: u64 = 20;

/// The URL a request goes to.
pub fn url_for(base: &str, protocol: Protocol, model: Option<&str>, stream: bool) -> String {
    let base = base.trim_end_matches('/');
    match protocol {
        Protocol::OpenAiChat => {
            if base.ends_with("/v1") {
                format!("{base}/chat/completions")
            } else {
                format!("{base}/v1/chat/completions")
            }
        }
        Protocol::OpenAiResponses => {
            if base.ends_with("/v1") {
                format!("{base}/responses")
            } else {
                format!("{base}/v1/responses")
            }
        }
        Protocol::Anthropic => {
            if base.ends_with("/v1") {
                format!("{base}/messages")
            } else {
                format!("{base}/v1/messages")
            }
        }
        Protocol::QwenWork => {
            // Never used: the QwenWork module builds its own URL.
            let m = model.unwrap_or("flash");
            format!("{base}/qwenwork/{m}")
        }
        Protocol::Gemini => {
            let m = model.unwrap_or("gemini-2.5-flash");
            let action = if stream {
                "streamGenerateContent"
            } else {
                "generateContent"
            };
            if base.ends_with("/v1beta") || base.ends_with("/v1") {
                format!("{base}/models/{m}:{action}")
            } else {
                format!("{base}/v1beta/models/{m}:{action}")
            }
        }
    }
}

/// Build the path of an OpenAI-style auxiliary endpoint under a provider
/// base URL.
///
/// Providers normally configure either `https://host/v1` or `https://host`;
/// both forms should reach `/v1/images/...` and `/v1/videos/...`.
pub fn auxiliary_path(base: &str, path: &str) -> String {
    let base = base.trim_end_matches('/');
    let path = format!("/{}", path.trim_start_matches('/'));
    if base.ends_with("/v1") {
        path
    } else {
        format!("/v1{path}")
    }
}

/// The URL that lists a vendor's models.
pub fn models_url(base: &str) -> String {
    let base = base.trim_end_matches('/');
    if base.ends_with("/v1") {
        format!("{base}/models")
    } else {
        format!("{base}/v1/models")
    }
}

/// One vendor, one key, one model: everything needed to make a call.
#[derive(Clone, Debug)]
pub struct Target {
    pub provider_id: String,
    pub provider_name: String,
    pub key_id: String,
    pub key_label: Option<String>,
    /// Maximum in-flight requests for this target. None means unlimited.
    pub max_concurrency: Option<usize>,
    /// Per-credential request limit (requests per minute).
    pub rpm: Option<u64>,
    /// Per-credential token limit (tokens per minute).
    pub tpm: Option<u64>,
    pub secret: String,
    /// The model id the vendor knows.
    pub model: String,
    /// The protocol the vendor speaks.
    pub protocol: Protocol,
    /// The full model id the caller asked for, e.g. `group/x` or `provider/model`.
    pub asked: String,
}

/// A prepared HTTP client for a provider. The timeouts come from the
/// provider: a hung vendor must not hold an agent for the default ten
/// minutes, and a slow-but-working one must not be cut short.
pub fn build_client(provider: &Provider) -> anyhow::Result<reqwest::Client> {
    let total = provider.timeout_secs.unwrap_or(DEFAULT_TIMEOUT_SECS);
    let connect = provider
        .connect_timeout_secs
        .unwrap_or(DEFAULT_CONNECT_TIMEOUT_SECS);
    let mut builder = reqwest::Client::builder()
        .user_agent(format!("local-router/{VERSION}"))
        .timeout(Duration::from_secs(total))
        .connect_timeout(Duration::from_secs(connect));
    if let Some(proxy) = &provider.proxy {
        if !proxy.trim().is_empty() {
            let p = if proxy.starts_with("http") {
                proxy.clone()
            } else {
                format!("http://{proxy}")
            };
            let proxy = reqwest::Proxy::all(&p)?;
            builder = builder.proxy(proxy);
        }
    }
    Ok(builder.build()?)
}

/// The headers a request to a vendor carries.
pub fn auth_headers(
    protocol: Protocol,
    provider: &Provider,
    key: &str,
    agent_user_agent: Option<&str>,
    caller_headers: Option<&reqwest::header::HeaderMap>,
    trace: Option<&TraceHeaders>,
) -> BTreeMap<String, String> {
    let mut headers = BTreeMap::new();
    match protocol {
        Protocol::Anthropic => {
            headers.insert("x-api-key".to_string(), key.to_string());
            headers.insert("anthropic-version".to_string(), "2023-06-01".to_string());
        }
        Protocol::Gemini => {
            headers.insert("x-goog-api-key".to_string(), key.to_string());
        }
        Protocol::OpenAiChat | Protocol::OpenAiResponses => {
            headers.insert("authorization".to_string(), format!("Bearer {key}"));
        }
        Protocol::QwenWork => {
            // Never used: the QwenWork module signs its own headers.
            headers.insert("authorization".to_string(), format!("Bearer {key}"));
        }
    }
    for (name, value) in &provider.headers {
        // Static values may carry {version} / {platform} / {arch} — the way
        // codex-proxy's user_agent_template does.
        headers.insert(name.to_lowercase(), expand_template(value));
    }
    let ua = provider
        .user_agent
        .as_deref()
        .map(expand_template)
        .filter(|v| !v.is_empty())
        .or_else(|| agent_user_agent.map(|s| s.to_string()));
    match ua {
        Some(ua) if ua == "local-router" => {}
        Some(ua) => {
            headers.insert("user-agent".to_string(), ua);
        }
        None => {}
    }
    // The trace travels with the request: the vendor (or the relay in front
    // of it) can put the id in its own log, and the call can be found back
    // here afterwards.
    if let Some(trace) = trace {
        headers.extend(trace.to_headers());
    }
    apply_header_rules(&mut headers, provider, caller_headers);
    headers
}

/// The trace identifiers that travel with an upstream request.
#[derive(Debug, Clone, Default)]
pub struct TraceHeaders {
    /// The trace the request belongs to.
    pub trace_id: String,
    /// The request's own span id.
    pub span_id: String,
    /// The caller's session, when it sent one.
    pub session_id: Option<String>,
    /// The caller's own id for this request.
    pub request_id: Option<String>,
    /// The caller's own name for the step.
    pub task_id: Option<String>,
}

impl TraceHeaders {
    /// The headers a vendor receives.
    pub fn to_headers(&self) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        if !self.trace_id.is_empty() {
            out.insert(
                crate::trace::TRACE_HEADER.to_string(),
                self.trace_id.clone(),
            );
        }
        if !self.span_id.is_empty() {
            out.insert(crate::trace::SPAN_HEADER.to_string(), self.span_id.clone());
        }
        if let Some(session) = &self.session_id {
            out.insert(crate::trace::SESSION_HEADER.to_string(), session.clone());
        }
        if let Some(request) = &self.request_id {
            out.insert(crate::trace::REQUEST_HEADER.to_string(), request.clone());
        }
        if let Some(task) = &self.task_id {
            out.insert(crate::trace::TASK_HEADER.to_string(), task.clone());
        }
        out
    }
}

/// Expand `{version}` / `{platform}` / `{arch}` placeholders in a header
/// value, the way codex-proxy's `user_agent_template` does. Unknown
/// placeholders are left alone, so a header carrying JSON braces survives.
pub fn expand_template(value: &str) -> String {
    value
        .replace("{version}", env!("CARGO_PKG_VERSION"))
        .replace("{platform}", std::env::consts::OS)
        .replace("{arch}", std::env::consts::ARCH)
}

/// Apply the provider's header rules, in codex-proxy's order:
///
/// 1. `forward_headers` — copy the named headers from the caller's request
///    verbatim, when the caller sent them (Console Go refuses requests
///    without the client's own `x-opencode-session`; relays that log want
///    the caller's `x-request-id`).
/// 2. `remove_headers` — drop named headers last, so a rule here wins over
///    the auth header and anything injected above.
///
/// `header_order` is applied last, by `ordered_headers`, at send time.
fn apply_header_rules(
    headers: &mut BTreeMap<String, String>,
    provider: &Provider,
    agent_headers: Option<&reqwest::header::HeaderMap>,
) {
    if let Some(incoming) = agent_headers {
        for name in &provider.forward_headers {
            let name = name.to_lowercase();
            if let Some(value) = incoming
                .get(&name)
                .and_then(|v| v.to_str().ok())
                .filter(|v| !v.trim().is_empty())
            {
                headers.insert(name, value.to_string());
            }
        }
    }
    for name in &provider.remove_headers {
        headers.remove(&name.to_lowercase());
    }
}

/// Send-time shape of the header map: the provider's `header_order` when it
/// lists any, else the natural order. Ordering is a hint to picky relays;
/// HTTP itself does not care.
pub fn ordered_headers(
    mut headers: BTreeMap<String, String>,
    order: &[String],
) -> Vec<(String, String)> {
    if order.is_empty() {
        return headers.into_iter().collect();
    }
    let mut out: Vec<(String, String)> = Vec::with_capacity(headers.len());
    for name in order {
        let name = name.to_lowercase();
        if let Some(value) = headers.remove(&name) {
            out.push((name, value));
        }
    }
    out.extend(headers);
    out
}

/// The headers for a provider that authenticates with a local app's
/// session rather than a stored key.
pub fn session_headers(
    protocol: Protocol,
    provider: &Provider,
    session: &crate::workbuddy::Session,
    trace: Option<&TraceHeaders>,
) -> BTreeMap<String, String> {
    let mut headers = session.auth_headers();
    // A session provider speaks OpenAI's Chat shape, so the bearer token
    // goes in the same header it would for a stored key.
    headers.remove("x-api-key");
    headers.remove("x-goog-api-key");
    if protocol == Protocol::Anthropic {
        headers.remove("authorization");
        headers.insert("x-api-key".to_string(), session.access_token.clone());
    }
    for (name, value) in &provider.headers {
        headers.insert(name.to_lowercase(), value.clone());
    }
    if let Some(trace) = trace {
        headers.extend(trace.to_headers());
    }
    apply_header_rules(&mut headers, provider, None);
    headers
}

/// A vendor's reply, either whole or streamed.
pub enum UpstreamReply {
    Whole {
        status: u16,
        body: Value,
        /// The vendor's own `Retry-After`, in seconds, when it sent one.
        retry_after: Option<u64>,
    },
    Stream {
        status: u16,
        bytes: ByteStream,
        retry_after: Option<u64>,
    },
}

impl UpstreamReply {
    pub fn retry_after(&self) -> Option<u64> {
        match self {
            UpstreamReply::Whole { retry_after, .. }
            | UpstreamReply::Stream { retry_after, .. } => *retry_after,
        }
    }
}

/// Read a vendor's pacing hint from its response headers.
///
/// The standard `Retry-After` carries delta seconds or an HTTP date. Many
/// vendors instead send `x-ratelimit-reset` / `ratelimit-reset`, which is an
/// absolute epoch timestamp (seconds or milliseconds) or a delta in seconds.
/// All of them mean the same thing: do not ask this upstream again until then.
pub fn retry_after_from_headers(
    headers: &reqwest::header::HeaderMap,
    now: chrono::DateTime<chrono::Utc>,
) -> Option<u64> {
    if let Some(raw) = headers.get("retry-after").and_then(|v| v.to_str().ok()) {
        let raw = raw.trim();
        if let Ok(secs) = raw.parse::<u64>() {
            return Some(secs);
        }
        if let Some(secs) = wait_from_date(raw, now) {
            return Some(secs);
        }
    }
    for name in ["x-ratelimit-reset", "ratelimit-reset", "x-rate-limit-reset"] {
        let Some(raw) = headers.get(name).and_then(|v| v.to_str().ok()) else {
            continue;
        };
        let raw = raw.trim();
        if let Ok(n) = raw.parse::<f64>() {
            return Some(wait_from_number(n, now));
        }
        if let Some(secs) = wait_from_date(raw, now) {
            return Some(secs);
        }
    }
    None
}

/// A number is either an absolute epoch (seconds or milliseconds) or a
/// relative wait in seconds. Small values are always relative, so a vendor
/// saying "wait 30" is not mistaken for 1970.
fn wait_from_number(n: f64, now: chrono::DateTime<chrono::Utc>) -> u64 {
    if n > 1_000_000_000.0 {
        let at = if n > 1e12 { n / 1000.0 } else { n };
        (at - now.timestamp() as f64).max(0.0) as u64
    } else {
        n.max(0.0) as u64
    }
}

/// Seconds from `now` until an RFC 2822 / RFC 3339 / `YYYY-MM-DD HH:MM:SS`
/// timestamp. Dates without a zone are read as UTC.
fn wait_from_date(raw: &str, now: chrono::DateTime<chrono::Utc>) -> Option<u64> {
    let date = chrono::DateTime::parse_from_rfc2822(raw)
        .or_else(|_| chrono::DateTime::parse_from_rfc3339(raw))
        .map(|d| d.with_timezone(&chrono::Utc))
        .or_else(|_| {
            chrono::NaiveDateTime::parse_from_str(raw, "%Y-%m-%d %H:%M:%S").map(|d| d.and_utc())
        })
        .ok()?;
    Some((date - now).num_seconds().max(0) as u64)
}

/// Vendors that send no pacing header often put the wait — or an absolute
/// reset time — in the error JSON instead. WorkBuddy, for one, answers
/// `{"msg": ..., "retry_policy": {...}}`. Walk the shallow JSON tree for a
/// known key and turn its value into seconds from now.
///
/// Only called for non-2xx whole replies, so a successful body's `created`
/// timestamps can never be mistaken for a reset time.
pub fn retry_after_from_body(body: &Value, now: chrono::DateTime<chrono::Utc>) -> Option<u64> {
    fn is_wait_key(key: &str) -> bool {
        let k = key.to_ascii_lowercase().replace(['_', '-'], "");
        [
            "retryafter",
            "retryafterseconds",
            "retryafterms",
            "retryat",
            "retrytime",
            "resetat",
            "resettime",
            "resetin",
            "nextretrytime",
            "nextavailabletime",
            "availableat",
            "limitreset",
            "limitresettime",
            "waitseconds",
            "cooluntil",
        ]
        .contains(&k.as_str())
    }

    fn wait_value(value: &Value, now: chrono::DateTime<chrono::Utc>) -> Option<u64> {
        match value {
            Value::Number(n) => n.as_f64().map(|n| wait_from_number(n, now)),
            Value::String(s) => {
                let s = s.trim();
                if let Ok(n) = s.parse::<f64>() {
                    Some(wait_from_number(n, now))
                } else {
                    wait_from_date(s, now)
                }
            }
            _ => None,
        }
    }

    fn walk(value: &Value, now: chrono::DateTime<chrono::Utc>, depth: u8) -> Option<u64> {
        if depth > 5 {
            return None;
        }
        match value {
            Value::Object(map) => {
                for (key, child) in map {
                    if is_wait_key(key) {
                        if let Some(secs) = wait_value(child, now) {
                            return Some(secs);
                        }
                    }
                }
                map.values().find_map(|child| walk(child, now, depth + 1))
            }
            Value::Array(items) => items.iter().find_map(|item| walk(item, now, depth + 1)),
            _ => None,
        }
    }
    walk(body, now, 0)
}

/// Wait for the first byte of a stream, then put it back at the head.
///
/// A vendor that accepts the connection and never answers is the worst
/// failure mode: the agent sees nothing until the total timeout fires.
/// Before the first byte the response has not been committed to the caller,
/// so a timeout here can still fail over to the next target. None means no
/// separate first-byte deadline.
pub async fn await_first_byte(
    mut stream: ByteStream,
    timeout: Option<Duration>,
) -> Result<ByteStream, String> {
    let Some(timeout) = timeout.filter(|d| !d.is_zero()) else {
        return Ok(stream);
    };
    match tokio::time::timeout(timeout, stream.next()).await {
        Ok(Some(Ok(first))) => {
            let head = futures_util::stream::once(async move { Ok::<_, reqwest::Error>(first) });
            Ok(Box::pin(head.chain(stream)))
        }
        Ok(Some(Err(err))) => Err(err.to_string()),
        Ok(None) => Ok(Box::pin(futures_util::stream::empty())),
        Err(_) => Err(format!(
            "the upstream did not start streaming within {}s",
            timeout.as_secs()
        )),
    }
}

/// Send a request to a vendor.
pub async fn send(
    client: &reqwest::Client,
    target: &Target,
    provider: &Provider,
    body: Value,
    headers: BTreeMap<String, String>,
    stream: bool,
) -> anyhow::Result<UpstreamReply> {
    let base = provider
        .base_url_for(target.protocol)
        .ok_or_else(|| anyhow::anyhow!("the provider {} has no url", target.provider_id))?;
    let url = match &provider.chat_path {
        // A vendor that does not use the protocol's default path.
        Some(path) => format!("{}{}", base.trim_end_matches('/'), path),
        None => url_for(&base, target.protocol, Some(&target.model), stream),
    };

    let mut req = client.post(&url).json(&body);
    // The provider's header_order, when it lists any, shapes the wire.
    for (name, value) in ordered_headers(headers, &provider.header_order) {
        req = req.header(name.as_str(), value.as_str());
    }
    if stream {
        req = req.header("accept", "text/event-stream");
    }

    let resp = req.send().await?;
    let status = resp.status().as_u16();
    let retry_after = retry_after_from_headers(resp.headers(), chrono::Utc::now());
    let content_type = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let really_streaming =
        stream && (200..300).contains(&status) && content_type.contains("event-stream");
    if really_streaming {
        let bytes: ByteStream = Box::pin(resp.bytes_stream());
        Ok(UpstreamReply::Stream {
            status,
            bytes,
            retry_after,
        })
    } else {
        let text = resp.text().await.unwrap_or_default();
        let parsed: Value = serde_json::from_str(&text)
            .unwrap_or_else(|_| serde_json::json!({"error": {"message": text}}));
        // An error body is the other place a vendor states when its limit
        // lifts. Only errors carry this: a success body has timestamps of
        // its own that mean something else entirely.
        let retry_after = retry_after.or_else(|| {
            (400..600)
                .contains(&status)
                .then(|| retry_after_from_body(&parsed, chrono::Utc::now()))
                .flatten()
        });
        Ok(UpstreamReply::Whole {
            status,
            body: parsed,
            retry_after,
        })
    }
}

/// Read an SSE body into chunks, whatever the vendor's framing.
pub async fn read_sse(mut stream: ByteStream) -> Vec<Value> {
    let mut buffer = String::new();
    let mut out = Vec::new();
    while let Some(item) = stream.next().await {
        let Ok(bytes) = item else { break };
        buffer.push_str(&String::from_utf8_lossy(&bytes));
        // Frames are separated by a blank line.
        while let Some(pos) = find_frame_end(&buffer) {
            let (frame, rest) = buffer.split_at(pos.0);
            let frame = frame.to_string();
            buffer = rest[pos.1..].to_string();
            if let Some(value) = parse_frame(&frame) {
                out.push(value);
            }
        }
    }
    if let Some(value) = parse_frame(&buffer) {
        out.push(value);
    }
    out
}

/// The byte range of the next complete frame, and where the rest starts.
pub fn find_frame_end(buffer: &str) -> Option<(usize, usize)> {
    let a = buffer.find("\n\n").map(|i| (i, i + 2));
    let b = buffer.find("\r\n\r\n").map(|i| (i, i + 4));
    match (a, b) {
        (Some(x), Some(y)) => Some(if x.0 <= y.0 { x } else { y }),
        (Some(x), None) => Some(x),
        (None, Some(y)) => Some(y),
        (None, None) => None,
    }
}

/// Turn one SSE frame into its JSON payload.
pub fn parse_frame(frame: &str) -> Option<Value> {
    let mut data = String::new();
    for line in frame.lines() {
        let line = line.trim_end_matches('\r');
        if let Some(rest) = line.strip_prefix("data:") {
            if !data.is_empty() {
                data.push('\n');
            }
            data.push_str(rest.trim_start());
        }
    }
    let data = data.trim();
    if data.is_empty() || data == "[DONE]" {
        return None;
    }
    serde_json::from_str::<Value>(data).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    // -------------------------------------------------------- url_for --\n
    #[test]
    fn url_for_builds_each_protocols_endpoint() {
        // OpenAI-style bases may already carry /v1.
        assert_eq!(
            url_for(
                "https://api.deepseek.com/v1",
                Protocol::OpenAiChat,
                None,
                false
            ),
            "https://api.deepseek.com/v1/chat/completions"
        );
        assert_eq!(
            url_for("https://api.vendor.com", Protocol::OpenAiChat, None, false),
            "https://api.vendor.com/v1/chat/completions"
        );
        assert_eq!(
            url_for(
                "https://api.vendor.com/v1",
                Protocol::OpenAiResponses,
                None,
                false
            ),
            "https://api.vendor.com/v1/responses"
        );
        assert_eq!(
            url_for("https://api.vendor.com/", Protocol::Anthropic, None, false),
            "https://api.vendor.com/v1/messages"
        );
        // Trailing slashes are trimmed before joining.
        assert_eq!(
            url_for(
                "https://api.vendor.com//",
                Protocol::OpenAiChat,
                None,
                false
            ),
            "https://api.vendor.com//v1/chat/completions".replace("//v1", "/v1")
        );
    }

    #[test]
    fn url_for_gemini_switches_action_and_fills_the_model() {
        assert_eq!(
            url_for(
                "https://generativelanguage.googleapis.com/v1beta",
                Protocol::Gemini,
                Some("glm-4.6"),
                true
            ),
            "https://generativelanguage.googleapis.com/v1beta/models/glm-4.6:streamGenerateContent"
        );
        assert_eq!(
            url_for("https://gemini.vendor.com", Protocol::Gemini, None, false),
            "https://gemini.vendor.com/v1beta/models/gemini-2.5-flash:generateContent"
        );
    }

    #[test]
    fn auxiliary_and_models_paths_follow_the_v1_family() {
        assert_eq!(
            auxiliary_path("https://api.vendor.com/v1", "/images/generations"),
            "/images/generations"
        );
        assert_eq!(
            auxiliary_path("https://api.vendor.com", "/images/generations"),
            "/v1/images/generations"
        );
        assert_eq!(
            auxiliary_path("https://api.vendor.com/", "images/edits"),
            "/v1/images/edits"
        );
        assert_eq!(
            models_url("https://api.vendor.com/v1"),
            "https://api.vendor.com/v1/models"
        );
        assert_eq!(
            models_url("https://api.vendor.com"),
            "https://api.vendor.com/v1/models"
        );
    }

    // -------------------------------------------------------- frames --\n
    #[test]
    fn frames_split_on_lf_lf_and_crlf_crlf() {
        assert_eq!(find_frame_end("data: {\"a\":1}\n\nrest"), Some((13, 15)));
        assert_eq!(
            find_frame_end("data: {\"a\":1}\r\n\r\nrest"),
            Some((13, 17))
        );
        // The earlier terminator wins when both are present.
        let both = "a\n\nb\r\n\r\n";
        let (end, next) = find_frame_end(both).unwrap();
        assert_eq!(&both[..end], "a");
        assert_eq!(&both[next..], "b\r\n\r\n");
        assert_eq!(find_frame_end("no terminator here"), None);
    }

    #[tokio::test]
    async fn first_byte_wait_puts_the_first_chunk_back() {
        let chunks: Vec<Result<bytes::Bytes, reqwest::Error>> = vec![
            Ok(bytes::Bytes::from_static(b"one\n")),
            Ok(bytes::Bytes::from_static(b"two\n")),
        ];
        let stream: ByteStream = Box::pin(futures_util::stream::iter(chunks));
        let mut out = await_first_byte(stream, Some(Duration::from_secs(5)))
            .await
            .unwrap();
        let mut joined = String::new();
        while let Some(chunk) = out.next().await {
            joined.push_str(&String::from_utf8_lossy(&chunk.unwrap()));
        }
        assert_eq!(joined, "one\ntwo\n");
    }

    #[tokio::test]
    async fn first_byte_wait_times_out_on_a_hung_stream() {
        let pending: ByteStream = Box::pin(futures_util::stream::pending());
        let err = match await_first_byte(pending, Some(Duration::from_millis(10))).await {
            Ok(_) => panic!("a hung stream must time out"),
            Err(err) => err,
        };
        assert!(err.contains("did not start streaming"), "{err}");
    }

    #[tokio::test]
    async fn no_first_byte_deadline_passes_the_stream_through() {
        let chunks: Vec<Result<bytes::Bytes, reqwest::Error>> =
            vec![Ok(bytes::Bytes::from_static(b"hi"))];
        let stream: ByteStream = Box::pin(futures_util::stream::iter(chunks));
        let mut out = await_first_byte(stream, None).await.unwrap();
        assert_eq!(
            out.next().await.unwrap().unwrap(),
            bytes::Bytes::from_static(b"hi")
        );
    }

    #[test]
    fn retry_after_accepts_seconds_and_http_dates() {
        use reqwest::header::{HeaderMap, HeaderValue};
        let mut h = HeaderMap::new();
        h.insert("retry-after", HeaderValue::from_static("120"));
        assert_eq!(retry_after_from_headers(&h, chrono::Utc::now()), Some(120));
        let now = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let mut h = HeaderMap::new();
        h.insert(
            "retry-after",
            HeaderValue::from_static("Thu, 01 Jan 2026 00:01:30 +0000"),
        );
        assert_eq!(retry_after_from_headers(&h, now), Some(90));
        // A date in the past is a zero-second wait, never a negative one.
        h.insert(
            "retry-after",
            HeaderValue::from_static("Wed, 31 Dec 2025 23:59:00 +0000"),
        );
        assert_eq!(retry_after_from_headers(&h, now), Some(0));
        assert_eq!(retry_after_from_headers(&HeaderMap::new(), now), None);
    }

    #[test]
    fn reset_headers_and_error_bodies_state_a_wait() {
        use reqwest::header::{HeaderMap, HeaderValue};
        let now = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let epoch = now.timestamp();

        // Absolute epoch seconds and milliseconds, and a plain delta.
        let mut h = HeaderMap::new();
        h.insert(
            "x-ratelimit-reset",
            HeaderValue::from_str(&(epoch + 90).to_string()).unwrap(),
        );
        assert_eq!(retry_after_from_headers(&h, now), Some(90));
        let mut h = HeaderMap::new();
        h.insert(
            "ratelimit-reset",
            HeaderValue::from_str(&((epoch + 90) * 1000).to_string()).unwrap(),
        );
        assert_eq!(retry_after_from_headers(&h, now), Some(90));
        let mut h = HeaderMap::new();
        h.insert("x-ratelimit-reset", HeaderValue::from_static("30"));
        assert_eq!(retry_after_from_headers(&h, now), Some(30));

        // WorkBuddy-style nested error body: the wait is inside retry_policy.
        let body = serde_json::json!({
            "code": 42901,
            "msg": "rate limited",
            "retry_policy": {"retry": true, "retryAfter": 120},
        });
        assert_eq!(retry_after_from_body(&body, now), Some(120));
        // An absolute wall-clock reset, nested under data.
        let body = serde_json::json!({"data": {"resetTime": "2026-01-01 00:01:30"}});
        assert_eq!(retry_after_from_body(&body, now), Some(90));
        // No timing field: no invented wait.
        let body = serde_json::json!({"msg": "rate limited", "code": 42901});
        assert_eq!(retry_after_from_body(&body, now), None);
    }

    #[test]
    fn parse_frame_joins_data_lines_and_skips_sentinels() {
        assert_eq!(
            parse_frame("data: {\"x\":1}"),
            Some(serde_json::json!({"x": 1}))
        );
        // Multi-line data is joined with newlines (SSE semantics).
        let joined = parse_frame("data: {\"a\":\ndata: 1}");
        assert!(joined.is_some());
        // A sentinel and an empty frame produce nothing.
        assert_eq!(parse_frame("data: [DONE]"), None);
        assert_eq!(parse_frame("event: ping\ndata: "), None);
        // Broken JSON is dropped, not a panic.
        assert_eq!(parse_frame("data: {oops"), None);
        // CRLF line endings survive.
        assert_eq!(
            parse_frame("data: {\"y\":2}\r\n"),
            Some(serde_json::json!({"y": 2}))
        );
    }
}

#[cfg(test)]
mod header_rewrite_tests {
    use super::*;
    use reqwest::header::HeaderMap;

    fn provider(
        headers: &[(&str, &str)],
        forward: &[&str],
        remove: &[&str],
        order: &[&str],
    ) -> Provider {
        Provider {
            headers: headers
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            forward_headers: forward.iter().map(|s| s.to_string()).collect(),
            remove_headers: remove.iter().map(|s| s.to_string()).collect(),
            header_order: order.iter().map(|s| s.to_string()).collect(),
            ..Provider::default()
        }
    }

    fn caller(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (k, v) in pairs {
            map.insert(
                reqwest::header::HeaderName::from_bytes(k.as_bytes()).unwrap(),
                reqwest::header::HeaderValue::from_str(v).unwrap(),
            );
        }
        map
    }

    // codex-proxy 的 user_agent_template 语义：占位符展开，未知占位符保留。
    #[test]
    fn templates_expand_version_platform_arch_and_keep_unknowns() {
        let out = expand_template("codex_cli_rs/{version} ({platform} {arch})");
        assert_eq!(
            out,
            format!(
                "codex_cli_rs/{} ({} {})",
                env!("CARGO_PKG_VERSION"),
                std::env::consts::OS,
                std::env::consts::ARCH
            )
        );
        // 未知占位符原样保留（JSON 体的花括号不能被误伤）。
        assert_eq!(expand_template("{\"a\":1}"), "{\"a\":1}");
        assert_eq!(expand_template("{nonce}"), "{nonce}");
    }

    // forward_headers：调用方的头原样带到上游；没带就不造一个。
    #[test]
    fn forward_headers_copy_the_callers_values_verbatim() {
        let p = provider(&[], &["x-opencode-session", "x-request-id"], &[], &[]);
        let incoming = caller(&[("x-opencode-session", "sess-42"), ("x-request-id", "req-9")]);
        let out = auth_headers(Protocol::OpenAiChat, &p, "sk", None, Some(&incoming), None);
        assert_eq!(
            out.get("x-opencode-session").map(String::as_str),
            Some("sess-42")
        );
        assert_eq!(out.get("x-request-id").map(String::as_str), Some("req-9"));
        // 没发送的转发头不会凭空出现。
        let empty = HeaderMap::new();
        let out = auth_headers(Protocol::OpenAiChat, &p, "sk", None, Some(&empty), None);
        assert!(!out.contains_key("x-opencode-session"));
    }

    // remove_headers 最后跑：能删掉默认鉴权头（例如中转站只要自己的头）。
    #[test]
    fn remove_headers_win_over_auth_and_static() {
        let p = provider(
            &[("x-static", "yes")],
            &[],
            &["authorization", "x-static"],
            &[],
        );
        let out = auth_headers(Protocol::OpenAiChat, &p, "sk", None, None, None);
        assert!(!out.contains_key("authorization"));
        assert!(!out.contains_key("x-static"));
        // 鉴权头还在的默认行为不受影响。
        let plain = Provider::default();
        let out = auth_headers(Protocol::OpenAiChat, &plain, "sk", None, None, None);
        assert_eq!(
            out.get("authorization").map(String::as_str),
            Some("Bearer sk")
        );
    }

    // 转发 + 删除叠加：转发进来的也可能被删掉。
    #[test]
    fn remove_runs_after_forward() {
        let p = provider(&[], &["x-session"], &["x-session"], &[]);
        let incoming = caller(&[("x-session", "s")]);
        let out = auth_headers(Protocol::OpenAiChat, &p, "sk", None, Some(&incoming), None);
        assert!(!out.contains_key("x-session"));
    }

    // header_order：列出的先按序排，其余跟在后面。
    #[test]
    fn header_order_puts_listed_headers_first() {
        let p = provider(&[], &[], &[], &["user-agent", "authorization"]);
        let out = auth_headers(Protocol::OpenAiChat, &p, "sk", Some("agent-ua"), None, None);
        let ordered = ordered_headers(
            out,
            &["user-agent".to_string(), "authorization".to_string()],
        );
        let names: Vec<&str> = ordered.iter().map(|(k, _)| k.as_str()).collect();
        let ua = names.iter().position(|n| *n == "user-agent").unwrap();
        let auth = names.iter().position(|n| *n == "authorization").unwrap();
        assert!(
            ua < auth,
            "user-agent should come before authorization: {names:?}"
        );
        // 没列的头跟在后面，不丢。
        assert!(!names.contains(&"anthropic-version")); // openai 协议没有这个头
        assert!(ordered.iter().any(|(k, _)| k == "authorization"));
    }

    // UA 模板作为静态头注入时同样展开。
    #[test]
    fn static_header_values_expand_placeholders() {
        let p = provider(
            &[("user-agent", "my-relay/{version} ({arch})")],
            &[],
            &[],
            &[],
        );
        let out = auth_headers(Protocol::OpenAiChat, &p, "sk", None, None, None);
        let ua = out.get("user-agent").unwrap();
        assert!(ua.contains(env!("CARGO_PKG_VERSION")), "ua {ua}");
        assert!(ua.contains(std::env::consts::ARCH), "ua {ua}");
        assert!(!ua.contains("{version}"));
    }
}

//! The web page and the API behind it.
//!
//! The console trusts its own machine: on a loopback address every page and
//! API answers without a key. Bound anywhere else — a container, `--lan` —
//! the `/api` surface needs the same bearer key the gateway asks for, and
//! every write checks the Origin header so a web page in the user's browser
//! cannot drive the console cross-site.

use std::collections::BTreeMap;

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{delete, get, patch, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::config::{AppState, Config, Group, Provider, ProviderKey, Routing, Settings, Stays};
use crate::gateway::client;
use crate::gateway::usage;
use crate::presets;
use crate::trace;

const INDEX_HTML: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/frontend/dist/index.html"
));
const APP_JS: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/frontend/dist/assets/app.js"
));
const STYLE_CSS: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/frontend/dist/assets/style.css"
));

/// Build the web server's routes.
pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/assets/app.js", get(app_js))
        .route("/assets/style.css", get(style_css))
        .route("/api/status", get(api_status))
        .route("/api/workbuddy", get(api_workbuddy))
        .route("/api/presets", get(api_presets))
        .route("/api/providers", get(api_providers).post(api_add_provider))
        .route(
            "/api/providers/{id}",
            patch(api_update_provider).delete(api_delete_provider),
        )
        .route("/api/providers/{id}/keys", post(api_add_key))
        .route(
            "/api/providers/{id}/keys/{key_id}",
            delete(api_delete_key).patch(api_update_key),
        )
        .route(
            "/api/providers/{id}/keys/{key_id}/secret",
            get(api_provider_key_secret),
        )
        .route("/api/providers/{id}/models", post(api_set_models))
        .route("/api/providers/{id}/refresh", post(api_refresh_models))
        .route("/api/providers/{id}/test", post(api_test_provider))
        .route("/api/cooldowns", get(api_cooldowns))
        .route("/api/rate-limits", get(api_rate_limits))
        .route("/api/system", get(api_system))
        .route("/api/system/series", get(api_system_series))
        .route("/api/schedules", get(api_schedules))
        .route("/api/providers/{id}/oauth", post(api_oauth_start))
        .route("/api/providers/{id}/login", post(api_session_login_start))
        .route(
            "/api/providers/{id}/login/status",
            get(api_session_login_status),
        )
        .route("/api/providers/{id}/accounts", get(api_provider_accounts))
        .route(
            "/api/providers/{id}/accounts/active",
            post(api_provider_account_active),
        )
        .route(
            "/api/providers/{id}/accounts/{name}",
            delete(api_provider_account_remove),
        )
        .route(
            "/api/providers/{id}/accounts/{name}/quota",
            get(api_provider_account_quota),
        )
        .route(
            "/api/providers/{id}/accounts/{name}/checkin",
            post(api_provider_account_checkin),
        )
        .route("/api/providers/{id}/oauth", get(api_oauth_status))
        // The vendor redirects the browser here after the user signed in.
        .route("/oauth/callback", get(oauth_callback))
        .route("/api/models", get(api_models))
        .route("/api/groups", get(api_groups).post(api_add_group))
        .route(
            "/api/groups/{id}",
            patch(api_update_group).delete(api_delete_group),
        )
        .route("/api/settings", get(api_settings).put(api_save_settings))
        .route("/api/config", get(api_config_export).put(api_config_import))
        .route(
            "/api/caller-keys",
            get(api_caller_keys).post(api_add_caller_key),
        )
        .route("/api/caller-keys/{id}", delete(api_delete_caller_key))
        .route("/api/usage", get(api_usage))
        .route("/api/usage/export", get(api_usage_export))
        .route("/api/traces", get(api_traces))
        .route("/api/traces/export", get(api_traces_export))
        .route("/api/traces/sessions", get(api_trace_sessions))
        .route("/api/traces/sessions/{id}", get(api_trace_session))
        .route("/api/traces/{id}", get(api_trace))
        .route("/api/projects", get(api_projects).patch(api_update_project))
        .route("/api/projects/merge", post(api_merge_projects))
        // SPA deep links: everything that is not an API path or a known
        // asset falls back to the app shell.
        .fallback(spa_fallback)
        // Project ids are directories; a directory cannot ride in one path
        // segment (the %2F is decoded before routing), so an edit takes the
        // id as a query parameter instead.
        .layer(middleware::from_fn_with_state(state.clone(), guard))
        .with_state(state)
}

/// The one guard every console request passes through.
async fn guard(State(state): State<AppState>, req: axum::extract::Request, next: Next) -> Response {
    // A cross-site write: browsers always send Origin on cross-site posts,
    // and a same-origin post's authority matches the host. Tools that talk
    // to the API directly send no Origin and pass untouched.
    if matches!(
        *req.method(),
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    ) {
        if let Some(origin) = req
            .headers()
            .get(axum::http::header::ORIGIN)
            .and_then(|v| v.to_str().ok())
        {
            if !same_origin(origin, req.headers()) {
                return (
                    StatusCode::FORBIDDEN,
                    Json(json!({"error": "cross-origin request refused"})),
                )
                    .into_response();
            }
        }
    }

    // Away from loopback the API needs a key — the same keys the gateway
    // accepts. The static page itself stays open; it holds no secrets.
    let remote = !listens_locally(&state).await;
    if remote && req.uri().path().starts_with("/api") {
        let presented = crate::gateway::presented_key(req.headers());
        let accepted = presented
            .filter(|k| {
                let keys = crate::gateway::allowed_keys(&state);
                !keys.is_empty() && keys.contains(k)
            })
            .is_some();
        if !accepted {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({"error": "send Authorization: Bearer <key>"})),
            )
                .into_response();
        }
    }

    next.run(req).await
}

/// True when an Origin header names the host the request was sent to.
fn same_origin(origin: &str, headers: &HeaderMap) -> bool {
    let Some(host) = headers
        .get(axum::http::header::HOST)
        .and_then(|v| v.to_str().ok())
    else {
        return false;
    };
    let authority = origin
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(origin);
    authority.eq_ignore_ascii_case(host)
}

/// The console only trusts the machine when the page binds a loopback address.
async fn listens_locally(state: &AppState) -> bool {
    let addr = state.web_bind().await;
    if addr.eq_ignore_ascii_case("localhost") {
        return true;
    }
    addr.parse::<std::net::IpAddr>()
        .map(|ip| ip.is_loopback())
        .unwrap_or(false)
}

// ------------------------------------------------------------------ pages --

async fn index() -> Html<&'static str> {
    Html(INDEX_HTML)
}

/// The SPA's routes live in the browser; any unknown path the user lands on
/// directly (a refresh on /providers, a bookmark, a shared link) must serve
/// the app and let the router pick the page.
///
/// API-shaped paths (`/api/…`) are excluded: a mistyped API call should get
/// a JSON 404 the console can display, not an HTML page it cannot parse.
async fn spa_fallback(uri: axum::http::Uri) -> Response {
    if uri.path().starts_with("/api/") {
        return (
            axum::http::StatusCode::NOT_FOUND,
            axum::Json(serde_json::json!({"error": "no such api path"})),
        )
            .into_response();
    }
    Html(INDEX_HTML).into_response()
}

async fn app_js() -> impl IntoResponse {
    (
        [(
            axum::http::header::CONTENT_TYPE,
            "application/javascript; charset=utf-8",
        )],
        APP_JS,
    )
}

async fn style_css() -> impl IntoResponse {
    (
        [(axum::http::header::CONTENT_TYPE, "text/css; charset=utf-8")],
        STYLE_CSS,
    )
}

// ------------------------------------------------------------------- api --

async fn api_status(State(state): State<AppState>) -> Json<Value> {
    state.sync().await;
    let config = state.config.read().await;
    Json(json!({
        "version": client::VERSION,
        "providers": config.providers.len(),
        "groups": config.groups.len(),
        "models": config.model_ids().len(),
        "settings": config.settings,
    }))
}

async fn api_workbuddy() -> Json<Value> {
    // The WorkBuddy session lives on the machine that runs local-router;
    // a container without it simply reports that nobody is signed in.
    let mut out = json!({
        "signed_in": false,
        "account": Value::Null,
        "account_name": Value::Null,
        "token_expires_at": Value::Null,
        "credits": Value::Null,
        "note": Value::Null,
    });
    // The account in use — the one the console's buttons act on.
    let active = crate::workbuddy::read_pool()
        .map(|pool| pool.active)
        .unwrap_or_default();
    out["account_name"] = json!(active);
    match crate::workbuddy::read_session_file() {
        Ok(session) => {
            out["signed_in"] = json!(true);
            out["account"] = json!({
                "uid": session.account.uid,
                "nickname": session.account.nickname,
                "type": session.account.account_type,
            });
            out["token_expires_at"] = json!(session.expires_at);
            out["checkin"] = match crate::workbuddy::checkin_state().await {
                Some(state) => serde_json::to_value(state).unwrap_or(Value::Null),
                None => Value::Null,
            };
            match crate::workbuddy::credits().await {
                Ok(credits) => {
                    out["credits"] = serde_json::to_value(credits).unwrap_or(Value::Null)
                }
                Err(err) => out["note"] = json!(err.to_string()),
            }
        }
        Err(err) => out["note"] = json!(err.to_string()),
    }
    Json(out)
}

async fn api_presets() -> Json<Value> {
    let grouped = presets::grouped();
    let out: Vec<Value> = grouped
        .into_iter()
        .map(|(group, list)| {
            json!({
                "group": group,
                "presets": list.iter().map(|p| json!({
                    "id": p.id,
                    "name": p.name,
                    "protocol": p.protocol,
                    "base_url": p.base_url,
                    "catalog": p.catalog,
                    "default_models": p.default_models,
                    "key_hint": p.key_hint,
                    "docs": p.docs,
                    // A vendor that supports a browser login says so, and the
                    // console offers that instead of a key field:
                    //   oauth    — a standard OAuth 2.0 sign-in;
                    //   session  — the vendor's own login (WorkBuddy,
                    //              QwenWork), no key involved.
                    "oauth": p.oauth.is_some(),
                    "session_login": match p.auth {
                        Some(crate::config::AuthKind::WorkBuddy) => Some("workbuddy"),
                        Some(crate::config::AuthKind::QwenWork) => Some("qwenwork"),
                        Some(crate::config::AuthKind::TraeCn) => Some("trae_cn"),
                        _ => None,
                    },
                })).collect::<Vec<_>>(),
            })
        })
        .collect();
    Json(json!({"presets": out}))
}

/// A provider as the browser may see it: the keys are masked.
fn redact(provider: &Provider) -> Value {
    let mut p = provider.clone();
    p.keys = provider
        .keys
        .iter()
        .map(|k| ProviderKey {
            id: k.id.clone(),
            key: mask(&k.key),
            enabled: k.enabled,
            label: k.label.clone(),
            max_concurrency: k.max_concurrency,
            rpm: k.rpm,
            tpm: k.tpm,
        })
        .collect();
    serde_json::to_value(p).unwrap_or(json!({}))
}

fn mask(key: &str) -> String {
    if key.len() <= 8 {
        "••••".to_string()
    } else {
        format!("{}…{}", &key[..4], &key[key.len() - 4..])
    }
}

/// The full secret of one stored key, for the console to show and copy.
///
/// Only the machine the console runs on may read it: the loopback rule is
/// the same one the guard uses for the rest of the API. A remote caller
/// holds a gateway key, which is for calling models, not for reading the
/// providers' secrets.
async fn api_provider_key_secret(
    State(state): State<AppState>,
    Path((id, key_id)): Path<(String, String)>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    if !listens_locally(&state).await {
        return Err((
            StatusCode::FORBIDDEN,
            Json(json!({"error":"the key can only be read from the machine the console runs on"})),
        ));
    }
    let provider = {
        let config = state.config.read().await;
        config.provider(&id).cloned()
    };
    let Some(provider) = provider else {
        return Err((
            StatusCode::NOT_FOUND,
            Json(json!({"error": "there is no provider with that id"})),
        ));
    };
    let Some(key) = provider.keys.iter().find(|k| k.id == key_id) else {
        return Err((
            StatusCode::NOT_FOUND,
            Json(json!({"error": "there is no such key"})),
        ));
    };
    Ok(Json(
        json!({"id": key.id, "key": key.key, "label": key.label}),
    ))
}

async fn api_providers(State(state): State<AppState>) -> Json<Value> {
    state.sync().await;
    let providers = {
        let config = state.config.read().await;
        config.providers.clone()
    };
    let mut output = Vec::new();
    for provider in providers {
        let mut value = redact(&provider);
        if let Some(account) = session_identity(&provider).await {
            value["account"] = account;
        }
        output.push(value);
    }
    Json(json!({ "providers": output }))
}

/// The identity of the account behind a session-backed provider. If an old
/// session file has empty identity fields, fetch the profile once and persist
/// it before returning it to the provider card.
async fn session_identity(provider: &Provider) -> Option<Value> {
    match provider.auth {
        Some(crate::config::AuthKind::WorkBuddy) => {
            let mut session = crate::workbuddy::read_session_file().ok()?;
            if session.account.uid.is_empty() {
                if let Ok(profile) = crate::workbuddy::login_account(&session, "").await {
                    let _ = crate::workbuddy::update_active_identity(&profile).await;
                    if let Some(uid) = profile.get("uid").and_then(Value::as_str) {
                        session.account.uid = uid.to_string();
                    }
                    if let Some(nickname) = profile.get("nickname").and_then(Value::as_str) {
                        session.account.nickname = nickname.to_string();
                    }
                    if let Some(kind) = profile.get("type").and_then(Value::as_str) {
                        session.account.account_type = kind.to_string();
                    }
                }
            }
            Some(
                json!({"nickname": session.account.nickname, "uid": session.account.uid, "type": session.account.account_type}),
            )
        }
        Some(crate::config::AuthKind::QwenWork) => {
            let session = crate::qwen::login::read_session_file().ok()?;
            Some(
                json!({"nickname": session.account.nickname, "uid": session.account.uid, "email": session.account.email}),
            )
        }
        Some(crate::config::AuthKind::TraeCn) => {
            let pool = crate::trae::read_pool().ok()?;
            let file = pool
                .accounts
                .get(&pool.active)
                .or_else(|| pool.accounts.values().next())?;
            Some(
                json!({"nickname": file.account.nickname, "uid": file.account.uid, "type": file.account.account_type}),
            )
        }
        _ => None,
    }
}

#[derive(serde::Deserialize)]
struct AddProvider {
    /// A preset id, or `custom`.
    #[serde(default)]
    preset: Option<String>,
    name: String,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    base_url: Option<String>,
    #[serde(default)]
    anthropic_base_url: Option<String>,
    #[serde(default)]
    protocol: Option<crate::protocol::ir::Protocol>,
    #[serde(default)]
    key: Option<String>,
    #[serde(default)]
    models: Vec<String>,
}

async fn api_add_provider(
    State(state): State<AppState>,
    body: Bytes,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let input: AddProvider = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(err) => {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(json!({"error": format!("the body is not json: {err}")})),
            ))
        }
    };

    let provider = match input.preset.as_deref() {
        Some(preset_id) if preset_id != "custom" => match presets::get(preset_id) {
            Some(preset) => {
                let mut p = presets::to_provider(preset, input.key.as_deref());
                if let Some(url) = &input.base_url {
                    p.base_url = Some(url.trim_end_matches('/').to_string());
                }
                if let Some(url) = &input.anthropic_base_url {
                    p.anthropic_base_url = Some(url.trim_end_matches('/').to_string());
                }
                if !input.models.is_empty() {
                    p.models = input.models.clone();
                }
                p
            }
            None => {
                // Not a preset: a provider the user described by hand.
                let protocol = input
                    .protocol
                    .unwrap_or(crate::protocol::ir::Protocol::OpenAiChat);
                let mut p = crate::presets::custom_provider(
                    &input.name,
                    input.base_url.as_deref(),
                    input.anthropic_base_url.as_deref(),
                    protocol,
                    input.key.as_deref(),
                    &input.models,
                );
                if let Some(id) = &input.id {
                    p.id = id.trim().to_string();
                }
                p
            }
        },
        _ => {
            let protocol = input
                .protocol
                .unwrap_or(crate::protocol::ir::Protocol::OpenAiChat);
            let mut p = crate::presets::custom_provider(
                &input.name,
                input.base_url.as_deref(),
                input.anthropic_base_url.as_deref(),
                protocol,
                input.key.as_deref(),
                &input.models,
            );
            if let Some(id) = &input.id {
                p.id = id.trim().to_string();
            }
            p
        }
    };

    let id = provider.id.clone();
    let name = provider.name.clone();
    state
        .update(|config| {
            if config.providers.iter().any(|p| p.id == id) {
                return Err("there is already a provider with that id".to_string());
            }
            config.providers.push(provider);
            Ok(())
        })
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": e.to_string()})),
            )
        })?
        .map_err(|e| (StatusCode::CONFLICT, Json(json!({"error": e}))))?;

    Ok(Json(json!({"ok": true, "id": id, "name": name})))
}

#[derive(serde::Deserialize)]
struct UpdateProvider {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    base_url: Option<String>,
    #[serde(default)]
    anthropic_base_url: Option<String>,
    #[serde(default)]
    protocol: Option<crate::protocol::ir::Protocol>,
    #[serde(default)]
    models: Option<Vec<String>>,
    #[serde(default)]
    auto_include: Option<Vec<String>>,
    #[serde(default)]
    group_only: Option<bool>,
    /// Hold the provider back while its subscription quota is empty, so an
    /// exhausted account is not asked again until its window resets.
    #[serde(default)]
    hold_when_exhausted: Option<bool>,
    #[serde(default)]
    headers: Option<BTreeMap<String, String>>,
    #[serde(default)]
    user_agent: Option<Option<String>>,
    #[serde(default)]
    forward_headers: Option<Vec<String>>,
    #[serde(default)]
    remove_headers: Option<Vec<String>>,
    #[serde(default)]
    header_order: Option<Vec<String>>,
    /// The provider's local rate limits. `null` (or 0) clears a limit;
    /// absent leaves it alone.
    #[serde(default, deserialize_with = "de_optional_optional")]
    rpm: Option<Option<u64>>,
    #[serde(default, deserialize_with = "de_optional_optional")]
    tpm: Option<Option<u64>>,
    /// Daily token budget (UTC). `null` (or 0) clears it.
    #[serde(default, deserialize_with = "de_optional_optional")]
    daily_tokens: Option<Option<u64>>,
    /// Rename the vendor's real model ids to public ones. `null` clears
    /// the whole map; absent leaves it alone.
    #[serde(default, deserialize_with = "de_optional_optional")]
    model_map: Option<Option<BTreeMap<String, String>>>,
    /// Per-provider timeouts in seconds. `null` (or 0) clears an override;
    /// absent leaves it alone.
    #[serde(default, deserialize_with = "de_optional_optional")]
    timeout_secs: Option<Option<u64>>,
    #[serde(default, deserialize_with = "de_optional_optional")]
    connect_timeout_secs: Option<Option<u64>>,
    #[serde(default, deserialize_with = "de_optional_optional")]
    first_byte_timeout_secs: Option<Option<u64>>,
    /// The provider's usage windows. `null` or `[]` clears them; absent
    /// leaves them alone. Bad windows are refused, not silently dropped.
    #[serde(default, deserialize_with = "de_optional_optional")]
    schedule: Option<Option<Vec<crate::gateway::schedule::ScheduleWindow>>>,
}

/// Distinguishes "absent" (outer `None`, leaves the limit alone) from
/// "present as null" (inner `None`, clears it). Plain
/// `Option<Option<T>>` would collapse both to the same value.
fn de_optional_optional<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: serde::Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Ok(Some(Option::<T>::deserialize(deserializer)?))
}

async fn api_update_provider(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let input: UpdateProvider = serde_json::from_slice(&body).unwrap_or(UpdateProvider {
        name: None,
        enabled: None,
        base_url: None,
        anthropic_base_url: None,
        protocol: None,
        models: None,
        auto_include: None,
        group_only: None,
        hold_when_exhausted: None,
        headers: None,
        user_agent: None,
        forward_headers: None,
        remove_headers: None,
        header_order: None,
        rpm: None,
        tpm: None,
        daily_tokens: None,
        model_map: None,
        timeout_secs: None,
        connect_timeout_secs: None,
        first_byte_timeout_secs: None,
        schedule: None,
    });
    state
        .update(|config| {
            let Some(p) = config.provider_mut(&id) else {
                return Err("there is no provider with that id".to_string());
            };
            if let Some(v) = input.name {
                p.name = v;
            }
            if let Some(v) = input.enabled {
                p.enabled = v;
                if v {
                    // A manual enable is the user's say-so: drop the quota
                    // pause marker so the timer does not fight them.
                    p.auto_disabled_at = None;
                }
            }
            if let Some(v) = input.base_url {
                p.base_url = Some(v.trim_end_matches('/').to_string());
            }
            if let Some(v) = input.anthropic_base_url {
                p.anthropic_base_url = Some(v.trim_end_matches('/').to_string());
            }
            if let Some(v) = input.protocol {
                p.protocol = v;
            }
            if let Some(v) = input.models {
                p.models = v;
            }
            if let Some(v) = input.auto_include {
                p.auto_include = v;
            }
            if let Some(v) = input.group_only {
                p.group_only = v;
            }
            if let Some(v) = input.hold_when_exhausted {
                p.hold_when_exhausted = v;
            }
            if let Some(v) = input.headers {
                p.headers = v;
            }
            if let Some(v) = input.user_agent {
                p.user_agent = v.filter(|s| !s.trim().is_empty());
            }
            if let Some(v) = input.forward_headers {
                p.forward_headers = v;
            }
            if let Some(v) = input.remove_headers {
                p.remove_headers = v;
            }
            if let Some(v) = input.header_order {
                p.header_order = v;
            }
            // `null` clears a limit; a number sets it; absent leaves it alone.
            if let Some(v) = input.rpm {
                p.rpm = v.filter(|n| *n > 0);
            }
            if let Some(v) = input.tpm {
                p.tpm = v.filter(|n| *n > 0);
            }
            if let Some(v) = input.daily_tokens {
                p.daily_tokens = v.filter(|n| *n > 0);
            }
            if let Some(v) = input.model_map {
                p.model_map = v.unwrap_or_default();
            }
            if let Some(v) = input.timeout_secs {
                p.timeout_secs = v.filter(|n| *n > 0);
            }
            if let Some(v) = input.connect_timeout_secs {
                p.connect_timeout_secs = v.filter(|n| *n > 0);
            }
            if let Some(v) = input.first_byte_timeout_secs {
                p.first_byte_timeout_secs = v.filter(|n| *n > 0);
            }
            // Usage windows: validate before they land, so a typo cannot
            // silently disable the provider's restriction.
            if let Some(v) = input.schedule {
                let windows = v.unwrap_or_default();
                for window in &windows {
                    window.validate()?;
                }
                p.schedule = windows;
            }
            Ok(())
        })
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": e.to_string()})),
            )
        })?
        .map_err(|e| (StatusCode::NOT_FOUND, Json(json!({"error": e}))))?;
    Ok(Json(json!({"ok": true})))
}

async fn api_delete_provider(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    state
        .update(|config| {
            let before = config.providers.len();
            config.providers.retain(|p| p.id != id);
            if config.providers.len() == before {
                return Err("there is no provider with that id".to_string());
            }
            for group in &mut config.groups {
                group.models.retain(|m| !m.starts_with(&format!("{id}/")));
            }
            Ok(())
        })
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": e.to_string()})),
            )
        })?
        .map_err(|e| (StatusCode::NOT_FOUND, Json(json!({"error": e}))))?;
    Ok(Json(json!({"ok": true})))
}

#[derive(serde::Deserialize)]
struct AddKey {
    key: String,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    max_concurrency: Option<usize>,
    #[serde(default)]
    rpm: Option<u64>,
    #[serde(default)]
    tpm: Option<u64>,
}

async fn api_add_key(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let input: AddKey = serde_json::from_slice(&body).map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": format!("the body is not json: {e}")})),
        )
    })?;
    state
        .update(|config| {
            let Some(p) = config.provider_mut(&id) else {
                return Err("there is no provider with that id".to_string());
            };
            p.keys.push(ProviderKey {
                id: crate::config::new_id(),
                key: input.key,
                enabled: true,
                label: input.label,
                max_concurrency: input.max_concurrency,
                rpm: input.rpm.filter(|limit| *limit > 0),
                tpm: input.tpm.filter(|limit| *limit > 0),
            });
            Ok(())
        })
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": e.to_string()})),
            )
        })?
        .map_err(|e| (StatusCode::NOT_FOUND, Json(json!({"error": e}))))?;
    Ok(Json(json!({"ok": true})))
}

#[derive(serde::Deserialize)]
struct UpdateKey {
    /// Absent leaves the value alone; `null` or 0 clears it.
    #[serde(default, deserialize_with = "de_optional_optional")]
    max_concurrency: Option<Option<usize>>,
    #[serde(default, deserialize_with = "de_optional_optional")]
    rpm: Option<Option<u64>>,
    #[serde(default, deserialize_with = "de_optional_optional")]
    tpm: Option<Option<u64>>,
}

async fn api_update_key(
    State(state): State<AppState>,
    Path((id, key_id)): Path<(String, String)>,
    body: Bytes,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let input: UpdateKey = serde_json::from_slice(&body).map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": e.to_string()})),
        )
    })?;
    state
        .update(|config| {
            let Some(provider) = config.provider_mut(&id) else {
                return Err("there is no provider with that id".to_string());
            };
            let Some(key) = provider.keys.iter_mut().find(|key| key.id == key_id) else {
                return Err("there is no such key".to_string());
            };
            if let Some(limit) = input.max_concurrency {
                key.max_concurrency = limit;
            }
            if let Some(limit) = input.rpm {
                key.rpm = limit.filter(|limit| *limit > 0);
            }
            if let Some(limit) = input.tpm {
                key.tpm = limit.filter(|limit| *limit > 0);
            }
            Ok(())
        })
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": e.to_string()})),
            )
        })?
        .map_err(|e| (StatusCode::NOT_FOUND, Json(json!({"error": e}))))?;
    Ok(Json(json!({"ok": true})))
}

async fn api_delete_key(
    State(state): State<AppState>,
    Path((id, key_id)): Path<(String, String)>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    state
        .update(|config| {
            let Some(p) = config.provider_mut(&id) else {
                return Err("there is no provider with that id".to_string());
            };
            p.keys.retain(|k| k.id != key_id);
            Ok(())
        })
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": e.to_string()})),
            )
        })?
        .map_err(|e| (StatusCode::NOT_FOUND, Json(json!({"error": e}))))?;
    Ok(Json(json!({"ok": true})))
}

#[derive(serde::Deserialize)]
struct SetModels {
    models: Vec<String>,
}

async fn api_set_models(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let input: SetModels = serde_json::from_slice(&body).map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": format!("the body is not json: {e}")})),
        )
    })?;
    state
        .update(|config| {
            let Some(p) = config.provider_mut(&id) else {
                return Err("there is no provider with that id".to_string());
            };
            p.models = input.models;
            Ok(())
        })
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": e.to_string()})),
            )
        })?
        .map_err(|e| (StatusCode::NOT_FOUND, Json(json!({"error": e}))))?;
    Ok(Json(json!({"ok": true})))
}

/// Fetch the vendor's own list of models.
async fn api_refresh_models(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let provider = {
        let config = state.config.read().await;
        config.provider(&id).cloned()
    };
    let Some(provider) = provider else {
        return Err((
            StatusCode::NOT_FOUND,
            Json(json!({"error": "there is no provider with that id"})),
        ));
    };
    // A session-backed provider lists models from its own account API.
    if provider.auth == Some(crate::config::AuthKind::WorkBuddy) {
        let models = crate::workbuddy::models().await.map_err(|e| {
            (
                StatusCode::BAD_GATEWAY,
                Json(json!({"error": e.to_string()})),
            )
        })?;
        let mut ids: Vec<String> = models.into_iter().collect();
        ids.sort();
        ids.dedup();
        return Ok(Json(json!({"models": ids})));
    }
    if provider.auth == Some(crate::config::AuthKind::QwenWork) {
        let session = crate::qwen::login::session().await.map_err(|e| {
            (
                StatusCode::BAD_GATEWAY,
                Json(json!({"error": e.to_string()})),
            )
        })?;
        let mut ids = crate::qwen::client::models(&session).await.map_err(|e| {
            (
                StatusCode::BAD_GATEWAY,
                Json(json!({"error": e.to_string()})),
            )
        })?;
        ids.sort();
        ids.dedup();
        return Ok(Json(json!({"models": ids})));
    }
    if provider.auth == Some(crate::config::AuthKind::TraeCn) {
        let models = provider.models.clone();
        return Ok(Json(json!({"models": models})));
    }
    let base = provider.base_url.clone().ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "the provider has no url"})),
        )
    })?;
    let url = client::models_url(&base);
    let key = provider
        .enabled_keys()
        .next()
        .map(|k| k.key.clone())
        .unwrap_or_default();
    let http = reqwest::Client::builder()
        .user_agent(format!("local-router/{}", client::VERSION))
        .build()
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": e.to_string()})),
            )
        })?;
    let mut req = http.get(&url);
    if !key.is_empty() {
        req = req.bearer_auth(&key);
    }
    let resp = req.send().await.map_err(|e| {
        (
            StatusCode::BAD_GATEWAY,
            Json(json!({"error": e.to_string()})),
        )
    })?;
    let status = resp.status().as_u16();
    let text = resp.text().await.unwrap_or_default();
    if !(200..300).contains(&status) {
        return Err((
            StatusCode::BAD_GATEWAY,
            Json(json!({"error": format!("the vendor answered {status}: {text}")})),
        ));
    }
    let value: Value = serde_json::from_str(&text).unwrap_or(json!({}));
    let mut models: Vec<String> = value
        .get("data")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|i| i.get("id").and_then(Value::as_str))
                .map(|s| s.to_string())
                .collect()
        })
        .unwrap_or_default();
    if models.is_empty() {
        models = value
            .get("models")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|i| {
                        i.get("name")
                            .or_else(|| i.get("id"))
                            .and_then(Value::as_str)
                    })
                    .map(|s| s.to_string())
                    .collect()
            })
            .unwrap_or_default();
    }
    models.sort();
    models.dedup();
    // Auto-include: glob matches the vendor just listed are folded into the
    // provider's model list on disk, so a new model shows up without a
    // release or a manual edit.
    let mut auto_added: Vec<String> = Vec::new();
    if !provider.auto_include.is_empty() {
        for m in &models {
            if !provider.models.contains(m)
                && provider
                    .auto_include
                    .iter()
                    .any(|pat| auto_include_match(pat, m))
            {
                auto_added.push(m.clone());
            }
        }
    }
    if !auto_added.is_empty() {
        let to_add = auto_added.clone();
        let _ = state
            .update(move |config| {
                if let Some(p) = config.provider_mut(&id) {
                    for m in to_add {
                        if !p.models.contains(&m) {
                            p.models.push(m);
                        }
                    }
                    p.models.sort();
                    Ok::<(), String>(())
                } else {
                    Err(format!("the provider {id} vanished mid-refresh"))
                }
            })
            .await
            .map_err(|e| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({"error": e.to_string()})),
                )
            })?;
    }
    let merged = if auto_added.is_empty() {
        models.clone()
    } else {
        let mut all = models.clone();
        all.extend(auto_added.iter().cloned());
        all.sort();
        all.dedup();
        all
    };
    Ok(Json(json!({
        "models": merged,
        "auto_included": auto_added,
    })))
}
pub(crate) fn auto_include_match(pattern: &str, model: &str) -> bool {
    if !pattern.contains('*') {
        return pattern == model;
    }
    // Fold every `*` into two: head must prefix, tail must suffix, and the
    // middle only has to exist (multiple stars act as one greedy star).
    let mut split = pattern.split('*');
    let head = split.next().unwrap_or_default();
    let last = split.next_back().unwrap_or_default();
    model.len() >= head.len() + last.len() && model.starts_with(head) && model.ends_with(last)
}

#[cfg(test)]
mod auto_include_tests {
    use super::auto_include_match as m;

    #[test]
    fn globs_match_prefix_suffix_and_exact() {
        assert!(m("mock-*", "mock-small"));
        assert!(m("mock-*", "mock-"));
        assert!(!m("mock-*", "not-mock-small"));
        assert!(m("*-turbo", "glm-5-turbo"));
        assert!(!m("*-turbo", "glm-5-turbo-v"));
        assert!(m("glm-4.6", "glm-4.6"));
        assert!(!m("glm-4.6", "glm-4.5"));
        assert!(m("*", "anything"));
        assert!(m("*mini*", "gpt-4o-mini-2024"));
    }
}

/// Send a tiny request to a provider, to see whether it answers.
/// Start a browser sign-in for a provider that wants one.
///
/// The console calls this, gets the authorize URL, and sends the browser
/// there. The vendor redirects back to `/oauth/callback`, which finishes
/// the flow; the console polls the status endpoint.
async fn api_oauth_start(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let provider = {
        let config = state.config.read().await;
        config.provider(&id).cloned()
    };
    let Some(provider) = provider else {
        return Err((
            StatusCode::NOT_FOUND,
            Json(json!({"error": "there is no provider with that id"})),
        ));
    };
    let Some(oauth) = provider.oauth.clone() else {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "this provider has no browser sign-in configured"})),
        ));
    };
    let redirect = format!("{}/oauth/callback", console_base(&state).await);
    match crate::oauth::start_flow(&id, &oauth, &redirect) {
        Ok((url, state_token)) => Ok(Json(json!({"url": url, "state": state_token}))),
        Err(err) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": err.to_string()})),
        )),
    }
}

/// The accounts behind a session-backed provider.
async fn api_provider_accounts(
    State(_state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    match id.as_str() {
        "workbuddy" => {
            let pool = crate::workbuddy::read_pool().unwrap_or_default();
            let accounts: Vec<Value> = pool
                .accounts
                .iter()
                .map(|(name, file)| {
                    json!({
                        "name": name,
                        "nickname": file.account.nickname,
                        "uid": file.account.uid,
                        "type": file.account.account_type,
                        "active": *name == pool.active,
                        "expires_at": file.auth.expires_at,
                    })
                })
                .collect();
            Ok(Json(json!({"accounts": accounts, "active": pool.active})))
        }
        "qwenwork" => {
            let pool = crate::qwen::login::read_pool().unwrap_or_default();
            let accounts: Vec<Value> = pool
                .accounts
                .iter()
                .map(|(name, file)| {
                    json!({
                        "name": name,
                        "nickname": file.account.nickname,
                        "uid": file.account.uid,
                        "email": file.account.email,
                        "active": *name == pool.active,
                        "expires_at": file.auth.expires_at,
                    })
                })
                .collect();
            Ok(Json(json!({"accounts": accounts, "active": pool.active})))
        }
        "trae-cn" => {
            let pool = crate::trae::read_pool().unwrap_or_default();
            let accounts: Vec<Value> = pool
                .accounts
                .iter()
                .map(|(name, file)| {
                    json!({
                        "name": name,
                        "nickname": file.account.nickname,
                        "uid": file.account.uid,
                        "type": file.account.account_type,
                        "active": *name == pool.active,
                        "expires_at": file.auth.expires_at,
                    })
                })
                .collect();
            Ok(Json(json!({"accounts": accounts, "active": pool.active})))
        }
        _ => Ok(Json(json!({"accounts": [], "active": ""}))),
    }
}

/// Switch the active account in a session-backed provider's account pool.
async fn api_provider_account_active(
    State(_state): State<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let name = serde_json::from_slice::<Value>(&body)
        .ok()
        .and_then(|v| v.get("name").and_then(Value::as_str).map(str::to_string))
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({"error":"name is required"})),
            )
        })?;
    let result = match id.as_str() {
        "workbuddy" => crate::workbuddy::use_account(&name),
        "qwenwork" => crate::qwen::login::use_account(&name),
        "trae-cn" => crate::trae::use_account(&name),
        _ => {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(json!({"error":"this provider has one account"})),
            ))
        }
    };
    result.map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":e.to_string()})),
        )
    })?;
    Ok(Json(json!({"ok": true, "active": name})))
}

/// Forget one saved account of a session-backed provider.
async fn api_provider_account_remove(
    State(_state): State<AppState>,
    Path((id, name)): Path<(String, String)>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let result = match id.as_str() {
        "workbuddy" => crate::workbuddy::remove_account(&name),
        "qwenwork" => crate::qwen::login::remove_account(&name),
        "trae-cn" => crate::trae::remove_account(&name),
        _ => {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(json!({"error":"this provider has one account"})),
            ))
        }
    };
    let was_active = result.map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":e.to_string()})),
        )
    })?;
    Ok(Json(
        json!({"ok": true, "removed": name, "was_active": was_active}),
    ))
}

/// The live quota of one saved account (each account has its own independent
/// quota), for the provider's account row in the console. WorkBuddy reports
/// resource packages and a daily check-in state; QwenWork reports its plan
/// balance and wallet pools; Trae CN exposes none.
async fn api_provider_account_quota(
    State(_state): State<AppState>,
    Path((id, name)): Path<(String, String)>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    match id.as_str() {
        "workbuddy" => {
            let credits = crate::workbuddy::credits_for(&name).await.map_err(|e| {
                (
                    StatusCode::BAD_GATEWAY,
                    Json(json!({"error": e.to_string()})),
                )
            })?;
            Ok(Json(json!({
                "kind": "workbuddy",
                "credits": serde_json::to_value(&credits).unwrap_or(Value::Null),
            })))
        }
        "qwenwork" => {
            let session = crate::qwen::login::session_of(&name).map_err(|e| {
                (
                    StatusCode::BAD_GATEWAY,
                    Json(json!({"error": e.to_string()})),
                )
            })?;
            let quota = crate::qwen::client::account_quota(&session)
                .await
                .map_err(|e| {
                    (
                        StatusCode::BAD_GATEWAY,
                        Json(json!({"error": e.to_string()})),
                    )
                })?;
            Ok(Json(json!({
                "kind": "qwenwork",
                "quota": serde_json::to_value(&quota).unwrap_or(Value::Null),
            })))
        }
        "trae-cn" => Ok(Json(json!({"kind": "trae-cn", "credits": Value::Null }))),
        _ => Err((
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "this provider has no per-account quota"})),
        )),
    }
}

/// Claim the day's check-in for one saved WorkBuddy account (each signed-in
/// account claims its own credits, not only the one in use). Other session
/// providers do not expose a check-in.
async fn api_provider_account_checkin(
    State(_state): State<AppState>,
    Path((id, name)): Path<(String, String)>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    if id.as_str() != "workbuddy" {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "check-in is only available for WorkBuddy"})),
        ));
    }
    let outcome = crate::workbuddy::claim_checkin_for(&name)
        .await
        .map_err(|e| {
            (
                StatusCode::BAD_GATEWAY,
                Json(json!({"error": e.to_string()})),
            )
        })?;
    Ok(Json(serde_json::to_value(&outcome).unwrap_or(Value::Null)))
}

/// The pool slot a new sign-in should fill when the caller did not name
/// one: the first free name, so a second sign-in never overwrites the
/// first account.
///
/// `default` first, then `workbuddy-2`, `workbuddy-3`, … (the provider id
/// keeps the names apart when several vendors share one console).
fn free_slot_name(provider_id: &str, taken: &[String]) -> String {
    if !taken.iter().any(|n| n == "default") {
        return "default".to_string();
    }
    let mut index = 2;
    loop {
        let candidate = format!("{provider_id}-{index}");
        if !taken.iter().any(|n| n == &candidate) {
            return candidate;
        }
        index += 1;
    }
}

/// The accounts a session-backed provider already holds, by name.
///
/// A sign-in that is still in flight counts as taken: it has already
/// claimed a slot, and it only lands in the pool when it finishes.
fn taken_slot_names(provider_id: &str) -> Vec<String> {
    let mut names: Vec<String> = match provider_id {
        "workbuddy" => crate::workbuddy::read_pool()
            .map(|p| p.accounts.keys().cloned().collect())
            .unwrap_or_default(),
        "qwenwork" => crate::qwen::login::read_pool()
            .map(|p| p.accounts.keys().cloned().collect())
            .unwrap_or_default(),
        _ => Vec::new(),
    };
    let pending = crate::session_logins::peek_all(provider_id);
    for one in pending {
        let name = one.slot().to_string();
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

/// Start a browser sign-in for a vendor that keeps its own session
/// (WorkBuddy, QwenWork): no key, no OAuth — the vendor's own login page.
///
/// The console opens the returned URL and polls the status endpoint; the
/// session lands in local-router's own file next to the config when the
/// sign-in lands.
async fn api_session_login_start(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    // Which of the pool's slots this sign-in fills: "default", "work", …
    let wanted: Option<String> = serde_json::from_slice::<serde_json::Value>(&body)
        .ok()
        .and_then(|v| {
            v.get("account")
                .and_then(|a| a.as_str())
                .map(|s| s.to_string())
        })
        .filter(|s| !s.trim().is_empty());
    // The pool slot this sign-in fills. When the caller does not name one,
    // the first free slot is taken — so signing in twice keeps both
    // accounts instead of the second overwriting the first.
    let account_name = match wanted {
        Some(name) => name,
        None => free_slot_name(&id, &taken_slot_names(&id)),
    };
    // The provider may not exist yet: the console offers the sign-in on the
    // preset, before anything is configured. Create it on sight — a
    // session-backed vendor needs no key, so an empty provider is complete.
    if state.config.read().await.provider(&id).is_none() {
        let Some(preset) = crate::presets::get(&id) else {
            return Err((
                StatusCode::NOT_FOUND,
                Json(json!({"error": format!("there is no provider called {id}")})),
            ));
        };
        let provider = crate::presets::to_provider(preset, None);
        let _ = state
            .update(|config| {
                config.providers.push(provider.clone());
                Ok::<(), String>(())
            })
            .await;
    }
    let kind = {
        let config = state.config.read().await;
        config.provider(&id).and_then(|p| p.auth)
    };
    match kind {
        Some(crate::config::AuthKind::WorkBuddy) => {
            let session = crate::workbuddy::start_login().await.map_err(oauth_err)?;
            crate::session_logins::remember(
                &id,
                crate::session_logins::Pending::WorkBuddy {
                    state: session.state.clone(),
                    account: account_name.clone(),
                },
            );
            Ok(Json(json!({
                "url": session.auth_url,
                "state": session.state,
                "account": account_name,
            })))
        }
        Some(crate::config::AuthKind::TraeCn) => Err((
            StatusCode::BAD_REQUEST,
            Json(
                json!({"error":"Trae CN imported sessions are supported; browser sign-in is not yet wired"}),
            ),
        )),
        Some(crate::config::AuthKind::QwenWork) => {
            let session = crate::qwen::login::start_login().await.map_err(oauth_err)?;
            crate::session_logins::remember(
                &id,
                crate::session_logins::Pending::QwenWork {
                    state: session.state.clone(),
                    account: account_name.clone(),
                },
            );
            Ok(Json(json!({
                "url": session.auth_url,
                "account": account_name,
            })))
        }
        _ => Err((
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "this vendor does not sign in with a browser session"})),
        )),
    }
}

/// Whether the browser sign-in finished, and what it produced.
///
/// Several sign-ins can be in flight for one provider (each claims its own
/// slot in the account pool). Every one of them is polled, and the first
/// that lands is reported; the others stay in flight for the next poll.
async fn api_session_login_status(
    State(app_state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let pending = crate::session_logins::peek_all(&id);
    if pending.is_empty() {
        // Nothing in flight: the session file tells us whether it worked.
        let signed_in = match crate::config::AuthKind::WorkBuddy {
            crate::config::AuthKind::WorkBuddy => crate::workbuddy::read_session_file().is_ok(),
            crate::config::AuthKind::QwenWork => crate::qwen::login::read_session_file().is_ok(),
            crate::config::AuthKind::TraeCn => crate::trae::read_pool().is_ok(),
            crate::config::AuthKind::Stored => false,
        };
        return Ok(Json(json!({"done": signed_in, "waiting": false})));
    }
    for one in pending {
        match one {
            crate::session_logins::Pending::WorkBuddy { state, account } => {
                match crate::workbuddy::poll_login(&state).await {
                    Ok(crate::workbuddy::LoginPoll::Waiting) => continue,
                    Ok(crate::workbuddy::LoginPoll::Ready(result)) => {
                        let nickname = result
                            .account
                            .get("nickname")
                            .and_then(|v| v.as_str())
                            .unwrap_or("unknown")
                            .to_string();
                        let stored = crate::workbuddy::store_session(
                            &result.session,
                            &result.account,
                            &account,
                        )
                        .await
                        .unwrap_or_else(|_| {
                            crate::workbuddy::StoredLogin {
                                path: crate::workbuddy::own_session_path(),
                                slot: account.clone(),
                                same_uid_elsewhere: false,
                            }
                        });
                        crate::session_logins::forget_slot(&id, &account);
                        // Signing in is only the first step: wire the provider,
                        // pull the model list, claim the day's check-in. The user
                        // asked to sign in, not to run four more commands.
                        let setup = complete_workbuddy_signin(&app_state).await;
                        return Ok(Json(json!({
                            "done": true,
                            "waiting": false,
                            "account": nickname,
                            "account_name": stored.slot,
                            "same_uid_elsewhere": stored.same_uid_elsewhere,
                            "setup": setup,
                        })));
                    }
                    Err(err) => {
                        crate::session_logins::forget_slot(&id, &account);
                        return Err(oauth_err(err));
                    }
                }
            }
            crate::session_logins::Pending::QwenWork {
                state: login_state,
                account,
            } => match crate::qwen::login::poll_login(&login_state).await {
                Ok(crate::qwen::login::LoginPoll::Waiting) => continue,
                Ok(crate::qwen::login::LoginPoll::Ready(token)) => {
                    let account_info = crate::qwen::login::login_account(&login_state, &token)
                        .await
                        .unwrap_or(serde_json::Value::Null);
                    let nickname = account_info
                        .get("nickname")
                        .and_then(|v| v.as_str())
                        .unwrap_or("unknown")
                        .to_string();
                    let stored = crate::qwen::login::store_session(
                        &token,
                        &account_info,
                        &login_state.machine_id,
                        &account,
                    )
                    .await
                    .unwrap_or_else(|_| crate::qwen::login::StoredLogin {
                        path: crate::qwen::login::own_session_path(),
                        slot: account.clone(),
                        same_uid_elsewhere: false,
                    });
                    crate::session_logins::forget_slot(&id, &account);
                    let setup = complete_qwenwork_signin(&app_state).await;
                    return Ok(Json(json!({
                        "done": true,
                        "waiting": false,
                        "account": nickname,
                        "account_name": stored.slot,
                        "same_uid_elsewhere": stored.same_uid_elsewhere,
                        "setup": setup,
                    })));
                }
                Err(err) => {
                    crate::session_logins::forget_slot(&id, &account);
                    return Err(oauth_err(err));
                }
            },
        }
    }
    // None of them has landed yet.
    Ok(Json(json!({"done": false, "waiting": true})))
}

/// Everything that follows a WorkBuddy sign-in: the provider exists, the
/// models are pulled, the day's check-in is claimed. Returns what each step
/// did, so the console can report it truthfully.
async fn complete_workbuddy_signin(state: &AppState) -> serde_json::Value {
    let mut report = serde_json::Map::new();

    // 1. The provider, with its preset models as a starting point.
    wire_session_provider(state, "workbuddy").await;

    // 2. The vendor's own model list, merged into the provider.
    match crate::workbuddy::models().await {
        Ok(list) => {
            let mut ids: Vec<String> = list.into_iter().collect();
            ids.sort();
            ids.dedup();
            let models_added = ids.len();
            let _ = state
                .update(|config| {
                    if let Some(provider) = config.provider_mut("workbuddy") {
                        for id in ids {
                            if !provider.models.contains(&id) {
                                provider.models.push(id);
                            }
                        }
                        provider.models.sort();
                        provider.models.dedup();
                    }
                    Ok::<(), String>(())
                })
                .await;
            report.insert("models".into(), json!(models_added));
        }
        Err(err) => {
            report.insert("modelsError".into(), json!(err.to_string()));
        }
    }

    // 3. The daily check-in, so the credits land without opening the app.
    match crate::workbuddy::claim_checkin().await {
        Ok(outcome) => {
            report.insert(
                "checkin".into(),
                serde_json::to_value(&outcome).unwrap_or(Value::Null),
            );
        }
        Err(err) => {
            report.insert("checkinError".into(), json!(err.to_string()));
        }
    }

    serde_json::Value::Object(report)
}

/// The same for QwenWork: provider plus its account's model list.
async fn complete_qwenwork_signin(state: &AppState) -> serde_json::Value {
    let mut report = serde_json::Map::new();
    wire_session_provider(state, "qwenwork").await;

    if let Ok(session) = crate::qwen::login::session().await {
        match crate::qwen::client::models(&session).await {
            Ok(list) => {
                let mut ids: Vec<String> = list.into_iter().collect();
                ids.sort();
                ids.dedup();
                report.insert("models".into(), json!(ids.len()));
                let _ = state
                    .update(|config| {
                        if let Some(provider) = config.provider_mut("qwenwork") {
                            for id in ids {
                                if !provider.models.contains(&id) {
                                    provider.models.push(id);
                                }
                            }
                            provider.models.sort();
                            provider.models.dedup();
                        }
                        Ok::<(), String>(())
                    })
                    .await;
            }
            Err(err) => {
                report.insert("modelsError".into(), json!(err.to_string()));
            }
        }
    }

    serde_json::Value::Object(report)
}

/// Add the provider a session-backed vendor needs, if it is not there yet.
async fn wire_session_provider(state: &AppState, kind: &str) {
    let preset_id = match kind {
        "workbuddy" => "workbuddy",
        "qwenwork" => "qwenwork",
        _ => return,
    };
    let has = {
        let config = state.config.read().await;
        config.provider(preset_id).is_some()
    };
    if has {
        return;
    }
    let Some(preset) = crate::presets::get(preset_id) else {
        return;
    };
    let provider = crate::presets::to_provider(preset, None);
    let _ = state
        .update(|config| {
            config.providers.push(provider.clone());
            Ok::<(), String>(())
        })
        .await;
}

/// Turn a login error into a JSON answer the console can show.
fn oauth_err(err: anyhow::Error) -> (StatusCode, Json<Value>) {
    (
        StatusCode::BAD_GATEWAY,
        Json(json!({"error": err.to_string()})),
    )
}

/// Whether the sign-in finished, and what it produced.
async fn api_oauth_status(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let provider = {
        let config = state.config.read().await;
        config.provider(&id).cloned()
    };
    let Some(provider) = provider else {
        return Err((
            StatusCode::NOT_FOUND,
            Json(json!({"error": "there is no provider with that id"})),
        ));
    };
    // The stored credential means the sign-in went through.
    let signed_in = provider
        .keys
        .iter()
        .any(|k| k.key.starts_with("oauth:") || !k.key.trim().is_empty());
    Ok(Json(json!({
        "signed_in": signed_in,
        "keys": provider.keys.len(),
    })))
}

/// Where the vendor sends the browser back to.
async fn console_base(state: &AppState) -> String {
    let settings = state.config.read().await.settings.clone();
    format!("http://{}:{}", settings.gateway_addr, settings.gateway_port)
}

/// The vendor redirects the browser here with the code. We swap it for a
/// credential, store it on the provider, and send the user back to the
/// console with a note.
async fn oauth_callback(
    State(state): State<AppState>,
    axum::extract::Query(params): axum::extract::Query<BTreeMap<String, String>>,
) -> Response {
    let code = params.get("code").or_else(|| params.get("auth_code"));
    let state_token = params.get("state").cloned();
    let error = params.get("error").cloned();

    let title = "local-router";
    let (heading, detail, ok) = match (error, code, state_token) {
        (Some(err), _, _) => ("Sign-in failed", format!("the vendor said: {err}"), false),
        (None, Some(code), Some(state_token)) => {
            match crate::oauth::finish_flow(code, &state_token).await {
                Ok((provider_id, token)) => {
                    // Store the credential on the provider and save it.
                    let key = token.api_key.clone();
                    let stored = state
                        .update(|config| {
                            let Some(provider) = config.provider_mut(&provider_id) else {
                                return Err(format!("there is no provider called {provider_id}"));
                            };
                            provider.keys.push(ProviderKey::new(key.clone()));
                            Ok::<(), String>(())
                        })
                        .await;
                    match stored {
                        Ok(Ok(())) => (
                            "Signed in",
                            format!(
                                "the credential for {provider_id} is stored — you can close this tab"
                            ),
                            true,
                        ),
                        Ok(Err(err)) => ("Sign-in failed", err, false),
                        Err(err) => ("Sign-in failed", err.to_string(), false),
                    }
                }
                Err(err) => ("Sign-in failed", err.to_string(), false),
            }
        }
        _ => (
            "Sign-in failed",
            "the vendor sent back neither a code nor a state".to_string(),
            false,
        ),
    };

    let color = if ok { "#9ef0bf" } else { "#ff8d8d" };
    let html = format!(
        r#"<!doctype html><html lang="zh-CN"><head><meta charset="utf-8"><title>{title}</title><style>body{{background:#0a0d0e;color:#edf2f0;font:14px -apple-system,BlinkMacSystemFont,sans-serif;display:grid;place-content:center;min-height:100dvh;text-align:center;gap:8px}}h1{{font-size:20px;letter-spacing:-0.03em;margin:0}}p{{color:#7d8988;font-size:12px;max-width:34ch;margin:0}}a{{color:{color};font-size:12px}}</style></head><body><h1>{heading}</h1><p>{detail}</p><p><a href="/providers">← back to the console</a></p></body></html>"#
    );
    Html(html).into_response()
}

async fn api_cooldowns(State(state): State<AppState>) -> Json<Value> {
    Json(json!({"cooldowns": state.cooldowns.snapshot().await}))
}

/// The live usage windows: which providers are in service right now, and
/// when the closed ones reopen.
async fn api_schedules(State(state): State<AppState>) -> Json<Value> {
    let config = state.config.read().await;
    Json(json!({"schedules": crate::gateway::schedule::snapshot(&config, chrono::Utc::now())}))
}

/// The live windows of every local rate limit: how many requests and tokens
/// each limited scope has spent in the current minute, and its running
/// daily-token total. Budget overrun shows up here before it bites.
async fn api_rate_limits(State(state): State<AppState>) -> Json<Value> {
    Json(json!({"rate_limits": state.rate_limits.snapshot()}))
}

/// The gateway's own vitals: CPU, memory, threads and the answer-rate
/// windows the process sampler keeps. Sampled every ten seconds; the
/// percentiles cover successful replies only.
async fn api_system(State(state): State<AppState>) -> Json<Value> {
    let in_flight = state.in_flight.load(std::sync::atomic::Ordering::Relaxed);
    Json(serde_json::to_value(state.sys.snapshot(in_flight)).unwrap_or_else(|_| Value::Null))
}

/// The process vitals as one time series, ready for a chart. Samples come
/// from `usage.db` (so a restart does not erase the day) and are merged into
/// fixed-width buckets, so any range is a few hundred points.
async fn api_system_series(
    State(state): State<AppState>,
    Query(query): Query<SystemSeriesQuery>,
) -> Json<Value> {
    use crate::sysmon;
    let minutes = query.minutes.unwrap_or(60).clamp(5, 1440);
    let since = chrono::Utc::now().timestamp_millis() - (minutes as i64) * 60_000;
    // About 180 points per range, never finer than one sample.
    let bucket_ms = ((minutes as i64 * 60_000) / 180).max(sysmon::SAMPLE_SECS as i64 * 1000);
    let mut samples = match &state.sqlite {
        Some(store) => store.sys_samples_since(since),
        None => Vec::new(),
    };
    if samples.is_empty() {
        // SQLite off (or nobody has sampled yet): the live ring still has
        // something to draw.
        samples = state.sys.series(since);
    }
    let points = sysmon::bucketize(&samples, bucket_ms);
    Json(json!({
        "minutes": minutes,
        "bucket_secs": bucket_ms / 1000,
        "interval_secs": sysmon::SAMPLE_SECS,
        "sampling": state.sys.is_sampling(),
        "points": points,
    }))
}

#[derive(Debug, Deserialize)]
struct SystemSeriesQuery {
    minutes: Option<u64>,
}

async fn api_test_provider(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let provider = {
        let config = state.config.read().await;
        config.provider(&id).cloned()
    };
    let Some(provider) = provider else {
        return Err((
            StatusCode::NOT_FOUND,
            Json(json!({"error": "there is no provider with that id"})),
        ));
    };
    let Some(model) = provider.models.first().cloned() else {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "the provider exposes no model"})),
        ));
    };
    let test_key = provider.enabled_keys().next();
    let test_key_id = test_key
        .map(|key| key.id.clone())
        .unwrap_or_else(|| "session".into());
    if state.cooldowns.account_is_cooling(&id, &test_key_id).await {
        return Err((
            StatusCode::TOO_MANY_REQUESTS,
            Json(
                json!({"error": "this provider key is cooling down after a 429; try again shortly"}),
            ),
        ));
    }
    let test_limit = match test_key.and_then(|key| key.max_concurrency) {
        Some(limit) => Some(limit),
        None => provider.max_concurrency,
    };
    let _concurrency_permit = state
        .concurrency
        .acquire(&format!("{}:{}", id, test_key_id), test_limit)
        .await;
    let cooldowns = state.cooldowns.clone();
    // Session vendors have a dedicated wire protocol. Use the same real
    // request path as the gateway rather than pretending their endpoint is
    // generic OpenAI.
    if provider.auth == Some(crate::config::AuthKind::QwenWork) {
        let session = crate::qwen::login::session().await.map_err(|e| {
            (
                StatusCode::UNAUTHORIZED,
                Json(json!({"error": e.to_string()})),
            )
        })?;
        let mut request = crate::protocol::ir::ChatRequest {
            model: model.clone(),
            ..Default::default()
        };
        request.messages.push(crate::protocol::ir::Message {
            role: crate::protocol::ir::Role::User,
            content: vec![crate::protocol::ir::ContentBlock::text("ping")],
            tool_call_id: None,
            name: None,
        });
        request.max_tokens = Some(16);
        let body = crate::gateway::build_qwen_body(&request, &model);
        let started = std::time::Instant::now();
        let events = crate::qwen::client::chat(&session, &body)
            .await
            .map_err(|e| {
                if e.to_string().contains("429") || e.to_string().contains("限流") {
                    // Keep the provider quiet after a real vendor rate limit.
                    let cooldowns = cooldowns.clone();
                    tokio::spawn(async move {
                        cooldowns.penalize("qwenwork", None).await;
                    });
                }
                (
                    StatusCode::BAD_GATEWAY,
                    Json(json!({"ok": false, "error": e.to_string()})),
                )
            })?;
        let reply = crate::protocol::ir::ChatResponse::from_events(&events).text();
        state.cooldowns.clear("qwenwork", None).await;
        return Ok(Json(json!({
            "ok": true,
            "status": 200,
            "latency_ms": started.elapsed().as_millis() as u64,
            "model": model,
            "reply": reply,
        })));
    }
    if provider.auth == Some(crate::config::AuthKind::TraeCn) {
        let (account, session) = crate::trae::session_rotating().await.map_err(|e| {
            (
                StatusCode::UNAUTHORIZED,
                Json(json!({"error": e.to_string()})),
            )
        })?;
        let mut request = crate::protocol::ir::ChatRequest {
            model: model.clone(),
            ..Default::default()
        };
        request.messages.push(crate::protocol::ir::Message {
            role: crate::protocol::ir::Role::User,
            content: vec![crate::protocol::ir::ContentBlock::text("ping")],
            tool_call_id: None,
            name: None,
        });
        request.max_tokens = Some(16);
        let started = std::time::Instant::now();
        let events = crate::trae::chat(&session, &request).await.map_err(|e| {
            if e.to_string().contains("429") || e.to_string().contains("限流") {
                let cooldowns = cooldowns.clone();
                tokio::spawn(async move {
                    cooldowns.penalize("trae-cn", None).await;
                });
            }
            (
                StatusCode::BAD_GATEWAY,
                Json(json!({"ok": false, "error": e.to_string()})),
            )
        })?;
        let reply = crate::protocol::ir::ChatResponse::from_events(&events).text();
        state.cooldowns.clear("trae-cn", Some(&account)).await;
        return Ok(Json(json!({
            "ok": true,
            "status": 200,
            "latency_ms": started.elapsed().as_millis() as u64,
            "model": model,
            "reply": reply,
        })));
    }
    // The generic provider smoke test only applies to WorkBuddy's generic
    // OpenAI upstream; QwenWork and Trae have dedicated request protocols.
    if provider.auth == Some(crate::config::AuthKind::QwenWork)
        || provider.auth == Some(crate::config::AuthKind::TraeCn)
    {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(
                json!({"error":"this session provider uses a dedicated protocol and cannot use the generic test"}),
            ),
        ));
    }
    let headers = if provider.auth == Some(crate::config::AuthKind::WorkBuddy) {
        let session = crate::workbuddy::session().await.map_err(|e| {
            (
                StatusCode::UNAUTHORIZED,
                Json(json!({"error": e.to_string()})),
            )
        })?;
        client::session_headers(provider.protocol, &provider, &session, None)
    } else {
        let Some(key) = provider.enabled_keys().next().cloned() else {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(json!({"error": "the provider has no key"})),
            ));
        };
        client::auth_headers(provider.protocol, &provider, &key.key, None, None, None)
    };
    let base = provider.base_url.clone().ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "the provider has no url"})),
        )
    })?;
    let url = match &provider.chat_path {
        Some(path) => format!("{}{}", base.trim_end_matches('/'), path),
        None => client::url_for(&base, provider.protocol, Some(&model), false),
    };
    let mut body = json!({
        "model": model,
        "messages": [{"role": "user", "content": "ping"}],
        "max_tokens": 8,
    });
    if provider.stream_only {
        body["stream"] = json!(true);
        body["stream_options"] = json!({"include_usage": true});
    }
    let http = reqwest::Client::builder()
        .user_agent(format!("local-router/{}", client::VERSION))
        .build()
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": e.to_string()})),
            )
        })?;
    let mut req = http.post(&url).json(&body);
    for (name, value) in &headers {
        req = req.header(name.as_str(), value.as_str());
    }
    let started = std::time::Instant::now();
    let resp = match req.send().await {
        Ok(r) => r,
        Err(e) => {
            return Err((
                StatusCode::BAD_GATEWAY,
                Json(json!({"ok": false, "error": e.to_string()})),
            ))
        }
    };
    let status = resp.status().as_u16();
    let text = resp.text().await.unwrap_or_default();
    let latency = started.elapsed().as_millis() as u64;
    let ok = (200..300).contains(&status);
    if status == 429 {
        state.cooldowns.penalize(&id, None).await;
    } else if ok {
        state.cooldowns.clear(&id, None).await;
    }
    Ok(Json(json!({
        "ok": ok,
        "status": status,
        "latency_ms": latency,
        "model": model,
        "reply": text.chars().take(400).collect::<String>(),
    })))
}

async fn api_models(State(state): State<AppState>) -> Json<Value> {
    state.sync().await;
    let config = state.config.read().await;
    let mut out = Vec::new();
    for p in &config.providers {
        for m in &p.models {
            out.push(json!({
                "id": format!("{}/{}", p.id, m),
                "provider": p.id,
                "provider_name": p.name,
                "model": m,
                "enabled": p.enabled,
            }));
        }
    }
    for g in &config.groups {
        out.push(json!({
            "id": format!("group/{}", g.id),
            "provider": "group",
            "provider_name": g.name,
            "model": g.id,
            "enabled": true,
            "group": true,
        }));
    }
    Json(json!({"models": out}))
}

async fn api_groups(State(state): State<AppState>) -> Json<Value> {
    state.sync().await;
    let config = state.config.read().await;
    Json(json!({"groups": config.groups}))
}

#[derive(serde::Deserialize)]
struct GroupInput {
    id: Option<String>,
    /// PATCH bodies may omit the name; only POST requires it.
    #[serde(default)]
    name: String,
    #[serde(default)]
    models: Vec<String>,
    #[serde(default)]
    routing: Option<Routing>,
    #[serde(default)]
    stays: Option<Stays>,
    #[serde(default)]
    listed: Option<bool>,
    /// A public alias shaped like `provider/model` (e.g. `local-router/auto`).
    #[serde(default)]
    alias: Option<String>,
    #[serde(default)]
    note: Option<String>,
    /// The weight of each member, for `weight` routing (member=weight).
    #[serde(default)]
    weights: Option<BTreeMap<String, u32>>,
    /// Scenario routes (background / think / long_context).
    #[serde(default)]
    scenarios: Option<crate::config::Scenarios>,
    /// Only try members whose price is at or below this USD/M tokens.
    #[serde(default, deserialize_with = "de_optional_optional")]
    max_price: Option<Option<f64>>,
}

async fn api_add_group(
    State(state): State<AppState>,
    body: Bytes,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let input: GroupInput = serde_json::from_slice(&body).map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": format!("the body is not json: {e}")})),
        )
    })?;
    let id = input
        .id
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| slug(&input.name));
    let group = Group {
        id: id.clone(),
        name: input.name,
        models: input.models,
        routing: input.routing.unwrap_or_default(),
        weights: Default::default(),
        stays: input.stays.unwrap_or_default(),
        listed: input.listed.unwrap_or(true),
        alias: input.alias.filter(|s| !s.trim().is_empty()),
        note: input.note,
        scenarios: input.scenarios.unwrap_or_default(),
        max_price: input.max_price.flatten(),
    };
    state
        .update(|config| {
            if config.groups.iter().any(|g| g.id == id) {
                return Err("there is already a group with that id".to_string());
            }
            config.groups.push(group);
            config.validate()?;
            Ok(())
        })
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": e.to_string()})),
            )
        })?
        .map_err(|e| (StatusCode::CONFLICT, Json(json!({"error": e}))))?;
    Ok(Json(json!({"ok": true, "id": id})))
}

async fn api_update_group(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let input: GroupInput = serde_json::from_slice(&body).unwrap_or(GroupInput {
        id: None,
        name: String::new(),
        models: Vec::new(),
        routing: None,
        stays: None,
        listed: None,
        alias: None,
        note: None,
        weights: None,
        scenarios: None,
        max_price: None,
    });
    state
        .update(|config| {
            let Some(g) = config.group_mut(&id) else {
                return Err("there is no group with that id".to_string());
            };
            if !input.name.is_empty() {
                g.name = input.name;
            }
            if !input.models.is_empty() {
                g.models = input.models;
            }
            if let Some(r) = input.routing {
                g.routing = r;
            }
            if let Some(s) = input.stays {
                g.stays = s;
            }
            if let Some(l) = input.listed {
                g.listed = l;
            }
            if let Some(a) = input.alias {
                g.alias = if a.trim().is_empty() { None } else { Some(a) };
            }
            if input.note.is_some() {
                g.note = input.note;
            }
            if let Some(w) = input.weights {
                g.weights = w;
            }
            if let Some(scen) = input.scenarios {
                g.scenarios = scen;
            }
            if let Some(price) = input.max_price {
                g.max_price = price.filter(|p| *p >= 0.0);
            }
            config.validate()?;
            Ok(())
        })
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": e.to_string()})),
            )
        })?
        .map_err(|e| (StatusCode::NOT_FOUND, Json(json!({"error": e}))))?;
    Ok(Json(json!({"ok": true})))
}

async fn api_delete_group(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    state
        .update(|config| {
            let before = config.groups.len();
            config.groups.retain(|g| g.id != id);
            if config.groups.len() == before {
                return Err("there is no group with that id".to_string());
            }
            for group in &mut config.groups {
                group.models.retain(|m| m != &format!("group/{id}"));
            }
            Ok(())
        })
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": e.to_string()})),
            )
        })?
        .map_err(|e| (StatusCode::NOT_FOUND, Json(json!({"error": e}))))?;
    Ok(Json(json!({"ok": true})))
}

fn slug(name: &str) -> String {
    let mut out = String::new();
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if ch == '-' || ch == '_' {
            out.push(ch);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    let out = out.trim_matches('-').to_string();
    if out.is_empty() {
        "group".to_string()
    } else {
        out
    }
}

// --------------------------------------------------------------- settings --

async fn api_settings(State(state): State<AppState>) -> Json<Value> {
    state.sync().await;
    let config = state.config.read().await;
    Json(json!({"settings": config.settings}))
}

/// Query parameters for `GET /api/config`.
#[derive(serde::Deserialize)]
struct ConfigExportQuery {
    /// When true, provider and caller keys are included in the response.
    /// Defaults to false so an accidental `curl` or console read never leaks
    /// a key onto a terminal or into a copied payload.
    #[serde(default)]
    include_keys: bool,
}

/// Export the full configuration as JSON. Keys are redacted unless
/// `?include_keys=true` is given — the safe default keeps secrets out of
/// logs, clipboard, and the console's network pane.
async fn api_config_export(
    State(state): State<AppState>,
    Query(query): Query<ConfigExportQuery>,
) -> Response {
    state.sync().await;
    let mut config = state.config.read().await.clone();
    if !query.include_keys {
        mask_config_keys(&mut config);
    }
    match serde_json::to_string_pretty(&config) {
        Ok(body) => (
            StatusCode::OK,
            [(axum::http::header::CONTENT_TYPE, "application/json")],
            body,
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            [(axum::http::header::CONTENT_TYPE, "application/json")],
            format!(r#"{{"error":"could not serialize config: {e}"}}"#),
        )
            .into_response(),
    }
}

/// Replace the whole configuration. The body must carry the current
/// `revision`; an outdated one is rejected with 409 (optimistic concurrency),
/// and an unknown `schema_version` or an invalid structure returns 400. On
/// success the config is written atomically and its `revision` is bumped.
async fn api_config_import(State(state): State<AppState>, Json(body): Json<Config>) -> Response {
    if body.schema_version != crate::config::CURRENT_CONFIG_VERSION {
        return (
            StatusCode::BAD_REQUEST,
            [(axum::http::header::CONTENT_TYPE, "application/json")],
            format!(
                r#"{{"error":"unsupported config schema version {} (expected {})"}}"#,
                body.schema_version,
                crate::config::CURRENT_CONFIG_VERSION
            ),
        )
            .into_response();
    }
    let current = state.config.read().await.clone();
    if body.revision != current.revision {
        return (
            StatusCode::CONFLICT,
            [(axum::http::header::CONTENT_TYPE, "application/json")],
            format!(
                r#"{{"error":"revision conflict","expected_revision":{}}}"#,
                current.revision
            ),
        )
            .into_response();
    }
    if let Err(e) = body.validate() {
        return (
            StatusCode::BAD_REQUEST,
            [(axum::http::header::CONTENT_TYPE, "application/json")],
            format!(r#"{{"error":"invalid config: {e}"}}"#),
        )
            .into_response();
    }
    let mut next = body;
    next.revision = current.revision + 1;
    if let Err(e) = state.commit_config(next.clone()).await {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            [(axum::http::header::CONTENT_TYPE, "application/json")],
            format!(r#"{{"error":"could not write config: {e}"}}"#),
        )
            .into_response();
    }
    (
        StatusCode::OK,
        [(axum::http::header::CONTENT_TYPE, "application/json")],
        format!(r#"{{"ok":true,"revision":{}}}"#, next.revision),
    )
        .into_response()
}

/// Redact every secret in a config copy so it can be exported without leaking
/// keys. Importing a masked config yields providers and caller keys with empty
/// secrets — a safe template, not a working credential set.
fn mask_config_keys(config: &mut Config) {
    for p in &mut config.providers {
        for k in &mut p.keys {
            k.key.clear();
        }
    }
    for k in &mut config.caller_keys {
        k.key.clear();
    }
    config.settings.default_caller_key.clear();
}

async fn api_save_settings(
    State(state): State<AppState>,
    body: Bytes,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let input: Settings = serde_json::from_slice(&body).map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": format!("the body is not json: {e}")})),
        )
    })?;
    state
        .update(|config| {
            config.settings = input;
            Ok::<(), String>(())
        })
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": e.to_string()})),
            )
        })?
        .ok();
    Ok(Json(json!({"ok": true})))
}

async fn api_caller_keys(State(state): State<AppState>) -> Json<Value> {
    let config = state.config.read().await;
    let keys: Vec<Value> = config
        .caller_keys
        .iter()
        .map(|k| {
            json!({
                "id": k.id,
                "name": k.name,
                "key": mask(&k.key),
                "enabled": k.enabled,
                "daily_tokens": k.daily_tokens,
                "monthly_cost": k.monthly_cost,
                "models": k.models,
                "expires_at": k.expires_at,
            })
        })
        .collect();
    Json(json!({"keys": keys}))
}

#[derive(serde::Deserialize)]
struct CallerKeyInput {
    name: String,
    key: Option<String>,
    #[serde(default)]
    enabled: Option<bool>,
    /// Optional model allow-list and expiry, for keys handed to remote
    /// machines or temporary collaborators.
    #[serde(default)]
    models: Option<Vec<String>>,
    #[serde(default)]
    expires_at: Option<String>,
}

async fn api_add_caller_key(
    State(state): State<AppState>,
    body: Bytes,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let input: CallerKeyInput = serde_json::from_slice(&body).map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": format!("the body is not json: {e}")})),
        )
    })?;
    let key = input
        .key
        .unwrap_or_else(|| format!("sk-local-router-{}", uuid::Uuid::new_v4().simple()));
    // Fail early on a typo: a malformed expiry would otherwise create a
    // key that is permanently refused (the auth check fails closed).
    if let Some(raw) = &input.expires_at {
        if chrono::DateTime::parse_from_rfc3339(raw).is_err() {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(json!({"error": "expires_at must be an RFC 3339 date"})),
            ));
        }
    }
    state
        .update(|config| {
            config.caller_keys.push(crate::config::CallerKey {
                id: crate::config::new_id(),
                name: input.name,
                key,
                enabled: input.enabled.unwrap_or(true),
                daily_tokens: None,
                rpm: None,
                tpm: None,
                monthly_cost: None,
                models: input.models.unwrap_or_default(),
                expires_at: input.expires_at,
            });
            Ok::<(), String>(())
        })
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": e.to_string()})),
            )
        })?
        .ok();
    Ok(Json(json!({"ok": true})))
}

async fn api_delete_caller_key(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    state
        .update(|config| {
            config.caller_keys.retain(|k| k.id != id);
            Ok::<(), String>(())
        })
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": e.to_string()})),
            )
        })?
        .ok();
    Ok(Json(json!({"ok": true})))
}

// ------------------------------------------------------------------ usage --

/// How far back to look, and in what money.
type UsageWindow = (i64, String);

/// The shape the Usage page asks for: how far back, and in what money.
fn usage_query(query: &BTreeMap<String, String>) -> UsageWindow {
    // An explicit `from` (RFC 3339) wins over the canned periods, so an
    // accountant can ask for exactly last month. Clamped to 100 years.
    if let Some(from) = query.get("from") {
        if let Ok(start) = chrono::DateTime::parse_from_rfc3339(from) {
            let secs = (chrono::Utc::now() - start.with_timezone(&chrono::Utc))
                .num_seconds()
                .max(0);
            let days = (secs / 86_400).min(36_500);
            let currency = query
                .get("currency")
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_else(|| "usd".to_string());
            return (days, currency);
        }
    }
    let period = query.get("period").map(|s| s.as_str()).unwrap_or("7d");
    let days: i64 = match period {
        "today" | "24h" => 1,
        "30d" => 30,
        "all" => 36500,
        _ => 7,
    };
    let currency = query
        .get("currency")
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_else(|| "usd".to_string());
    (days, currency)
}

/// The trace list: one row per trace, newest first.
///
/// A trace is a task: the caller's own trace id when it sent one, the
/// session otherwise. Each row says how many requests it holds, how many
/// vendor calls those took, and what they cost.
async fn api_traces(
    State(state): State<AppState>,
    axum::extract::Query(query): axum::extract::Query<BTreeMap<String, String>>,
) -> Json<Value> {
    let (days, _) = usage_query(&query);
    let cutoff = (chrono::Utc::now() - chrono::Duration::days(days)).to_rfc3339();
    let spans = trace_spans_since(&state, &cutoff);
    let filtered = filter_spans(spans, &query);
    let traces = trace::summarize(&filtered);
    Json(json!({
        "traces": traces,
        "spans": filtered.len(),
        "cutoff": cutoff,
    }))
}

/// One trace, with the tree of spans under it.
async fn api_trace(State(state): State<AppState>, Path(id): Path<String>) -> Json<Value> {
    let id = urlencoding_decode(&id);
    let spans = match &state.sqlite {
        Some(store) => store.trace(&id),
        None => trace::trace_spans(&trace::read_all(&state.trace_path()), &id),
    };
    Json(json!({
        "trace_id": id,
        "spans": spans,
        "tree": trace::tree(&spans),
        "summary": trace::summarize(&spans),
    }))
}

/// The sessions the gateway has seen, with the whole chain of each.
///
/// A session is the unit a person thinks in: one conversation, every
/// request it made, every vendor call those took — even when the requests
/// were filed under different trace ids.
async fn api_trace_sessions(
    State(state): State<AppState>,
    axum::extract::Query(query): axum::extract::Query<BTreeMap<String, String>>,
) -> Json<Value> {
    let (days, _) = usage_query(&query);
    let cutoff = (chrono::Utc::now() - chrono::Duration::days(days)).to_rfc3339();
    let spans = filter_spans(trace_spans_since(&state, &cutoff), &query);
    let sessions: Vec<trace::SessionSummary> = trace::summarize_sessions(&spans)
        .into_iter()
        .map(|mut session| {
            session.title = crate::sessions::title_of(&session.session_id)
                .filter(|title| !title.trim().is_empty());
            session
        })
        .collect();
    Json(json!({ "sessions": sessions, "spans": spans.len() }))
}

/// One session, with its whole chain: every request and every vendor call,
/// gathered from every trace id they were filed under.
async fn api_trace_session(State(state): State<AppState>, Path(id): Path<String>) -> Json<Value> {
    let id = urlencoding_decode(&id);
    let spans = match &state.sqlite {
        Some(store) => store.session_trace(&id),
        None => trace::session_spans(&trace::read_all(&state.trace_path()), &id),
    };
    let tree = trace::session_view(&spans, &id);
    let mut summary = trace::summarize_sessions(&spans);
    if let Some(first) = summary.first_mut() {
        first.title = crate::sessions::title_of(&id).filter(|title| !title.trim().is_empty());
    }
    Json(json!({
        "session_id": id,
        "title": crate::sessions::title_of(&id),
        "spans": spans,
        "tree": tree,
        "summary": summary,
    }))
}

/// The trace log, as a file an auditor can take away.
async fn api_traces_export(
    State(state): State<AppState>,
    axum::extract::Query(query): axum::extract::Query<BTreeMap<String, String>>,
) -> Response {
    let (days, _) = usage_query(&query);
    let cutoff = (chrono::Utc::now() - chrono::Duration::days(days)).to_rfc3339();
    let spans = filter_spans(trace_spans_since(&state, &cutoff), &query);
    let format = query
        .get("format")
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_else(|| "csv".to_string());
    let (body, content_type, name) = if format == "jsonl" {
        let mut out = String::new();
        for span in &spans {
            if let Ok(line) = serde_json::to_string(span) {
                out.push_str(&line);
                out.push('\n');
            }
        }
        (out, "application/x-ndjson", "traces.jsonl")
    } else {
        (trace::to_csv(&spans), "text/csv", "traces.csv")
    };
    Response::builder()
        .status(StatusCode::OK)
        .header("content-type", content_type)
        .header(
            "content-disposition",
            format!("attachment; filename=\"{name}\""),
        )
        .body(axum::body::Body::from(body))
        .unwrap()
}

/// Every span since the cutoff, from whichever store is on.
fn trace_spans_since(state: &AppState, cutoff: &str) -> Vec<trace::Span> {
    if let Some(store) = &state.sqlite {
        store.spans_since(cutoff)
    } else {
        trace::read_all(&state.trace_path())
            .into_iter()
            .filter(|s| s.started_at.as_str() >= cutoff)
            .collect()
    }
}

/// Keep only the spans the filters ask for.
fn filter_spans(spans: Vec<trace::Span>, query: &BTreeMap<String, String>) -> Vec<trace::Span> {
    let wanted = |key: &str| -> Option<String> {
        query
            .get(key)
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    };
    let session = wanted("session");
    let provider = wanted("provider");
    let agent = wanted("agent");
    let project = wanted("project");
    spans
        .into_iter()
        .filter(|span| {
            let keep = |needle: &Option<String>, value: Option<&str>| match needle {
                Some(needle) => value
                    .map(|value| value.to_lowercase().contains(&needle.to_lowercase()))
                    .unwrap_or(false),
                None => true,
            };
            keep(&session, span.session_id.as_deref())
                && keep(&provider, span.provider.as_deref())
                && keep(&agent, span.agent.as_deref())
                && keep(&project, span.project.as_deref())
        })
        .collect()
}

/// Export usage records as CSV for spreadsheets and reconciliation. The
/// same period/`from` filters as `/api/usage`; a `to` bound is applied on
/// the collected rows. Prompts are never part of the export.
async fn api_usage_export(
    State(state): State<AppState>,
    axum::extract::Query(query): axum::extract::Query<BTreeMap<String, String>>,
) -> Response {
    let (days, _) = usage_query(&query);
    let cutoff = (chrono::Utc::now() - chrono::Duration::days(days)).to_rfc3339();
    let to = query.get("to").map(|s| s.as_str());
    let records: Vec<usage::UsageRecord> = if let Some(store) = &state.sqlite {
        store.all_since(&cutoff)
    } else {
        usage::read_all(&state.usage_path())
            .into_iter()
            .filter(|r| r.time.as_str() >= cutoff.as_str())
            .collect()
    };
    let mut out = String::from(
        "time,model,provider,key_id,caller_key_id,group,agent,session_id,protocol,status,ok,input_tokens,output_tokens,cache_read_tokens,cache_write_tokens,reasoning_tokens,ttft_ms,latency_ms,cost_usd,credits,priced,error\n",
    );
    for r in records {
        if to.is_some_and(|end| r.time.as_str() > end) {
            continue;
        }
        let field = |s: &str| trace::csv_field(s);
        out.push_str(&format!(
            "{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}\n",
            field(&r.time),
            field(&r.model),
            field(&r.provider),
            field(r.key_id.as_deref().unwrap_or("")),
            field(r.caller_key_id.as_deref().unwrap_or("")),
            field(r.group.as_deref().unwrap_or("")),
            field(r.agent.as_deref().unwrap_or("")),
            field(r.session_id.as_deref().unwrap_or("")),
            field(&r.protocol),
            r.status,
            r.ok,
            r.input_tokens,
            r.output_tokens,
            r.cache_read_tokens,
            r.cache_write_tokens,
            r.reasoning_tokens,
            r.ttft_ms.map(|n| n.to_string()).unwrap_or_default(),
            r.latency_ms,
            r.cost_usd.map(|n| n.to_string()).unwrap_or_default(),
            r.credits.map(|n| n.to_string()).unwrap_or_default(),
            r.priced,
            field(r.error.as_deref().unwrap_or("")),
        ));
    }
    Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "text/csv; charset=utf-8")
        .header("content-disposition", "attachment; filename=\"usage.csv\"")
        .body(axum::body::Body::from(out))
        .unwrap()
}

async fn api_usage(
    State(state): State<AppState>,
    axum::extract::Query(query): axum::extract::Query<BTreeMap<String, String>>,
) -> Json<Value> {
    let (days, currency) = usage_query(&query);
    let cutoff = (chrono::Utc::now() - chrono::Duration::days(days)).to_rfc3339();

    // One owned copy of the records, newest last, from either store.
    let use_sqlite = state.sqlite.is_some();
    let records: Vec<usage::UsageRecord> = if let Some(store) = &state.sqlite {
        store.all_since(&cutoff)
    } else {
        usage::read_all(&state.usage_path())
            .into_iter()
            .filter(|r| r.time.as_str() >= cutoff.as_str())
            .collect()
    };
    // Today's ledger, only for the daily token budget gauge. A separate
    // read because a custom `from`/`to` window might not contain today.
    let today_start = format!("{}T00:00:00+00:00", chrono::Utc::now().format("%Y-%m-%d"));
    let today_records: Vec<usage::UsageRecord> = if let Some(store) = &state.sqlite {
        store.all_since(&today_start)
    } else {
        usage::read_all(&state.usage_path())
            .into_iter()
            .filter(|r| r.time.as_str() >= today_start.as_str())
            .collect()
    };
    // Reuse the legacy `recent` order (newest first) for the request log.
    let recent: Vec<Value> = records
        .iter()
        .rev()
        .take(200)
        .map(|r| serde_json::to_value(r).unwrap_or(json!({})))
        .collect();

    // Aggregate every dimension from the same records, so the page never
    // shows a field the backend forgot to fill.
    let totals = usage::totals(&records);
    let by_model = usage::group_by(&records, |r| r.model.clone());
    let by_provider = usage::group_by(&records, |r| r.provider.clone());
    let _ = &by_provider;
    let by_day = usage::by_day(&records);
    let by_session = usage::group_by(&records, |r| r.session_id.clone().unwrap_or_default());
    let by_agent = usage::group_by(&records, |r| {
        r.agent.clone().unwrap_or_else(|| "unknown".into())
    });
    let by_project = usage::group_by(&records, |r| r.project.clone().unwrap_or_default());
    let by_key = usage::group_by(&records, |r| {
        format!(
            "{} / {}",
            r.provider,
            r.key_label
                .clone()
                .or_else(|| r.key_id.clone())
                .unwrap_or_else(|| "default".into())
        )
    });
    let by_caller_key = usage::group_by(&records, |r| {
        r.caller_key_label
            .clone()
            .or_else(|| r.caller_key_id.clone())
            .unwrap_or_else(|| "unknown".into())
    });

    // Per-hour request counts AND token counts. Both the request timeline
    // and the token panel read this one series, so the two charts can never
    // disagree. Failed attempts are counted as requests but carry no tokens,
    // exactly as `usage::totals` does.
    #[derive(Default)]
    struct HourTotals {
        requests: u64,
        input: u64,
        output: u64,
        cache_read: u64,
        cache_write: u64,
        reasoning: u64,
    }
    let mut hour_map: BTreeMap<String, HourTotals> = BTreeMap::new();
    for r in &records {
        let hour = r.time.chars().take(13).collect::<String>();
        let entry = hour_map.entry(hour).or_default();
        entry.requests += 1;
        if !r.ok {
            continue;
        }
        entry.input += r.input_tokens;
        entry.output += r.output_tokens;
        entry.cache_read += r.cache_read_tokens;
        entry.cache_write += r.cache_write_tokens;
        entry.reasoning += r.reasoning_tokens;
    }
    // `total_tokens` is the billable volume: reasoning tokens are a break-out
    // of the output tokens, so adding them again would double count.
    let requests_timeline: Vec<Value> = hour_map
        .into_iter()
        .map(|(hour, h)| {
            json!({
                "hour": hour,
                "requests": h.requests,
                "input_tokens": h.input,
                "output_tokens": h.output,
                "cache_read_tokens": h.cache_read,
                "cache_write_tokens": h.cache_write,
                "reasoning_tokens": h.reasoning,
                "total_tokens": h.input + h.output + h.cache_read + h.cache_write,
            })
        })
        .collect();

    // Per-provider cost, as a map (the legacy by_provider_costs field, now
    // actually returned so the platform-cost panels render).
    let by_provider_costs: BTreeMap<String, usage::Totals> = by_provider.iter().cloned().collect();

    // Context: average fill ratio and score per provider, over the requests
    // that carried a breakdown. Values: (count, sum_fill, system, tool, file,
    // conversation, cache_read).
    type CtxAgg = (u64, f64, u64, u64, u64, u64, u64);
    let mut ctx_providers: BTreeMap<String, CtxAgg> = BTreeMap::new();
    let mut ctx_total = (0u64, 0u64, 0u64, 0u64);
    for r in &records {
        if let Some(ctx) = &r.context {
            ctx_total.0 += ctx.system_tokens;
            ctx_total.1 += ctx.tool_tokens;
            ctx_total.2 += ctx.file_tokens;
            ctx_total.3 += ctx.conversation_tokens;
            let entry = ctx_providers.entry(r.provider.clone()).or_default();
            entry.0 += 1;
            entry.1 += ctx.fill_ratio();
            entry.2 += ctx.system_tokens;
            entry.3 += ctx.tool_tokens;
            entry.4 += ctx.file_tokens;
            entry.5 += ctx.conversation_tokens;
            entry.6 += ctx.cache_read_tokens;
        }
    }
    let context = json!({
        "by_provider": ctx_providers
            .into_iter()
            .map(|(provider, e)| json!({
                "provider": provider,
                "requests": e.0,
                "avg_fill": if e.0 > 0 { e.1 / e.0 as f64 } else { 0.0 },
                "system_tokens": e.2,
                "tool_tokens": e.3,
                "file_tokens": e.4,
                "conversation_tokens": e.5,
                "cache_read_tokens": e.6,
            }))
            .collect::<Vec<_>>(),
        "totals": {
            "system_tokens": ctx_total.0,
            "tool_tokens": ctx_total.1,
            "file_tokens": ctx_total.2,
            "conversation_tokens": ctx_total.3,
        },
        "captured": records.iter().any(|r| r.context.is_some()),
    });

    // Sessions: title each session id from the session book.
    let sessions = crate::sessions::load();
    let by_session_json: Vec<Value> = by_session
        .into_iter()
        .filter(|(id, _)| !id.is_empty())
        .map(|(id, t)| {
            let session = sessions.sessions.get(&id);
            json!({
                "id": id,
                "title": session.map(|s| s.title.clone()).filter(|s| !s.is_empty()).unwrap_or_else(|| id.clone()),
                "requests": t.requests,
                "input_tokens": t.input_tokens,
                "output_tokens": t.output_tokens,
                "cost_usd": t.cost_usd,
                "credits": t.credits,
                "failed": t.failed,
                "last_seen": session.map(|s| s.last_seen.clone()).unwrap_or_default(),
            })
        })
        .collect();

    let totals_json = json!({
        "requests": totals.requests,
        "failed": totals.failed,
        "input_tokens": totals.input_tokens,
        "output_tokens": totals.output_tokens,
        "cache_read_tokens": totals.cache_read_tokens,
        "cache_write_tokens": totals.cache_write_tokens,
        "reasoning_tokens": totals.reasoning_tokens,
        "cost_usd": totals.cost_usd,
        "credits": totals.credits,
        "unpriced": totals.unpriced,
        "ttft_samples": totals.ttft_samples,
        "ttft_avg_ms": totals.ttft_avg_ms,
        "ttft_p50_ms": totals.ttft_p50_ms,
        "ttft_p95_ms": totals.ttft_p95_ms,
        "tokens_per_sec": totals.tokens_per_sec,
        "output_tokens_per_sec": totals.output_tokens_per_sec,
    });
    let map_to_array = |rows: Vec<(String, usage::Totals)>| {
        rows.into_iter()
            .map(|(label, t)| {
                json!([
                    label,
                    {
                        "requests": t.requests,
                        "failed": t.failed,
                        "input_tokens": t.input_tokens,
                        "output_tokens": t.output_tokens,
                        "cache_read_tokens": t.cache_read_tokens,
                        "cache_write_tokens": t.cache_write_tokens,
                        "reasoning_tokens": t.reasoning_tokens,
                        "cost_usd": t.cost_usd,
                        "credits": t.credits,
                        "unpriced": t.unpriced,
                        "ttft_samples": t.ttft_samples,
                        "ttft_avg_ms": t.ttft_avg_ms,
                        "ttft_p50_ms": t.ttft_p50_ms,
                        "ttft_p95_ms": t.ttft_p95_ms,
                        "tokens_per_sec": t.tokens_per_sec,
                        "output_tokens_per_sec": t.output_tokens_per_sec,
                    }
                ])
            })
            .collect::<Vec<_>>()
    };
    let by_model_json = map_to_array(by_model);
    let by_provider_json = map_to_array(by_provider);
    let by_agent_json = map_to_array(by_agent);
    let by_key_json = map_to_array(by_key.clone());
    let by_provider_key_json = by_key_json.clone();
    let by_caller_key_json = map_to_array(by_caller_key);
    let by_project_json = map_to_array(by_project);
    // Same shape as every other dimension, so the daily chart can switch
    // between requests and any token kind without a second code path.
    let by_day_json = map_to_array(by_day);

    // Credentials: every configured API key / account slot gets a row, even
    // when it served nothing in this period, so no provider is missing from
    // the accounting. The config is read in a short scope because
    // quota_summary does network calls and takes the same read lock.
    let (specs, budgets, provider_meta) = {
        let config = state.config.read().await;
        let meta: BTreeMap<String, (String, bool)> = config
            .providers
            .iter()
            .map(|p| (p.id.clone(), (p.name.clone(), p.enabled)))
            .collect();
        let budgets = provider_budgets(&config, &today_records);
        (credential_specs(&config), budgets, meta)
    };
    let quota = quota_summary(&state).await;
    let quota_rows = quota_by_credential(&quota);
    let credentials: Vec<Value> = usage::by_credential(&records, &specs)
        .into_iter()
        .map(|row| {
            let mut value = serde_json::to_value(&row).unwrap_or(json!({}));
            let key = (row.provider.clone(), row.credential.clone());
            if let Some(window) = quota_rows.get(&key) {
                value["quota"] = window.clone();
            }
            if let Some(budget) = budgets.get(&row.provider) {
                value["budget"] = budget.clone();
            }
            if let Some((name, enabled)) = provider_meta.get(&row.provider) {
                value["provider_name"] = json!(name);
                value["provider_enabled"] = json!(enabled);
            }
            value
        })
        .collect();

    Json(json!({
        "storage": if use_sqlite { "sqlite" } else { "jsonl" },
        "currency": currency,
        "totals": totals_json,
        "by_model": by_model_json,
        "by_provider": by_provider_json,
        "by_provider_costs": by_provider_costs,
        "by_key_speed": usage::by_provider_key(&records),
        "credentials": credentials,
        "by_agent": by_agent_json,
        "by_key": by_key_json,
        "by_provider_key": by_provider_key_json,
        "by_caller_key": by_caller_key_json,
        "by_project": by_project_json,
        "by_day": by_day_json,
        "by_session": by_session_json,
        "requests_timeline": requests_timeline,
        "context": context,
        "quota": quota,
        "recent": recent,
    }))
}

/// The quota summary for the Usage page's Quota panel.
///
/// Session-backed providers list **each saved account with its own windows**
/// — the vendor's quota and sign-in state are per account, not per provider.
/// Every other provider bills by token (no window to run out of) and is
/// listed as unlimited.
async fn quota_summary(state: &AppState) -> Value {
    /// Which vendor endpoint a pool account's quota comes from.
    #[derive(Clone, Copy)]
    enum Vendor {
        WorkBuddy,
        QwenWork,
    }

    struct Slot {
        row: usize,
        provider: String,
        provider_name: String,
        account: String,
        user: String,
        vendor: Vendor,
    }

    // Collect first, fetch later: the fetches hit the vendors over the
    // network, so they run concurrently and outside the config lock. Rows
    // are emitted in provider order; each account's row is reserved here as
    // a placeholder and patched once its fetch lands.
    let mut rows: Vec<Value> = Vec::new();
    let mut slots: Vec<Slot> = Vec::new();
    {
        let config = state.config.read().await;
        for provider in &config.providers {
            if !provider.uses_session() {
                rows.push(json!({
                    "provider": provider.id,
                    "name": provider.name,
                    "kind": "token",
                    "windows": [],
                    "unlimited": true,
                }));
                continue;
            }
            // The accounts the pool holds, by slot name: the vendor's quota is
            // per account, so every one of them gets its own row.
            let pool: Vec<(String, String)> = match provider.auth {
                Some(crate::config::AuthKind::WorkBuddy) => crate::workbuddy::read_pool()
                    .map(|p| {
                        p.accounts
                            .into_iter()
                            .map(|(name, f)| (name, crate::mask::person(&f.account.nickname)))
                            .collect()
                    })
                    .unwrap_or_default(),
                Some(crate::config::AuthKind::QwenWork) => crate::qwen::login::read_pool()
                    .map(|p| {
                        p.accounts
                            .into_iter()
                            .map(|(name, f)| (name, crate::mask::person(&f.account.nickname)))
                            .collect()
                    })
                    .unwrap_or_default(),
                _ => Vec::new(),
            };
            if pool.is_empty() {
                rows.push(json!({
                    "provider": provider.id,
                    "name": provider.name,
                    "kind": "token",
                    "windows": [],
                    "unlimited": true,
                    "error": "no account signed in",
                }));
                continue;
            }
            let vendor = match provider.auth {
                Some(crate::config::AuthKind::WorkBuddy) => Some(Vendor::WorkBuddy),
                Some(crate::config::AuthKind::QwenWork) => Some(Vendor::QwenWork),
                _ => None,
            };
            let Some(vendor) = vendor else { continue };
            for (name, holder) in pool {
                rows.push(Value::Null);
                slots.push(Slot {
                    row: rows.len() - 1,
                    provider: provider.id.clone(),
                    provider_name: provider.name.clone(),
                    account: name,
                    user: holder,
                    vendor,
                });
            }
        }
    }
    let fetches = slots.iter().map(|slot| async move {
        let error_row = |err: String| {
            json!({
                "provider": slot.provider,
                "account": slot.account,
                "name": slot.provider_name,
                "kind": "token",
                "user": slot.user,
                "windows": [],
                "unlimited": true,
                "error": err,
            })
        };
        match slot.vendor {
            Vendor::WorkBuddy => match crate::workbuddy::quota_for(&slot.account).await {
                Ok(q) => json!({
                    "provider": slot.provider,
                    "account": slot.account,
                    "name": q.name,
                    "kind": q.kind,
                    "user": slot.user,
                    "windows": q.windows.iter().map(|w| json!({
                        "name": w.name,
                        "used": w.used,
                        "remaining": w.remaining,
                        "resets_at": w.resets_at,
                        "display": w.display,
                        "unit": w.unit,
                        "unlimited": w.unlimited(),
                        "holds_why": w.holds_why,
                    })).collect::<Vec<_>>(),
                    "unlimited": false,
                    "read_at": q.read_at,
                }),
                Err(err) => error_row(err.to_string()),
            },
            Vendor::QwenWork => match crate::qwen::login::session_of(&slot.account) {
                Ok(session) => match crate::qwen::client::account_quota(&session).await {
                    Ok(q) => json!({
                        "provider": slot.provider,
                        "account": slot.account,
                        "name": "QwenWork（千问办公）",
                        "kind": "subscription",
                        "user": slot.user,
                        "windows": [{
                            "name": "Credits",
                            "used": Value::Null,
                            "remaining": q.pools.iter().map(|p| p.balance).sum::<f64>(),
                            "resets_at": q.resets_at,
                            "display": q.display,
                            "unit": "credits",
                            "unlimited": false,
                            "holds_why": if q.empty { Some("balance is zero".to_string()) } else { None },
                        }],
                        "unlimited": false,
                        "read_at": chrono::Utc::now().to_rfc3339(),
                    }),
                    Err(err) => error_row(err.to_string()),
                },
                Err(err) => error_row(err.to_string()),
            },
        }
    });
    for (slot, value) in slots
        .iter()
        .zip(futures_util::future::join_all(fetches).await)
    {
        rows[slot.row] = value;
    }
    json!(rows)
}

/// Every credential the live config can spend through: each stored API key
/// of a key-based provider, and each saved account slot of a session-backed
/// one. The shared implementation lives in `usage` so the gateway's own
/// usage endpoint and the console cannot disagree about who a credential is.
fn credential_specs(config: &Config) -> Vec<usage::CredentialSpec> {
    usage::CredentialSpec::from_config(config)
}

/// Join the vendor's live quota windows onto credentials by (provider,
/// account slot). Token-billed providers have no window and get no entry.
fn quota_by_credential(quota: &Value) -> BTreeMap<(String, String), Value> {
    let mut out = BTreeMap::new();
    let Some(rows) = quota.as_array() else {
        return out;
    };
    for row in rows {
        let provider = row["provider"].as_str().unwrap_or_default();
        let account = row["account"].as_str().unwrap_or_default();
        let windows = row["windows"].as_array().cloned().unwrap_or_default();
        let Some(window) = windows
            .iter()
            .find(|w| !w["unlimited"].as_bool().unwrap_or(false))
        else {
            continue;
        };
        let used = window["used"].as_f64().unwrap_or(0.0);
        let remaining = window["remaining"].as_f64().unwrap_or(0.0);
        out.insert(
            (provider.to_string(), account.to_string()),
            json!({
                "used": used,
                "remaining": remaining,
                "capacity": used + remaining,
                "unit": window["unit"].as_str().unwrap_or("credits"),
                "display": window["display"].as_str().unwrap_or(""),
                "resets_at": window["resets_at"],
                "window": window["name"].as_str().unwrap_or("quota"),
                "windows": windows.len(),
                "error": row["error"],
            }),
        );
    }
    out
}

/// The provider's daily token budget, spent from `usage.db` today (UTC).
/// The display reads the ledger (the durable truth); enforcement uses the
/// in-process rolling counter, so a restart can make the two differ until
/// the next request — the ledger is the number the console shows.
fn provider_budgets(config: &Config, today: &[usage::UsageRecord]) -> BTreeMap<String, Value> {
    let by_provider = usage::group_by(today, |r| r.provider.clone());
    let spent: BTreeMap<String, u64> = by_provider
        .iter()
        .map(|(id, t)| {
            (
                id.clone(),
                t.input_tokens + t.output_tokens + t.cache_read_tokens + t.cache_write_tokens,
            )
        })
        .collect();
    config
        .providers
        .iter()
        .filter_map(|p| {
            let limit = p.daily_tokens.filter(|n| *n > 0)?;
            let used = spent.get(&p.id).copied().unwrap_or(0);
            Some((
                p.id.clone(),
                json!({
                    "limit": limit,
                    "used": used,
                    "remaining": limit.saturating_sub(used),
                    "used_pct": (used as f64 / limit as f64).min(1.0),
                    "exhausted": used >= limit,
                }),
            ))
        })
        .collect()
}

// ---------------------------------------------------------------- projects --

/// One project row on the Usage page: the registry entry joined with what
/// the period's requests charged it.
#[derive(serde::Serialize)]
struct ProjectRow {
    id: String,
    name: String,
    color: String,
    created_at: String,
    budget_tokens: Option<u64>,
    budget_cost: Option<f64>,
    requests: u64,
    failed: u64,
    input_tokens: u64,
    output_tokens: u64,
    cost_usd: f64,
    credits: f64,
    last_seen: String,
}

async fn project_rows(state: &AppState, days: i64) -> Vec<ProjectRow> {
    let cutoff = (chrono::Utc::now() - chrono::Duration::days(days)).to_rfc3339();
    let records: Vec<usage::UsageRecord> = if let Some(store) = &state.sqlite {
        store.all_since(&cutoff)
    } else {
        usage::read_all(&state.usage_path())
            .into_iter()
            .filter(|r| r.time.as_str() >= cutoff.as_str())
            .collect()
    };
    type ProjectUsage = (u64, u64, u64, u64, f64, f64, String);
    let mut usage_by_project: BTreeMap<String, ProjectUsage> = BTreeMap::new();
    for r in &records {
        let Some(project) = &r.project else { continue };
        let entry = usage_by_project
            .entry(project.clone())
            .or_insert_with(|| (0, 0, 0, 0, 0.0, 0.0, String::new()));
        entry.0 += 1;
        if !r.ok {
            entry.1 += 1;
            continue;
        }
        entry.2 += r.input_tokens;
        entry.3 += r.output_tokens;
        if let Some(usd) = r.cost_usd {
            entry.4 += usd;
        }
        if let Some(c) = r.credits {
            entry.5 += c;
        }
        if r.time.as_str() > entry.6.as_str() {
            entry.6 = r.time.clone();
        }
    }
    let registry = crate::projects::load();
    let mut rows: Vec<ProjectRow> = Vec::new();
    for (id, project) in &registry.projects {
        let (requests, failed, input_tokens, output_tokens, cost_usd, credits, last_seen) =
            usage_by_project.remove(id).unwrap_or_default();
        rows.push(ProjectRow {
            id: id.clone(),
            name: project.display_name().to_string(),
            color: project.color.clone(),
            created_at: project.created_at.clone(),
            budget_tokens: project.budget_tokens,
            budget_cost: project.budget_cost,
            requests,
            failed,
            input_tokens,
            output_tokens,
            cost_usd,
            credits,
            last_seen,
        });
    }
    // A directory usage knows but the registry lost (a cleared projects.json)
    // still gets a row: the data is honest even when the registry is behind.
    for (id, (requests, failed, input_tokens, output_tokens, cost_usd, credits, last_seen)) in
        usage_by_project
    {
        rows.push(ProjectRow {
            id: id.clone(),
            name: id.clone(),
            color: "#9ef0bf".to_string(),
            created_at: String::new(),
            budget_tokens: None,
            budget_cost: None,
            requests,
            failed,
            input_tokens,
            output_tokens,
            cost_usd,
            credits,
            last_seen,
        });
    }
    rows.sort_by(|a, b| {
        b.cost_usd
            .total_cmp(&a.cost_usd)
            .then(b.requests.cmp(&a.requests))
    });
    rows
}

/// The project registry with the period's spend, for the Usage page.
async fn api_projects(
    State(state): State<AppState>,
    axum::extract::Query(query): axum::extract::Query<BTreeMap<String, String>>,
) -> Json<Value> {
    let (days, _) = usage_query(&query);
    let rows = project_rows(&state, days).await;
    Json(json!({ "projects": rows }))
}

/// Rename a project, recolor it, or set or clear its budgets.
async fn api_update_project(
    State(state): State<AppState>,
    axum::extract::Query(query): axum::extract::Query<BTreeMap<String, String>>,
    axum::Json(patch): axum::Json<crate::projects::ProjectPatch>,
) -> Response {
    let Some(id) = query.get("id").cloned() else {
        return (
            axum::http::StatusCode::BAD_REQUEST,
            Json(json!({"error": "id is required"})),
        )
            .into_response();
    };
    let id = urlencoding_decode(&id);
    let ok = crate::projects::patch(&id, &patch);
    if !ok {
        return (
            axum::http::StatusCode::NOT_FOUND,
            Json(json!({"error": "no such project"})),
        )
            .into_response();
    }
    let (days, _) = usage_query(&query);
    let rows = project_rows(&state, days).await;
    Json(json!({ "ok": true, "projects": rows })).into_response()
}

/// Merge one project into another: the records are re-keyed in both stores.
async fn api_merge_projects(
    State(state): State<AppState>,
    axum::extract::Query(query): axum::extract::Query<BTreeMap<String, String>>,
    axum::Json(body): axum::Json<serde_json::Value>,
) -> Response {
    let Some(from) = body.get("from").and_then(Value::as_str) else {
        return (
            axum::http::StatusCode::BAD_REQUEST,
            Json(json!({"error": "from is required"})),
        )
            .into_response();
    };
    let Some(into) = body.get("into").and_then(Value::as_str) else {
        return (
            axum::http::StatusCode::BAD_REQUEST,
            Json(json!({"error": "into is required"})),
        )
            .into_response();
    };
    if !crate::projects::merge(from, into) {
        return (
            axum::http::StatusCode::NOT_FOUND,
            Json(json!({"error": "merge failed: target unknown or same"})),
        )
            .into_response();
    }
    // Re-key the stored records so the history follows the merge.
    merge_project_records(&state, from, into);
    let (days, _) = usage_query(&query);
    let rows = project_rows(&state, days).await;
    Json(json!({ "ok": true, "projects": rows })).into_response()
}

/// Re-key every stored usage record from one project to another.
fn merge_project_records(state: &AppState, from: &str, into: &str) {
    let path = state.usage_path();
    let mut lines = Vec::new();
    {
        let Ok(text) = std::fs::read_to_string(&path) else {
            return;
        };
        for line in text.lines() {
            if let Ok(mut rec) = serde_json::from_str::<usage::UsageRecord>(line) {
                if rec.project.as_deref() == Some(from) {
                    rec.project = Some(into.to_string());
                }
                if let Ok(json) = serde_json::to_string(&rec) {
                    lines.push(json);
                }
            } else {
                lines.push(line.to_string());
            }
        }
    }
    if lines.is_empty() {
        return;
    }
    let _ = std::fs::write(&path, lines.join("\n") + "\n");
    if let Some(store) = &state.sqlite {
        store.rekey_project(from, into);
    }
}

/// Decode a percent-encoded path segment back into a directory. Project ids
/// are directories, so `/api/projects/~%2Fwork%2Facme` names the same project
/// the agent reported. A segment without escapes passes through untouched.
fn urlencoding_decode(segment: &str) -> String {
    let bytes = segment.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
            if let Ok(v) = u8::from_str_radix(hex, 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A small helper the CLI and the page share.
pub fn provider_map(config: &crate::config::Config) -> BTreeMap<String, String> {
    config
        .providers
        .iter()
        .map(|p| (p.id.clone(), p.name.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderMap;

    fn headers_with_host(host: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            axum::http::header::HOST,
            axum::http::HeaderValue::from_str(host).unwrap(),
        );
        headers
    }

    #[test]
    fn an_origin_matching_the_host_is_same_origin() {
        let headers = headers_with_host("127.0.0.1:3426");
        assert!(same_origin("http://127.0.0.1:3426", &headers));
        // The scheme is not compared: a page served over http/https to the
        // same host is the same site as far as this check goes.
        assert!(same_origin("https://127.0.0.1:3426", &headers));
        // Host names are case-insensitive.
        assert!(same_origin(
            "http://LOCALHOST:3426",
            &headers_with_host("localhost:3426")
        ));
        // An origin without a scheme still matches (defensive).
        assert!(same_origin("127.0.0.1:3426", &headers));
    }

    #[test]
    fn a_foreign_origin_is_refused() {
        let headers = headers_with_host("127.0.0.1:3426");
        assert!(!same_origin("http://evil.example.com", &headers));
        assert!(!same_origin("http://127.0.0.1:9999", &headers));
        assert!(!same_origin("http://127.0.0.1.evil.com", &headers));
    }

    #[test]
    fn a_missing_host_header_refuses_everything() {
        let headers = HeaderMap::new();
        assert!(!same_origin("http://127.0.0.1:3426", &headers));
    }

    #[test]
    fn a_new_sign_in_takes_the_first_free_slot() {
        // Nothing taken yet: the first slot is "default".
        assert_eq!(free_slot_name("workbuddy", &[]), "default");
        // "default" is taken: the next free name is used, so the first
        // account is never overwritten.
        assert_eq!(
            free_slot_name("workbuddy", &["default".to_string()]),
            "workbuddy-2"
        );
        assert_eq!(
            free_slot_name(
                "workbuddy",
                &["default".to_string(), "workbuddy-2".to_string()]
            ),
            "workbuddy-3"
        );
        // A gap is filled before a new number is handed out.
        assert_eq!(
            free_slot_name(
                "workbuddy",
                &["default".to_string(), "workbuddy-3".to_string()]
            ),
            "workbuddy-2"
        );
        // Each vendor keeps its own names apart.
        assert_eq!(
            free_slot_name("qwenwork", &["default".to_string()]),
            "qwenwork-2"
        );
    }

    #[test]
    fn the_pool_holds_more_than_two_accounts() {
        // Three accounts side by side: the pool is a map, not a pair.
        let mut accounts = std::collections::BTreeMap::new();
        for name in ["default", "second", "third"] {
            accounts.insert(
                name.to_string(),
                crate::workbuddy::SessionFile {
                    account: crate::workbuddy::Account {
                        uid: format!("uid-{name}"),
                        nickname: name.to_string(),
                        account_type: "personal".to_string(),
                        last_login: true,
                    },
                    auth: crate::workbuddy::Auth {
                        access_token: format!("token-{name}"),
                        refresh_token: format!("refresh-{name}"),
                        token_type: "Bearer".to_string(),
                        expires_at: Some(9_000_000_000_000),
                        refresh_expires_at: None,
                        domain: "www.codebuddy.cn".to_string(),
                        scope: String::new(),
                    },
                },
            );
        }
        let pool = crate::workbuddy::SessionPool {
            active: "third".to_string(),
            accounts,
        };
        assert_eq!(pool.accounts.len(), 3);
        assert_eq!(pool.active, "third");
        assert_eq!(pool.accounts["second"].account.nickname, "second");
        assert_eq!(pool.accounts["third"].auth.access_token, "token-third");
    }
}

#[cfg(test)]
mod setup_tests {
    use super::*;

    /// A completed sign-in must leave the provider wired with the vendor's
    /// models — the user asked to sign in, not to configure anything else.
    #[tokio::test]
    async fn a_finished_signin_wires_the_provider_and_its_models() {
        let dir = std::env::temp_dir().join(format!("local-router-setup-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = std::sync::Arc::new(crate::config::Store::at(dir.join("config.json")));
        store.save(&crate::config::Config::default()).unwrap();
        let state = AppState::load(store).await.unwrap();

        // The provider does not exist yet: signing in creates it.
        assert!(state.config.read().await.provider("workbuddy").is_none());
        wire_session_provider(&state, "workbuddy").await;
        let provider = {
            let config = state.config.read().await;
            config.provider("workbuddy").cloned()
        }
        .expect("the provider is wired");
        assert!(provider.uses_session(), "it authenticates with the session");
        assert!(!provider.models.is_empty(), "the preset models came along");

        let _ = std::fs::remove_dir_all(&dir);
    }
}

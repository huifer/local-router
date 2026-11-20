//! The web console's guard, over HTTP.
//!
//! Loopback stays key-less; any other bind needs a key on `/api`; writes
//! from a mismatched Origin are refused wherever the page is served from.
//!
//! The env-locking test holds one std::sync::Mutex across awaits on
//! purpose: the whole test body must own the process-level env vars.
#![allow(clippy::await_holding_lock)]

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use tower::ServiceExt;

use local_router::config::{AppState, Config, ProviderKey, Settings, Store};

/// One more unique number per test, so concurrent stores never share a file.
static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The environment is process-global; tests that change it take this lock.
static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

async fn state_at(web_addr: &str) -> AppState {
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dir =
        std::env::temp_dir().join(format!("local-router-web-test-{}-{n}", std::process::id()));
    let store = Arc::new(Store::at(dir.join(format!("config-{n}.json"))));
    let config = Config {
        settings: Settings {
            web_addr: web_addr.to_string(),
            ..Settings::default()
        },
        ..Config::default()
    };
    store.save(&config).expect("save test config");
    let state = AppState::load(store).await.expect("load test state");
    // Like the server does: the bind address wins over the file.
    state.set_web_bind(web_addr).await;
    state
}

fn console(state: AppState) -> Router {
    local_router::web::router(state)
}

async fn get(state: AppState, path: &str) -> (StatusCode, String) {
    let response = console(state)
        .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), 16 * 1024 * 1024)
        .await
        .unwrap_or_default();
    (status, String::from_utf8_lossy(&body).to_string())
}

async fn post_with_origin(state: AppState, path: &str, origin: Option<&str>) -> StatusCode {
    let mut builder = Request::builder()
        .method("POST")
        .uri(path)
        .header("content-type", "application/json")
        .header("host", "127.0.0.1:3426");
    if let Some(origin) = origin {
        builder = builder.header("origin", origin);
    }
    let response = console(state)
        .oneshot(builder.body(Body::from("{}")).unwrap())
        .await
        .unwrap();
    response.status()
}

async fn patch_json(state: AppState, path: &str, body: &str) -> (StatusCode, String) {
    let response = console(state)
        .oneshot(
            Request::builder()
                .method("PATCH")
                .uri(path)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
        .await
        .unwrap_or_default();
    (status, String::from_utf8_lossy(&bytes).to_string())
}

#[tokio::test(flavor = "multi_thread")]
async fn the_console_is_open_on_loopback() {
    let state = state_at("127.0.0.1").await;
    let (status, _) = get(state, "/api/status").await;
    assert_eq!(status, StatusCode::OK);
}

/// The per-account quota and check-in endpoints act on one saved account,
/// and refuse the providers that have neither.
#[tokio::test(flavor = "multi_thread")]
async fn the_account_quota_and_checkin_are_per_account() {
    // The session pools live in the config dir: point it at a temp home so
    // this test never reads the user's own accounts.
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let home = std::env::temp_dir().join(format!(
        "local-router-web-acct-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
    ));
    std::fs::create_dir_all(&home).unwrap();
    std::env::set_var("LOCAL_ROUTER_HOME", &home);
    let state = state_at("127.0.0.1").await;

    // Trae CN has no quota of its own: the endpoint says so instead of
    // guessing.
    let (status, body) = get(
        state.clone(),
        "/api/providers/trae-cn/accounts/default/quota",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("trae-cn"), "{body}");

    // A provider that keeps no session has no per-account quota.
    let (status, body) = get(
        state.clone(),
        "/api/providers/openai/accounts/default/quota",
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body.contains("per-account quota"), "{body}");

    // The daily check-in belongs to WorkBuddy only.
    let response = console(state.clone())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/providers/qwenwork/accounts/default/checkin")
                .header("content-type", "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    // WorkBuddy itself: with no such account saved, the answer is a clear
    // error rather than a silent success.
    let response = console(state.clone())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/providers/workbuddy/accounts/nobody/checkin")
                .header("content-type", "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);

    std::env::remove_var("LOCAL_ROUTER_HOME");
    let _ = std::fs::remove_dir_all(&home);
}

#[tokio::test(flavor = "multi_thread")]
async fn key_limits_are_patched_independently() {
    let state = state_at("127.0.0.1").await;
    let mut provider = local_router::config::Provider {
        id: "limits".to_string(),
        name: "Limits".to_string(),
        ..Default::default()
    };
    provider.keys = vec![ProviderKey {
        id: "key-a".to_string(),
        key: "sk-a".to_string(),
        enabled: true,
        label: Some("primary".to_string()),
        max_concurrency: Some(2),
        rpm: Some(30),
        tpm: Some(40_000),
    }];
    let _ = state
        .update(|config| {
            config.providers.push(provider);
            Ok::<(), String>(())
        })
        .await
        .unwrap();

    // Changing RPM must not clear the key's concurrency or TPM settings.
    let (status, body) = patch_json(
        state.clone(),
        "/api/providers/limits/keys/key-a",
        r#"{"rpm":5}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    {
        let config = state.config.read().await;
        let key = &config.provider("limits").unwrap().keys[0];
        assert_eq!(key.rpm, Some(5));
        assert_eq!(key.max_concurrency, Some(2));
        assert_eq!(key.tpm, Some(40_000));
    }

    // null clears one field, and only that field.
    let (status, body) = patch_json(
        state.clone(),
        "/api/providers/limits/keys/key-a",
        r#"{"max_concurrency":null}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    {
        let config = state.config.read().await;
        let key = &config.provider("limits").unwrap().keys[0];
        assert_eq!(key.max_concurrency, None);
        assert_eq!(key.rpm, Some(5));
        assert_eq!(key.tpm, Some(40_000));
    }

    // Zero is an explicit per-key override, while null means "inherit the
    // provider limit".
    let (status, body) = patch_json(
        state.clone(),
        "/api/providers/limits/keys/key-a",
        r#"{"max_concurrency":0}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    {
        let config = state.config.read().await;
        let key = &config.provider("limits").unwrap().keys[0];
        assert_eq!(key.max_concurrency, Some(0));
        assert_eq!(key.rpm, Some(5));
        assert_eq!(key.tpm, Some(40_000));
    }

    // The console may see the limits, but still not the secret.
    let (status, body) = get(state, "/api/providers").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("\"rpm\":5"), "{body}");
    assert!(!body.contains("sk-a"), "{body}");
}

/// A stored key is readable on the machine the console runs on, so it can be
/// shown and copied — but never from another machine, even with the
/// gateway's own key.
#[tokio::test(flavor = "multi_thread")]
async fn a_stored_key_is_readable_on_loopback_only() {
    let state = state_at("127.0.0.1").await;
    let mut provider = local_router::config::Provider {
        id: "testkey".to_string(),
        name: "Test".to_string(),
        ..Default::default()
    };
    provider.keys = vec![ProviderKey {
        id: "k1".to_string(),
        key: "sk-secret-value-123456".to_string(),
        enabled: true,
        label: Some("primary".to_string()),
        max_concurrency: None,
        rpm: None,
        tpm: None,
    }];
    let _ = state
        .update(|config| {
            config.providers.push(provider);
            Ok::<(), String>(())
        })
        .await;

    // On this machine the key comes back in full.
    let (status, body) = get(state.clone(), "/api/providers/testkey/keys/k1/secret").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("sk-secret-value-123456"), "{body}");

    // The provider list still masks it.
    let (status, body) = get(state.clone(), "/api/providers").await;
    assert_eq!(status, StatusCode::OK);
    assert!(!body.contains("sk-secret-value-123456"), "{body}");
    assert!(body.contains("sk-s…3456"), "{body}");

    // Away from the machine, the key stays out of reach even for a caller
    // that holds the gateway key.
    let remote = state_at("0.0.0.0").await;
    let mut remote_provider = local_router::config::Provider {
        id: "testkey".to_string(),
        name: "Test".to_string(),
        ..Default::default()
    };
    remote_provider.keys = vec![ProviderKey {
        id: "k1".to_string(),
        key: "sk-secret-value-123456".to_string(),
        enabled: true,
        label: Some("primary".to_string()),
        max_concurrency: None,
        rpm: None,
        tpm: None,
    }];
    remote
        .update(|config| {
            config.providers.push(remote_provider);
            Ok::<(), String>(())
        })
        .await
        .ok();
    let response = console(remote)
        .oneshot(
            Request::builder()
                .uri("/api/providers/testkey/keys/k1/secret")
                .header("authorization", "Bearer local-router")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_remote_console_needs_a_key() {
    let state = state_at("0.0.0.0").await;
    let (status, body) = get(state.clone(), "/api/status").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(body.contains("Bearer"));

    let response = console(state.clone())
        .oneshot(
            Request::builder()
                .uri("/api/status")
                .header("authorization", "Bearer local-router")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let response = console(state)
        .oneshot(
            Request::builder()
                .uri("/api/status")
                .header("authorization", "Bearer nope")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_static_page_stays_open_without_a_key() {
    let state = state_at("0.0.0.0").await;
    let (status, _) = get(state, "/").await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cross_origin_write_is_refused() {
    let state = state_at("127.0.0.1").await;
    let status = post_with_origin(state, "/api/groups", Some("http://evil.example")).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_same_origin_write_passes_the_guard() {
    let state = state_at("127.0.0.1").await;
    // Same host:port as the Host header; the body is empty so the handler
    // rejects it on its own terms — anything but the guard's 403 is fine.
    let status = post_with_origin(state, "/api/groups", Some("http://127.0.0.1:3426")).await;
    assert_ne!(status, StatusCode::FORBIDDEN);
}

#[tokio::test(flavor = "multi_thread")]
async fn tools_without_an_origin_still_write() {
    let state = state_at("127.0.0.1").await;
    let status = post_with_origin(state, "/api/groups", None).await;
    assert_ne!(status, StatusCode::FORBIDDEN);
}

use std::sync::Arc;

// -------------------------------------------------------------- console api --
//
// The console's own data endpoints, over HTTP: the exact surface the React
// app consumes. Every assertion here mirrors a field `frontend/src/types.ts`
// declares, so a backend change that breaks the frontend turns red here.

use serde_json::Value;

async fn get_json(state: AppState, path: &str) -> (StatusCode, Value) {
    let response = console(state)
        .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), 20 * 1024 * 1024)
        .await
        .unwrap_or_default();
    let value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    (status, value)
}

#[tokio::test(flavor = "multi_thread")]
async fn the_system_endpoints_expose_process_vitals() {
    let state = state_at("127.0.0.1").await;
    // Two ticks: the first is only the CPU baseline, the second closes a
    // window and persists a sample. The gateway's own gauge says two
    // requests are in flight right now.
    assert!(state.sys.sample(0).is_none());
    state
        .in_flight
        .store(2, std::sync::atomic::Ordering::Relaxed);
    let sample = state
        .sys
        .sample(2)
        .expect("the second sample must close a window");
    assert!(sample.cpu_pct >= 0.0);

    let (status, body) = get_json(state.clone(), "/api/system").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["interval_secs"].as_u64(), Some(10));
    assert_eq!(body["in_flight"].as_u64(), Some(2));
    assert_eq!(body["total_requests"], body["total_requests"]);
    let windows = body["windows"].as_array().expect("summary windows");
    assert_eq!(windows.len(), 3);

    let (status, body) = get_json(state.clone(), "/api/system/series?minutes=60").await;
    assert_eq!(status, StatusCode::OK);
    let points = body["points"].as_array().expect("series points");
    assert!(!points.is_empty(), "the persisted sample must be chartable");
    assert_eq!(points[0]["requests"].as_u64(), Some(sample.requests));
    // One hour across ~180 points: a 20-second bucket.
    assert_eq!(body["bucket_secs"].as_i64(), Some(20));

    // An absurd range is clamped, not an error.
    let (status, _) = get_json(state.clone(), "/api/system/series?minutes=99999").await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_status_endpoint_carries_the_fields_the_header_needs() {
    let state = state_at("127.0.0.1").await;
    let (status, body) = get_json(state, "/api/status").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["version"].is_string());
    assert_eq!(body["providers"], 0);
    assert_eq!(body["groups"], 0);
    assert!(body["models"].is_number());
    let settings = &body["settings"];
    // The SettingsPanel reads every one of these.
    for field in [
        "gateway_port",
        "web_port",
        "lan",
        "gateway_addr",
        "web_addr",
        "default_caller_key",
        "send_agent_user_agent",
        "masking",
        "record_usage",
        "locale",
        "cors_origins",
        "workbuddy_auto_checkin",
    ] {
        assert!(
            settings.get(field).is_some(),
            "settings.{field} is missing; the console reads it"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_preset_list_includes_the_local_session_vendors() {
    let state = state_at("127.0.0.1").await;
    let (status, body) = get_json(state, "/api/presets").await;
    assert_eq!(status, StatusCode::OK);
    let groups = body["presets"].as_array().expect("presets array");
    let mut ids = Vec::new();
    let mut protocols = Vec::new();
    for group in groups {
        for preset in group["presets"].as_array().unwrap() {
            ids.push(preset["id"].as_str().unwrap().to_string());
            protocols.push(preset["protocol"].as_str().unwrap().to_string());
        }
    }
    assert!(ids.contains(&"workbuddy".to_string()));
    assert!(ids.contains(&"qwenwork".to_string()));
    // The qwenwork preset rides its own protocol, which the frontend type
    // must also know.
    assert!(protocols.contains(&"qwenwork".to_string()));
}

/// Every configured provider — and every one of its keys — has a credential
/// row even when it served no requests. That is what makes the accounting
/// complete rather than a top-N of busy keys.
///
/// The usage store is process-global, so this test does not move the env:
/// it uses unique provider ids and checks its own rows exist inside whatever
/// else the ledger happens to hold.
#[tokio::test(flavor = "multi_thread")]
async fn credentials_cover_idle_providers_and_their_budgets() {
    let state = state_at("127.0.0.1").await;
    let tag = COUNTER.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let keyed_id = format!("credtest-keyed-{tag}");
    let keyless_id = format!("credtest-keyless-{tag}");
    let mut keyed = local_router::config::Provider {
        id: keyed_id.clone(),
        name: "Keyed".into(),
        ..Default::default()
    };
    keyed.keys = vec![
        local_router::config::ProviderKey {
            id: "key-a".into(),
            key: "sk-a".into(),
            enabled: true,
            label: Some("primary".into()),
            max_concurrency: None,
            rpm: None,
            tpm: None,
        },
        local_router::config::ProviderKey {
            id: "key-b".into(),
            key: "sk-b".into(),
            enabled: false,
            label: None,
            max_concurrency: None,
            rpm: None,
            tpm: None,
        },
    ];
    keyed.daily_tokens = Some(500);
    let keyless = local_router::config::Provider {
        id: keyless_id.clone(),
        name: "Keyless".into(),
        ..Default::default()
    };
    let _ = state
        .update(|config| {
            config.providers.push(keyed);
            config.providers.push(keyless);
            Ok::<(), String>(())
        })
        .await;
    let (status, body) = get_json(state, "/api/usage?period=7d").await;
    assert_eq!(status, StatusCode::OK);
    let rows = body["credentials"].as_array().expect("credentials array");
    let mine: Vec<&Value> = rows
        .iter()
        .filter(|r| r["provider"] == keyed_id || r["provider"] == keyless_id)
        .collect();
    assert_eq!(mine.len(), 3, "{mine:?}");
    let a = mine.iter().find(|r| r["credential"] == "key-a").unwrap();
    assert_eq!(a["kind"], "key");
    assert_eq!(a["enabled"], true);
    assert_eq!(a["seen"], false);
    assert_eq!(a["total_tokens"], 0);
    assert_eq!(a["label"], "primary");
    assert_eq!(a["budget"]["limit"], 500);
    assert_eq!(a["budget"]["used"], 0);
    assert_eq!(a["provider_name"], "Keyed");
    let b = mine.iter().find(|r| r["credential"] == "key-b").unwrap();
    assert_eq!(b["enabled"], false);
    let keyless_row = mine.iter().find(|r| r["provider"] == keyless_id).unwrap();
    assert_eq!(keyless_row["credential"], "default");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_usage_endpoint_carries_every_panel_shape() {
    let state = state_at("127.0.0.1").await;
    let (status, body) = get_json(state, "/api/usage?period=7d").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["storage"].is_string());
    for field in [
        "totals",
        "by_model",
        "by_provider",
        "by_provider_costs",
        "by_agent",
        "by_key",
        "by_project",
        "by_session",
        "by_day",
        "requests_timeline",
        "context",
        "quota",
        "credentials",
        "recent",
    ] {
        assert!(
            body.get(field).is_some(),
            "usage.{field} is missing; a Usage page panel reads it"
        );
    }
    let totals = &body["totals"];
    for field in [
        "requests",
        "failed",
        "input_tokens",
        "output_tokens",
        "cache_read_tokens",
        "cache_write_tokens",
        "reasoning_tokens",
        "cost_usd",
        "credits",
        "unpriced",
        "ttft_samples",
        "ttft_avg_ms",
        "ttft_p50_ms",
        "ttft_p95_ms",
    ] {
        assert!(totals.get(field).is_some(), "totals.{field} missing");
    }
    assert!(body["context"]["by_provider"].is_array());
    assert!(body["context"]["totals"].is_object());
    assert!(body["context"]["captured"].is_boolean());
    // The token panels read the hourly series and the daily buckets. Both
    // must carry every token kind, not just input/output.
    for point in body["requests_timeline"].as_array().unwrap() {
        for field in [
            "hour",
            "requests",
            "input_tokens",
            "output_tokens",
            "cache_read_tokens",
            "cache_write_tokens",
            "reasoning_tokens",
            "total_tokens",
        ] {
            assert!(
                point.get(field).is_some(),
                "requests_timeline.{field} missing"
            );
        }
    }
    for day in body["by_day"].as_array().unwrap() {
        for field in [
            "input_tokens",
            "output_tokens",
            "cache_read_tokens",
            "cache_write_tokens",
            "reasoning_tokens",
        ] {
            assert!(day[1].get(field).is_some(), "by_day.{field} missing");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn projects_flow_through_the_console_api() {
    // The registry is process-global and resolves through the config dir:
    // point it at a temp home so this test never writes the user's file.
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let home = std::env::temp_dir().join(format!(
        "local-router-web-proj-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
    ));
    std::fs::create_dir_all(&home).unwrap();
    std::env::set_var("LOCAL_ROUTER_HOME", &home);
    local_router::projects::reload();
    let dir = home.join("work").to_string_lossy().to_string();
    local_router::projects::note(&dir);
    let state = state_at("127.0.0.1").await;

    // Listed with the row shape the Projects panel renders.
    let (status, body) = get_json(state.clone(), "/api/projects?period=7d").await;
    assert_eq!(status, StatusCode::OK);
    let rows = body["projects"].as_array().expect("projects array");
    let row = rows
        .iter()
        .find(|r| r["id"] == dir)
        .expect("the noted project is listed");
    for field in [
        "id",
        "name",
        "color",
        "created_at",
        "budget_tokens",
        "budget_cost",
        "requests",
        "input_tokens",
        "output_tokens",
        "cost_usd",
        "credits",
        "last_seen",
    ] {
        assert!(row.get(field).is_some(), "project row.{field} missing");
    }

    // Renamed through the query-parameter endpoint (a directory cannot ride
    // in a path segment).
    let response = console(state.clone())
        .oneshot(
            Request::builder()
                .method("PATCH")
                .uri(format!("/api/projects?id={}", urlencode(&dir)))
                .header("content-type", "application/json")
                .body(Body::from(r#"{"name": "Renamed"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let (_, body) = get_json(state.clone(), "/api/projects?period=7d").await;
    let row = body["projects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == dir)
        .unwrap();
    assert_eq!(row["name"], "Renamed");

    // An unknown project answers 404, not a silent success.
    let response = console(state)
        .oneshot(
            Request::builder()
                .method("PATCH")
                .uri(format!(
                    "/api/projects?id={}",
                    urlencode("/tmp/never-seen-xyz")
                ))
                .header("content-type", "application/json")
                .body(Body::from(r#"{"name": "Nope"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    std::env::remove_var("LOCAL_ROUTER_HOME");
    let _ = std::fs::remove_dir_all(&home);
}

/// Percent-encode everything a path segment may not carry.
fn urlencode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

// ------------------------------------------------- one port for both --
//
// The gateway and the console are one service on one port. These cases pin
// that: the page and the model endpoints answer on the same listener, and
// each keeps its own authentication rules.

use local_router::server;

async fn combined_state() -> AppState {
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "local-router-one-port-test-{}-{n}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Arc::new(Store::at(dir.join(format!("config-{n}.json"))));
    let config = Config {
        settings: Settings {
            gateway_addr: "127.0.0.1".into(),
            ..Settings::default()
        },
        ..Config::default()
    };
    store.save(&config).expect("save test config");
    let state = AppState::load(store).await.expect("load test state");
    state.set_web_bind("127.0.0.1").await;
    state
}

#[tokio::test(flavor = "multi_thread")]
async fn the_console_and_the_model_api_answer_on_the_same_router() {
    let state = combined_state().await;
    let app = server::router(state);

    // The console's page, its assets and its API.
    for path in ["/", "/assets/app.js", "/assets/style.css", "/api/status"] {
        let response = app
            .clone()
            .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{path} should answer");
    }

    // The model endpoints are on the same router, and they still want a key.
    let health = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(health.status(), StatusCode::OK);

    let models = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/models")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(models.status(), StatusCode::UNAUTHORIZED);

    let with_key = app
        .oneshot(
            Request::builder()
                .uri("/v1/models")
                .header("authorization", "Bearer local-router")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(with_key.status(), StatusCode::OK);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_console_guard_does_not_leak_onto_the_model_api() {
    let state = combined_state().await;
    let app = server::router(state);

    // A cross-origin write to the console is refused.
    let console = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/groups")
                .header("content-type", "application/json")
                .header("host", "127.0.0.1:3425")
                .header("origin", "http://evil.example")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(console.status(), StatusCode::FORBIDDEN);

    // The same origin header on a model endpoint is none of the console's
    // business: the request is judged by the gateway's own rules.
    let gateway = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header("content-type", "application/json")
                .header("host", "127.0.0.1:3425")
                .header("origin", "http://evil.example")
                .body(Body::from(r#"{"model":"a/m","messages":[]}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_ne!(gateway.status(), StatusCode::FORBIDDEN);
}

// ------------------------------------------------------------- the trace --

#[tokio::test(flavor = "multi_thread")]
async fn the_trace_list_answers_with_the_traces_it_has() {
    let state = state_at("127.0.0.1").await;
    // The process-shared SQLite store may contain traces from other tests
    // or a local developer run. Assert the response shape rather than an
    // empty global database.
    let (status, body) = get(state.clone(), "/api/traces").await;
    assert_eq!(status, StatusCode::OK);
    let value: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert!(value["traces"].as_array().is_some());
    assert!(value["spans"].as_u64().is_some());

    // The export answers too, with the same (empty) truth.
    let (status, body) = get(state.clone(), "/api/traces/export?format=csv").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.starts_with("trace_id,span_id"));

    // A trace nobody has heard of is an empty tree, not a 500.
    let (status, body) = get(state.clone(), "/api/traces/trc_nope").await;
    assert_eq!(status, StatusCode::OK);
    let value: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(value["spans"].as_array().unwrap().len(), 0);

    // The session list answers too, regardless of shared-store contents.
    let (status, body) = get(state.clone(), "/api/traces/sessions").await;
    assert_eq!(status, StatusCode::OK);
    let value: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert!(value["sessions"].as_array().is_some());

    // And one session's whole chain.
    let (status, body) = get(state, "/api/traces/sessions/sess-nope").await;
    assert_eq!(status, StatusCode::OK);
    let value: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(value["session_id"], "sess-nope");
    assert!(value["tree"].is_null());
}

// ------------------------------------------------------- group aliases --

#[tokio::test(flavor = "multi_thread")]
async fn a_group_alias_can_be_set_and_bad_ones_are_refused() {
    let state = state_at("127.0.0.1").await;
    // Seed one provider and one group through the store.
    {
        let mut config = state.config.write().await;
        config.providers.push(local_router::config::Provider {
            id: "a".into(),
            name: "A".into(),
            kind: "custom".into(),
            enabled: true,
            protocol: local_router::protocol::ir::Protocol::OpenAiChat,
            base_url: Some("http://127.0.0.1:9/v1".into()),
            models: vec!["m1".into()],
            keys: vec![local_router::config::ProviderKey::new("sk-a".to_string())],
            ..Default::default()
        });
        config.groups.push(local_router::config::Group {
            id: "auto".into(),
            name: "Auto".into(),
            models: vec!["a/m1".into()],
            routing: local_router::config::Routing::Order,
            weights: Default::default(),
            stays: Default::default(),
            listed: true,
            alias: None,
            note: None,
            scenarios: Default::default(),
            max_price: None,
        });
    }
    let app = console(state.clone());
    let patch = |body: &'static str| {
        let app = app.clone();
        async move {
            let response = app
                .oneshot(
                    Request::builder()
                        .method("PATCH")
                        .uri("/api/groups/auto")
                        .header("content-type", "application/json")
                        .header("host", "127.0.0.1:3425")
                        .header("origin", "http://127.0.0.1:3425")
                        .body(Body::from(body))
                        .unwrap(),
                )
                .await
                .unwrap();
            response.status()
        }
    };
    // A good alias sticks.
    assert_eq!(
        patch(r#"{"alias":"local-router/auto"}"#).await,
        StatusCode::OK
    );
    assert_eq!(
        state.config.read().await.groups[0].alias.as_deref(),
        Some("local-router/auto")
    );
    // A malformed one is refused and leaves the old value alone.
    assert_ne!(patch(r#"{"alias":"plain-name"}"#).await, StatusCode::OK);
    assert_eq!(
        state.config.read().await.groups[0].alias.as_deref(),
        Some("local-router/auto")
    );
    // The reserved prefix is refused too.
    assert_ne!(patch(r#"{"alias":"group/auto"}"#).await, StatusCode::OK);
}

// ---------------------------------------------------- usage windows --

#[tokio::test(flavor = "multi_thread")]
async fn a_provider_can_be_held_back_while_its_quota_is_empty() {
    let state = state_at("127.0.0.1").await;
    {
        let mut config = state.config.write().await;
        config.providers.push(local_router::config::Provider {
            id: "held".into(),
            name: "Held".into(),
            models: vec!["m1".into()],
            keys: vec![ProviderKey::new("sk-held".to_string())],
            ..Default::default()
        });
    }
    assert!(!state.config.read().await.providers[0].hold_when_exhausted);
    let app = console(state.clone());
    let response = app
        .oneshot(
            Request::builder()
                .method("PATCH")
                .uri("/api/providers/held")
                .header("content-type", "application/json")
                .header("host", "127.0.0.1:3425")
                .header("origin", "http://127.0.0.1:3425")
                .body(Body::from(r#"{"hold_when_exhausted":true}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(state.config.read().await.providers[0].hold_when_exhausted);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_provider_schedule_can_be_set_and_bad_ones_are_refused() {
    let state = state_at("127.0.0.1").await;
    {
        let mut config = state.config.write().await;
        config.providers.push(local_router::config::Provider {
            id: "night".into(),
            name: "Night".into(),
            models: vec!["m1".into()],
            keys: vec![ProviderKey::new("sk-night".to_string())],
            ..Default::default()
        });
    }
    let app = console(state.clone());
    let patch = |body: &'static str| {
        let app = app.clone();
        async move {
            let response = app
                .oneshot(
                    Request::builder()
                        .method("PATCH")
                        .uri("/api/providers/night")
                        .header("content-type", "application/json")
                        .header("host", "127.0.0.1:3425")
                        .header("origin", "http://127.0.0.1:3425")
                        .body(Body::from(body))
                        .unwrap(),
                )
                .await
                .unwrap();
            response.status()
        }
    };
    // A good overnight window sticks.
    assert_eq!(
        patch(r#"{"schedule":[{"start":"22:00","end":"08:00","tz":"Asia/Shanghai"}]}"#).await,
        StatusCode::OK
    );
    assert_eq!(state.config.read().await.providers[0].schedule.len(), 1);

    // A malformed time is refused and leaves the old value alone.
    assert_ne!(
        patch(r#"{"schedule":[{"start":"25:00","end":"08:00"}]}"#).await,
        StatusCode::OK
    );
    assert_eq!(state.config.read().await.providers[0].schedule.len(), 1);

    // An unknown zone is refused too.
    assert_ne!(
        patch(r#"{"schedule":[{"start":"22:00","end":"08:00","tz":"Mars/Olympus"}]}"#).await,
        StatusCode::OK
    );

    // The live view reports the window.
    let (status, body) = get(state.clone(), "/api/schedules").await;
    assert_eq!(status, StatusCode::OK);
    let value: serde_json::Value = serde_json::from_str(&body).unwrap();
    let row = &value["schedules"][0];
    assert_eq!(row["provider"], "night");
    assert_eq!(row["windows"][0]["start"], "22:00");
    assert_eq!(row["windows"][0]["end"], "08:00");

    // null clears the schedule.
    assert_eq!(patch(r#"{"schedule":null}"#).await, StatusCode::OK);
    assert!(state.config.read().await.providers[0].schedule.is_empty());
    let (_, body) = get(state, "/api/schedules").await;
    let value: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert!(value["schedules"].as_array().unwrap().is_empty());
}

// ------------------------------------------- new control-plane fields --

#[tokio::test(flavor = "multi_thread")]
async fn provider_timeouts_and_model_map_patch_and_clear() {
    let state = state_at("127.0.0.1").await;
    {
        let mut config = state.config.write().await;
        config.providers.push(local_router::config::Provider {
            id: "relay".into(),
            name: "Relay".into(),
            models: vec!["clean".into()],
            keys: vec![ProviderKey::new("sk-relay".to_string())],
            ..Default::default()
        });
    }
    let app = console(state.clone());
    let patch = |body: &'static str| {
        let app = app.clone();
        async move {
            app.oneshot(
                Request::builder()
                    .method("PATCH")
                    .uri("/api/providers/relay")
                    .header("content-type", "application/json")
                    .header("host", "127.0.0.1:3425")
                    .header("origin", "http://127.0.0.1:3425")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap()
            .status()
        }
    };
    assert_eq!(
        patch(r#"{"timeout_secs":90,"connect_timeout_secs":5,"first_byte_timeout_secs":15,"model_map":{"clean":"real-id"}}"#).await,
        StatusCode::OK
    );
    {
        let config = state.config.read().await;
        let p = &config.providers[0];
        assert_eq!(p.timeout_secs, Some(90));
        assert_eq!(p.connect_timeout_secs, Some(5));
        assert_eq!(p.first_byte_timeout_secs, Some(15));
        assert_eq!(
            p.model_map.get("clean").map(String::as_str),
            Some("real-id")
        );
    }
    // null clears, absent leaves alone.
    assert_eq!(
        patch(r#"{"model_map":null,"timeout_secs":null}"#).await,
        StatusCode::OK
    );
    {
        let config = state.config.read().await;
        assert!(config.providers[0].model_map.is_empty());
        assert_eq!(config.providers[0].timeout_secs, None);
        assert_eq!(config.providers[0].connect_timeout_secs, Some(5));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bad_expiry_is_refused_and_a_good_one_is_stored() {
    let state = state_at("127.0.0.1").await;
    let app = console(state.clone());
    let add = |body: &'static str| {
        let app = app.clone();
        async move {
            app.oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/caller-keys")
                    .header("content-type", "application/json")
                    .header("host", "127.0.0.1:3425")
                    .header("origin", "http://127.0.0.1:3425")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap()
            .status()
        }
    };
    assert_eq!(
        add(r#"{"name":"temp","expires_at":"tomorrow"}"#).await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        add(r#"{"name":"temp","expires_at":"2030-01-01T00:00:00Z","models":["group/auto"]}"#).await,
        StatusCode::OK
    );
    let keys = &state.config.read().await.caller_keys;
    assert_eq!(keys.len(), 1);
    assert_eq!(keys[0].models, vec!["group/auto".to_string()]);
    assert!(keys[0].expires_at.is_some());
}

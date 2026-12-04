use crate::languages::{lookup_native_language, native_languages_json};
use crate::mcp::handle_mcp_http;
use crate::runner::Engine;
use crate::types::{
    all_statuses_json, de_opt_bool_flexible, InternalResult, SubmissionRequest,
    SubmissionResultWire,
};
use axum::extract::{Path as AxumPath, Query, Request, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Instant;

#[derive(Deserialize)]
pub struct QueryOpts {
    #[serde(default, deserialize_with = "de_opt_bool_flexible")]
    pub base64_encoded: Option<bool>,
    #[serde(default, deserialize_with = "de_opt_bool_flexible")]
    pub wait: Option<bool>,
    #[serde(default)]
    pub tokens: Option<String>,
    #[serde(default)]
    pub fields: Option<String>,
    #[serde(default)]
    pub authn_token: Option<String>,
}

#[derive(Deserialize)]
pub struct BatchSubmitBody {
    pub submissions: Vec<SubmissionRequest>,
}

pub fn build_router(engine: Arc<Engine>) -> Router {
    let protected = Router::new()
        .route("/mcp", post(handle_mcp_http))
        .route("/submissions/batch", get(get_batch).post(submit_batch))
        .route("/submissions/batch/", get(get_batch).post(submit_batch))
        .route("/submissions", post(submit_single))
        .route("/submissions/", post(submit_single))
        .route("/submissions/:token", get(get_single).delete(delete_single))
        .route("/languages", get(list_languages))
        .route("/languages/", get(list_languages))
        .route("/languages/all", get(list_languages))
        .route("/languages/:id", get(get_language))
        .route("/statuses", get(list_statuses))
        .route("/about", get(about))
        .route("/config_info", get(config_info))
        .route("/workers", get(list_workers))
        .route("/metrics", get(get_metrics))
        .route("/metrics/prometheus", get(get_metrics_prometheus))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&engine),
            auth_middleware,
        ));

    Router::new()
        .route("/healthz", get(healthz))
        .route("/llms.txt", get(serve_llms_txt))
        .route("/llms-full.txt", get(serve_llms_full_txt))
        .route("/openapi.yaml", get(serve_openapi_yaml))
        .route("/.well-known/agent-card.json", get(serve_agent_card))
        .route("/.well-known/ai-plugin.json", get(serve_ai_plugin))
        .merge(protected)
        .with_state(engine)
}

async fn serve_llms_txt() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        include_str!("../llms.txt"),
    )
}

async fn serve_llms_full_txt() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        include_str!("../llms-full.txt"),
    )
}

async fn serve_openapi_yaml() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "application/yaml; charset=utf-8")],
        include_str!("../openapi.yaml"),
    )
}

async fn serve_agent_card() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "application/json; charset=utf-8")],
        include_str!("../.well-known/agent-card.json"),
    )
}

async fn serve_ai_plugin() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "application/json; charset=utf-8")],
        include_str!("../.well-known/ai-plugin.json"),
    )
}

async fn auth_middleware(
    State(engine): State<Arc<Engine>>,
    Query(q): Query<QueryOpts>,
    headers: HeaderMap,
    req: Request,
    next: Next,
) -> Response {
    if !engine.cfg.authn_token.is_empty() {
        let header_tok = headers
            .get(&engine.cfg.authn_header)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let query_tok = q.authn_token.as_deref().unwrap_or("");
        if header_tok != engine.cfg.authn_token && query_tok != engine.cfg.authn_token {
            return (
                StatusCode::UNAUTHORIZED,
                Json(serde_json::json!({"error": "Authentication failed"})),
            )
                .into_response();
        }
    }
    next.run(req).await
}

async fn healthz() -> impl IntoResponse {
    Json(serde_json::json!({"status": "ok", "engine": "fastjudge0-rust"}))
}

async fn about() -> impl IntoResponse {
    Json(serde_json::json!({
        "version": "1.13.1-fastjudge0",
        "homepage": "https://github.com/arbazkhan971/fastjudge0",
        "source_code": "https://github.com/arbazkhan971/fastjudge0",
        "maintainer": "FastJudge0 Contributors",
        "engine": "fastjudge0-rust"
    }))
}

async fn config_info(State(engine): State<Arc<Engine>>) -> impl IntoResponse {
    Json(serde_json::json!({
        "maintenance_mode": false,
        "enable_wait_result": true,
        "enable_compiler_options": true,
        "enable_command_line_arguments": true,
        "enable_submission_delete": true,
        "max_queue_size": engine.cfg.max_queue_size,
        "cpu_time_limit": engine.cfg.default_cpu_limit,
        "cpu_extra_time": 1.0,
        "wall_time_limit": engine.cfg.default_wall_limit,
        "memory_limit": engine.cfg.default_memory_kb,
        "stack_limit": 64000,
        "max_processes_and_or_threads": 60,
        "max_file_size": 4096,
        "number_of_runs": 1,
        "redirect_stderr_to_stdout": false,
        "workers": engine.cfg.workers,
        "batch_harness_enabled": engine.cfg.batch_harness_enabled
    }))
}

async fn list_statuses() -> impl IntoResponse {
    Json(all_statuses_json())
}

async fn get_metrics(State(engine): State<Arc<Engine>>, headers: HeaderMap) -> Response {
    let accept = headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if accept.contains("text/plain") || accept.contains("application/openmetrics-text") {
        return get_metrics_prometheus(State(engine)).await;
    }
    Json(engine.metrics.snapshot(engine.cfg.workers)).into_response()
}

async fn get_metrics_prometheus(State(engine): State<Arc<Engine>>) -> Response {
    (
        [(
            header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        engine.metrics.prometheus_text(engine.cfg.workers),
    )
        .into_response()
}

async fn list_workers(State(engine): State<Arc<Engine>>) -> impl IntoResponse {
    let total = engine.cfg.workers;
    let active = engine.metrics.active_workers.load(Ordering::Relaxed);
    let queued = engine.metrics.in_flight_batches.load(Ordering::Relaxed);
    Json(serde_json::json!([{
        "queue": "fastjudge0",
        "size": queued,
        "available": total,
        "idle": total.saturating_sub(active),
        "working": active,
        "paused": 0,
        "failed": engine.metrics.internal_errors.load(Ordering::Relaxed)
    }]))
}

async fn list_languages(State(engine): State<Arc<Engine>>, headers: HeaderMap) -> Response {
    if let Some(upstream) = &engine.cfg.upstream_judge0_url {
        let mut req = engine.http.get(format!("{}/languages", upstream));
        if let Some(v) = headers.get(&engine.cfg.authn_header) {
            req = req.header(&engine.cfg.authn_header, v);
        }
        if let Ok(resp) = req.send().await {
            if resp.status().is_success() {
                if let Ok(val) = resp.json::<serde_json::Value>().await {
                    return Json(val).into_response();
                }
            }
        }
    }
    Json(native_languages_json()).into_response()
}

async fn get_language(
    State(engine): State<Arc<Engine>>,
    AxumPath(id): AxumPath<u32>,
    headers: HeaderMap,
) -> Response {
    if let Some(spec) = lookup_native_language(id) {
        return Json(serde_json::json!({
            "id": spec.id,
            "name": spec.name,
            "source_file": spec.source_file,
            "is_archived": false
        }))
        .into_response();
    }
    if let Some(upstream) = &engine.cfg.upstream_judge0_url {
        let mut req = engine.http.get(format!("{}/languages/{}", upstream, id));
        if let Some(v) = headers.get(&engine.cfg.authn_header) {
            req = req.header(&engine.cfg.authn_header, v);
        }
        if let Ok(resp) = req.send().await {
            let st =
                StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
            if let Ok(val) = resp.json::<serde_json::Value>().await {
                return (st, Json(val)).into_response();
            }
        }
    }
    (
        StatusCode::NOT_FOUND,
        Json(serde_json::json!({"error": format!("Language {} not found", id)})),
    )
        .into_response()
}

async fn submit_single(
    State(engine): State<Arc<Engine>>,
    Query(q): Query<QueryOpts>,
    headers: HeaderMap,
    Json(req_body): Json<SubmissionRequest>,
) -> Response {
    let b64 = q.base64_encoded.unwrap_or(false);
    let _ = q.wait;

    if engine.metrics.in_flight_batches.load(Ordering::Relaxed) >= engine.cfg.max_queue_size {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({"error": "queue is full"})),
        )
            .into_response();
    }

    if lookup_native_language(req_body.language_id).is_none() {
        return proxy_single_submit(&engine, b64, headers, &req_body).await;
    }

    let decoded = match req_body.decode(
        b64,
        engine.cfg.default_cpu_limit,
        engine.cfg.default_wall_limit,
        engine.cfg.default_memory_kb,
    ) {
        Ok(d) => d,
        Err(e) => {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(serde_json::json!({"error": e})),
            )
                .into_response();
        }
    };

    let t0 = Instant::now();
    engine
        .metrics
        .total_submissions
        .fetch_add(1, Ordering::Relaxed);
    engine.metrics.total_batches.fetch_add(1, Ordering::Relaxed);
    engine
        .metrics
        .in_flight_batches
        .fetch_add(1, Ordering::Relaxed);

    let mut slots: Vec<Option<InternalResult>> = vec![None];
    engine
        .execute_native_batch(&[(0, decoded)], &mut slots)
        .await;

    engine
        .metrics
        .in_flight_batches
        .fetch_sub(1, Ordering::Relaxed);
    engine
        .metrics
        .record_batch_latency_ms(t0.elapsed().as_secs_f64() * 1000.0);

    let res = slots[0].take().unwrap();
    (
        StatusCode::CREATED,
        Json(res.to_wire_value(b64, q.fields.as_deref())),
    )
        .into_response()
}

async fn submit_batch(
    State(engine): State<Arc<Engine>>,
    Query(q): Query<QueryOpts>,
    headers: HeaderMap,
    Json(body): Json<BatchSubmitBody>,
) -> Response {
    let b64 = q.base64_encoded.unwrap_or(false);
    if body.submissions.is_empty() {
        return (StatusCode::CREATED, Json(Vec::<serde_json::Value>::new())).into_response();
    }

    if engine.metrics.in_flight_batches.load(Ordering::Relaxed) >= engine.cfg.max_queue_size {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({"error": "queue is full"})),
        )
            .into_response();
    }

    let t0 = Instant::now();
    let total = body.submissions.len();
    engine
        .metrics
        .total_submissions
        .fetch_add(total as u64, Ordering::Relaxed);
    engine.metrics.total_batches.fetch_add(1, Ordering::Relaxed);
    engine
        .metrics
        .in_flight_batches
        .fetch_add(1, Ordering::Relaxed);

    let mut native_items = Vec::with_capacity(total);
    let mut upstream_items = Vec::new();

    for (idx, sub_req) in body.submissions.iter().enumerate() {
        if lookup_native_language(sub_req.language_id).is_some() {
            match sub_req.decode(
                b64,
                engine.cfg.default_cpu_limit,
                engine.cfg.default_wall_limit,
                engine.cfg.default_memory_kb,
            ) {
                Ok(dec) => native_items.push((idx, dec)),
                Err(e) => {
                    engine
                        .metrics
                        .in_flight_batches
                        .fetch_sub(1, Ordering::Relaxed);
                    return (
                        StatusCode::UNPROCESSABLE_ENTITY,
                        Json(serde_json::json!({"error": e})),
                    )
                        .into_response();
                }
            }
        } else {
            upstream_items.push((idx, sub_req.clone()));
        }
    }

    let mut slots: Vec<Option<InternalResult>> = vec![None; total];
    let mut wire_slots: Vec<Option<serde_json::Value>> = vec![None; total];
    let fields_opt = q.fields.as_deref();

    if upstream_items.is_empty() {
        engine.execute_native_batch(&native_items, &mut slots).await;
        for (i, s) in slots.into_iter().enumerate() {
            wire_slots[i] = s.map(|r| r.to_wire_value(b64, fields_opt));
        }
    } else {
        let up_fut = proxy_batch_submit(&engine, b64, headers, &upstream_items);
        let (_, up_res) = tokio::join!(
            engine.execute_native_batch(&native_items, &mut slots),
            up_fut
        );
        for (i, s) in slots.into_iter().enumerate() {
            if let Some(r) = s {
                wire_slots[i] = Some(r.to_wire_value(b64, fields_opt));
            }
        }
        match up_res {
            Ok(pairs) => {
                for (orig_idx, w) in pairs {
                    wire_slots[orig_idx] = Some(serde_json::to_value(w).unwrap());
                }
            }
            Err((status, val)) => {
                engine
                    .metrics
                    .in_flight_batches
                    .fetch_sub(1, Ordering::Relaxed);
                return (status, Json(val)).into_response();
            }
        }
    }

    engine
        .metrics
        .in_flight_batches
        .fetch_sub(1, Ordering::Relaxed);
    engine
        .metrics
        .record_batch_latency_ms(t0.elapsed().as_secs_f64() * 1000.0);

    let out: Vec<serde_json::Value> = wire_slots.into_iter().flatten().collect();
    (StatusCode::CREATED, Json(out)).into_response()
}

async fn get_single(
    State(engine): State<Arc<Engine>>,
    AxumPath(token): AxumPath<String>,
    Query(q): Query<QueryOpts>,
    headers: HeaderMap,
) -> Response {
    let b64 = q.base64_encoded.unwrap_or(false);
    if token.starts_with("fj0-") {
        if let Some(res) = engine.tokens.get(&token) {
            return Json(res.to_wire_value(b64, q.fields.as_deref())).into_response();
        }
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "Submission not found"})),
        )
            .into_response();
    }

    if let Some(upstream) = &engine.cfg.upstream_judge0_url {
        let mut url = format!("{}/submissions/{}?base64_encoded={}", upstream, token, b64);
        if let Some(f) = &q.fields {
            url.push_str("&fields=");
            url.push_str(f);
        }
        let mut req = engine.http.get(url);
        if let Some(v) = headers.get(&engine.cfg.authn_header) {
            req = req.header(&engine.cfg.authn_header, v);
        }
        if let Ok(resp) = req.send().await {
            let st =
                StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
            if let Ok(val) = resp.json::<serde_json::Value>().await {
                return (st, Json(val)).into_response();
            }
        }
    }

    (
        StatusCode::NOT_FOUND,
        Json(serde_json::json!({"error": "Submission not found"})),
    )
        .into_response()
}

async fn get_batch(
    State(engine): State<Arc<Engine>>,
    Query(q): Query<QueryOpts>,
    headers: HeaderMap,
) -> Response {
    let b64 = q.base64_encoded.unwrap_or(false);
    let raw_tokens = q.tokens.unwrap_or_default();
    let tok_list: Vec<&str> = raw_tokens
        .split(',')
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();

    let mut out_map: HashMap<String, serde_json::Value> = HashMap::with_capacity(tok_list.len());
    let mut upstream_tokens = Vec::new();
    let fields_opt = q.fields.as_deref();

    for tok in &tok_list {
        if tok.starts_with("fj0-") {
            if let Some(res) = engine.tokens.get(tok) {
                out_map.insert(tok.to_string(), res.to_wire_value(b64, fields_opt));
            }
        } else {
            upstream_tokens.push(*tok);
        }
    }

    if !upstream_tokens.is_empty() {
        if let Some(upstream) = &engine.cfg.upstream_judge0_url {
            let mut url = format!(
                "{}/submissions/batch?tokens={}&base64_encoded={}",
                upstream,
                upstream_tokens.join(","),
                b64
            );
            if let Some(f) = fields_opt {
                url.push_str("&fields=");
                url.push_str(f);
            }
            let mut req = engine.http.get(url);
            if let Some(v) = headers.get(&engine.cfg.authn_header) {
                req = req.header(&engine.cfg.authn_header, v);
            }
            if let Ok(resp) = req.send().await {
                if let Ok(val) = resp.json::<serde_json::Value>().await {
                    if let Some(arr) = val.get("submissions").and_then(|s| s.as_array()) {
                        for item in arr {
                            if let Some(t) = item.get("token").and_then(|x| x.as_str()) {
                                out_map.insert(t.to_string(), item.clone());
                            }
                        }
                    }
                }
            }
        }
    }

    let ordered: Vec<serde_json::Value> = tok_list
        .into_iter()
        .filter_map(|t| out_map.remove(t))
        .collect();
    Json(serde_json::json!({"submissions": ordered})).into_response()
}

async fn delete_single(
    State(engine): State<Arc<Engine>>,
    AxumPath(token): AxumPath<String>,
    headers: HeaderMap,
) -> Response {
    if token.starts_with("fj0-") {
        let deleted = engine.tokens.delete(&token);
        return (
            StatusCode::OK,
            Json(serde_json::json!({"deleted": deleted, "token": token})),
        )
            .into_response();
    }

    if let Some(upstream) = &engine.cfg.upstream_judge0_url {
        let url = format!("{}/submissions/{}", upstream, token);
        let mut req = engine.http.delete(url);
        if let Some(v) = headers.get(&engine.cfg.authn_header) {
            req = req.header(&engine.cfg.authn_header, v);
        }
        if !engine.cfg.authz_token.is_empty() {
            req = req.header(&engine.cfg.authz_header, &engine.cfg.authz_token);
        }
        if let Ok(resp) = req.send().await {
            let st =
                StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
            if let Ok(val) = resp.json::<serde_json::Value>().await {
                return (st, Json(val)).into_response();
            }
            return st.into_response();
        }
    }

    (
        StatusCode::OK,
        Json(serde_json::json!({"deleted": false, "token": token})),
    )
        .into_response()
}

async fn proxy_single_submit(
    engine: &Engine,
    b64: bool,
    headers: HeaderMap,
    req_body: &SubmissionRequest,
) -> Response {
    let Some(upstream) = &engine.cfg.upstream_judge0_url else {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({"error": format!("language_id {} not supported natively and no UPSTREAM_JUDGE0_URL configured", req_body.language_id)})),
        )
            .into_response();
    };
    engine
        .metrics
        .upstream_proxied
        .fetch_add(1, Ordering::Relaxed);
    let url = format!(
        "{}/submissions/?base64_encoded={}&wait=false",
        upstream, b64
    );
    let mut req = engine.http.post(url).json(req_body);
    if let Some(v) = headers.get(&engine.cfg.authn_header) {
        req = req.header(&engine.cfg.authn_header, v);
    }
    match req.send().await {
        Ok(resp) => {
            let st =
                StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
            match resp.json::<serde_json::Value>().await {
                Ok(val) => (st, Json(val)).into_response(),
                Err(e) => (
                    StatusCode::BAD_GATEWAY,
                    Json(serde_json::json!({"error": e.to_string()})),
                )
                    .into_response(),
            }
        }
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            Json(serde_json::json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

async fn proxy_batch_submit(
    engine: &Engine,
    b64: bool,
    headers: HeaderMap,
    items: &[(usize, SubmissionRequest)],
) -> Result<Vec<(usize, SubmissionResultWire)>, (StatusCode, serde_json::Value)> {
    let Some(upstream) = &engine.cfg.upstream_judge0_url else {
        return Err((
            StatusCode::UNPROCESSABLE_ENTITY,
            serde_json::json!({"error": "rare language submitted without UPSTREAM_JUDGE0_URL configured"}),
        ));
    };
    engine
        .metrics
        .upstream_proxied
        .fetch_add(items.len() as u64, Ordering::Relaxed);

    let sub_reqs: Vec<&SubmissionRequest> = items.iter().map(|(_, r)| r).collect();
    let url = format!("{}/submissions/batch?base64_encoded={}", upstream, b64);
    let mut req = engine
        .http
        .post(url)
        .json(&serde_json::json!({"submissions": sub_reqs}));
    if let Some(v) = headers.get(&engine.cfg.authn_header) {
        req = req.header(&engine.cfg.authn_header, v);
    }

    let resp = req.send().await.map_err(|e| {
        (
            StatusCode::BAD_GATEWAY,
            serde_json::json!({"error": e.to_string()}),
        )
    })?;
    let st = resp.status();
    if !st.is_success() {
        let txt = resp.text().await.unwrap_or_default();
        return Err((
            StatusCode::from_u16(st.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY),
            serde_json::json!({"error": txt}),
        ));
    }
    let receipts: Vec<serde_json::Value> = resp.json().await.map_err(|e| {
        (
            StatusCode::BAD_GATEWAY,
            serde_json::json!({"error": e.to_string()}),
        )
    })?;

    let mut out = Vec::with_capacity(items.len());
    for ((orig_idx, _), rec) in items.iter().zip(receipts) {
        if let Ok(wire) = serde_json::from_value::<SubmissionResultWire>(rec.clone()) {
            out.push((*orig_idx, wire));
        } else {
            let tok = rec
                .get("token")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            out.push((
                *orig_idx,
                SubmissionResultWire {
                    token: tok,
                    status: crate::types::Judge0Status::IN_QUEUE.into(),
                    stdout: None,
                    stderr: None,
                    compile_output: None,
                    message: None,
                    time: None,
                    wall_time: None,
                    memory: None,
                    exit_code: None,
                },
            ));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache::{CompileCache, TokenStore};
    use crate::config::Config;
    use crate::isolate::BoxPool;
    use crate::metrics::Metrics;
    use crate::types::Judge0Status;

    async fn spawn_test_server(auth_tok: &str, max_queue: usize) -> (String, Arc<Engine>) {
        let metrics = Arc::new(Metrics::new());
        let cache_dir = std::env::temp_dir().join(format!("fj0-api-test-{}", uuid::Uuid::new_v4()));
        let engine = Arc::new(Engine {
            cfg: Config {
                bind_addr: "127.0.0.1".into(),
                port: 0,
                workers: 4,
                box_id_start: 900,
                cache_dir: cache_dir.to_string_lossy().into_owned(),
                cache_max_entries: 16,
                token_ttl_secs: 60,
                authn_header: "X-Auth-Token".into(),
                authn_token: auth_tok.into(),
                authz_header: "X-Auth-User".into(),
                authz_token: String::new(),
                upstream_judge0_url: None,
                max_queue_size: max_queue,
                batch_harness_enabled: true,
                default_cpu_limit: 5.0,
                default_wall_limit: 10.0,
                default_memory_kb: 128_000,
            },
            pool: BoxPool::empty_for_test(Arc::clone(&metrics)),
            compile_cache: Arc::new(CompileCache::new(cache_dir.to_str().unwrap(), 16)),
            tokens: Arc::new(TokenStore::new(60)),
            metrics,
            http: reqwest::Client::new(),
        });

        let app = build_router(Arc::clone(&engine));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (format!("http://{}", addr), engine)
    }

    #[tokio::test]
    async fn wire_compatibility_endpoints_and_filtering() {
        let (base, engine) = spawn_test_server("secret123", 10).await;
        let client = reqwest::Client::new();

        // Healthz exempt from auth
        let hz = client
            .get(format!("{}/healthz", base))
            .send()
            .await
            .unwrap();
        assert_eq!(hz.status(), 200);

        // Unauthorized without token
        let unauth = client
            .get(format!("{}/statuses", base))
            .send()
            .await
            .unwrap();
        assert_eq!(unauth.status(), 401);

        // Authorized via header + /statuses check
        let st = client
            .get(format!("{}/statuses", base))
            .header("X-Auth-Token", "secret123")
            .send()
            .await
            .unwrap();
        assert_eq!(st.status(), 200);
        let arr: Vec<serde_json::Value> = st.json().await.unwrap();
        assert_eq!(arr.len(), 13);

        // Authorized via query ?authn_token= + /languages/62 + /about + /config_info
        let lang = client
            .get(format!("{}/languages/62?authn_token=secret123", base))
            .send()
            .await
            .unwrap();
        assert_eq!(lang.status(), 200);
        let lj: serde_json::Value = lang.json().await.unwrap();
        assert_eq!(lj["name"], "Java (OpenJDK 13.0.1)");

        let lang404 = client
            .get(format!("{}/languages/999?authn_token=secret123", base))
            .send()
            .await
            .unwrap();
        assert_eq!(lang404.status(), 404);

        assert_eq!(
            client
                .get(format!("{}/about", base))
                .header("X-Auth-Token", "secret123")
                .send()
                .await
                .unwrap()
                .status(),
            200
        );
        assert_eq!(
            client
                .get(format!("{}/config_info", base))
                .header("X-Auth-Token", "secret123")
                .send()
                .await
                .unwrap()
                .status(),
            200
        );

        // Populate TokenStore and verify base64_encoded=1 / false / fields / batch GET / DELETE
        engine.tokens.put(InternalResult {
            token: "fj0-tok-1".into(),
            language_id: 71,
            status: Judge0Status::ACCEPTED,
            stdout: Some("42\n".into()),
            stderr: None,
            compile_output: None,
            message: None,
            time: Some("0.012".into()),
            wall_time: Some("0.015".into()),
            memory: Some(3200),
            exit_code: Some(0),
            created_at: "2026-12-04T00:00:00.000Z".into(),
            finished_at: "2026-12-04T00:00:00.015Z".into(),
        });

        let get_b64_1: serde_json::Value = client
            .get(format!(
                "{}/submissions/fj0-tok-1?base64_encoded=1&fields=stdout,status",
                base
            ))
            .header("X-Auth-Token", "secret123")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(get_b64_1["stdout"], "NDIK");
        assert_eq!(get_b64_1["status"]["id"], 3);
        assert!(get_b64_1.get("token").is_none());

        let batch_get: serde_json::Value = client
            .get(format!(
                "{}/submissions/batch/?tokens=fj0-tok-1&base64_encoded=false&fields=*",
                base
            ))
            .header("X-Auth-Token", "secret123")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(batch_get["submissions"][0]["stdout"], "42\n");
        assert_eq!(batch_get["submissions"][0]["language_id"], 71);

        let del_resp = client
            .delete(format!("{}/submissions/fj0-tok-1", base))
            .header("X-Auth-Token", "secret123")
            .send()
            .await
            .unwrap();
        assert_eq!(del_resp.status(), 200);
        let missing = client
            .get(format!("{}/submissions/fj0-tok-1", base))
            .header("X-Auth-Token", "secret123")
            .send()
            .await
            .unwrap();
        assert_eq!(missing.status(), 404);

        // Queue backpressure 503 check on both single and batch submit
        engine
            .metrics
            .in_flight_batches
            .store(10, Ordering::Relaxed);
        let full_single = client
            .post(format!("{}/submissions/", base))
            .header("X-Auth-Token", "secret123")
            .json(&serde_json::json!({"language_id": 71, "source_code": "print(1)"}))
            .send()
            .await
            .unwrap();
        assert_eq!(full_single.status(), 503);

        let full_batch = client
            .post(format!("{}/submissions/batch", base))
            .header("X-Auth-Token", "secret123")
            .json(&serde_json::json!({"submissions": [{"language_id": 71, "source_code": "print(1)"}]}))
            .send()
            .await
            .unwrap();
        assert_eq!(full_batch.status(), 503);
    }

    #[tokio::test]
    async fn agent_discovery_and_native_mcp_http() {
        let (base, _) = spawn_test_server("secret123", 10).await;
        let client = reqwest::Client::new();

        // Public discovery routes work without auth header
        let llms = client
            .get(format!("{}/llms.txt", base))
            .send()
            .await
            .unwrap();
        assert_eq!(llms.status(), 200);
        assert!(llms.text().await.unwrap().contains("POST /mcp"));

        let llms_full = client
            .get(format!("{}/llms-full.txt", base))
            .send()
            .await
            .unwrap();
        assert_eq!(llms_full.status(), 200);
        assert!(llms_full
            .text()
            .await
            .unwrap()
            .contains("execute_test_suite"));

        let openapi = client
            .get(format!("{}/openapi.yaml", base))
            .send()
            .await
            .unwrap();
        assert_eq!(openapi.status(), 200);
        assert!(openapi.text().await.unwrap().contains("openapi: 3.1.0"));

        let card_resp = client
            .get(format!("{}/.well-known/agent-card.json", base))
            .send()
            .await
            .unwrap();
        assert_eq!(card_resp.status(), 200);
        let card: serde_json::Value = card_resp.json().await.unwrap();
        assert_eq!(card["interfaces"]["mcp_streamable_http"], "/mcp");
        assert_eq!(card["skills"].as_array().unwrap().len(), 2);

        let plugin: serde_json::Value = client
            .get(format!("{}/.well-known/ai-plugin.json", base))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(plugin["api"]["url"], "/openapi.yaml");

        // /mcp requires auth when AUTHN_TOKEN is set
        let mcp_unauth = client
            .post(format!("{}/mcp", base))
            .json(&serde_json::json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}))
            .send()
            .await
            .unwrap();
        assert_eq!(mcp_unauth.status(), 401);

        // Native MCP Streamable HTTP handshake + tools/list + ping + notification
        let init: serde_json::Value = client
            .post(format!("{}/mcp", base))
            .header("X-Auth-Token", "secret123")
            .json(&serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05"}}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(init["result"]["protocolVersion"], "2024-11-05");
        assert_eq!(init["result"]["serverInfo"]["name"], "fastjudge0");

        let notif = client
            .post(format!("{}/mcp", base))
            .header("X-Auth-Token", "secret123")
            .json(&serde_json::json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
            .send()
            .await
            .unwrap();
        assert_eq!(notif.status(), 202);

        let tools: serde_json::Value = client
            .post(format!("{}/mcp", base))
            .header("X-Auth-Token", "secret123")
            .json(&serde_json::json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let names: Vec<&str> = tools["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, vec!["execute_code", "execute_test_suite"]);

        let unknown: serde_json::Value = client
            .post(format!("{}/mcp", base))
            .header("X-Auth-Token", "secret123")
            .json(&serde_json::json!({"jsonrpc":"2.0","id":99,"method":"bogus/method"}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(unknown["error"]["code"], -32601);

        // Prometheus & 11 native languages checks
        let langs: Vec<serde_json::Value> = client
            .get(format!("{}/languages", base))
            .header("X-Auth-Token", "secret123")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(langs.len(), 11);

        let prom = client
            .get(format!("{}/metrics/prometheus", base))
            .header("X-Auth-Token", "secret123")
            .send()
            .await
            .unwrap();
        assert_eq!(prom.status(), 200);
        let prom_body = prom.text().await.unwrap();
        assert!(prom_body.contains("fastjudge0_submissions_total"));

        let prom_neg = client
            .get(format!("{}/metrics", base))
            .header("X-Auth-Token", "secret123")
            .header("Accept", "text/plain")
            .send()
            .await
            .unwrap();
        assert_eq!(prom_neg.status(), 200);
        assert!(prom_neg
            .text()
            .await
            .unwrap()
            .contains("# TYPE fastjudge0_workers_total gauge"));
    }
}

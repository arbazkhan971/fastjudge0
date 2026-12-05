use crate::cache::TokenStore;
use crate::callbacks::spawn_callback_delivery;
use crate::languages::{lookup_native_language, native_languages_json};
use crate::mcp::handle_mcp_http;
use crate::metrics::Metrics;
use crate::runner::Engine;
use crate::types::{
    all_statuses_json, de_opt_bool_flexible, utc_now_iso, InternalResult, Judge0Status,
    SubmissionRequest, SubmissionResultWire,
};
use axum::extract::{DefaultBodyLimit, Path as AxumPath, Query, Request, State};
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
use tokio::sync::OwnedSemaphorePermit;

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
    #[serde(default)]
    pub authz_token: Option<String>,
    #[serde(default, deserialize_with = "de_opt_bool_flexible")]
    pub stop_on_first_failure: Option<bool>,
}

#[derive(Deserialize)]
pub struct BatchSubmitBody {
    pub submissions: Vec<SubmissionRequest>,
    #[serde(default)]
    pub stop_on_first_failure: Option<bool>,
}

/// RAII guard tying queue slot admission permit & `in_flight_batches` gauge together,
/// preventing gauge drift even if a request future is cancelled or panics.
pub struct InFlightGuard {
    metrics: Arc<Metrics>,
    _permit: OwnedSemaphorePermit,
}

impl InFlightGuard {
    pub fn new(metrics: Arc<Metrics>, permit: OwnedSemaphorePermit) -> Self {
        metrics.in_flight_batches.fetch_add(1, Ordering::Relaxed);
        Self {
            metrics,
            _permit: permit,
        }
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.metrics
            .in_flight_batches
            .fetch_sub(1, Ordering::Relaxed);
    }
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in ab.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn is_valid_token_str(tok: &str) -> bool {
    !tok.is_empty()
        && tok.len() <= 128
        && tok
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

pub fn build_router(engine: Arc<Engine>) -> Router {
    let protected = Router::new()
        .route("/mcp", post(handle_mcp_http))
        .route("/submissions/batch", get(get_batch).post(submit_batch))
        .route("/submissions/batch/", get(get_batch).post(submit_batch))
        .route("/submissions", post(submit_single))
        .route("/submissions/", post(submit_single))
        .route("/submissions/stream", post(submit_stream))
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
        .route("/ui", get(serve_ui))
        .route("/ui/app.js", get(serve_ui_js))
        .route("/llms.txt", get(serve_llms_txt))
        .route("/llms-full.txt", get(serve_llms_full_txt))
        .route("/openapi.yaml", get(serve_openapi_yaml))
        .route("/.well-known/agent-card.json", get(serve_agent_card))
        .route("/.well-known/ai-plugin.json", get(serve_ai_plugin))
        .merge(protected)
        .layer(DefaultBodyLimit::max(16 * 1024 * 1024))
        .with_state(engine)
}

async fn serve_ui() -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'none'; script-src 'self'; style-src 'unsafe-inline'; connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'",
            ),
            (header::X_FRAME_OPTIONS, "DENY"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        include_str!("ui.html"),
    )
}

async fn serve_ui_js() -> impl IntoResponse {
    (
        [
            (
                header::CONTENT_TYPE,
                "application/javascript; charset=utf-8",
            ),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        include_str!("ui.js"),
    )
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
        if !constant_time_eq(header_tok, &engine.cfg.authn_token)
            && !constant_time_eq(query_tok, &engine.cfg.authn_token)
        {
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
        "version": format!("1.13.1-fastjudge0-{}", env!("CARGO_PKG_VERSION")),
        "homepage": "https://arbazkhan971.github.io/fastjudge0/",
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
        "max_batch_size": engine.cfg.max_batch_size,
        "max_output_bytes": engine.cfg.max_output_bytes,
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
        "use_cg": engine.pool.use_cg,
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
    if accept.contains("application/openmetrics-text") {
        return (
            [(
                header::CONTENT_TYPE,
                "application/openmetrics-text; version=1.0.0; charset=utf-8",
            )],
            engine.metrics.prometheus_text(engine.cfg.workers, true),
        )
            .into_response();
    }
    if accept.contains("text/plain") {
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
        engine.metrics.prometheus_text(engine.cfg.workers, false),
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
        "failed": engine.metrics.internal_errors.load(Ordering::Relaxed),
        "unhealthy_boxes": engine.metrics.unhealthy_boxes.load(Ordering::Relaxed)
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
    let wait_sync = q.wait.unwrap_or(true);

    let Ok(permit) = engine.admission_sem.clone().try_acquire_owned() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({"error": "queue is full"})),
        )
            .into_response();
    };
    let guard = InFlightGuard::new(Arc::clone(&engine.metrics), permit);

    if lookup_native_language(req_body.language_id).is_none() {
        return proxy_single_submit(&engine, b64, wait_sync, headers, &req_body).await;
    }

    let decoded = match req_body.decode(
        b64,
        engine.cfg.default_cpu_limit,
        engine.cfg.default_wall_limit,
        engine.cfg.default_memory_kb,
        engine.cfg.allow_private_callbacks,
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

    let cb_url = decoded.callback_url.clone();
    engine
        .metrics
        .total_submissions
        .fetch_add(1, Ordering::Relaxed);
    engine.metrics.total_batches.fetch_add(1, Ordering::Relaxed);

    if !wait_sync {
        let tok = TokenStore::new_token();
        let now = utc_now_iso();
        if let Err(e) = engine
            .tokens
            .put_checked(InternalResult {
                token: tok.clone(),
                language_id: decoded.language_id,
                status: Judge0Status::IN_QUEUE,
                stdout: None,
                stderr: None,
                compile_output: None,
                message: None,
                time: None,
                wall_time: None,
                memory: None,
                exit_code: None,
                exit_signal: None,
                created_at: now.clone(),
                finished_at: now,
            })
            .await
        {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(serde_json::json!({"error": e})),
            )
                .into_response();
        }

        let eng = Arc::clone(&engine);
        let tok_c = tok.clone();
        let fields_owned = q.fields.clone();
        tokio::spawn(async move {
            let _g = guard;
            let t0 = Instant::now();
            let mut slots: Vec<Option<InternalResult>> = vec![None];
            eng.execute_native_batch(&[(0, decoded)], &mut slots, false)
                .await;
            if let Some(mut res) = slots[0].take() {
                res.token = tok_c;
                eng.tokens.complete_pending(res.clone()).await;
                if eng.cfg.enable_callbacks {
                    if let Some(url) = cb_url {
                        spawn_callback_delivery(
                            eng.http.clone(),
                            url,
                            res.to_wire_value(true, fields_owned.as_deref()),
                            eng.cfg.allow_private_callbacks,
                        );
                    }
                }
            }
            eng.metrics
                .record_batch_latency_ms(t0.elapsed().as_secs_f64() * 1000.0);
        });

        return (StatusCode::CREATED, Json(serde_json::json!({"token": tok}))).into_response();
    }

    let t0 = Instant::now();
    let mut slots: Vec<Option<InternalResult>> = vec![None];
    engine
        .execute_native_batch(&[(0, decoded)], &mut slots, false)
        .await;
    drop(guard);

    engine
        .metrics
        .record_batch_latency_ms(t0.elapsed().as_secs_f64() * 1000.0);

    let res = slots[0].take().unwrap();
    if engine.cfg.enable_callbacks {
        if let Some(url) = cb_url {
            spawn_callback_delivery(
                engine.http.clone(),
                url,
                res.to_wire_value(true, q.fields.as_deref()),
                engine.cfg.allow_private_callbacks,
            );
        }
    }
    (
        StatusCode::CREATED,
        Json(res.to_wire_value(b64, q.fields.as_deref())),
    )
        .into_response()
}

async fn submit_stream(
    State(engine): State<Arc<Engine>>,
    Query(q): Query<QueryOpts>,
    Json(req_body): Json<SubmissionRequest>,
) -> Response {
    if lookup_native_language(req_body.language_id).is_none() {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({"error": "streaming is supported for native languages only"})),
        )
            .into_response();
    }
    let Ok(permit) = engine.admission_sem.clone().try_acquire_owned() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({"error": "queue is full"})),
        )
            .into_response();
    };
    let guard = InFlightGuard::new(Arc::clone(&engine.metrics), permit);
    let b64 = q.base64_encoded.unwrap_or(false);
    let decoded = match req_body.decode(
        b64,
        engine.cfg.default_cpu_limit,
        engine.cfg.default_wall_limit,
        engine.cfg.default_memory_kb,
        engine.cfg.allow_private_callbacks,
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

    engine
        .metrics
        .total_submissions
        .fetch_add(1, Ordering::Relaxed);
    engine.metrics.total_batches.fetch_add(1, Ordering::Relaxed);

    let stream = async_stream_single(engine, guard, decoded, b64, q.fields);
    (
        [
            (header::CONTENT_TYPE, "text/event-stream; charset=utf-8"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        axum::body::Body::from_stream(stream),
    )
        .into_response()
}

struct RecvStream(tokio::sync::mpsc::Receiver<Result<String, std::convert::Infallible>>);

impl futures_core::Stream for RecvStream {
    type Item = Result<String, std::convert::Infallible>;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        self.0.poll_recv(cx)
    }
}

fn async_stream_single(
    engine: Arc<Engine>,
    guard: InFlightGuard,
    decoded: crate::types::DecodedSubmission,
    b64: bool,
    fields: Option<String>,
) -> impl futures_core::Stream<Item = Result<String, std::convert::Infallible>> {
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<String, std::convert::Infallible>>(4);
    tokio::spawn(async move {
        let _g = guard;
        let _ = tx
            .send(Ok(
                "event: status\ndata: {\"phase\":\"running\"}\n\n".to_string()
            ))
            .await;
        let t0 = Instant::now();
        let cb_url = decoded.callback_url.clone();
        let mut slots: Vec<Option<InternalResult>> = vec![None];
        engine
            .execute_native_batch(&[(0, decoded)], &mut slots, false)
            .await;
        engine
            .metrics
            .record_batch_latency_ms(t0.elapsed().as_secs_f64() * 1000.0);
        if let Some(res) = slots[0].take() {
            let wire = res.to_wire_value(b64, fields.as_deref());
            if engine.cfg.enable_callbacks {
                if let Some(url) = cb_url {
                    spawn_callback_delivery(
                        engine.http.clone(),
                        url,
                        res.to_wire_value(true, fields.as_deref()),
                        engine.cfg.allow_private_callbacks,
                    );
                }
            }
            let payload = serde_json::to_string(&wire).unwrap_or_else(|_| "{}".to_string());
            let _ = tx
                .send(Ok(format!("event: result\ndata: {}\n\n", payload)))
                .await;
        }
    });
    RecvStream(rx)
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
    if body.submissions.len() > engine.cfg.max_batch_size {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({
                "error": format!("batch length {} exceeds MAX_BATCH_SIZE ({})", body.submissions.len(), engine.cfg.max_batch_size)
            })),
        )
            .into_response();
    }

    let Ok(permit) = engine.admission_sem.clone().try_acquire_owned() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({"error": "queue is full"})),
        )
            .into_response();
    };
    let guard = InFlightGuard::new(Arc::clone(&engine.metrics), permit);

    let t0 = Instant::now();
    let total = body.submissions.len();
    engine
        .metrics
        .total_submissions
        .fetch_add(total as u64, Ordering::Relaxed);
    engine.metrics.total_batches.fetch_add(1, Ordering::Relaxed);

    let mut native_items = Vec::with_capacity(total);
    let mut upstream_items = Vec::new();

    for (idx, sub_req) in body.submissions.iter().enumerate() {
        if lookup_native_language(sub_req.language_id).is_some() {
            match sub_req.decode(
                b64,
                engine.cfg.default_cpu_limit,
                engine.cfg.default_wall_limit,
                engine.cfg.default_memory_kb,
                engine.cfg.allow_private_callbacks,
            ) {
                Ok(dec) => native_items.push((idx, dec)),
                Err(e) => {
                    return (
                        StatusCode::UNPROCESSABLE_ENTITY,
                        Json(serde_json::json!({"error": format!("item {}: {}", idx, e)})),
                    )
                        .into_response();
                }
            }
        } else {
            upstream_items.push((idx, sub_req.clone()));
        }
    }

    let mut native_callbacks: HashMap<usize, String> = HashMap::new();
    for (orig_idx, dec) in &native_items {
        if let Some(url) = &dec.callback_url {
            native_callbacks.insert(*orig_idx, url.clone());
        }
    }

    let mut slots: Vec<Option<InternalResult>> = vec![None; total];
    let mut wire_slots: Vec<Option<serde_json::Value>> = vec![None; total];
    let fields_opt = q.fields.as_deref();
    let stop_early = body
        .stop_on_first_failure
        .or(q.stop_on_first_failure)
        .unwrap_or(false);

    if upstream_items.is_empty() {
        engine
            .execute_native_batch(&native_items, &mut slots, stop_early)
            .await;
        for (i, s) in slots.into_iter().enumerate() {
            if let Some(r) = s {
                if engine.cfg.enable_callbacks {
                    if let Some(url) = native_callbacks.remove(&i) {
                        spawn_callback_delivery(
                            engine.http.clone(),
                            url,
                            r.to_wire_value(true, fields_opt),
                            engine.cfg.allow_private_callbacks,
                        );
                    }
                }
                wire_slots[i] = Some(r.to_wire_value(b64, fields_opt));
            }
        }
    } else if stop_early {
        let mut failed = false;
        let mut native_by_idx: HashMap<usize, crate::types::DecodedSubmission> =
            native_items.into_iter().collect();
        let mut upstream_by_idx: HashMap<usize, SubmissionRequest> =
            upstream_items.into_iter().collect();

        for (idx, wire_slot) in wire_slots.iter_mut().enumerate().take(total) {
            if failed {
                let lang_id = native_by_idx
                    .get(&idx)
                    .map(|d| d.language_id)
                    .or_else(|| upstream_by_idx.get(&idx).map(|r| r.language_id))
                    .unwrap_or(0);
                let skipped_at = utc_now_iso();
                let skip = InternalResult {
                    token: TokenStore::new_token(),
                    language_id: lang_id,
                    status: Judge0Status::RUNTIME_OTHER,
                    stdout: None,
                    stderr: None,
                    compile_output: None,
                    message: Some("Skipped (stop_on_first_failure)".to_string()),
                    time: None,
                    wall_time: None,
                    memory: None,
                    exit_code: None,
                    exit_signal: None,
                    created_at: skipped_at.clone(),
                    finished_at: skipped_at,
                };
                if native_by_idx.contains_key(&idx) {
                    engine.tokens.put(skip.clone()).await;
                }
                *wire_slot = Some(skip.to_wire_value(b64, fields_opt));
                continue;
            }

            if let Some(dec) = native_by_idx.remove(&idx) {
                let mut one = vec![None];
                engine
                    .execute_native_batch(&[(0, dec)], &mut one, false)
                    .await;
                if let Some(r) = one[0].take() {
                    if r.status != Judge0Status::ACCEPTED {
                        failed = true;
                    }
                    if engine.cfg.enable_callbacks {
                        if let Some(url) = native_callbacks.remove(&idx) {
                            spawn_callback_delivery(
                                engine.http.clone(),
                                url,
                                r.to_wire_value(true, fields_opt),
                                engine.cfg.allow_private_callbacks,
                            );
                        }
                    }
                    *wire_slot = Some(r.to_wire_value(b64, fields_opt));
                }
            } else if let Some(up_req) = upstream_by_idx.remove(&idx) {
                match proxy_single_wait_val(&engine, b64, fields_opt, &headers, &up_req).await {
                    Ok(val) => {
                        let st_id = val
                            .get("status")
                            .and_then(|s| s.get("id"))
                            .and_then(|i| i.as_u64())
                            .unwrap_or(0);
                        if st_id != 3 {
                            failed = true;
                        }
                        *wire_slot = Some(filter_json_fields(val, fields_opt));
                    }
                    Err((status, val)) => return (status, Json(val)).into_response(),
                }
            }
        }
    } else {
        let up_fut = proxy_batch_submit(&engine, b64, &headers, &upstream_items);
        let (_, up_res) = tokio::join!(
            engine.execute_native_batch(&native_items, &mut slots, stop_early),
            up_fut
        );
        for (i, s) in slots.into_iter().enumerate() {
            if let Some(r) = s {
                if engine.cfg.enable_callbacks {
                    if let Some(url) = native_callbacks.remove(&i) {
                        spawn_callback_delivery(
                            engine.http.clone(),
                            url,
                            r.to_wire_value(true, fields_opt),
                            engine.cfg.allow_private_callbacks,
                        );
                    }
                }
                wire_slots[i] = Some(r.to_wire_value(b64, fields_opt));
            }
        }
        match up_res {
            Ok(pairs) => {
                for (orig_idx, val) in pairs {
                    wire_slots[orig_idx] = Some(val);
                }
            }
            Err((status, val)) => {
                return (status, Json(val)).into_response();
            }
        }
    }

    drop(guard);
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
    if !is_valid_token_str(&token) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "Invalid submission token format"})),
        )
            .into_response();
    }
    let b64 = q.base64_encoded.unwrap_or(false);
    if token.starts_with("fj0-") {
        if let Some(res) = engine.tokens.get(&token).await {
            return Json(res.to_wire_value(b64, q.fields.as_deref())).into_response();
        }
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "Submission not found"})),
        )
            .into_response();
    }

    if let Some(upstream) = &engine.cfg.upstream_judge0_url {
        let Ok(mut url) = reqwest::Url::parse(&format!("{}/submissions/{}", upstream, token))
        else {
            return (
                StatusCode::BAD_GATEWAY,
                Json(serde_json::json!({"error": "invalid upstream url"})),
            )
                .into_response();
        };
        {
            let mut pairs = url.query_pairs_mut();
            pairs.append_pair("base64_encoded", if b64 { "true" } else { "false" });
            if let Some(f) = &q.fields {
                pairs.append_pair("fields", f);
            }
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

    for t in &tok_list {
        if !is_valid_token_str(t) {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": format!("Invalid submission token '{}'", t)})),
            )
                .into_response();
        }
    }

    let mut out_map: HashMap<String, serde_json::Value> = HashMap::with_capacity(tok_list.len());
    let mut upstream_tokens = Vec::new();
    let fields_opt = q.fields.as_deref();

    for tok in &tok_list {
        if tok.starts_with("fj0-") {
            if let Some(res) = engine.tokens.get(tok).await {
                out_map.insert(tok.to_string(), res.to_wire_value(b64, fields_opt));
            }
        } else {
            upstream_tokens.push(*tok);
        }
    }

    if !upstream_tokens.is_empty() {
        if let Some(upstream) = &engine.cfg.upstream_judge0_url {
            if let Ok(mut url) = reqwest::Url::parse(&format!("{}/submissions/batch", upstream)) {
                {
                    let mut pairs = url.query_pairs_mut();
                    pairs.append_pair("tokens", &upstream_tokens.join(","));
                    pairs.append_pair("base64_encoded", if b64 { "true" } else { "false" });
                    if let Some(f) = fields_opt {
                        pairs.append_pair("fields", f);
                    }
                }
                let mut req = engine.http.get(url);
                if let Some(v) = headers.get(&engine.cfg.authn_header) {
                    req = req.header(&engine.cfg.authn_header, v);
                }
                if let Ok(resp) = req.send().await {
                    if let Ok(val) = resp.json::<serde_json::Value>().await {
                        if let Some(arr) = val.get("submissions").and_then(|s| s.as_array()) {
                            for (pos, item) in arr.iter().enumerate() {
                                let key_tok = item
                                    .get("token")
                                    .and_then(|x| x.as_str())
                                    .map(|s| s.to_string())
                                    .or_else(|| upstream_tokens.get(pos).map(|s| (*s).to_string()));
                                if let Some(t) = key_tok {
                                    out_map.insert(t, item.clone());
                                }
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
    Query(q): Query<QueryOpts>,
    headers: HeaderMap,
) -> Response {
    if !engine.cfg.authz_token.is_empty() {
        let header_tok = headers
            .get(&engine.cfg.authz_header)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let query_tok = q.authz_token.as_deref().unwrap_or("");
        if !constant_time_eq(header_tok, &engine.cfg.authz_token)
            && !constant_time_eq(query_tok, &engine.cfg.authz_token)
        {
            return (
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({"error": "Authorization failed for DELETE"})),
            )
                .into_response();
        }
    }

    if !is_valid_token_str(&token) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "Invalid submission token format"})),
        )
            .into_response();
    }

    if token.starts_with("fj0-") {
        match engine.tokens.delete(&token).await {
            Ok(deleted) => {
                return (
                    StatusCode::OK,
                    Json(serde_json::json!({"deleted": deleted, "token": token})),
                )
                    .into_response();
            }
            Err(e) => {
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(serde_json::json!({"error": e})),
                )
                    .into_response();
            }
        }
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

fn filter_json_fields(val: serde_json::Value, fields: Option<&str>) -> serde_json::Value {
    let Some(f_str) = fields else {
        return val;
    };
    let trimmed = f_str.trim();
    if trimmed.is_empty() || trimmed == "*" {
        return val;
    }
    if let serde_json::Value::Object(mut map) = val {
        let wanted: std::collections::HashSet<&str> = trimmed
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        map.retain(|k, _| wanted.contains(k.as_str()));
        serde_json::Value::Object(map)
    } else {
        val
    }
}

fn spawn_proxied_callback_tracker(
    engine: Arc<Engine>,
    token: String,
    cb_url: String,
    auth_header_val: Option<axum::http::HeaderValue>,
) {
    tokio::spawn(async move {
        let Some(upstream) = engine.cfg.upstream_judge0_url.as_ref() else {
            return;
        };
        let Ok(mut url) = reqwest::Url::parse(&format!("{}/submissions/{}", upstream, token))
        else {
            return;
        };
        url.query_pairs_mut().append_pair("base64_encoded", "true");
        for attempt in 0..340u32 {
            let mut req = engine.http.get(url.clone());
            if let Some(ref hv) = auth_header_val {
                req = req.header(&engine.cfg.authn_header, hv);
            }
            if let Ok(resp) = req.send().await {
                if resp.status().is_success() {
                    if let Ok(val) = resp.json::<serde_json::Value>().await {
                        let st_id = val
                            .get("status")
                            .and_then(|s| s.get("id"))
                            .and_then(|i| i.as_u64())
                            .unwrap_or(0);
                        if st_id >= 3 {
                            spawn_callback_delivery(
                                engine.http.clone(),
                                cb_url,
                                val,
                                engine.cfg.allow_private_callbacks,
                            );
                            return;
                        }
                    }
                } else if resp.status().is_client_error() {
                    return;
                }
            }
            let sleep_ms = if attempt < 40 { 250 } else { 1000 };
            tokio::time::sleep(std::time::Duration::from_millis(sleep_ms)).await;
        }
    });
}

async fn sanitize_proxy_request(
    engine: &Engine,
    req_body: &SubmissionRequest,
) -> Result<(SubmissionRequest, Option<String>), String> {
    let mut sanitized = req_body.clone();
    let local_cb = if !engine.cfg.enable_callbacks {
        None
    } else if let Some(u) = sanitized.callback_url.as_deref().map(str::trim) {
        if u.is_empty() {
            None
        } else {
            let _ = crate::callbacks::validate_callback_url(u, engine.cfg.allow_private_callbacks)?;
            Some(u.to_string())
        }
    } else {
        None
    };
    sanitized.callback_url = None;
    Ok((sanitized, local_cb))
}

async fn proxy_single_wait_val(
    engine: &Arc<Engine>,
    b64: bool,
    fields: Option<&str>,
    headers: &HeaderMap,
    req_body: &SubmissionRequest,
) -> Result<serde_json::Value, (StatusCode, serde_json::Value)> {
    let (sanitized, local_cb) = sanitize_proxy_request(engine, req_body)
        .await
        .map_err(|e| {
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                serde_json::json!({"error": e}),
            )
        })?;
    let Some(upstream) = &engine.cfg.upstream_judge0_url else {
        return Err((
            StatusCode::UNPROCESSABLE_ENTITY,
            serde_json::json!({
                "error": format!("language_id {} is not native and UPSTREAM_JUDGE0_URL is not configured", sanitized.language_id)
            }),
        ));
    };
    engine
        .metrics
        .upstream_proxied
        .fetch_add(1, Ordering::Relaxed);
    let mut url = reqwest::Url::parse(&format!("{}/submissions/", upstream)).map_err(|_| {
        (
            StatusCode::BAD_GATEWAY,
            serde_json::json!({"error": "invalid upstream url"}),
        )
    })?;
    {
        let mut pairs = url.query_pairs_mut();
        pairs.append_pair("base64_encoded", if b64 { "true" } else { "false" });
        pairs.append_pair("wait", "true");
        if let Some(f) = fields {
            let trimmed = f.trim();
            if trimmed == "*" {
                pairs.append_pair("fields", "*");
            } else if !trimmed.is_empty() {
                let mut parts: Vec<&str> = trimmed
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .collect();
                if !parts.contains(&"status") {
                    parts.push("status");
                }
                if local_cb.is_some() && !parts.contains(&"token") {
                    parts.push("token");
                }
                pairs.append_pair("fields", &parts.join(","));
            }
        }
    }
    let mut req = engine.http.post(url).json(&sanitized);
    if let Some(v) = headers.get(&engine.cfg.authn_header) {
        req = req.header(&engine.cfg.authn_header, v);
    }
    let resp = req.send().await.map_err(|e| {
        (
            StatusCode::BAD_GATEWAY,
            serde_json::json!({"error": e.without_url().to_string()}),
        )
    })?;
    let st = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let val = resp.json::<serde_json::Value>().await.map_err(|e| {
        (
            StatusCode::BAD_GATEWAY,
            serde_json::json!({"error": e.without_url().to_string()}),
        )
    })?;
    if !st.is_success() {
        return Err((st, val));
    }
    if let Some(cb_url) = local_cb {
        if let Some(tok) = val.get("token").and_then(|t| t.as_str()) {
            spawn_proxied_callback_tracker(
                Arc::clone(engine),
                tok.to_string(),
                cb_url,
                headers.get(&engine.cfg.authn_header).cloned(),
            );
        }
    }
    Ok(val)
}

async fn proxy_single_submit(
    engine: &Arc<Engine>,
    b64: bool,
    wait: bool,
    headers: HeaderMap,
    req_body: &SubmissionRequest,
) -> Response {
    let (sanitized, local_cb) = match sanitize_proxy_request(engine, req_body).await {
        Ok(s) => s,
        Err(e) => {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(serde_json::json!({"error": e})),
            )
                .into_response();
        }
    };
    let Some(upstream) = &engine.cfg.upstream_judge0_url else {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({
                "error": format!("language_id {} is not native and UPSTREAM_JUDGE0_URL is not configured", sanitized.language_id)
            })),
        )
            .into_response();
    };
    engine
        .metrics
        .upstream_proxied
        .fetch_add(1, Ordering::Relaxed);
    let Ok(mut url) = reqwest::Url::parse(&format!("{}/submissions/", upstream)) else {
        return (
            StatusCode::BAD_GATEWAY,
            Json(serde_json::json!({"error": "invalid upstream url"})),
        )
            .into_response();
    };
    {
        let mut pairs = url.query_pairs_mut();
        pairs.append_pair("base64_encoded", if b64 { "true" } else { "false" });
        pairs.append_pair("wait", if wait { "true" } else { "false" });
    }
    let mut req = engine.http.post(url).json(&sanitized);
    if let Some(v) = headers.get(&engine.cfg.authn_header) {
        req = req.header(&engine.cfg.authn_header, v);
    }
    match req.send().await {
        Ok(resp) => {
            let st =
                StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
            match resp.json::<serde_json::Value>().await {
                Ok(val) => {
                    if st.is_success() {
                        if let Some(cb_url) = local_cb {
                            if let Some(tok) = val.get("token").and_then(|t| t.as_str()) {
                                spawn_proxied_callback_tracker(
                                    Arc::clone(engine),
                                    tok.to_string(),
                                    cb_url,
                                    headers.get(&engine.cfg.authn_header).cloned(),
                                );
                            } else if wait {
                                spawn_callback_delivery(
                                    engine.http.clone(),
                                    cb_url,
                                    val.clone(),
                                    engine.cfg.allow_private_callbacks,
                                );
                            }
                        }
                    }
                    (st, Json(val)).into_response()
                }
                Err(e) => (
                    StatusCode::BAD_GATEWAY,
                    Json(serde_json::json!({"error": e.without_url().to_string()})),
                )
                    .into_response(),
            }
        }
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            Json(serde_json::json!({"error": e.without_url().to_string()})),
        )
            .into_response(),
    }
}

async fn proxy_batch_submit(
    engine: &Arc<Engine>,
    b64: bool,
    headers: &HeaderMap,
    items: &[(usize, SubmissionRequest)],
) -> Result<Vec<(usize, serde_json::Value)>, (StatusCode, serde_json::Value)> {
    let mut sanitized_reqs = Vec::with_capacity(items.len());
    let mut local_cbs: Vec<Option<String>> = Vec::with_capacity(items.len());
    for (idx, r) in items {
        let (s, cb) = sanitize_proxy_request(engine, r).await.map_err(|e| {
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                serde_json::json!({"error": format!("item {}: {}", idx, e)}),
            )
        })?;
        sanitized_reqs.push(s);
        local_cbs.push(cb);
    }
    let Some(upstream) = &engine.cfg.upstream_judge0_url else {
        return Err((
            StatusCode::UNPROCESSABLE_ENTITY,
            serde_json::json!({"error": "non-native language submitted without UPSTREAM_JUDGE0_URL configured"}),
        ));
    };
    engine
        .metrics
        .upstream_proxied
        .fetch_add(sanitized_reqs.len() as u64, Ordering::Relaxed);

    let mut url =
        reqwest::Url::parse(&format!("{}/submissions/batch", upstream)).map_err(|_| {
            (
                StatusCode::BAD_GATEWAY,
                serde_json::json!({"error": "invalid upstream url"}),
            )
        })?;
    url.query_pairs_mut()
        .append_pair("base64_encoded", if b64 { "true" } else { "false" });
    let mut req = engine
        .http
        .post(url)
        .json(&serde_json::json!({"submissions": sanitized_reqs}));
    if let Some(v) = headers.get(&engine.cfg.authn_header) {
        req = req.header(&engine.cfg.authn_header, v);
    }

    let resp = req.send().await.map_err(|e| {
        (
            StatusCode::BAD_GATEWAY,
            serde_json::json!({"error": e.without_url().to_string()}),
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
            serde_json::json!({"error": e.without_url().to_string()}),
        )
    })?;
    if receipts.len() != items.len() {
        return Err((
            StatusCode::BAD_GATEWAY,
            serde_json::json!({
                "error": format!("upstream batch cardinality mismatch: sent {}, received {}", items.len(), receipts.len())
            }),
        ));
    }

    let auth_hv = headers.get(&engine.cfg.authn_header).cloned();
    let _ = std::mem::size_of::<SubmissionResultWire>();
    Ok(items
        .iter()
        .zip(receipts)
        .zip(local_cbs)
        .map(|(((orig_idx, _), rec), cb_opt)| {
            if let Some(cb_url) = cb_opt {
                if let Some(tok) = rec.get("token").and_then(|t| t.as_str()) {
                    spawn_proxied_callback_tracker(
                        Arc::clone(engine),
                        tok.to_string(),
                        cb_url,
                        auth_hv.clone(),
                    );
                } else {
                    let st_id = rec
                        .get("status")
                        .and_then(|s| s.get("id"))
                        .and_then(|i| i.as_u64())
                        .unwrap_or(0);
                    if st_id >= 3 {
                        spawn_callback_delivery(
                            engine.http.clone(),
                            cb_url,
                            rec.clone(),
                            engine.cfg.allow_private_callbacks,
                        );
                    }
                }
            }
            (*orig_idx, rec)
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache::{CompileCache, TokenStore};
    use crate::config::Config;
    use crate::isolate::BoxPool;
    use crate::types::Judge0Status;
    use tokio::sync::Semaphore;

    async fn spawn_test_server(
        auth_tok: &str,
        authz_tok: &str,
        max_queue: usize,
        max_batch: usize,
    ) -> (String, Arc<Engine>) {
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
                cache_max_bytes: 16 * 1024 * 1024,
                token_ttl_secs: 60,
                max_stored_tokens: 1000,
                token_db_path: None,
                enable_callbacks: false,
                allow_private_callbacks: false,
                authn_header: "X-Auth-Token".into(),
                authn_token: auth_tok.into(),
                authz_header: "X-Auth-User".into(),
                authz_token: authz_tok.into(),
                upstream_judge0_url: None,
                max_queue_size: max_queue,
                max_batch_size: max_batch,
                max_output_bytes: 4 * 1024 * 1024,
                isolate_cgroup_mode: "auto".into(),
                batch_harness_enabled: false,
                default_cpu_limit: 5.0,
                default_wall_limit: 10.0,
                default_memory_kb: 128_000,
            },
            pool: BoxPool::empty_for_test(Arc::clone(&metrics)),
            compile_cache: Arc::new(CompileCache::new(
                cache_dir.to_str().unwrap(),
                16,
                16 * 1024 * 1024,
            )),
            tokens: Arc::new(TokenStore::new(60, 1000, None)),
            metrics,
            admission_sem: Arc::new(Semaphore::new(max_queue)),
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
    async fn wire_compatibility_security_and_backpressure() {
        let (base, engine) = spawn_test_server("secret123", "admin456", 2, 3).await;
        let client = reqwest::Client::new();

        assert_eq!(
            client
                .get(format!("{}/healthz", base))
                .send()
                .await
                .unwrap()
                .status(),
            200
        );
        assert_eq!(
            client
                .get(format!("{}/statuses", base))
                .send()
                .await
                .unwrap()
                .status(),
            401
        );

        let langs: Vec<serde_json::Value> = client
            .get(format!("{}/languages", base))
            .header("X-Auth-Token", "secret123")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(langs.len(), 12);

        // /ui Playground serves HTML without auth
        let ui = client.get(format!("{}/ui", base)).send().await.unwrap();
        assert_eq!(ui.status(), 200);
        assert!(ui.text().await.unwrap().contains("FastJudge0 Playground"));

        // Callback SSRF rejected (422)
        let ssrf = client
            .post(format!("{}/submissions", base))
            .header("X-Auth-Token", "secret123")
            .json(&serde_json::json!({
                "language_id": 71,
                "source_code": "print(1)",
                "callback_url": "http://169.254.169.254/latest/meta-data/"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(ssrf.status(), 422);

        // Inline files path traversal rejected (422)
        let bad_file = client
            .post(format!("{}/submissions", base))
            .header("X-Auth-Token", "secret123")
            .json(&serde_json::json!({
                "language_id": 71,
                "source_code": "print(1)",
                "files": [{"path": "../../etc/evil", "content": "x"}]
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_file.status(), 422);

        // Batch size cap (> max_batch=3 => 422)
        let too_many = client
            .post(format!("{}/submissions/batch", base))
            .header("X-Auth-Token", "secret123")
            .json(&serde_json::json!({
                "submissions": [
                    {"language_id": 71, "source_code": "print(1)"},
                    {"language_id": 71, "source_code": "print(2)"},
                    {"language_id": 71, "source_code": "print(3)"},
                    {"language_id": 71, "source_code": "print(4)"}
                ]
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(too_many.status(), 422);

        // NaN limit rejected
        let nan_resp = client
            .post(format!("{}/submissions", base))
            .header("X-Auth-Token", "secret123")
            .json(&serde_json::json!({"language_id": 71, "source_code": "print(1)", "cpu_time_limit": "NaN"}))
            .send()
            .await
            .unwrap();
        assert_eq!(nan_resp.status(), 422);

        // Invalid token format (%2F traversal) rejected cleanly
        let bad_tok = client
            .get(format!("{}/submissions/..%2Fadmin", base))
            .header("X-Auth-Token", "secret123")
            .send()
            .await
            .unwrap();
        assert_eq!(bad_tok.status(), 400);

        // Token put, GET base64, DELETE authz enforcement
        engine
            .tokens
            .put(InternalResult {
                token: "fj0-tok-1".into(),
                language_id: 71,
                status: Judge0Status::ACCEPTED,
                stdout: Some(b"42\n".to_vec()),
                stderr: None,
                compile_output: None,
                message: None,
                time: Some("0.012".into()),
                wall_time: Some("0.015".into()),
                memory: Some(2048),
                exit_code: Some(0),
                exit_signal: Some(0),
                created_at: "2026-12-04T00:00:00.000Z".into(),
                finished_at: "2026-12-04T00:00:00.015Z".into(),
            })
            .await;

        // DELETE without AUTHZ_TOKEN -> 403 Forbidden
        let del_forb = client
            .delete(format!("{}/submissions/fj0-tok-1", base))
            .header("X-Auth-Token", "secret123")
            .send()
            .await
            .unwrap();
        assert_eq!(del_forb.status(), 403);

        // DELETE with AUTHZ_TOKEN -> 200 OK
        let del_ok = client
            .delete(format!("{}/submissions/fj0-tok-1", base))
            .header("X-Auth-Token", "secret123")
            .header("X-Auth-User", "admin456")
            .send()
            .await
            .unwrap();
        assert_eq!(del_ok.status(), 200);

        // OpenMetrics content negotiation
        let om = client
            .get(format!("{}/metrics", base))
            .header("X-Auth-Token", "secret123")
            .header("Accept", "application/openmetrics-text")
            .send()
            .await
            .unwrap();
        assert_eq!(om.status(), 200);
        let om_txt = om.text().await.unwrap();
        assert!(om_txt.ends_with("# EOF\n"));

        // Exhaust RAII Semaphore permits -> 503 backpressure
        let _p1 = engine.admission_sem.clone().try_acquire_owned().unwrap();
        let _p2 = engine.admission_sem.clone().try_acquire_owned().unwrap();
        let full = client
            .post(format!("{}/submissions", base))
            .header("X-Auth-Token", "secret123")
            .json(&serde_json::json!({"language_id": 71, "source_code": "print(1)"}))
            .send()
            .await
            .unwrap();
        assert_eq!(full.status(), 503);
    }

    #[tokio::test]
    async fn agent_discovery_and_mcp_2025_03_26() {
        let (base, _) = spawn_test_server("secret123", "", 10, 100).await;
        let client = reqwest::Client::new();

        // Non-local and spoofed-prefix Origin rejected with 403
        for bad_orig in ["https://evil.example.com", "http://localhost.evil.com"] {
            let bad_origin = client
                .post(format!("{}/mcp", base))
                .header("X-Auth-Token", "secret123")
                .header("Origin", bad_orig)
                .json(&serde_json::json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}))
                .send()
                .await
                .unwrap();
            assert_eq!(bad_origin.status(), 403);
        }

        // Localhost Origin + MCP 2025-03-26 handshake
        let init: serde_json::Value = client
            .post(format!("{}/mcp", base))
            .header("X-Auth-Token", "secret123")
            .header("Origin", "http://127.0.0.1:3000")
            .json(&serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(init["result"]["serverInfo"]["name"], "fastjudge0");

        // Built-in playground UI + strict CSP ('self' script-src) & framing headers
        let ui = client.get(format!("{}/ui", base)).send().await.unwrap();
        assert_eq!(ui.status(), 200);
        let csp = ui
            .headers()
            .get("content-security-policy")
            .and_then(|v| v.to_str().ok())
            .unwrap();
        assert!(
            csp.contains("script-src 'self'")
                && !csp.contains("script-src 'unsafe-inline'")
                && csp.contains("base-uri 'none'")
        );
        assert_eq!(
            ui.headers()
                .get("x-frame-options")
                .and_then(|v| v.to_str().ok()),
            Some("DENY")
        );
        assert!(ui.text().await.unwrap().contains("FastJudge0"));
        let ui_js = client
            .get(format!("{}/ui/app.js", base))
            .send()
            .await
            .unwrap();
        assert_eq!(ui_js.status(), 200);
        assert!(ui_js.text().await.unwrap().contains("SAMPLES"));

        // SSE streaming auth & non-native language guard
        let unauth_stream = client
            .post(format!("{}/submissions/stream", base))
            .json(&serde_json::json!({"language_id": 71, "source_code": "print(1)"}))
            .send()
            .await
            .unwrap();
        assert_eq!(unauth_stream.status(), 401);

        let non_native_stream = client
            .post(format!("{}/submissions/stream", base))
            .header("X-Auth-Token", "secret123")
            .json(&serde_json::json!({"language_id": 43, "source_code": "plain"}))
            .send()
            .await
            .unwrap();
        assert_eq!(non_native_stream.status(), 422);

        // SSRF callback URL rejected on submission decode
        let ssrf = client
            .post(format!("{}/submissions", base))
            .header("X-Auth-Token", "secret123")
            .json(&serde_json::json!({
                "language_id": 71,
                "source_code": "print(1)",
                "callback_url": "http://169.254.169.254/latest/meta-data"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(ssrf.status(), 422);

        // Inline files path traversal rejected on submission decode
        let traversal = client
            .post(format!("{}/submissions", base))
            .header("X-Auth-Token", "secret123")
            .json(&serde_json::json!({
                "language_id": 71,
                "source_code": "print(1)",
                "files": [{"path": "../../etc/passwd", "content": "x"}]
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(traversal.status(), 422);
    }
}

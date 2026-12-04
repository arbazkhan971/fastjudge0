use crate::languages::{lookup_native_language, native_languages_json};
use crate::runner::Engine;
use crate::types::{InternalResult, SubmissionRequest, SubmissionResultWire};
use axum::extract::{Path as AxumPath, Query, Request, State};
use axum::http::{HeaderMap, StatusCode};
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
    #[serde(default)]
    pub base64_encoded: Option<bool>,
    #[serde(default)]
    pub wait: Option<bool>,
    #[serde(default)]
    pub tokens: Option<String>,
}

#[derive(Deserialize)]
pub struct BatchSubmitBody {
    pub submissions: Vec<SubmissionRequest>,
}

pub fn build_router(engine: Arc<Engine>) -> Router {
    let protected = Router::new()
        .route("/submissions/batch", post(submit_batch).get(get_batch))
        .route("/submissions", post(submit_single))
        .route("/submissions/", post(submit_single))
        .route("/submissions/:token", get(get_single).delete(delete_single))
        .route("/languages", get(list_languages))
        .route("/workers", get(list_workers))
        .route("/metrics", get(get_metrics))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&engine),
            auth_middleware,
        ));

    Router::new()
        .route("/healthz", get(healthz))
        .merge(protected)
        .with_state(engine)
}

async fn auth_middleware(
    State(engine): State<Arc<Engine>>,
    headers: HeaderMap,
    req: Request,
    next: Next,
) -> Response {
    if !engine.cfg.authn_token.is_empty() {
        let supplied = headers
            .get(&engine.cfg.authn_header)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if supplied != engine.cfg.authn_token {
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

async fn get_metrics(State(engine): State<Arc<Engine>>) -> impl IntoResponse {
    Json(engine.metrics.snapshot(engine.cfg.workers))
}

async fn list_workers(State(engine): State<Arc<Engine>>) -> impl IntoResponse {
    let total = engine.cfg.workers;
    let active = engine.metrics.active_workers.load(Ordering::Relaxed);
    let queued = engine
        .metrics
        .in_flight_batches
        .load(Ordering::Relaxed);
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

async fn submit_single(
    State(engine): State<Arc<Engine>>,
    Query(q): Query<QueryOpts>,
    headers: HeaderMap,
    Json(req_body): Json<SubmissionRequest>,
) -> Response {
    let b64 = q.base64_encoded.unwrap_or(false);
    let _ = q.wait;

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
    if engine.metrics.in_flight_batches.load(Ordering::Relaxed) >= engine.cfg.max_queue_size {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({"error": "queue full"})),
        )
            .into_response();
    }
    engine.metrics.total_submissions.fetch_add(1, Ordering::Relaxed);
    engine.metrics.total_batches.fetch_add(1, Ordering::Relaxed);
    engine.metrics.in_flight_batches.fetch_add(1, Ordering::Relaxed);

    let mut slots: Vec<Option<InternalResult>> = vec![None];
    engine.execute_native_batch(&[(0, decoded)], &mut slots).await;

    engine.metrics.in_flight_batches.fetch_sub(1, Ordering::Relaxed);
    engine
        .metrics
        .record_batch_latency_ms(t0.elapsed().as_secs_f64() * 1000.0);

    let res = slots[0].take().unwrap();
    (StatusCode::CREATED, Json(res.to_wire(b64))).into_response()
}

async fn submit_batch(
    State(engine): State<Arc<Engine>>,
    Query(q): Query<QueryOpts>,
    headers: HeaderMap,
    Json(body): Json<BatchSubmitBody>,
) -> Response {
    let b64 = q.base64_encoded.unwrap_or(false);
    if body.submissions.is_empty() {
        return (StatusCode::CREATED, Json(Vec::<SubmissionResultWire>::new())).into_response();
    }

    let t0 = Instant::now();
    let total = body.submissions.len();
    engine
        .metrics
        .total_submissions
        .fetch_add(total as u64, Ordering::Relaxed);
    engine.metrics.total_batches.fetch_add(1, Ordering::Relaxed);
    engine.metrics.in_flight_batches.fetch_add(1, Ordering::Relaxed);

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
                    engine.metrics.in_flight_batches.fetch_sub(1, Ordering::Relaxed);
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
    let mut wire_slots: Vec<Option<SubmissionResultWire>> = vec![None; total];

    if upstream_items.is_empty() {
        engine.execute_native_batch(&native_items, &mut slots).await;
        for (i, s) in slots.into_iter().enumerate() {
            wire_slots[i] = s.map(|r| r.to_wire(b64));
        }
    } else {
        // Execute native items locally and proxy rare-language items concurrently.
        let up_fut = proxy_batch_submit(&engine, b64, headers, &upstream_items);
        let (_, up_res) = tokio::join!(
            engine.execute_native_batch(&native_items, &mut slots),
            up_fut
        );
        for (i, s) in slots.into_iter().enumerate() {
            if let Some(r) = s {
                wire_slots[i] = Some(r.to_wire(b64));
            }
        }
        match up_res {
            Ok(pairs) => {
                for (orig_idx, w) in pairs {
                    wire_slots[orig_idx] = Some(w);
                }
            }
            Err((status, val)) => {
                engine.metrics.in_flight_batches.fetch_sub(1, Ordering::Relaxed);
                return (status, Json(val)).into_response();
            }
        }
    }

    engine.metrics.in_flight_batches.fetch_sub(1, Ordering::Relaxed);
    engine
        .metrics
        .record_batch_latency_ms(t0.elapsed().as_secs_f64() * 1000.0);

    let out: Vec<SubmissionResultWire> = wire_slots.into_iter().flatten().collect();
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
            return Json(res.to_wire(b64)).into_response();
        }
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "Submission not found"})),
        )
            .into_response();
    }

    if let Some(upstream) = &engine.cfg.upstream_judge0_url {
        let url = format!("{}/submissions/{}?base64_encoded={}", upstream, token, b64);
        let mut req = engine.http.get(url);
        if let Some(v) = headers.get(&engine.cfg.authn_header) {
            req = req.header(&engine.cfg.authn_header, v);
        }
        if let Ok(resp) = req.send().await {
            let st = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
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

    for tok in &tok_list {
        if tok.starts_with("fj0-") {
            if let Some(res) = engine.tokens.get(tok) {
                out_map.insert(
                    tok.to_string(),
                    serde_json::to_value(res.to_wire(b64)).unwrap(),
                );
            }
        } else {
            upstream_tokens.push(*tok);
        }
    }

    if !upstream_tokens.is_empty() {
        if let Some(upstream) = &engine.cfg.upstream_judge0_url {
            let url = format!(
                "{}/submissions/batch?tokens={}&base64_encoded={}",
                upstream,
                upstream_tokens.join(","),
                b64
            );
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
            let st = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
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
    engine.metrics.upstream_proxied.fetch_add(1, Ordering::Relaxed);
    let url = format!("{}/submissions/?base64_encoded={}&wait=false", upstream, b64);
    let mut req = engine.http.post(url).json(req_body);
    if let Some(v) = headers.get(&engine.cfg.authn_header) {
        req = req.header(&engine.cfg.authn_header, v);
    }
    match req.send().await {
        Ok(resp) => {
            let st = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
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

    // Map upstream receipt tokens back; if upstream returned queued tokens, return stub In Queue status
    // so LINEUPX-BE-GO polls GET /submissions/batch?tokens=... seamlessly via FastJudge0's proxy!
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

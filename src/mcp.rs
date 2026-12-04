use crate::languages::lookup_native_language;
use crate::runner::Engine;
use crate::types::{InternalResult, SubmissionRequest};
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Instant;

const MCP_PROTOCOL_VERSION: &str = "2024-11-05";

#[derive(Deserialize)]
pub struct JsonRpcRequest {
    #[serde(default)]
    pub jsonrpc: Option<String>,
    #[serde(default)]
    pub id: Option<serde_json::Value>,
    pub method: String,
    #[serde(default)]
    pub params: serde_json::Value,
}

#[derive(Serialize)]
struct JsonRpcResponse {
    jsonrpc: &'static str,
    id: serde_json::Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<JsonRpcError>,
}

#[derive(Serialize)]
struct JsonRpcError {
    code: i32,
    message: String,
}

pub fn mcp_tools_json() -> serde_json::Value {
    serde_json::json!([
        {
            "name": "execute_code",
            "description": "Execute untrusted code inside a FastJudge0 Linux isolate --cg sandbox. Native fast language_id values: 46=Bash, 50=C, 54=C++, 60=Go, 62=Java13, 63=NodeJS, 68=PHP, 71=Python3, 73=Rust, 74=TypeScript, 82=SQLite.",
            "inputSchema": {
                "type": "object",
                "required": ["language_id", "source_code"],
                "properties": {
                    "language_id": {"type": "integer", "description": "Judge0 language ID (46=Bash, 50=C, 54=C++, 60=Go, 62=Java13, 63=NodeJS, 68=PHP, 71=Python3, 73=Rust, 74=TypeScript, 82=SQLite)"},
                    "source_code": {"type": "string"},
                    "stdin": {"type": "string", "default": ""},
                    "expected_output": {"type": "string"},
                    "cpu_time_limit": {"type": "number", "default": 5.0},
                    "wall_time_limit": {"type": "number", "default": 10.0},
                    "redirect_stderr_to_stdout": {"type": "boolean", "default": false}
                }
            }
        },
        {
            "name": "execute_test_suite",
            "description": "Compile once and execute multiple stdin/expected_output test cases against the same program inside one isolated batch, returning per-case verdicts and pass summary.",
            "inputSchema": {
                "type": "object",
                "required": ["language_id", "source_code", "cases"],
                "properties": {
                    "language_id": {"type": "integer"},
                    "source_code": {"type": "string"},
                    "cases": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "stdin": {"type": "string", "default": ""},
                                "expected_output": {"type": "string"}
                            }
                        }
                    },
                    "cpu_time_limit": {"type": "number", "default": 5.0},
                    "wall_time_limit": {"type": "number", "default": 10.0}
                }
            }
        }
    ])
}

pub async fn handle_mcp_http(
    State(engine): State<Arc<Engine>>,
    Json(req): Json<JsonRpcRequest>,
) -> Response {
    let _ = req.jsonrpc.as_deref();
    let Some(req_id) = req.id else {
        // JSON-RPC notifications (e.g. notifications/initialized) carry no id.
        return StatusCode::ACCEPTED.into_response();
    };

    match req.method.as_str() {
        "initialize" => Json(JsonRpcResponse {
            jsonrpc: "2.0",
            id: req_id,
            result: Some(serde_json::json!({
                "protocolVersion": MCP_PROTOCOL_VERSION,
                "capabilities": {"tools": {}},
                "serverInfo": {
                    "name": "fastjudge0",
                    "version": env!("CARGO_PKG_VERSION")
                }
            })),
            error: None,
        })
        .into_response(),
        "ping" => Json(JsonRpcResponse {
            jsonrpc: "2.0",
            id: req_id,
            result: Some(serde_json::json!({})),
            error: None,
        })
        .into_response(),
        "tools/list" => Json(JsonRpcResponse {
            jsonrpc: "2.0",
            id: req_id,
            result: Some(serde_json::json!({"tools": mcp_tools_json()})),
            error: None,
        })
        .into_response(),
        "tools/call" => {
            let name = req
                .params
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let args = req
                .params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| serde_json::json!({}));
            match call_tool(&engine, name, &args).await {
                Ok(val) => Json(JsonRpcResponse {
                    jsonrpc: "2.0",
                    id: req_id,
                    result: Some(serde_json::json!({
                        "content": [{
                            "type": "text",
                            "text": serde_json::to_string_pretty(&val).unwrap_or_default()
                        }]
                    })),
                    error: None,
                })
                .into_response(),
                Err(msg) => Json(JsonRpcResponse {
                    jsonrpc: "2.0",
                    id: req_id,
                    result: Some(serde_json::json!({
                        "isError": true,
                        "content": [{"type": "text", "text": msg}]
                    })),
                    error: None,
                })
                .into_response(),
            }
        }
        other => Json(JsonRpcResponse {
            jsonrpc: "2.0",
            id: req_id,
            result: None,
            error: Some(JsonRpcError {
                code: -32601,
                message: format!("Method not found: {}", other),
            }),
        })
        .into_response(),
    }
}

async fn call_tool(
    engine: &Arc<Engine>,
    name: &str,
    args: &serde_json::Value,
) -> Result<serde_json::Value, String> {
    if engine.metrics.in_flight_batches.load(Ordering::Relaxed) >= engine.cfg.max_queue_size {
        return Err("queue is full (backpressure)".to_string());
    }

    let lang_id = args
        .get("language_id")
        .and_then(|v| v.as_u64().or_else(|| v.as_str()?.trim().parse().ok()))
        .ok_or_else(|| "missing or invalid integer field: language_id".to_string())?
        as u32;

    if lookup_native_language(lang_id).is_none() {
        return Err(format!(
            "language_id {} is not in native MCP sandbox set (46,50,54,60,62,63,68,71,73,74,82)",
            lang_id
        ));
    }

    let source_code = args
        .get("source_code")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "missing required string field: source_code".to_string())?
        .to_string();
    let cpu = args.get("cpu_time_limit").and_then(|v| v.as_f64());
    let wall = args.get("wall_time_limit").and_then(|v| v.as_f64());
    let redirect = args
        .get("redirect_stderr_to_stdout")
        .and_then(|v| v.as_bool());

    let requests: Vec<SubmissionRequest> = match name {
        "execute_code" => vec![SubmissionRequest {
            language_id: lang_id,
            source_code: Some(source_code),
            stdin: Some(
                args.get("stdin")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
            ),
            expected_output: args
                .get("expected_output")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
            compiler_options: None,
            command_line_arguments: None,
            cpu_time_limit: cpu,
            cpu_extra_time: None,
            wall_time_limit: wall,
            memory_limit: None,
            stack_limit: None,
            max_processes_and_or_threads: None,
            max_file_size: None,
            redirect_stderr_to_stdout: redirect,
        }],
        "execute_test_suite" => {
            let cases = args
                .get("cases")
                .and_then(|v| v.as_array())
                .ok_or_else(|| "missing array field: cases".to_string())?;
            if cases.is_empty() {
                return Ok(serde_json::json!({"passed": 0, "total": 0, "results": []}));
            }
            cases
                .iter()
                .map(|c| SubmissionRequest {
                    language_id: lang_id,
                    source_code: Some(source_code.clone()),
                    stdin: Some(
                        c.get("stdin")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string(),
                    ),
                    expected_output: c
                        .get("expected_output")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string()),
                    compiler_options: None,
                    command_line_arguments: None,
                    cpu_time_limit: cpu,
                    cpu_extra_time: None,
                    wall_time_limit: wall,
                    memory_limit: None,
                    stack_limit: None,
                    max_processes_and_or_threads: None,
                    max_file_size: None,
                    redirect_stderr_to_stdout: redirect,
                })
                .collect()
        }
        other => return Err(format!("Unknown MCP tool: {}", other)),
    };

    let mut native_items = Vec::with_capacity(requests.len());
    for (i, r) in requests.iter().enumerate() {
        let dec = r.decode(
            false,
            engine.cfg.default_cpu_limit,
            engine.cfg.default_wall_limit,
            engine.cfg.default_memory_kb,
        )?;
        native_items.push((i, dec));
    }

    let t0 = Instant::now();
    engine
        .metrics
        .total_submissions
        .fetch_add(native_items.len() as u64, Ordering::Relaxed);
    engine.metrics.total_batches.fetch_add(1, Ordering::Relaxed);
    engine
        .metrics
        .in_flight_batches
        .fetch_add(1, Ordering::Relaxed);

    let mut slots: Vec<Option<InternalResult>> = vec![None; native_items.len()];
    engine.execute_native_batch(&native_items, &mut slots).await;

    engine
        .metrics
        .in_flight_batches
        .fetch_sub(1, Ordering::Relaxed);
    engine
        .metrics
        .record_batch_latency_ms(t0.elapsed().as_secs_f64() * 1000.0);

    let results: Vec<serde_json::Value> = slots
        .into_iter()
        .flatten()
        .map(|r| r.to_wire_value(false, None))
        .collect();

    if name == "execute_code" {
        Ok(results
            .into_iter()
            .next()
            .unwrap_or_else(|| serde_json::json!({})))
    } else {
        let passed = results
            .iter()
            .filter(|r| {
                r.get("status")
                    .and_then(|s| s.get("id"))
                    .and_then(|id| id.as_u64())
                    == Some(3)
            })
            .count();
        Ok(serde_json::json!({
            "passed": passed,
            "total": results.len(),
            "results": results
        }))
    }
}

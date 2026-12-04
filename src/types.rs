use base64::{engine::general_purpose::STANDARD, Engine};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::HashSet;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Judge0Status(pub u16);

impl Judge0Status {
    pub const IN_QUEUE: Self = Self(1);
    #[allow(dead_code)]
    pub const PROCESSING: Self = Self(2);
    pub const ACCEPTED: Self = Self(3);
    pub const WRONG_ANSWER: Self = Self(4);
    pub const TIME_LIMIT_EXCEEDED: Self = Self(5);
    pub const COMPILATION_ERROR: Self = Self(6);
    pub const RUNTIME_SIGSEGV: Self = Self(7);
    pub const RUNTIME_SIGXFSZ: Self = Self(8);
    pub const RUNTIME_SIGFPE: Self = Self(9);
    pub const RUNTIME_SIGABRT: Self = Self(10);
    pub const RUNTIME_NZEC: Self = Self(11);
    pub const RUNTIME_OTHER: Self = Self(12);
    pub const INTERNAL_ERROR: Self = Self(13);

    pub fn description(self) -> &'static str {
        match self.0 {
            1 => "In Queue",
            2 => "Processing",
            3 => "Accepted",
            4 => "Wrong Answer",
            5 => "Time Limit Exceeded",
            6 => "Compilation Error",
            7 => "Runtime Error (SIGSEGV)",
            8 => "Runtime Error (SIGXFSZ)",
            9 => "Runtime Error (SIGFPE)",
            10 => "Runtime Error (SIGABRT)",
            11 => "Runtime Error (NZEC)",
            12 => "Runtime Error (Other)",
            13 => "Internal Error",
            _ => "Unknown",
        }
    }

    pub fn from_signal(sig: i32) -> Self {
        match sig {
            11 => Self::RUNTIME_SIGSEGV,
            25 => Self::RUNTIME_SIGXFSZ,
            8 => Self::RUNTIME_SIGFPE,
            6 => Self::RUNTIME_SIGABRT,
            24 => Self::TIME_LIMIT_EXCEEDED, // SIGXCPU
            _ => Self::RUNTIME_OTHER,
        }
    }
}

pub fn all_statuses_json() -> serde_json::Value {
    let items: Vec<StatusObj> = (1..=13).map(|id| Judge0Status(id).into()).collect();
    serde_json::to_value(items).unwrap_or_else(|_| serde_json::json!([]))
}

/// Format current UTC timestamp in ISO-8601 (`YYYY-MM-DDTHH:MM:SS.sssZ`) without external crates.
pub fn utc_now_iso() -> String {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let total_secs = dur.as_secs() as i64;
    let millis = dur.subsec_millis();
    let days = total_secs.div_euclid(86_400);
    let rem = total_secs.rem_euclid(86_400);
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;
    let second = rem % 60;

    // Howard Hinnant civil-from-days algorithm
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };

    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        year, m, d, hour, minute, second, millis
    )
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StatusObj {
    pub id: u16,
    pub description: String,
}

impl From<Judge0Status> for StatusObj {
    fn from(s: Judge0Status) -> Self {
        Self {
            id: s.0,
            description: s.description().to_string(),
        }
    }
}

pub fn de_opt_bool_flexible<'de, D>(deserializer: D) -> Result<Option<bool>, D::Error>
where
    D: Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OptBoolOrStr {
        Null,
        Bool(bool),
        Int(i64),
        Str(String),
    }
    match Option::<OptBoolOrStr>::deserialize(deserializer)? {
        None | Some(OptBoolOrStr::Null) => Ok(None),
        Some(OptBoolOrStr::Bool(b)) => Ok(Some(b)),
        Some(OptBoolOrStr::Int(i)) => Ok(Some(i != 0)),
        Some(OptBoolOrStr::Str(s)) => match s.trim().to_ascii_lowercase().as_str() {
            "" => Ok(None),
            "true" | "1" | "yes" => Ok(Some(true)),
            "false" | "0" | "no" => Ok(Some(false)),
            other => Err(serde::de::Error::custom(format!(
                "invalid boolean '{}'",
                other
            ))),
        },
    }
}

fn de_u32_flexible<'de, D>(deserializer: D) -> Result<u32, D::Error>
where
    D: Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum NumOrStr {
        Int(u32),
        Float(f64),
        Str(String),
    }
    match NumOrStr::deserialize(deserializer)? {
        NumOrStr::Int(v) => Ok(v),
        NumOrStr::Float(v) => Ok(v as u32),
        NumOrStr::Str(s) => s
            .trim()
            .parse::<u32>()
            .map_err(|e| serde::de::Error::custom(format!("invalid u32 '{}': {}", s, e))),
    }
}

fn de_opt_u32_flexible<'de, D>(deserializer: D) -> Result<Option<u32>, D::Error>
where
    D: Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OptNumOrStr {
        Null,
        Int(u32),
        Float(f64),
        Str(String),
    }
    match Option::<OptNumOrStr>::deserialize(deserializer)? {
        None | Some(OptNumOrStr::Null) => Ok(None),
        Some(OptNumOrStr::Int(v)) => Ok(Some(v)),
        Some(OptNumOrStr::Float(v)) => Ok(Some(v as u32)),
        Some(OptNumOrStr::Str(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                trimmed
                    .parse::<u32>()
                    .map(Some)
                    .map_err(|e| serde::de::Error::custom(format!("invalid u32 '{}': {}", s, e)))
            }
        }
    }
}

fn de_opt_f64_flexible<'de, D>(deserializer: D) -> Result<Option<f64>, D::Error>
where
    D: Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OptNumOrStr {
        Null,
        Int(i64),
        Float(f64),
        Str(String),
    }
    let val = Option::<OptNumOrStr>::deserialize(deserializer)?;
    match val {
        None | Some(OptNumOrStr::Null) => Ok(None),
        Some(OptNumOrStr::Int(v)) => Ok(Some(v as f64)),
        Some(OptNumOrStr::Float(v)) => Ok(Some(v)),
        Some(OptNumOrStr::Str(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                trimmed
                    .parse::<f64>()
                    .map(Some)
                    .map_err(|e| serde::de::Error::custom(format!("invalid f64 '{}': {}", s, e)))
            }
        }
    }
}

fn de_opt_u64_flexible<'de, D>(deserializer: D) -> Result<Option<u64>, D::Error>
where
    D: Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OptNumOrStr {
        Null,
        Int(u64),
        Float(f64),
        Str(String),
    }
    let val = Option::<OptNumOrStr>::deserialize(deserializer)?;
    match val {
        None | Some(OptNumOrStr::Null) => Ok(None),
        Some(OptNumOrStr::Int(v)) => Ok(Some(v)),
        Some(OptNumOrStr::Float(v)) => Ok(Some(v as u64)),
        Some(OptNumOrStr::Str(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                trimmed
                    .parse::<f64>()
                    .map(|f| Some(f as u64))
                    .map_err(|e| serde::de::Error::custom(format!("invalid u64 '{}': {}", s, e)))
            }
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SubmissionRequest {
    #[serde(deserialize_with = "de_u32_flexible")]
    pub language_id: u32,
    #[serde(default)]
    pub source_code: Option<String>,
    #[serde(default)]
    pub stdin: Option<String>,
    #[serde(default)]
    pub expected_output: Option<String>,
    #[serde(default)]
    pub compiler_options: Option<String>,
    #[serde(default)]
    pub command_line_arguments: Option<String>,
    #[serde(default, deserialize_with = "de_opt_f64_flexible")]
    pub cpu_time_limit: Option<f64>,
    #[serde(default, deserialize_with = "de_opt_f64_flexible")]
    pub cpu_extra_time: Option<f64>,
    #[serde(default, deserialize_with = "de_opt_f64_flexible")]
    pub wall_time_limit: Option<f64>,
    #[serde(default, deserialize_with = "de_opt_u64_flexible")]
    pub memory_limit: Option<u64>,
    #[serde(default, deserialize_with = "de_opt_u64_flexible")]
    pub stack_limit: Option<u64>,
    #[serde(default, deserialize_with = "de_opt_u32_flexible")]
    pub max_processes_and_or_threads: Option<u32>,
    #[serde(default, deserialize_with = "de_opt_u64_flexible")]
    pub max_file_size: Option<u64>,
    #[serde(default, deserialize_with = "de_opt_bool_flexible")]
    pub redirect_stderr_to_stdout: Option<bool>,
}

#[derive(Clone, Debug)]
pub struct DecodedSubmission {
    pub language_id: u32,
    pub source_code: String,
    pub stdin: String,
    pub expected_output: Option<String>,
    pub compiler_options: String,
    pub command_line_arguments: String,
    pub cpu_time_limit: f64,
    pub cpu_extra_time: f64,
    pub wall_time_limit: f64,
    pub memory_limit_kb: u64,
    pub stack_limit_kb: u64,
    pub max_procs: u32,
    pub max_file_size_kb: u64,
    pub redirect_stderr_to_stdout: bool,
}

pub fn decode_b64_opt(val: Option<&str>, b64: bool) -> Result<Option<String>, String> {
    match val {
        None => Ok(None),
        Some(s) if !b64 => Ok(Some(s.to_string())),
        Some("") => Ok(Some(String::new())),
        Some(s) => {
            let cleaned: String = s.chars().filter(|c| !c.is_ascii_whitespace()).collect();
            let bytes = STANDARD
                .decode(cleaned.as_bytes())
                .map_err(|e| format!("invalid base64: {}", e))?;
            Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
        }
    }
}

pub fn encode_b64_opt(val: Option<&str>, b64: bool) -> Option<String> {
    val.map(|s| {
        if b64 {
            STANDARD.encode(s.as_bytes())
        } else {
            s.to_string()
        }
    })
}

impl SubmissionRequest {
    pub fn decode(
        &self,
        b64: bool,
        default_cpu: f64,
        default_wall: f64,
        default_mem_kb: u64,
    ) -> Result<DecodedSubmission, String> {
        let source_code = decode_b64_opt(self.source_code.as_deref(), b64)?.unwrap_or_default();
        let stdin = decode_b64_opt(self.stdin.as_deref(), b64)?.unwrap_or_default();
        let expected_output = decode_b64_opt(self.expected_output.as_deref(), b64)?;
        Ok(DecodedSubmission {
            language_id: self.language_id,
            source_code,
            stdin,
            expected_output,
            compiler_options: self.compiler_options.clone().unwrap_or_default(),
            command_line_arguments: self.command_line_arguments.clone().unwrap_or_default(),
            cpu_time_limit: self.cpu_time_limit.unwrap_or(default_cpu).clamp(0.1, 30.0),
            cpu_extra_time: self.cpu_extra_time.unwrap_or(1.0).clamp(0.0, 10.0),
            wall_time_limit: self
                .wall_time_limit
                .unwrap_or(default_wall)
                .clamp(0.5, 45.0),
            memory_limit_kb: self
                .memory_limit
                .unwrap_or(default_mem_kb)
                .clamp(16_000, 1_048_576),
            stack_limit_kb: self.stack_limit.unwrap_or(64_000).clamp(1_024, 512_000),
            max_procs: self
                .max_processes_and_or_threads
                .unwrap_or(60)
                .clamp(1, 256),
            max_file_size_kb: self.max_file_size.unwrap_or(4096).clamp(64, 65_536),
            redirect_stderr_to_stdout: self.redirect_stderr_to_stdout.unwrap_or(false),
        })
    }
}

/// Apply `redirect_stderr_to_stdout` semantics cleanly before expected_output grading.
pub fn apply_redirect_stderr(stdout: String, stderr: String, redirect: bool) -> (String, String) {
    if !redirect {
        return (stdout, stderr);
    }
    if stderr.is_empty() {
        (stdout, String::new())
    } else if stdout.is_empty() {
        (stderr, String::new())
    } else {
        (format!("{}{}", stdout, stderr), String::new())
    }
}

/// Stored internally with plain UTF-8 stdout/stderr/compile_output/message;
/// encoded on serialization according to `?base64_encoded=true|false` & `?fields=...`.
#[derive(Clone, Debug)]
pub struct InternalResult {
    pub token: String,
    pub language_id: u32,
    pub status: Judge0Status,
    pub stdout: Option<String>,
    pub stderr: Option<String>,
    pub compile_output: Option<String>,
    pub message: Option<String>,
    pub time: Option<String>,
    pub wall_time: Option<String>,
    pub memory: Option<u64>,
    pub exit_code: Option<i32>,
    pub created_at: String,
    pub finished_at: String,
}

impl InternalResult {
    #[cfg(test)]
    pub fn to_wire(&self, b64: bool) -> SubmissionResultWire {
        SubmissionResultWire {
            token: self.token.clone(),
            status: self.status.into(),
            stdout: encode_b64_opt(self.stdout.as_deref(), b64),
            stderr: encode_b64_opt(self.stderr.as_deref(), b64),
            compile_output: encode_b64_opt(self.compile_output.as_deref(), b64),
            message: encode_b64_opt(self.message.as_deref(), b64),
            time: self.time.clone(),
            wall_time: self.wall_time.clone(),
            memory: self.memory,
            exit_code: self.exit_code,
        }
    }

    pub fn to_wire_value(&self, b64: bool, fields: Option<&str>) -> serde_json::Value {
        let mut obj = serde_json::Map::new();
        let mut add_full_meta = false;
        let requested: Option<HashSet<&str>> = fields.and_then(|f| {
            let trimmed = f.trim();
            if trimmed.is_empty() {
                None
            } else if trimmed == "*" {
                add_full_meta = true;
                None
            } else {
                Some(
                    trimmed
                        .split(',')
                        .map(|s| s.trim())
                        .filter(|s| !s.is_empty())
                        .collect(),
                )
            }
        });

        let want = |k: &str| match &requested {
            None => true,
            Some(set) => set.contains(k),
        };

        if want("token") {
            obj.insert("token".into(), serde_json::json!(self.token));
        }
        if want("status") {
            obj.insert(
                "status".into(),
                serde_json::to_value(StatusObj::from(self.status)).unwrap(),
            );
        }
        if (add_full_meta || requested.as_ref().is_some_and(|s| s.contains("status_id")))
            && want("status_id")
        {
            obj.insert("status_id".into(), serde_json::json!(self.status.0));
        }
        if (add_full_meta
            || requested
                .as_ref()
                .is_some_and(|s| s.contains("language_id")))
            && want("language_id")
        {
            obj.insert("language_id".into(), serde_json::json!(self.language_id));
        }
        if want("stdout") {
            obj.insert(
                "stdout".into(),
                serde_json::to_value(encode_b64_opt(self.stdout.as_deref(), b64)).unwrap(),
            );
        }
        if want("stderr") {
            obj.insert(
                "stderr".into(),
                serde_json::to_value(encode_b64_opt(self.stderr.as_deref(), b64)).unwrap(),
            );
        }
        if want("compile_output") {
            obj.insert(
                "compile_output".into(),
                serde_json::to_value(encode_b64_opt(self.compile_output.as_deref(), b64)).unwrap(),
            );
        }
        if want("message") {
            obj.insert(
                "message".into(),
                serde_json::to_value(encode_b64_opt(self.message.as_deref(), b64)).unwrap(),
            );
        }
        if want("time") {
            obj.insert("time".into(), serde_json::to_value(&self.time).unwrap());
        }
        if want("wall_time") {
            obj.insert(
                "wall_time".into(),
                serde_json::to_value(&self.wall_time).unwrap(),
            );
        }
        if want("memory") {
            obj.insert("memory".into(), serde_json::to_value(self.memory).unwrap());
        }
        if want("exit_code") {
            obj.insert(
                "exit_code".into(),
                serde_json::to_value(self.exit_code).unwrap(),
            );
        }
        if (add_full_meta || requested.as_ref().is_some_and(|s| s.contains("created_at")))
            && want("created_at")
        {
            obj.insert("created_at".into(), serde_json::json!(self.created_at));
        }
        if (add_full_meta
            || requested
                .as_ref()
                .is_some_and(|s| s.contains("finished_at")))
            && want("finished_at")
        {
            obj.insert("finished_at".into(), serde_json::json!(self.finished_at));
        }

        serde_json::Value::Object(obj)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SubmissionResultWire {
    pub token: String,
    pub status: StatusObj,
    pub stdout: Option<String>,
    pub stderr: Option<String>,
    pub compile_output: Option<String>,
    pub message: Option<String>,
    pub time: Option<String>,
    pub wall_time: Option<String>,
    pub memory: Option<u64>,
    pub exit_code: Option<i32>,
}

/// Matches Judge0 1.13.1 comparison semantics: normalize CRLF to LF and strip
/// trailing whitespace/newlines before comparing stdout against expected_output.
pub fn normalize_output_for_compare(s: &str) -> String {
    let lf = s.replace("\r\n", "\n").replace('\r', "\n");
    lf.lines()
        .map(|l| l.trim_end())
        .collect::<Vec<_>>()
        .join("\n")
        .trim_end()
        .to_string()
}

pub fn judge_status_with_expected(
    exec_status: Judge0Status,
    stdout: &str,
    expected_output: Option<&str>,
) -> Judge0Status {
    if exec_status != Judge0Status::ACCEPTED {
        return exec_status;
    }
    match expected_output {
        None => Judge0Status::ACCEPTED,
        Some(exp) => {
            if normalize_output_for_compare(stdout) == normalize_output_for_compare(exp) {
                Judge0Status::ACCEPTED
            } else {
                Judge0Status::WRONG_ANSWER
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn submission_request_accepts_string_and_int_fields() {
        let req_str: SubmissionRequest = serde_json::from_str(
            r#"{"language_id":"62","source_code":"aGVsbG8=","cpu_extra_time":"0.5","stack_limit":"32000","max_processes_and_or_threads":"32","max_file_size":"1024","redirect_stderr_to_stdout":"true"}"#,
        )
        .unwrap();
        assert_eq!(req_str.language_id, 62);
        let dec = req_str.decode(true, 5.0, 10.0, 128_000).unwrap();
        assert!((dec.cpu_extra_time - 0.5).abs() < 1e-6);
        assert_eq!(dec.stack_limit_kb, 32_000);
        assert_eq!(dec.max_procs, 32);
        assert_eq!(dec.max_file_size_kb, 1_024);
        assert!(dec.redirect_stderr_to_stdout);

        let req_int: SubmissionRequest = serde_json::from_str(
            r#"{"language_id":71,"cpu_time_limit":"2.5","memory_limit":256000,"redirect_stderr_to_stdout":0}"#,
        )
        .unwrap();
        assert_eq!(req_int.language_id, 71);
        assert_eq!(req_int.cpu_time_limit, Some(2.5));
        assert_eq!(req_int.memory_limit, Some(256000));
        assert_eq!(req_int.redirect_stderr_to_stdout, Some(false));
    }

    #[test]
    fn base64_roundtrip_and_fields_filtering() {
        let res = InternalResult {
            token: "fj0-test".to_string(),
            language_id: 71,
            status: Judge0Status::ACCEPTED,
            stdout: Some("1\n".to_string()),
            stderr: None,
            compile_output: None,
            message: None,
            time: Some("0.010".to_string()),
            wall_time: Some("0.012".to_string()),
            memory: Some(4096),
            exit_code: Some(0),
            created_at: "2026-12-04T00:00:00.000Z".to_string(),
            finished_at: "2026-12-04T00:00:00.012Z".to_string(),
        };
        let wire_b64 = res.to_wire(true);
        assert_eq!(wire_b64.stdout.as_deref(), Some("MQo="));
        assert!(wire_b64.stderr.is_none());

        let subset = res.to_wire_value(false, Some("stdout,status"));
        let obj = subset.as_object().unwrap();
        assert_eq!(obj.len(), 2);
        assert_eq!(obj["stdout"], "1\n");
        assert_eq!(obj["status"]["id"], 3);

        let star = res.to_wire_value(false, Some("*"));
        assert_eq!(star["language_id"], 71);
        assert_eq!(star["status_id"], 3);
        assert_eq!(star["created_at"], "2026-12-04T00:00:00.000Z");
    }

    #[test]
    fn redirect_stderr_merges_into_stdout() {
        let (out, err) = apply_redirect_stderr("out\n".into(), "warn\n".into(), true);
        assert_eq!(out, "out\nwarn\n");
        assert!(err.is_empty());
    }

    #[test]
    fn output_comparison_matches_judge0() {
        assert_eq!(
            judge_status_with_expected(Judge0Status::ACCEPTED, "42  \r\n\n", Some("42\n")),
            Judge0Status::ACCEPTED
        );
        assert_eq!(
            judge_status_with_expected(Judge0Status::ACCEPTED, "43\n", Some("42\n")),
            Judge0Status::WRONG_ANSWER
        );
        assert_eq!(
            judge_status_with_expected(Judge0Status::TIME_LIMIT_EXCEEDED, "42\n", Some("42\n")),
            Judge0Status::TIME_LIMIT_EXCEEDED
        );
    }
}

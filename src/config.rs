use std::env;

#[derive(Clone, Debug)]
pub struct Config {
    pub bind_addr: String,
    pub port: u16,
    pub workers: usize,
    pub box_id_start: u32,
    pub cache_dir: String,
    pub cache_max_entries: usize,
    pub cache_max_bytes: u64,
    pub token_ttl_secs: u64,
    pub max_stored_tokens: usize,
    pub token_db_path: Option<String>,
    pub enable_callbacks: bool,
    pub allow_private_callbacks: bool,
    pub authn_header: String,
    pub authn_token: String,
    pub authz_header: String,
    pub authz_token: String,
    pub upstream_judge0_url: Option<String>,
    pub max_queue_size: usize,
    pub max_batch_size: usize,
    pub max_output_bytes: usize,
    pub isolate_cgroup_mode: String,
    pub batch_harness_enabled: bool,
    pub default_cpu_limit: f64,
    pub default_wall_limit: f64,
    pub default_memory_kb: u64,
}

fn env_bool(key: &str, default: bool) -> bool {
    match env::var(key) {
        Ok(v) => match v.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" => true,
            "false" | "0" | "no" => false,
            _ => default,
        },
        Err(_) => default,
    }
}

impl Config {
    pub fn from_env() -> Self {
        let workers = env::var("WORKERS")
            .ok()
            .and_then(|v| v.parse().ok())
            .filter(|&n| n > 0)
            .unwrap_or_else(|| {
                std::thread::available_parallelism()
                    .map(|p| p.get())
                    .unwrap_or(16)
            });

        Self {
            bind_addr: env::var("BIND_ADDR").unwrap_or_else(|_| "0.0.0.0".to_string()),
            port: env::var("PORT")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(2358),
            workers,
            box_id_start: env::var("BOX_ID_START")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(900),
            cache_dir: env::var("CACHE_DIR")
                .unwrap_or_else(|_| "/dev/shm/fastjudge0-cache".to_string()),
            cache_max_entries: env::var("CACHE_MAX_ENTRIES")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(2048),
            cache_max_bytes: env::var("CACHE_MAX_BYTES")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(1_073_741_824),
            token_ttl_secs: env::var("TOKEN_TTL_SECS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(900),
            max_stored_tokens: env::var("MAX_STORED_TOKENS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(10_000),
            token_db_path: env::var("TOKEN_DB_PATH")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            enable_callbacks: env_bool("ENABLE_CALLBACKS", true),
            allow_private_callbacks: env_bool("ALLOW_PRIVATE_CALLBACKS", false),
            authn_header: env::var("AUTHN_HEADER").unwrap_or_else(|_| "X-Auth-Token".to_string()),
            authn_token: env::var("AUTHN_TOKEN").unwrap_or_default(),
            authz_header: env::var("AUTHZ_HEADER").unwrap_or_else(|_| "X-Auth-User".to_string()),
            authz_token: env::var("AUTHZ_TOKEN").unwrap_or_default(),
            upstream_judge0_url: env::var("UPSTREAM_JUDGE0_URL")
                .ok()
                .map(|s| s.trim().trim_end_matches('/').to_string())
                .filter(|s| !s.is_empty()),
            max_queue_size: env::var("MAX_QUEUE_SIZE")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(2000),
            max_batch_size: env::var("MAX_BATCH_SIZE")
                .ok()
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(100)
                .clamp(1, 1000),
            max_output_bytes: env::var("MAX_OUTPUT_BYTES")
                .ok()
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(4_194_304)
                .clamp(4096, 16_777_216),
            isolate_cgroup_mode: env::var("ISOLATE_CGROUP_MODE")
                .unwrap_or_else(|_| "auto".to_string())
                .trim()
                .to_ascii_lowercase(),
            batch_harness_enabled: env_bool("BATCH_HARNESS_ENABLED", false),
            default_cpu_limit: env::var("CPU_TIME_LIMIT")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(5.0),
            default_wall_limit: env::var("WALL_TIME_LIMIT")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(10.0),
            default_memory_kb: env::var("MEMORY_LIMIT")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(128_000),
        }
    }
}

mod api;
mod archive;
mod cache;
mod callbacks;
mod config;
mod isolate;
mod languages;
mod mcp;
mod metrics;
mod runner;
mod types;

use crate::cache::{CompileCache, TokenStore};
use crate::config::Config;
use crate::isolate::BoxPool;
use crate::metrics::Metrics;
use crate::runner::Engine;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Semaphore;
use tracing::{error, info, warn};

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "fastjudge0=info".into()),
        )
        .init();

    let cfg = Config::from_env();
    if cfg.authn_token.is_empty() && cfg.bind_addr != "127.0.0.1" && cfg.bind_addr != "::1" {
        warn!(
            "AUTHN_TOKEN is empty while bound to {} — set AUTHN_TOKEN before exposing FastJudge0 to untrusted networks",
            cfg.bind_addr
        );
    }

    info!(
        "starting fastjudge0 v{} on {}:{} with {} workers (box_id_start={}, cgroup_mode={}, batch_harness_enabled={}, token_db={:?})",
        env!("CARGO_PKG_VERSION"),
        cfg.bind_addr,
        cfg.port,
        cfg.workers,
        cfg.box_id_start,
        cfg.isolate_cgroup_mode,
        cfg.batch_harness_enabled,
        cfg.token_db_path
    );

    let metrics = Arc::new(Metrics::new());
    let pool = match BoxPool::init(
        cfg.box_id_start,
        cfg.workers,
        &cfg.isolate_cgroup_mode,
        Arc::clone(&metrics),
    )
    .await
    {
        Ok(p) => p,
        Err(e) => {
            error!("failed to initialize isolate BoxPool: {}", e);
            std::process::exit(1);
        }
    };
    info!("isolate BoxPool ready (use_cg={})", pool.use_cg);

    let compile_cache = Arc::new(CompileCache::new(
        &cfg.cache_dir,
        cfg.cache_max_entries,
        cfg.cache_max_bytes,
    ));
    let tokens = Arc::new(TokenStore::new(
        cfg.token_ttl_secs,
        cfg.max_stored_tokens,
        cfg.token_db_path.as_deref(),
    ));
    let admission_sem = Arc::new(Semaphore::new(cfg.max_queue_size.max(1)));

    let reaper_tokens = Arc::clone(&tokens);
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(60));
        loop {
            interval.tick().await;
            reaper_tokens.sweep_expired().await;
        }
    });

    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .pool_max_idle_per_host(32)
        .build()
        .expect("build reqwest client");

    let addr: SocketAddr = format!("{}:{}", cfg.bind_addr, cfg.port)
        .parse()
        .expect("valid bind address");

    let engine = Arc::new(Engine {
        cfg,
        pool,
        compile_cache,
        tokens,
        metrics,
        admission_sem,
        http,
    });

    let app = api::build_router(engine);
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .expect("bind tcp listener");
    info!("fastjudge0 listening on {}", addr);

    axum::serve(listener, app).await.expect("serve axum router");
}

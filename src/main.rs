mod api;
mod cache;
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
use tracing::{error, info};

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "fastjudge0=info".into()),
        )
        .init();

    let cfg = Config::from_env();
    info!(
        "starting fastjudge0 on {}:{} with {} workers (box_id_start={}, upstream={:?})",
        cfg.bind_addr, cfg.port, cfg.workers, cfg.box_id_start, cfg.upstream_judge0_url
    );

    let metrics = Arc::new(Metrics::new());
    let pool = match BoxPool::init(cfg.box_id_start, cfg.workers, Arc::clone(&metrics)).await {
        Ok(p) => p,
        Err(e) => {
            error!("failed to initialize isolate BoxPool: {}", e);
            std::process::exit(1);
        }
    };

    let compile_cache = Arc::new(CompileCache::new(&cfg.cache_dir, cfg.cache_max_entries));
    let tokens = Arc::new(TokenStore::new(cfg.token_ttl_secs));

    // Periodic expired-token reaper so in-memory TokenStore stays bounded.
    let reaper_tokens = Arc::clone(&tokens);
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(60));
        loop {
            interval.tick().await;
            reaper_tokens.sweep_expired();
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
        http,
    });

    let app = api::build_router(engine);
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .expect("bind tcp listener");
    info!("fastjudge0 listening on {}", addr);

    axum::serve(listener, app)
        .await
        .expect("serve axum router");
}

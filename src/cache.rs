use crate::types::InternalResult;
use dashmap::DashMap;
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{Mutex, OnceCell};
use uuid::Uuid;

#[derive(Clone, Debug)]
pub enum CompileArtifact {
    Success { dir: PathBuf },
    CompileError { message: String },
}

struct CacheEntry {
    artifact: Arc<CompileArtifact>,
}

pub struct CompileCache {
    base_dir: PathBuf,
    max_entries: usize,
    entries: DashMap<String, CacheEntry>,
    order: Mutex<VecDeque<String>>,
    inflight: DashMap<String, Arc<OnceCell<Arc<CompileArtifact>>>>,
}

impl CompileCache {
    pub fn new(base_dir: &str, max_entries: usize) -> Self {
        let p = PathBuf::from(base_dir);
        let _ = std::fs::create_dir_all(&p);
        Self {
            base_dir: p,
            max_entries: max_entries.max(32),
            entries: DashMap::new(),
            order: Mutex::new(VecDeque::with_capacity(max_entries.min(4096))),
            inflight: DashMap::new(),
        }
    }

    pub fn key_for(language_id: u32, source_code: &str, compiler_options: &str) -> String {
        let mut h = Sha256::new();
        h.update(language_id.to_le_bytes());
        h.update((compiler_options.len() as u64).to_le_bytes());
        h.update(compiler_options.as_bytes());
        h.update((source_code.len() as u64).to_le_bytes());
        h.update(source_code.as_bytes());
        hex::encode(h.finalize())
    }

    pub fn artifact_dir(&self, key: &str) -> PathBuf {
        self.base_dir.join(key)
    }

    pub fn get(&self, key: &str) -> Option<Arc<CompileArtifact>> {
        self.entries.get(key).map(|e| Arc::clone(&e.artifact))
    }

    pub async fn get_or_compile<F, Fut>(
        &self,
        key: &str,
        compile_fn: F,
    ) -> Result<(Arc<CompileArtifact>, bool), String>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Result<(CompileArtifact, bool), String>>,
    {
        if let Some(hit) = self.get(key) {
            return Ok((hit, true));
        }

        let cell = self
            .inflight
            .entry(key.to_string())
            .or_insert_with(|| Arc::new(OnceCell::new()))
            .clone();

        let key_owned = key.to_string();
        let mut was_leader = false;
        let res = cell
            .get_or_try_init(|| async {
                was_leader = true;
                if let Some(hit) = self.get(&key_owned) {
                    return Ok(hit);
                }
                let (artifact, should_cache) = compile_fn().await?;
                let arc = Arc::new(artifact);
                if should_cache {
                    self.insert(&key_owned, Arc::clone(&arc)).await;
                }
                Ok::<Arc<CompileArtifact>, String>(arc)
            })
            .await;

        if was_leader {
            self.inflight.remove(key);
        }
        res.map(|a| (Arc::clone(a), !was_leader))
    }

    async fn insert(&self, key: &str, artifact: Arc<CompileArtifact>) {
        if self.entries.contains_key(key) {
            return;
        }
        self.entries.insert(
            key.to_string(),
            CacheEntry {
                artifact,
            },
        );
        let mut evicted: Option<PathBuf> = None;
        {
            let mut order = self.order.lock().await;
            order.push_back(key.to_string());
            while order.len() > self.max_entries {
                if let Some(old_key) = order.pop_front() {
                    if let Some((_, old_entry)) = self.entries.remove(&old_key) {
                        if let CompileArtifact::Success { dir } = &*old_entry.artifact {
                            evicted = Some(dir.clone());
                        }
                    }
                }
            }
        }
        if let Some(dir) = evicted {
            let _ = tokio::fs::remove_dir_all(dir).await;
        }
    }
}

pub fn copy_dir_files(src: &Path, dst: &Path) -> std::io::Result<()> {
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_file() {
            if let Some(name) = path.file_name() {
                std::fs::copy(&path, dst.join(name))?;
            }
        }
    }
    Ok(())
}

pub struct TokenStore {
    ttl: Duration,
    items: DashMap<String, (Instant, InternalResult)>,
}

impl TokenStore {
    pub fn new(ttl_secs: u64) -> Self {
        Self {
            ttl: Duration::from_secs(ttl_secs.max(30)),
            items: DashMap::new(),
        }
    }

    pub fn new_token() -> String {
        format!("fj0-{}", Uuid::new_v4())
    }

    pub fn put(&self, result: InternalResult) {
        self.items
            .insert(result.token.clone(), (Instant::now(), result));
    }

    pub fn get(&self, token: &str) -> Option<InternalResult> {
        let entry = self.items.get(token)?;
        if entry.0.elapsed() > self.ttl {
            drop(entry);
            self.items.remove(token);
            return None;
        }
        Some(entry.1.clone())
    }

    pub fn delete(&self, token: &str) -> bool {
        self.items.remove(token).is_some()
    }

    pub fn sweep_expired(&self) -> usize {
        let mut removed = 0usize;
        self.items.retain(|_, (ts, _)| {
            let keep = ts.elapsed() <= self.ttl;
            if !keep {
                removed += 1;
            }
            keep
        });
        removed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Judge0Status;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn compile_timeout_must_not_cache_while_genuine_error_caches() {
        let dir = std::env::temp_dir().join(format!("fj0-test-cache-{}", Uuid::new_v4()));
        let cache = CompileCache::new(dir.to_str().unwrap(), 16);
        let calls = Arc::new(AtomicUsize::new(0));

        // Simulate compile timeout -> should_cache = false -> called twice.
        for _ in 0..2 {
            let c = Arc::clone(&calls);
            let (art, hit) = cache
                .get_or_compile("k-timeout", || async move {
                    c.fetch_add(1, Ordering::SeqCst);
                    Ok((
                        CompileArtifact::CompileError {
                            message: "Compilation time limit exceeded.".to_string(),
                        },
                        false,
                    ))
                })
                .await
                .unwrap();
            assert!(!hit);
            match &*art {
                CompileArtifact::CompileError { message } => {
                    assert!(message.contains("Compilation time limit exceeded"))
                }
                _ => panic!("expected compile error"),
            }
        }
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        // Genuine compile error -> should_cache = true -> called once, second is hit.
        let calls2 = Arc::new(AtomicUsize::new(0));
        let c1 = Arc::clone(&calls2);
        let (_, hit1) = cache
            .get_or_compile("k-err", || async move {
                c1.fetch_add(1, Ordering::SeqCst);
                Ok((
                    CompileArtifact::CompileError {
                        message: "error: ';' expected".to_string(),
                    },
                    true,
                ))
            })
            .await
            .unwrap();
        assert!(!hit1);

        let c2 = Arc::clone(&calls2);
        let (_, hit2) = cache
            .get_or_compile("k-err", || async move {
                c2.fetch_add(1, Ordering::SeqCst);
                Ok((
                    CompileArtifact::CompileError {
                        message: "unexpected".to_string(),
                    },
                    true,
                ))
            })
            .await
            .unwrap();
        assert!(hit2);
        assert_eq!(calls2.load(Ordering::SeqCst), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn token_store_put_get_delete() {
        let store = TokenStore::new(60);
        let tok = TokenStore::new_token();
        assert!(tok.starts_with("fj0-"));
        store.put(InternalResult {
            token: tok.clone(),
            language_id: 71,
            status: Judge0Status::ACCEPTED,
            stdout: Some("ok\n".to_string()),
            stderr: None,
            compile_output: None,
            message: None,
            time: Some("0.010".to_string()),
            wall_time: Some("0.015".to_string()),
            memory: Some(1024),
            exit_code: Some(0),
            created_at: "2026-12-04T00:00:00.000Z".to_string(),
            finished_at: "2026-12-04T00:00:00.015Z".to_string(),
        });
        assert_eq!(store.get(&tok).unwrap().stdout.as_deref(), Some("ok\n"));
        assert!(store.delete(&tok));
        assert!(store.get(&tok).is_none());
    }
}

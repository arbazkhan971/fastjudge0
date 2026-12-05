use crate::types::InternalResult;
use dashmap::DashMap;
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{Mutex, OnceCell};
use uuid::Uuid;

/// Reference-counted compile artifact directory: removed automatically only once
/// evicted from cache AND all active `Arc<CompileArtifact>` leases finish using it.
#[derive(Debug)]
pub struct ArtifactDir {
    pub path: PathBuf,
    pub bytes: u64,
}

impl ArtifactDir {
    pub fn new(path: PathBuf, bytes: u64) -> Self {
        Self { path, bytes }
    }
}

impl Drop for ArtifactDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

#[derive(Debug)]
pub enum CompileArtifact {
    Success { dir: ArtifactDir },
    CompileError { message: String },
}

struct CacheEntry {
    artifact: Arc<CompileArtifact>,
    bytes: u64,
}

pub struct CompileCache {
    base_dir: PathBuf,
    max_entries: usize,
    max_bytes: u64,
    current_bytes: AtomicU64,
    entries: DashMap<String, CacheEntry>,
    order: Mutex<VecDeque<String>>,
    inflight: DashMap<String, Arc<OnceCell<Arc<CompileArtifact>>>>,
}

impl CompileCache {
    pub fn new(base_dir: &str, max_entries: usize, max_bytes: u64) -> Self {
        let p = PathBuf::from(base_dir);
        let _ = std::fs::create_dir_all(&p);
        Self {
            base_dir: p,
            max_entries: max_entries.max(32),
            max_bytes: max_bytes.max(16 * 1024 * 1024),
            current_bytes: AtomicU64::new(0),
            entries: DashMap::new(),
            order: Mutex::new(VecDeque::with_capacity(max_entries.min(4096))),
            inflight: DashMap::new(),
        }
    }

    pub fn key_for(
        toolchain_fp: &str,
        language_id: u32,
        source_code: &str,
        compiler_options: &str,
    ) -> String {
        let mut h = Sha256::new();
        h.update((toolchain_fp.len() as u64).to_le_bytes());
        h.update(toolchain_fp.as_bytes());
        h.update(language_id.to_le_bytes());
        h.update((compiler_options.len() as u64).to_le_bytes());
        h.update(compiler_options.as_bytes());
        h.update((source_code.len() as u64).to_le_bytes());
        h.update(source_code.as_bytes());
        hex::encode(h.finalize())
    }

    pub fn artifact_dir(&self, key: &str) -> PathBuf {
        self.base_dir.join(format!("{}-{}", key, Uuid::new_v4()))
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
        let bytes = match &*artifact {
            CompileArtifact::Success { dir } => dir.bytes,
            CompileArtifact::CompileError { message } => message.len() as u64,
        };
        self.entries
            .insert(key.to_string(), CacheEntry { artifact, bytes });
        self.current_bytes.fetch_add(bytes, Ordering::Relaxed);

        let mut order = self.order.lock().await;
        order.push_back(key.to_string());
        while order.len() > self.max_entries
            || (self.current_bytes.load(Ordering::Relaxed) > self.max_bytes && order.len() > 1)
        {
            if let Some(old_key) = order.pop_front() {
                if let Some((_, old_entry)) = self.entries.remove(&old_key) {
                    self.current_bytes
                        .fetch_sub(old_entry.bytes, Ordering::Relaxed);
                }
            }
        }
    }
}

/// Safely copy only non-symlink regular files from `src` to `dst`, enforcing a
/// per-file and total byte limit so attacker symlinks/FIFOs in `/box` cannot sneak
/// host secrets or bloat `/dev/shm`.
pub fn copy_dir_regular_files_safe(
    src: &Path,
    dst: &Path,
    max_file_bytes: u64,
    exclude_names: &[&str],
) -> Result<u64, String> {
    let mut total_bytes: u64 = 0;
    let entries = std::fs::read_dir(src).map_err(|e| format!("read dir: {}", e))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("dir entry: {}", e))?;
        let path = entry.path();
        let meta = match std::fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(_) => continue,
        };
        if !meta.file_type().is_file() {
            continue;
        }
        let fname = entry.file_name();
        let name = fname.to_string_lossy();
        if exclude_names.iter().any(|&ex| ex == name.as_ref()) {
            continue;
        }
        if meta.len() > max_file_bytes {
            return Err(format!("artifact '{}' exceeds byte cap", name));
        }

        let mut src_f = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)
            .map_err(|e| format!("open '{}': {}", name, e))?;
        let fmeta = src_f
            .metadata()
            .map_err(|e| format!("stat '{}': {}", name, e))?;
        if !fmeta.file_type().is_file() {
            continue;
        }

        let mut buf = Vec::with_capacity((fmeta.len() as usize).min(65536));
        (&mut src_f)
            .take(max_file_bytes + 1)
            .read_to_end(&mut buf)
            .map_err(|e| format!("read '{}': {}", name, e))?;
        if (buf.len() as u64) > max_file_bytes {
            return Err(format!("artifact '{}' exceeds byte cap", name));
        }

        let mut dst_f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(dst.join(&fname))
            .map_err(|e| format!("create '{}': {}", name, e))?;
        dst_f
            .write_all(&buf)
            .map_err(|e| format!("write '{}': {}", name, e))?;
        total_bytes += buf.len() as u64;
    }
    Ok(total_bytes)
}

pub struct TokenStore {
    ttl: Duration,
    max_entries: usize,
    items: DashMap<String, (Instant, InternalResult)>,
}

impl TokenStore {
    pub fn new(ttl_secs: u64, max_entries: usize) -> Self {
        Self {
            ttl: Duration::from_secs(ttl_secs.max(30)),
            max_entries: max_entries.max(64),
            items: DashMap::new(),
        }
    }

    pub fn new_token() -> String {
        format!("fj0-{}", Uuid::new_v4())
    }

    pub fn put(&self, result: InternalResult) {
        if self.items.len() >= self.max_entries {
            self.sweep_expired();
            if self.items.len() >= self.max_entries {
                if let Some(first_key) = self.items.iter().next().map(|e| e.key().clone()) {
                    self.items.remove(&first_key);
                }
            }
        }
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
    use std::sync::atomic::AtomicUsize;

    #[tokio::test]
    async fn compile_timeout_must_not_cache_while_genuine_error_caches() {
        let dir = std::env::temp_dir().join(format!("fj0-test-cache-{}", Uuid::new_v4()));
        let cache = CompileCache::new(dir.to_str().unwrap(), 16, 16 * 1024 * 1024);
        let calls = Arc::new(AtomicUsize::new(0));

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

    #[tokio::test]
    async fn evicted_artifact_stays_alive_until_last_lease_drops() {
        let base = std::env::temp_dir().join(format!("fj0-evict-test-{}", Uuid::new_v4()));
        let cache = CompileCache::new(base.to_str().unwrap(), 32, 16 * 1024 * 1024);

        let d0 = cache.artifact_dir("k0");
        std::fs::create_dir_all(&d0).unwrap();
        std::fs::write(d0.join("a.out"), b"ELF").unwrap();
        let p0 = d0.clone();

        let (held, _) = cache
            .get_or_compile("k0", || async move {
                Ok((
                    CompileArtifact::Success {
                        dir: ArtifactDir::new(d0, 3),
                    },
                    true,
                ))
            })
            .await
            .unwrap();

        // Fill >32 entries to evict k0 from the cache map.
        for i in 1..=35 {
            let k = format!("k{}", i);
            let _ = cache
                .get_or_compile(&k, || async move {
                    Ok((
                        CompileArtifact::CompileError {
                            message: "err".to_string(),
                        },
                        true,
                    ))
                })
                .await
                .unwrap();
        }

        // k0 is evicted from lookup, yet held Arc still keeps p0 intact!
        assert!(cache.get("k0").is_none());
        assert!(p0.join("a.out").exists());

        // Dropping last Arc removes the directory cleanly.
        drop(held);
        assert!(!p0.exists());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn token_store_put_get_delete() {
        let store = TokenStore::new(60, 64);
        let tok = TokenStore::new_token();
        assert!(tok.starts_with("fj0-"));
        store.put(InternalResult {
            token: tok.clone(),
            language_id: 71,
            status: Judge0Status::ACCEPTED,
            stdout: Some(b"ok\n".to_vec()),
            stderr: None,
            compile_output: None,
            message: None,
            time: Some("0.010".to_string()),
            wall_time: Some("0.015".to_string()),
            memory: Some(1024),
            exit_code: Some(0),
            exit_signal: None,
            created_at: "2026-12-04T00:00:00.000Z".to_string(),
            finished_at: "2026-12-04T00:00:00.015Z".to_string(),
        });
        assert_eq!(
            store.get(&tok).unwrap().stdout.as_deref(),
            Some(&b"ok\n"[..])
        );
        assert!(store.delete(&tok));
        assert!(store.get(&tok).is_none());
    }
}

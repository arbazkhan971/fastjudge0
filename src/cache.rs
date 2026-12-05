use crate::types::InternalResult;
use dashmap::DashMap;
use rusqlite::{params, Connection, OptionalExtension};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::{Mutex, OnceCell};
use tracing::warn;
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
        files_hash: &str,
    ) -> String {
        let mut h = Sha256::new();
        h.update((toolchain_fp.len() as u64).to_le_bytes());
        h.update(toolchain_fp.as_bytes());
        h.update(language_id.to_le_bytes());
        h.update((compiler_options.len() as u64).to_le_bytes());
        h.update(compiler_options.as_bytes());
        h.update((source_code.len() as u64).to_le_bytes());
        h.update(source_code.as_bytes());
        h.update((files_hash.len() as u64).to_le_bytes());
        h.update(files_hash.as_bytes());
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

/// Recursively and safely copy only non-symlink regular files from `src` to `dst`,
/// enforcing a cumulative byte limit, entry count cap, and recursion depth cap so
/// nested compiler outputs (e.g. Java `pkg/Helper.class`, TS `lib/helper.js`) survive
/// while symlinks/FIFOs cannot sneak host secrets.
pub fn copy_dir_regular_files_safe(
    src: &Path,
    dst: &Path,
    max_total_bytes: u64,
    exclude_rel_paths: &[&str],
) -> Result<u64, String> {
    let mut total_bytes: u64 = 0;
    let mut file_count: usize = 0;
    copy_dir_rec(
        src,
        dst,
        "",
        0,
        max_total_bytes,
        exclude_rel_paths,
        &mut total_bytes,
        &mut file_count,
    )?;
    Ok(total_bytes)
}

#[allow(clippy::too_many_arguments)]
fn copy_dir_rec(
    src_dir: &Path,
    dst_dir: &Path,
    rel_prefix: &str,
    depth: usize,
    max_total_bytes: u64,
    exclude_rel_paths: &[&str],
    total_bytes: &mut u64,
    file_count: &mut usize,
) -> Result<(), String> {
    if depth > 8 {
        return Err("compiled artifact directory nesting exceeds max depth 8".to_string());
    }
    let entries = std::fs::read_dir(src_dir).map_err(|e| format!("read dir: {}", e))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("dir entry: {}", e))?;
        let path = entry.path();
        let meta = match std::fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(_) => continue,
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        let fname = entry.file_name();
        let name = fname.to_string_lossy();
        let rel_path = if rel_prefix.is_empty() {
            name.to_string()
        } else {
            format!("{}/{}", rel_prefix, name)
        };
        if exclude_rel_paths.iter().any(|&ex| ex == rel_path) {
            continue;
        }
        let dst_path = dst_dir.join(&fname);
        if meta.file_type().is_dir() {
            *file_count += 1;
            if *file_count > 512 {
                return Err("compiled artifact entry count exceeds 512 limit".to_string());
            }
            if let Ok(dm) = std::fs::symlink_metadata(&dst_path) {
                if dm.file_type().is_symlink() || !dm.file_type().is_dir() {
                    return Err(format!("refusing to traverse non-directory '{}'", rel_path));
                }
            }
            copy_dir_rec(
                &path,
                &dst_path,
                &rel_path,
                depth + 1,
                max_total_bytes,
                exclude_rel_paths,
                total_bytes,
                file_count,
            )?;
            continue;
        }
        if !meta.file_type().is_file() {
            continue;
        }
        *file_count += 1;
        if *file_count > 512 {
            return Err("compiled artifact entry count exceeds 512 limit".to_string());
        }
        let rem = max_total_bytes.saturating_sub(*total_bytes);
        if meta.len() > rem {
            return Err(format!("artifact '{}' exceeds byte cap", rel_path));
        }

        let mut src_f = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)
            .map_err(|e| format!("open '{}': {}", rel_path, e))?;
        let fmeta = src_f
            .metadata()
            .map_err(|e| format!("stat '{}': {}", rel_path, e))?;
        if !fmeta.file_type().is_file() {
            continue;
        }

        let mut buf = Vec::with_capacity((fmeta.len() as usize).min(65536));
        (&mut src_f)
            .take(rem + 1)
            .read_to_end(&mut buf)
            .map_err(|e| format!("read '{}': {}", rel_path, e))?;
        if (buf.len() as u64) > rem {
            return Err(format!("artifact '{}' exceeds byte cap", rel_path));
        }

        if let Some(parent) = dst_path.parent() {
            if !parent.exists() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("create parent dir for '{}': {}", rel_path, e))?;
            }
        }
        if let Ok(dst_meta) = std::fs::symlink_metadata(&dst_path) {
            if dst_meta.file_type().is_symlink() || !dst_meta.file_type().is_file() {
                return Err(format!("refusing to overwrite non-regular '{}'", rel_path));
            }
            std::fs::remove_file(&dst_path)
                .map_err(|e| format!("replace '{}': {}", rel_path, e))?;
        }
        let mut dst_f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&dst_path)
            .map_err(|e| format!("create '{}': {}", rel_path, e))?;
        dst_f
            .write_all(&buf)
            .map_err(|e| format!("write '{}': {}", rel_path, e))?;
        *total_bytes += buf.len() as u64;
    }
    Ok(())
}

fn unix_now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

fn approx_result_bytes(res: &InternalResult) -> u64 {
    let out = res.stdout.as_ref().map_or(0, |b| b.len());
    let err = res.stderr.as_ref().map_or(0, |b| b.len());
    let comp = res.compile_output.as_ref().map_or(0, |s| s.len());
    let msg = res.message.as_ref().map_or(0, |s| s.len());
    (out + err + comp + msg + 256) as u64
}

fn approx_result_cap_bytes(res: &InternalResult) -> u64 {
    let out = res.stdout.as_ref().map_or(0, |b| b.capacity());
    let err = res.stderr.as_ref().map_or(0, |b| b.capacity());
    let comp = res.compile_output.as_ref().map_or(0, |s| s.capacity());
    let msg = res.message.as_ref().map_or(0, |s| s.capacity());
    (out + err + comp + msg + 256) as u64
}

fn shrink_result_buffers(res: &mut InternalResult) {
    if let Some(ref mut out) = res.stdout {
        out.shrink_to_fit();
    }
    if let Some(ref mut err) = res.stderr {
        err.shrink_to_fit();
    }
    if let Some(ref mut comp) = res.compile_output {
        comp.shrink_to_fit();
    }
    if let Some(ref mut msg) = res.message {
        msg.shrink_to_fit();
    }
}

fn truncate_utf8_shrink(s: &mut String, cap: usize) {
    if s.len() > cap {
        let mut end = cap;
        while end > 0 && !s.is_char_boundary(end) {
            end -= 1;
        }
        s.truncate(end);
    }
    s.shrink_to_fit();
}

fn fit_result_to_budget(mut res: InternalResult, max_bytes: u64) -> InternalResult {
    if approx_result_bytes(&res) <= max_bytes {
        if approx_result_cap_bytes(&res) > max_bytes {
            shrink_result_buffers(&mut res);
        }
        return res;
    }
    let slice_cap = (max_bytes.saturating_sub(2048) / 3) as usize;
    if let Some(ref mut out) = res.stdout {
        if out.len() > slice_cap {
            out.truncate(slice_cap);
        }
        out.shrink_to_fit();
    }
    if let Some(ref mut err) = res.stderr {
        if err.len() > slice_cap {
            err.truncate(slice_cap);
        }
        err.shrink_to_fit();
    }
    if let Some(ref mut comp) = res.compile_output {
        truncate_utf8_shrink(comp, slice_cap);
    }
    let note = "Output truncated in RAM to fit TOKEN_MAX_BYTES";
    let mut msg = match res.message.take() {
        Some(mut m) if !m.is_empty() => {
            truncate_utf8_shrink(&mut m, 900);
            format!("{} ({})", m, note)
        }
        _ => note.to_string(),
    };
    truncate_utf8_shrink(&mut msg, 1024);
    res.message = Some(msg);
    res
}

pub struct TokenStore {
    ttl: Duration,
    max_entries: usize,
    max_bytes: u64,
    current_bytes: AtomicU64,
    items: DashMap<String, (i64, u64, InternalResult)>,
    pending: DashMap<String, (i64, InternalResult)>,
    stale_pending_deletes: DashMap<String, i64>,
    op_mu: Arc<tokio::sync::Mutex<()>>,
    db: Option<Arc<StdMutex<Connection>>>,
}

impl TokenStore {
    pub fn new(ttl_secs: u64, max_entries: usize, db_path: Option<&str>) -> Self {
        let max_bytes = std::env::var("TOKEN_MAX_BYTES")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|&b| b >= 1024 * 1024)
            .unwrap_or(256 * 1024 * 1024);
        let db = db_path.and_then(|p| {
            let path = Path::new(p);
            if let Some(parent) = path.parent() {
                if !parent.as_os_str().is_empty() {
                    let _ = std::fs::create_dir_all(parent);
                }
            }
            match Connection::open(path) {
                Ok(conn) => {
                    let _ = conn.busy_timeout(Duration::from_millis(500));
                    if let Err(e) = conn.execute_batch(
                        "PRAGMA journal_mode=WAL;
                         PRAGMA synchronous=NORMAL;
                         CREATE TABLE IF NOT EXISTS submissions (
                           token TEXT PRIMARY KEY,
                           payload BLOB NOT NULL,
                           expires_at INTEGER NOT NULL,
                           is_pending INTEGER NOT NULL DEFAULT 0
                         );
                         CREATE INDEX IF NOT EXISTS idx_submissions_exp ON submissions(expires_at);",
                    ) {
                        warn!("failed initializing SQLite TokenStore at {}: {}", p, e);
                        None
                    } else {
                        let _ = conn.execute(
                            "ALTER TABLE submissions ADD COLUMN is_pending INTEGER NOT NULL DEFAULT 0",
                            [],
                        );
                        // Any IN_QUEUE row left from a crashed/restarted process (including pre-upgrade schemas) can never complete.
                        // Match `"status":1,` or `"status":1}` explicitly so codes 10-13 (SIGABRT/NZEC/OTHER/IE) are preserved.
                        let _ = conn.execute(
                            "DELETE FROM submissions WHERE is_pending = 1 OR CAST(payload AS TEXT) LIKE '%\"status\":1,%' OR CAST(payload AS TEXT) LIKE '%\"status\":1}%'",
                            [],
                        );
                        Some(Arc::new(StdMutex::new(conn)))
                    }
                }
                Err(e) => {
                    warn!("failed opening SQLite TokenStore at {}: {}", p, e);
                    None
                }
            }
        });

        Self {
            ttl: Duration::from_secs(ttl_secs.max(30)),
            max_entries: max_entries.max(64),
            max_bytes,
            current_bytes: AtomicU64::new(0),
            items: DashMap::new(),
            pending: DashMap::new(),
            stale_pending_deletes: DashMap::new(),
            op_mu: Arc::new(tokio::sync::Mutex::new(())),
            db,
        }
    }

    pub fn new_token() -> String {
        format!("fj0-{}", Uuid::new_v4())
    }

    fn insert_mem_item(&self, token: String, exp: i64, res: InternalResult) {
        let bytes = approx_result_bytes(&res);
        if bytes > self.max_bytes {
            return;
        }
        if let Some(old) = self.items.insert(token, (exp, bytes, res)) {
            self.current_bytes.fetch_sub(old.1, Ordering::Relaxed);
        }
        self.current_bytes.fetch_add(bytes, Ordering::Relaxed);
    }

    fn remove_mem_item(&self, token: &str) -> bool {
        if let Some((_, removed)) = self.items.remove(token) {
            self.current_bytes.fetch_sub(removed.1, Ordering::Relaxed);
            true
        } else {
            false
        }
    }

    fn sweep_mem_expired(&self, now: i64) -> usize {
        let mut expired_keys = Vec::new();
        for entry in self.items.iter() {
            if entry.value().0 < now {
                expired_keys.push(entry.key().clone());
            }
        }
        let mut removed = 0usize;
        for k in expired_keys {
            if self.remove_mem_item(&k) {
                removed += 1;
            }
        }
        self.pending.retain(|_, (exp, _)| *exp >= now);
        self.stale_pending_deletes.retain(|_, exp| *exp >= now);
        removed
    }

    fn ensure_mem_capacity(&self, now: i64, incoming_bytes: u64) {
        if incoming_bytes > self.max_bytes {
            return;
        }
        if self.items.len() >= self.max_entries
            || self
                .current_bytes
                .load(Ordering::Relaxed)
                .saturating_add(incoming_bytes)
                > self.max_bytes
        {
            self.sweep_mem_expired(now);
            while !self.items.is_empty()
                && (self.items.len() >= self.max_entries
                    || self
                        .current_bytes
                        .load(Ordering::Relaxed)
                        .saturating_add(incoming_bytes)
                        > self.max_bytes)
            {
                let first_key = { self.items.iter().next().map(|e| e.key().clone()) };
                if let Some(k) = first_key {
                    self.remove_mem_item(&k);
                } else {
                    break;
                }
            }
        }
    }

    pub async fn put_checked(&self, result: InternalResult) -> Result<(), String> {
        let _guard = self.op_mu.lock().await;
        let now = unix_now_secs();
        let exp = now + self.ttl.as_secs() as i64;
        let is_pending = result.status == crate::types::Judge0Status::IN_QUEUE;
        let is_pend_num: i64 = if is_pending { 1 } else { 0 };

        if let Some(db) = &self.db {
            let db_c = Arc::clone(db);
            let res_c = result.clone();
            tokio::task::spawn_blocking(move || -> Result<(), String> {
                let payload =
                    serde_json::to_vec(&res_c).map_err(|e| format!("serialize token: {}", e))?;
                let mut last_err = String::new();
                for (i, delay_ms) in [0u64, 15, 50].iter().enumerate() {
                    if *delay_ms > 0 {
                        std::thread::sleep(Duration::from_millis(*delay_ms));
                    }
                    let conn = db_c
                        .lock()
                        .map_err(|_| "token store mutex poisoned".to_string())?;
                    match conn.execute(
                        "INSERT OR REPLACE INTO submissions (token, payload, expires_at, is_pending) VALUES (?1, ?2, ?3, ?4)",
                        params![res_c.token, payload, exp, is_pend_num],
                    ) {
                        Ok(_) => return Ok(()),
                        Err(e) => {
                            last_err = e.to_string();
                            warn!("SQLite TokenStore put attempt {} error: {}", i + 1, e);
                        }
                    }
                }
                Err(format!("SQLite TokenStore put failed: {}", last_err))
            })
            .await
            .map_err(|e| format!("token store task join error: {}", e))??;
        }
        if is_pending {
            self.pending.insert(result.token.clone(), (exp, result));
        } else {
            let tok = result.token.clone();
            let fitted = fit_result_to_budget(result, self.max_bytes);
            self.ensure_mem_capacity(now, approx_result_bytes(&fitted));
            self.insert_mem_item(tok.clone(), exp, fitted);
            self.pending.remove(&tok);
        }
        Ok(())
    }

    /// Store a submission result, always preserving it in RAM even if best-effort SQLite fails.
    pub async fn put(&self, result: InternalResult) {
        let _guard = self.op_mu.lock().await;
        let now = unix_now_secs();
        let exp = now + self.ttl.as_secs() as i64;
        let is_pending = result.status == crate::types::Judge0Status::IN_QUEUE;
        let is_pend_num: i64 = if is_pending { 1 } else { 0 };

        if is_pending {
            self.pending
                .insert(result.token.clone(), (exp, result.clone()));
        } else {
            let tok = result.token.clone();
            let fitted = fit_result_to_budget(result.clone(), self.max_bytes);
            self.ensure_mem_capacity(now, approx_result_bytes(&fitted));
            self.insert_mem_item(tok.clone(), exp, fitted);
            self.pending.remove(&tok);
        }

        if let Some(db) = &self.db {
            let db_c = Arc::clone(db);
            let res_c = result;
            let _ = tokio::task::spawn_blocking(move || {
                if let Ok(payload) = serde_json::to_vec(&res_c) {
                    for (i, delay_ms) in [0u64, 15, 50].iter().enumerate() {
                        if *delay_ms > 0 {
                            std::thread::sleep(Duration::from_millis(*delay_ms));
                        }
                        let Ok(conn) = db_c.lock() else {
                            return;
                        };
                        match conn.execute(
                            "INSERT OR REPLACE INTO submissions (token, payload, expires_at, is_pending) VALUES (?1, ?2, ?3, ?4)",
                            params![res_c.token, payload, exp, is_pend_num],
                        ) {
                            Ok(_) => return,
                            Err(e) => warn!("SQLite TokenStore put attempt {} error: {}", i + 1, e),
                        }
                    }
                }
            })
            .await;
        }
    }

    /// Update an existing pending submission only if it was not concurrently deleted.
    /// Inserts into `items` BEFORE removing from `pending` so memory-only `get()` never hits a false 404.
    pub async fn complete_pending(&self, result: InternalResult) {
        let _guard = self.op_mu.lock().await;
        let now = unix_now_secs();
        let exp = now + self.ttl.as_secs() as i64;
        let tok = result.token.clone();

        let was_in_mem = self.pending.contains_key(&tok) || self.items.contains_key(&tok);
        let stale_ref = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let exists = if let Some(db) = &self.db {
            let db_c = Arc::clone(db);
            let res_c = result.clone();
            let stale_c = Arc::clone(&stale_ref);
            tokio::task::spawn_blocking(move || -> bool {
                let Ok(payload) = serde_json::to_vec(&res_c) else {
                    return was_in_mem;
                };
                for (i, delay_ms) in [0u64, 15, 40, 100].iter().enumerate() {
                    if *delay_ms > 0 {
                        std::thread::sleep(Duration::from_millis(*delay_ms));
                    }
                    let Ok(conn) = db_c.lock() else {
                        return was_in_mem;
                    };
                    match conn.execute(
                        "UPDATE submissions SET payload = ?1, expires_at = ?2, is_pending = 0 WHERE token = ?3",
                        params![payload, exp, res_c.token],
                    ) {
                        Ok(rows) => return rows > 0,
                        Err(e) => {
                            warn!(
                                "SQLite TokenStore complete_pending attempt {} error: {}",
                                i + 1,
                                e
                            );
                        }
                    }
                }
                let cleared = db_c
                    .lock()
                    .ok()
                    .and_then(|conn| {
                        conn.execute(
                            "DELETE FROM submissions WHERE token = ?1",
                            params![res_c.token],
                        )
                        .ok()
                    })
                    .is_some();
                if !cleared {
                    stale_c.store(true, Ordering::Relaxed);
                }
                was_in_mem
            })
            .await
            .unwrap_or(was_in_mem)
        } else {
            was_in_mem
        };

        if stale_ref.load(Ordering::Relaxed) {
            if self.stale_pending_deletes.len() >= 1024 {
                let evict_k = {
                    self.stale_pending_deletes
                        .iter()
                        .next()
                        .map(|e| e.key().clone())
                };
                if let Some(k) = evict_k {
                    self.stale_pending_deletes.remove(&k);
                }
            }
            self.stale_pending_deletes.insert(tok.clone(), exp);
        }
        if exists {
            let fitted = fit_result_to_budget(result, self.max_bytes);
            self.ensure_mem_capacity(now, approx_result_bytes(&fitted));
            self.insert_mem_item(tok.clone(), exp, fitted);
        }
        self.pending.remove(&tok);
    }

    pub async fn get(&self, token: &str) -> Option<InternalResult> {
        let now = unix_now_secs();
        if let Some(entry) = self.items.get(token) {
            if entry.0 < now {
                drop(entry);
                self.remove_mem_item(token);
            } else {
                return Some(entry.2.clone());
            }
        }
        if let Some(entry) = self.pending.get(token) {
            if entry.0 < now {
                drop(entry);
                self.pending.remove(token);
            } else {
                return Some(entry.1.clone());
            }
        }
        // Re-check items once more in case complete_pending handed off between the two checks.
        if let Some(entry) = self.items.get(token) {
            if entry.0 >= now {
                return Some(entry.2.clone());
            }
        }
        let db = self.db.as_ref()?;
        let _guard = self.op_mu.lock().await;
        if let Some(entry) = self.items.get(token) {
            if entry.0 >= now {
                return Some(entry.2.clone());
            }
        }
        if let Some(entry) = self.pending.get(token) {
            if entry.0 >= now {
                return Some(entry.1.clone());
            }
        }
        if self.stale_pending_deletes.contains_key(token) {
            let db_c = Arc::clone(db);
            let tok_c = token.to_string();
            let cleaned = tokio::task::spawn_blocking(move || {
                db_c.lock()
                    .ok()
                    .and_then(|conn| {
                        conn.execute("DELETE FROM submissions WHERE token = ?1", params![tok_c])
                            .ok()
                    })
                    .is_some()
            })
            .await
            .unwrap_or(false);
            if cleaned {
                self.stale_pending_deletes.remove(token);
            }
            return None;
        }
        let db_c = Arc::clone(db);
        let tok_c = token.to_string();
        if let Ok(Some((res, exp))) = tokio::task::spawn_blocking(move || {
            let conn = db_c.lock().ok()?;
            let (payload, exp) = conn
                .query_row(
                    "SELECT payload, expires_at FROM submissions WHERE token = ?1",
                    params![tok_c],
                    |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, i64>(1)?)),
                )
                .optional()
                .ok()??;
            if exp >= now {
                serde_json::from_slice::<InternalResult>(&payload)
                    .ok()
                    .map(|r| (r, exp))
            } else {
                let _ = conn.execute("DELETE FROM submissions WHERE token = ?1", params![tok_c]);
                None
            }
        })
        .await
        {
            let now_after = unix_now_secs();
            if exp < now_after {
                return None;
            }
            if res.status == crate::types::Judge0Status::IN_QUEUE {
                if let Some(entry) = self.pending.get(token) {
                    if entry.0 >= now_after {
                        return Some(entry.1.clone());
                    }
                }
                let db_del = Arc::clone(db);
                let tok_del = token.to_string();
                let _ = tokio::task::spawn_blocking(move || {
                    if let Ok(conn) = db_del.lock() {
                        let _ = conn.execute(
                            "DELETE FROM submissions WHERE token = ?1 AND (is_pending = 1 OR CAST(payload AS TEXT) LIKE '%\"status\":1,%' OR CAST(payload AS TEXT) LIKE '%\"status\":1}%')",
                            params![tok_del],
                        );
                    }
                })
                .await;
                return None;
            } else {
                let b = approx_result_bytes(&res);
                if b <= self.max_bytes {
                    self.ensure_mem_capacity(now_after, b);
                    let mut cached = res.clone();
                    if approx_result_cap_bytes(&cached) > self.max_bytes {
                        shrink_result_buffers(&mut cached);
                    }
                    self.insert_mem_item(token.to_string(), exp, cached);
                }
            }
            return Some(res);
        }
        None
    }

    pub async fn delete(&self, token: &str) -> Result<bool, String> {
        let _guard = self.op_mu.lock().await;
        let db_deleted = if let Some(db) = &self.db {
            let db_c = Arc::clone(db);
            let tok_c = token.to_string();
            tokio::task::spawn_blocking(move || -> Result<bool, String> {
                let conn = db_c
                    .lock()
                    .map_err(|_| "token store mutex poisoned".to_string())?;
                let rows = conn
                    .execute("DELETE FROM submissions WHERE token = ?1", params![tok_c])
                    .map_err(|e| format!("token store delete failed: {}", e))?;
                Ok(rows > 0)
            })
            .await
            .map_err(|e| format!("token store task join error: {}", e))??
        } else {
            false
        };
        let pend_deleted = self.pending.remove(token).is_some();
        let mem_deleted = self.remove_mem_item(token);
        Ok(mem_deleted || pend_deleted || db_deleted)
    }

    pub async fn sweep_expired(&self) -> usize {
        let now = unix_now_secs();
        let removed = self.sweep_mem_expired(now);
        if let Some(db) = &self.db {
            let stale_keys: Vec<String> = self
                .stale_pending_deletes
                .iter()
                .map(|e| e.key().clone())
                .collect();
            let db_c = Arc::clone(db);
            let reconciled = tokio::task::spawn_blocking(move || -> Vec<String> {
                let mut cleared = Vec::new();
                if let Ok(conn) = db_c.lock() {
                    let _ = conn.execute(
                        "DELETE FROM submissions WHERE expires_at < ?1",
                        params![now],
                    );
                    for k in stale_keys {
                        if conn
                            .execute("DELETE FROM submissions WHERE token = ?1", params![k])
                            .is_ok()
                        {
                            cleared.push(k);
                        }
                    }
                }
                cleared
            })
            .await
            .unwrap_or_default();
            for k in reconciled {
                self.stale_pending_deletes.remove(&k);
            }
        }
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

        assert!(cache.get("k0").is_none());
        assert!(p0.join("a.out").exists());
        drop(held);
        assert!(!p0.exists());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn token_store_sqlite_persists_across_reopen() {
        let db_file = std::env::temp_dir().join(format!("fj0-tokens-{}.db", Uuid::new_v4()));
        let db_str = db_file.to_str().unwrap();
        let tok = TokenStore::new_token();
        {
            let store = TokenStore::new(60, 64, Some(db_str));
            store
                .put(InternalResult {
                    token: tok.clone(),
                    language_id: 71,
                    status: Judge0Status::ACCEPTED,
                    stdout: Some(b"persisted\n".to_vec()),
                    stderr: None,
                    compile_output: None,
                    message: None,
                    time: Some("0.010".to_string()),
                    wall_time: Some("0.015".to_string()),
                    memory: Some(1024),
                    exit_code: Some(0),
                    exit_signal: None,
                    created_at: "2026-12-05T00:00:00.000Z".to_string(),
                    finished_at: "2026-12-05T00:00:00.015Z".to_string(),
                })
                .await;
        }
        // Reopen fresh TokenStore simulating server restart after SIGKILL
        let reopened = TokenStore::new(60, 64, Some(db_str));
        let loaded = reopened
            .get(&tok)
            .await
            .expect("expected token in SQLite WAL");
        assert_eq!(loaded.stdout.as_deref(), Some(&b"persisted\n"[..]));
        assert!(reopened.delete(&tok).await.unwrap());
        assert!(reopened.get(&tok).await.is_none());

        // Pending async completion must NOT resurrect a deleted token even across reopen
        let pend_tok = TokenStore::new_token();
        reopened
            .put(InternalResult {
                token: pend_tok.clone(),
                language_id: 71,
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
                created_at: "2026-12-05T00:00:00.000Z".to_string(),
                finished_at: "2026-12-05T00:00:00.000Z".to_string(),
            })
            .await;
        assert!(reopened.delete(&pend_tok).await.unwrap());
        reopened
            .complete_pending(InternalResult {
                token: pend_tok.clone(),
                language_id: 71,
                status: Judge0Status::ACCEPTED,
                stdout: Some(b"zombie\n".to_vec()),
                stderr: None,
                compile_output: None,
                message: None,
                time: Some("0.001".to_string()),
                wall_time: Some("0.001".to_string()),
                memory: Some(128),
                exit_code: Some(0),
                exit_signal: None,
                created_at: "2026-12-05T00:00:00.000Z".to_string(),
                finished_at: "2026-12-05T00:00:00.001Z".to_string(),
            })
            .await;
        assert!(reopened.get(&pend_tok).await.is_none());
        let reopened2 = TokenStore::new(60, 64, Some(db_str));
        assert!(reopened2.get(&pend_tok).await.is_none());

        // Capacity eviction (> max_entries=64) must never evict active IN_QUEUE pending jobs
        let mem_only = TokenStore::new(60, 64, None);
        for i in 0..80 {
            let mut p = loaded.clone();
            p.token = format!("fj0-pend-{}", i);
            p.status = Judge0Status::IN_QUEUE;
            mem_only.put(p).await;
        }
        for i in 0..80 {
            let mut done = loaded.clone();
            done.token = format!("fj0-pend-{}", i);
            done.status = Judge0Status::ACCEPTED;
            mem_only.complete_pending(done).await;
        }
        assert!(mem_only.pending.is_empty());
        assert!(mem_only.get("fj0-pend-79").await.is_some());
        assert!(mem_only.items.len() <= 64);

        // Status codes starting with 1 (e.g., 11 = RUNTIME_NZEC) must NOT be deleted as IN_QUEUE (1) on restart!
        let nzec_tok = TokenStore::new_token();
        let mut nzec = loaded.clone();
        nzec.token = nzec_tok.clone();
        nzec.status = Judge0Status::RUNTIME_NZEC;
        reopened2.put(nzec).await;
        let reopened3 = TokenStore::new(60, 64, Some(db_str));
        let nzec_loaded = reopened3
            .get(&nzec_tok)
            .await
            .expect("RUNTIME_NZEC (status 11) must survive SQLite reopen");
        assert_eq!(nzec_loaded.status, Judge0Status::RUNTIME_NZEC);

        // Oversized results must be truncated strictly within TOKEN_MAX_BYTES
        let mut huge = loaded.clone();
        huge.stdout = Some(vec![b'a'; 1_200_000]);
        huge.stderr = Some(vec![b'b'; 400_000]);
        huge.compile_output = Some("c".repeat(400_000));
        huge.message = Some("m".repeat(5_000));
        let fitted = fit_result_to_budget(huge, 1_048_576);
        assert!(
            approx_result_bytes(&fitted) <= 1_048_576,
            "fitted result byte estimate {} exceeded 1_048_576",
            approx_result_bytes(&fitted)
        );
        assert!(approx_result_cap_bytes(&fitted) <= 1_048_576);
        assert!(fitted.message.as_ref().unwrap().len() <= 1024);

        // Over-allocated empty/tiny buffers must also shrink within budget
        let mut over_cap = loaded.clone();
        let mut big_vec = Vec::with_capacity(2_000_000);
        big_vec.push(b'x');
        over_cap.stdout = Some(big_vec);
        let fitted_cap = fit_result_to_budget(over_cap, 1_048_576);
        assert!(approx_result_cap_bytes(&fitted_cap) <= 1_048_576);

        let _ = std::fs::remove_file(&db_file);
        let _ = std::fs::remove_file(format!("{}-wal", db_str));
        let _ = std::fs::remove_file(format!("{}-shm", db_str));
    }
}

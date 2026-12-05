use crate::metrics::Metrics;
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::Read;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};
use tokio::process::Command;
use tokio::sync::{mpsc, Mutex, OwnedSemaphorePermit, Semaphore};
use tracing::{debug, error, warn};

#[derive(Clone, Debug, Default)]
pub struct IsolateMeta {
    pub time_s: f64,
    pub wall_s: f64,
    pub cg_mem_kb: u64,
    pub exit_code: Option<i32>,
    pub exit_sig: Option<i32>,
    pub status: Option<String>, // "RE", "SG", "TO", "XX"
    pub message: Option<String>,
    pub cg_oom_killed: bool,
}

impl IsolateMeta {
    pub fn parse(content: &str) -> Self {
        let mut map = HashMap::new();
        for line in content.lines() {
            if let Some((k, v)) = line.split_once(':') {
                map.insert(k.trim(), v.trim());
            }
        }
        let cg_mem_kb = map.get("cg-mem").and_then(|v| v.parse().ok()).unwrap_or(0);
        let max_rss_kb = map.get("max-rss").and_then(|v| v.parse().ok()).unwrap_or(0);
        Self {
            time_s: map.get("time").and_then(|v| v.parse().ok()).unwrap_or(0.0),
            wall_s: map
                .get("time-wall")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0.0),
            cg_mem_kb: if cg_mem_kb > 0 { cg_mem_kb } else { max_rss_kb },
            exit_code: map.get("exitcode").and_then(|v| v.parse().ok()),
            exit_sig: map.get("exitsig").and_then(|v| v.parse().ok()),
            status: map.get("status").map(|s| s.to_string()),
            message: map.get("message").map(|s| s.to_string()),
            cg_oom_killed: map.get("cg-oom-killed").map(|v| *v == "1").unwrap_or(false),
        }
    }
}

/// Safely read a regular file without following symlinks, without blocking on FIFOs/devices,
/// and with an explicit byte cap to prevent OOM or host file disclosure.
pub fn safe_read_regular_file_capped(path: &Path, max_bytes: usize) -> std::io::Result<Vec<u8>> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.file_type().is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "refusing to read non-regular file",
        ));
    }
    let cap = (meta.len() as usize).min(max_bytes);
    let mut buf = Vec::with_capacity(cap.min(64 * 1024));
    let mut handle = file.take(max_bytes as u64);
    handle.read_to_end(&mut buf)?;
    Ok(buf)
}

pub struct BoxPool {
    tx: mpsc::Sender<(u32, PathBuf)>,
    rx: Mutex<mpsc::Receiver<(u32, PathBuf)>>,
    permits: Arc<Semaphore>,
    pub use_cg: bool,
    metrics: Arc<Metrics>,
}

impl BoxPool {
    pub async fn init(
        box_id_start: u32,
        workers: usize,
        cgroup_mode: &str,
        metrics: Arc<Metrics>,
    ) -> Result<Arc<Self>, String> {
        let use_cg = match cgroup_mode {
            "none" => false,
            "cg" => {
                init_single_box(box_id_start, true).await?;
                true
            }
            _ => {
                // Auto-detect whether `isolate --cg` works on this kernel/cgroup mount.
                match init_single_box(box_id_start, true).await {
                    Ok(_) => true,
                    Err(e) => {
                        warn!(
                            "isolate --cg unavailable ({}); falling back to non-cgroup rlimit mode (-m)",
                            e
                        );
                        init_single_box(box_id_start, false).await?;
                        false
                    }
                }
            }
        };

        // Keep 2x slots so returning boxes run full `--cleanup && --init` in the
        // background off the hot path without reducing active worker concurrency.
        let total_slots = (workers * 2).max(2);
        let (tx, rx) = mpsc::channel(total_slots);

        let first_dir = init_single_box(box_id_start, use_cg).await?;
        let _ = tx.send((box_id_start, first_dir)).await;

        for offset in 1..total_slots {
            let box_id = box_id_start + offset as u32;
            let box_dir = init_single_box(box_id, use_cg).await?;
            let _ = tx.send((box_id, box_dir)).await;
        }

        Ok(Arc::new(Self {
            tx,
            rx: Mutex::new(rx),
            permits: Arc::new(Semaphore::new(workers.max(1))),
            use_cg,
            metrics,
        }))
    }

    #[cfg(test)]
    pub fn empty_for_test(metrics: Arc<Metrics>) -> Arc<Self> {
        let (tx, rx) = mpsc::channel(1);
        Arc::new(Self {
            tx,
            rx: Mutex::new(rx),
            permits: Arc::new(Semaphore::new(1)),
            use_cg: false,
            metrics,
        })
    }

    pub async fn acquire(self: &Arc<Self>) -> Result<BoxLease, String> {
        tokio::time::timeout(std::time::Duration::from_secs(30), async {
            let permit = self
                .permits
                .clone()
                .acquire_owned()
                .await
                .map_err(|_| "isolate worker semaphore closed".to_string())?;

            let (box_id, box_dir) = {
                let mut rx = self.rx.lock().await;
                rx.recv()
                    .await
                    .ok_or_else(|| "isolate box pool exhausted (boxes quarantined)".to_string())?
            };

            self.metrics.active_workers.fetch_add(1, Ordering::Relaxed);
            Ok(BoxLease {
                box_id,
                box_dir,
                use_cg: self.use_cg,
                pool: Arc::clone(self),
                dirty_reinit: false,
                quarantined: false,
                _permit: Some(permit),
            })
        })
        .await
        .map_err(|_| "timed out waiting for healthy isolate box".to_string())?
    }

    fn return_box(self: &Arc<Self>, box_id: u32, _dirty_reinit: bool, quarantined: bool) {
        let pool = Arc::clone(self);
        tokio::spawn(async move {
            if quarantined {
                // Retry cleanup once in case a cancelled child process is tearing down.
                if cleanup_single_box(box_id, pool.use_cg).await.is_err() {
                    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                    if cleanup_single_box(box_id, pool.use_cg).await.is_err() {
                        pool.metrics.unhealthy_boxes.fetch_add(1, Ordering::Relaxed);
                        pool.metrics.active_workers.fetch_sub(1, Ordering::Relaxed);
                        error!("quarantined unhealthy isolate box {}", box_id);
                        return;
                    }
                }
                match init_single_box(box_id, pool.use_cg).await {
                    Ok(fresh_dir) => {
                        pool.metrics.active_workers.fetch_sub(1, Ordering::Relaxed);
                        let _ = pool.tx.send((box_id, fresh_dir)).await;
                    }
                    Err(e) => {
                        pool.metrics.unhealthy_boxes.fetch_add(1, Ordering::Relaxed);
                        pool.metrics.active_workers.fetch_sub(1, Ordering::Relaxed);
                        error!("quarantined unhealthy isolate box {}: {}", box_id, e);
                    }
                }
                return;
            }

            // Full `isolate --cleanup && --init` sweeps BOTH `/box` AND sandbox `/tmp`
            // (as well as resetting cgroup accounting), eliminating cross-tenant leaks.
            match init_single_box(box_id, pool.use_cg).await {
                Ok(fresh_dir) => {
                    pool.metrics.active_workers.fetch_sub(1, Ordering::Relaxed);
                    let _ = pool.tx.send((box_id, fresh_dir)).await;
                }
                Err(e) => {
                    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                    match init_single_box(box_id, pool.use_cg).await {
                        Ok(fresh_dir) => {
                            pool.metrics.active_workers.fetch_sub(1, Ordering::Relaxed);
                            let _ = pool.tx.send((box_id, fresh_dir)).await;
                        }
                        Err(_) => {
                            pool.metrics.unhealthy_boxes.fetch_add(1, Ordering::Relaxed);
                            pool.metrics.active_workers.fetch_sub(1, Ordering::Relaxed);
                            error!(
                                "reinit failed for box {}, quarantining to prevent dirty reuse: {}",
                                box_id, e
                            );
                        }
                    }
                }
            }
        });
    }
}

pub struct BoxLease {
    pub box_id: u32,
    pub box_dir: PathBuf,
    pub use_cg: bool,
    pool: Arc<BoxPool>,
    pub dirty_reinit: bool,
    pub quarantined: bool,
    _permit: Option<OwnedSemaphorePermit>,
}

impl Drop for BoxLease {
    fn drop(&mut self) {
        let _ = self._permit.take();
        self.pool
            .return_box(self.box_id, self.dirty_reinit, self.quarantined);
    }
}

async fn cleanup_single_box(box_id: u32, use_cg: bool) -> Result<(), String> {
    let mut args = Vec::new();
    if use_cg {
        args.push("--cg".to_string());
    }
    args.push("-b".to_string());
    args.push(box_id.to_string());
    args.push("--cleanup".to_string());
    let out = Command::new("isolate")
        .args(&args)
        .output()
        .await
        .map_err(|e| format!("spawn isolate --cleanup failed: {}", e))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).into_owned());
    }
    Ok(())
}

async fn init_single_box(box_id: u32, use_cg: bool) -> Result<PathBuf, String> {
    if let Err(e) = cleanup_single_box(box_id, use_cg).await {
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        cleanup_single_box(box_id, use_cg).await.map_err(|e2| {
            format!(
                "cleanup before init failed for box {}: {} ({})",
                box_id, e, e2
            )
        })?;
    }

    let mut args = Vec::new();
    if use_cg {
        args.push("--cg".to_string());
    }
    args.push("-b".to_string());
    args.push(box_id.to_string());
    args.push("--init".to_string());

    let out = Command::new("isolate")
        .args(&args)
        .output()
        .await
        .map_err(|e| format!("spawn isolate --init failed: {}", e))?;

    if !out.status.success() {
        return Err(format!(
            "isolate --init failed for box {} (cg={}): {}",
            box_id,
            use_cg,
            String::from_utf8_lossy(&out.stderr)
        ));
    }

    let root = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let box_path = PathBuf::from(&root).join("box");
    debug!(
        "initialized isolate box {} (cg={}) at {:?}",
        box_id, use_cg, box_path
    );
    Ok(box_path)
}

pub struct IsolateRunOpts<'a> {
    pub box_id: u32,
    pub use_cg: bool,
    pub cpu_time_s: f64,
    pub cpu_extra_time_s: f64,
    pub wall_time_s: f64,
    pub memory_kb: u64,
    pub stack_kb: u64,
    pub max_procs: u32,
    pub max_file_size_kb: u64,
    pub max_output_bytes: usize,
    pub allow_fcntl_locks: bool,
    pub stdin_bytes: &'a [u8],
    pub redirect_stderr_to_stdout: bool,
    pub extra_env: &'a [(&'a str, &'a str)],
    pub argv: &'a [&'a str],
}

fn reset_box_cgroup_limits(box_id: u32) {
    let mem_dir = format!("/sys/fs/cgroup/memory/box-{}", box_id);
    if Path::new(&mem_dir).exists() {
        let _ = std::fs::write(format!("{}/memory.memsw.limit_in_bytes", mem_dir), "-1");
        let _ = std::fs::write(format!("{}/memory.limit_in_bytes", mem_dir), "-1");
    }
}

static SUPPORTS_CG_TIMING: OnceLock<bool> = OnceLock::new();
static SUPPORTS_SYSCALLS: OnceLock<bool> = OnceLock::new();

fn isolate_help_has(flag: &str) -> bool {
    std::process::Command::new("isolate")
        .arg("--help")
        .output()
        .map(|o| {
            let s = String::from_utf8_lossy(&o.stdout);
            let e = String::from_utf8_lossy(&o.stderr);
            s.contains(flag) || e.contains(flag)
        })
        .unwrap_or(false)
}

fn supports_cg_timing() -> bool {
    *SUPPORTS_CG_TIMING.get_or_init(|| isolate_help_has("--cg-timing"))
}

fn supports_syscalls_flag() -> bool {
    *SUPPORTS_SYSCALLS.get_or_init(|| isolate_help_has("--syscalls"))
}

struct IoDirGuard(PathBuf);
impl Drop for IoDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub async fn run_isolate(
    opts: IsolateRunOpts<'_>,
) -> Result<(IsolateMeta, Vec<u8>, Vec<u8>), String> {
    if opts.use_cg {
        reset_box_cgroup_limits(opts.box_id);
    }

    // Host-side 0700 staging directory OUTSIDE `/box` so untrusted code can NEVER
    // symlink, mkfifo, or overwrite stdio or meta files.
    let io_dir =
        std::env::temp_dir().join(format!("fj0-io-{}-{}", opts.box_id, uuid::Uuid::new_v4()));
    let _io_guard = IoDirGuard(io_dir.clone());
    tokio::fs::create_dir_all(&io_dir)
        .await
        .map_err(|e| format!("create host io dir: {}", e))?;
    let _ = tokio::fs::set_permissions(&io_dir, std::fs::Permissions::from_mode(0o700)).await;

    let meta_path = io_dir.join("meta.txt");
    let in_path = io_dir.join("stdin.bin");
    let out_path = io_dir.join("stdout.bin");
    let err_path = io_dir.join("stderr.bin");

    tokio::fs::write(&in_path, opts.stdin_bytes)
        .await
        .map_err(|e| format!("write host stdin: {}", e))?;

    let in_file = File::open(&in_path).map_err(|e| format!("open host stdin: {}", e))?;
    let out_file = File::create(&out_path).map_err(|e| format!("create host stdout: {}", e))?;
    let err_file = if opts.redirect_stderr_to_stdout {
        out_file
            .try_clone()
            .map_err(|e| format!("clone stdout fd for stderr: {}", e))?
    } else {
        File::create(&err_path).map_err(|e| format!("create host stderr: {}", e))?
    };

    let mut cmd = Command::new("isolate");
    cmd.kill_on_drop(true);
    if opts.use_cg {
        cmd.arg("--cg");
    }
    cmd.args([
        "-s",
        "-b",
        &opts.box_id.to_string(),
        "-M",
        meta_path.to_str().unwrap_or("/tmp/meta.txt"),
        "-t",
        &format!("{:.3}", opts.cpu_time_s),
        "-x",
        &format!("{:.3}", opts.cpu_extra_time_s),
        "-w",
        &format!("{:.3}", opts.wall_time_s),
        "-k",
        &opts.stack_kb.to_string(),
        &format!("-p{}", opts.max_procs),
        "-f",
        &opts.max_file_size_kb.to_string(),
        "-E",
        "HOME=/tmp",
        "-E",
        "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
        "-d",
        "/etc:noexec",
    ]);

    if opts.use_cg {
        if supports_cg_timing() {
            cmd.arg("--cg-timing");
        }
        cmd.arg(format!("--cg-mem={}", opts.memory_kb));
    } else {
        // Without cgroup physical RSS accounting, `-m` enforces virtual address space
        // (RLIMIT_AS); allow >=2 GiB virtual so Go/JVM/V8 arena mmaps succeed safely.
        cmd.arg(format!("-m{}", opts.memory_kb.max(2_097_152)));
    }

    for (k, v) in opts.extra_env {
        cmd.arg("-E").arg(format!("{}={}", k, v));
    }
    if opts.allow_fcntl_locks && supports_syscalls_flag() {
        // Go's compiler locks `trim.txt` inside the box's private GOCACHE via flock();
        // clear only CF_SYSCALL_FCNTL (4) while keeping keyctl, vsock, and io_uring blocked.
        cmd.arg("--syscalls=11");
    }

    cmd.stdin(Stdio::from(in_file));
    cmd.stdout(Stdio::from(out_file));
    cmd.stderr(Stdio::from(err_file));

    cmd.arg("--run").arg("--");
    for arg in opts.argv {
        cmd.arg(arg);
    }

    let run_status = cmd.status().await;
    let max_out = opts.max_output_bytes;
    let redirect = opts.redirect_stderr_to_stdout;
    let meta_p = meta_path.clone();
    let out_p = out_path.clone();
    let err_p = err_path.clone();
    let io_d = io_dir.clone();

    // Read outputs and meta on blocking pool with O_NOFOLLOW + byte cap, then remove io_dir.
    let read_res = tokio::task::spawn_blocking(move || {
        let meta_txt = std::fs::read_to_string(&meta_p).unwrap_or_default();
        let stdout_bytes = safe_read_regular_file_capped(&out_p, max_out).unwrap_or_default();
        let stderr_bytes = if redirect {
            Vec::new()
        } else {
            safe_read_regular_file_capped(&err_p, max_out).unwrap_or_default()
        };
        let _ = std::fs::remove_dir_all(&io_d);
        (meta_txt, stdout_bytes, stderr_bytes)
    })
    .await
    .map_err(|e| format!("join stdio reader: {}", e))?;

    let status = run_status.map_err(|e| format!("failed to spawn isolate --run: {}", e))?;
    let (meta_content, stdout_bytes, stderr_bytes) = read_res;

    if meta_content.is_empty() && !status.success() {
        return Err(format!(
            "isolate produced no metadata (exit={:?}): {}",
            status.code(),
            String::from_utf8_lossy(&stderr_bytes)
        ));
    }

    Ok((
        IsolateMeta::parse(&meta_content),
        stdout_bytes,
        stderr_bytes,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn parse_isolate_metadata_variants() {
        let meta = IsolateMeta::parse("time:0.042\ntime-wall:0.055\ncg-mem:32480\nexitcode:0\n");
        assert!((meta.time_s - 0.042).abs() < 1e-6);
        assert!((meta.wall_s - 0.055).abs() < 1e-6);
        assert_eq!(meta.cg_mem_kb, 32480);
        assert_eq!(meta.exit_code, Some(0));
        assert!(meta.status.is_none());

        let oom = IsolateMeta::parse(
            "time:0.120\ntime-wall:0.140\ncg-mem:128000\ncg-oom-killed:1\nexitsig:9\nstatus:SG\n",
        );
        assert!(oom.cg_oom_killed);
        assert_eq!(oom.exit_sig, Some(9));
        assert_eq!(oom.status.as_deref(), Some("SG"));
    }

    #[test]
    fn safe_read_rejects_symlinks_and_caps_bytes() {
        let dir = std::env::temp_dir().join(format!("fj0-iso-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("secret.txt");
        std::fs::write(&target, b"TOP_SECRET_DATA").unwrap();
        let link = dir.join("sym.txt");
        symlink(&target, &link).unwrap();

        let err = safe_read_regular_file_capped(&link, 1024).unwrap_err();
        assert_ne!(err.kind(), std::io::ErrorKind::NotFound);

        let large = dir.join("big.bin");
        std::fs::write(&large, vec![b'A'; 4096]).unwrap();
        let capped = safe_read_regular_file_capped(&large, 100).unwrap();
        assert_eq!(capped.len(), 100);

        let _ = std::fs::remove_dir_all(&dir);
    }
}

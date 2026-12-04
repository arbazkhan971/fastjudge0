use crate::metrics::Metrics;
use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use tokio::process::Command;
use tokio::sync::{mpsc, Mutex};
use tracing::{debug, warn};

#[derive(Clone, Debug, Default)]
pub struct IsolateMeta {
    pub time_s: f64,
    pub wall_s: f64,
    pub cg_mem_kb: u64,
    pub exit_code: Option<i32>,
    pub exit_sig: Option<i32>,
    pub status: Option<String>, // "RE", "SG", "TO", "XX"
    pub message: Option<String>,
    #[allow(dead_code)]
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
        Self {
            time_s: map.get("time").and_then(|v| v.parse().ok()).unwrap_or(0.0),
            wall_s: map
                .get("time-wall")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0.0),
            cg_mem_kb: map
                .get("cg-mem")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0),
            exit_code: map.get("exitcode").and_then(|v| v.parse().ok()),
            exit_sig: map.get("exitsig").and_then(|v| v.parse().ok()),
            status: map.get("status").map(|s| s.to_string()),
            message: map.get("message").map(|s| s.to_string()),
            cg_oom_killed: map.get("cg-oom-killed").map(|v| *v == "1").unwrap_or(false),
        }
    }
}

pub struct BoxPool {
    tx: mpsc::Sender<(u32, PathBuf)>,
    rx: Mutex<mpsc::Receiver<(u32, PathBuf)>>,
    metrics: Arc<Metrics>,
}

impl BoxPool {
    pub async fn init(box_id_start: u32, workers: usize, metrics: Arc<Metrics>) -> Result<Arc<Self>, String> {
        let (tx, rx) = mpsc::channel(workers.max(1));
        for offset in 0..workers {
            let box_id = box_id_start + offset as u32;
            let box_dir = init_single_box(box_id).await?;
            let _ = tx.send((box_id, box_dir)).await;
        }
        Ok(Arc::new(Self {
            tx,
            rx: Mutex::new(rx),
            metrics,
        }))
    }

    #[cfg(test)]
    pub fn empty_for_test(metrics: Arc<Metrics>) -> Arc<Self> {
        let (tx, rx) = mpsc::channel(1);
        Arc::new(Self {
            tx,
            rx: Mutex::new(rx),
            metrics,
        })
    }

    pub async fn acquire(self: &Arc<Self>) -> Result<BoxLease, String> {
        let (box_id, box_dir) = {
            let mut rx = self.rx.lock().await;
            rx.recv()
                .await
                .ok_or_else(|| "isolate box pool closed".to_string())?
        };
        if let Err(e) = clean_dir_contents(&box_dir) {
            warn!("failed cleaning box {} dir: {}, reinitializing", box_id, e);
            if let Ok(reinit_dir) = init_single_box(box_id).await {
                self.metrics.active_workers.fetch_add(1, Ordering::Relaxed);
                return Ok(BoxLease {
                    box_id,
                    box_dir: reinit_dir,
                    pool: Arc::clone(self),
                    dirty_reinit: false,
                });
            }
        }
        self.metrics.active_workers.fetch_add(1, Ordering::Relaxed);
        Ok(BoxLease {
            box_id,
            box_dir,
            pool: Arc::clone(self),
            dirty_reinit: false,
        })
    }

    fn return_box(self: &Arc<Self>, box_id: u32, box_dir: PathBuf, dirty_reinit: bool) {
        let pool = Arc::clone(self);
        tokio::spawn(async move {
            let dir = if dirty_reinit {
                match init_single_box(box_id).await {
                    Ok(d) => d,
                    Err(e) => {
                        warn!("reinit box {} failed: {}", box_id, e);
                        box_dir
                    }
                }
            } else {
                let _ = clean_dir_contents(&box_dir);
                box_dir
            };
            pool.metrics.active_workers.fetch_sub(1, Ordering::Relaxed);
            let _ = pool.tx.send((box_id, dir)).await;
        });
    }
}

pub struct BoxLease {
    pub box_id: u32,
    pub box_dir: PathBuf,
    pool: Arc<BoxPool>,
    pub dirty_reinit: bool,
}

impl Drop for BoxLease {
    fn drop(&mut self) {
        self.pool
            .return_box(self.box_id, self.box_dir.clone(), self.dirty_reinit);
    }
}

async fn init_single_box(box_id: u32) -> Result<PathBuf, String> {
    // Cleanup any stale leftover from a previous crash before --init.
    let _ = Command::new("isolate")
        .args(["--cg", "-b", &box_id.to_string(), "--cleanup"])
        .output()
        .await;

    let out = Command::new("isolate")
        .args(["--cg", "-b", &box_id.to_string(), "--init"])
        .output()
        .await
        .map_err(|e| format!("spawn isolate --init failed: {}", e))?;

    if !out.status.success() {
        return Err(format!(
            "isolate --init failed for box {}: {}",
            box_id,
            String::from_utf8_lossy(&out.stderr)
        ));
    }

    let root = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let box_path = PathBuf::from(&root).join("box");
    debug!("initialized isolate box {} at {:?}", box_id, box_path);
    Ok(box_path)
}

pub fn clean_dir_contents(dir: &Path) -> std::io::Result<()> {
    if !dir.exists() {
        return Ok(());
    }
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let p = entry.path();
        let ft = entry.file_type()?;
        if ft.is_dir() {
            let _ = std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755));
            std::fs::remove_dir_all(&p)?;
        } else {
            std::fs::remove_file(&p)?;
        }
    }
    Ok(())
}

pub struct IsolateRunOpts<'a> {
    pub box_id: u32,
    pub box_dir: &'a Path,
    pub cpu_time_s: f64,
    pub cpu_extra_time_s: f64,
    pub wall_time_s: f64,
    pub memory_kb: u64,
    pub stack_kb: u64,
    pub max_procs: u32,
    pub max_file_size_kb: u64,
    pub stdin_rel: Option<&'a str>,
    pub stdout_rel: Option<&'a str>,
    pub stderr_rel: Option<&'a str>,
    pub extra_env: &'a [(&'a str, &'a str)],
    pub argv: &'a [&'a str],
}

/// Reset cgroup v1 memory & memsw limits to unlimited before invoking isolate
/// with a different --cg-mem value (raising memory.limit_in_bytes above a
/// previously lowered memory.memsw.limit_in_bytes returns EINVAL otherwise).
fn reset_box_cgroup_limits(box_id: u32) {
    let mem_dir = format!("/sys/fs/cgroup/memory/box-{}", box_id);
    let _ = std::fs::write(format!("{}/memory.memsw.limit_in_bytes", mem_dir), "-1");
    let _ = std::fs::write(format!("{}/memory.limit_in_bytes", mem_dir), "-1");
}

pub async fn run_isolate(opts: IsolateRunOpts<'_>) -> Result<IsolateMeta, String> {
    reset_box_cgroup_limits(opts.box_id);
    // Host-side meta file outside /box so student code cannot overwrite it.
    let meta_path = std::env::temp_dir().join(format!(
        "fj0-meta-{}-{}.txt",
        opts.box_id,
        uuid::Uuid::new_v4()
    ));

    let mut cmd = Command::new("isolate");
    cmd.args([
        "--cg",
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
        "--cg-timing",
        &format!("--cg-mem={}", opts.memory_kb),
        "-f",
        &opts.max_file_size_kb.to_string(),
        "-E",
        "HOME=/tmp",
        "-E",
        "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
        "-d",
        "/etc:noexec",
    ]);

    for (k, v) in opts.extra_env {
        cmd.arg("-E").arg(format!("{}={}", k, v));
    }
    if let Some(in_rel) = opts.stdin_rel {
        cmd.arg("-i").arg(in_rel);
    }
    if let Some(out_rel) = opts.stdout_rel {
        cmd.arg("-o").arg(out_rel);
    }
    if let Some(err_rel) = opts.stderr_rel {
        cmd.arg("-r").arg(err_rel);
    }

    cmd.arg("--run").arg("--");
    for arg in opts.argv {
        cmd.arg(arg);
    }

    // Ensure box dir itself allows traversing and any default outputs can be created.
    let _ = opts.box_dir;

    let output = cmd
        .output()
        .await
        .map_err(|e| format!("failed to spawn isolate --run: {}", e))?;

    let meta_content = tokio::fs::read_to_string(&meta_path).await.unwrap_or_default();
    let _ = tokio::fs::remove_file(&meta_path).await;

    if meta_content.is_empty() && !output.status.success() {
        return Err(format!(
            "isolate produced no metadata (exit={:?}): {}",
            output.status.code(),
            String::from_utf8_lossy(&output.stderr)
        ));
    }

    Ok(IsolateMeta::parse(&meta_content))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_isolate_metadata_variants() {
        let meta = IsolateMeta::parse(
            "time:0.042\ntime-wall:0.055\ncg-mem:32480\nexitcode:0\n",
        );
        assert!((meta.time_s - 0.042).abs() < 1e-6);
        assert!((meta.wall_s - 0.055).abs() < 1e-6);
        assert_eq!(meta.cg_mem_kb, 32480);
        assert_eq!(meta.exit_code, Some(0));
        assert!(meta.status.is_none());

        let tle = IsolateMeta::parse(
            "time:5.001\ntime-wall:5.012\ncg-mem:18200\nstatus:TO\nmessage:Time limit exceeded\n",
        );
        assert_eq!(tle.status.as_deref(), Some("TO"));

        let oom = IsolateMeta::parse(
            "time:0.120\ntime-wall:0.140\ncg-mem:128000\ncg-oom-killed:1\nexitsig:9\nstatus:SG\n",
        );
        assert!(oom.cg_oom_killed);
        assert_eq!(oom.exit_sig, Some(9));
        assert_eq!(oom.status.as_deref(), Some("SG"));
    }
}

use crate::cache::{copy_dir_files, CompileArtifact, CompileCache, TokenStore};
use crate::config::Config;
use crate::isolate::{run_isolate, BoxLease, BoxPool, IsolateMeta, IsolateRunOpts};
use crate::languages::{lookup_native_language, LanguageSpec, NativeKind};
use crate::metrics::Metrics;
use crate::types::{
    apply_redirect_stderr, judge_status_with_expected, utc_now_iso, DecodedSubmission,
    InternalResult, Judge0Status,
};
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use tracing::warn;

const JAVA_HOME_BIN: &str = "/usr/local/openjdk13/bin";
const HARNESS_DIR: &str = "/usr/local/share/fastjudge0";

pub struct Engine {
    pub cfg: Config,
    pub pool: Arc<BoxPool>,
    pub compile_cache: Arc<CompileCache>,
    pub tokens: Arc<TokenStore>,
    pub metrics: Arc<Metrics>,
    pub http: reqwest::Client,
}

impl Engine {
    pub fn internal_error(&self, language_id: u32, msg: &str) -> InternalResult {
        self.metrics.internal_errors.fetch_add(1, Ordering::Relaxed);
        let now = utc_now_iso();
        let tok = TokenStore::new_token();
        let res = InternalResult {
            token: tok,
            language_id,
            status: Judge0Status::INTERNAL_ERROR,
            stdout: None,
            stderr: None,
            compile_output: None,
            message: Some(msg.to_string()),
            time: None,
            wall_time: None,
            memory: None,
            exit_code: None,
            created_at: now.clone(),
            finished_at: now,
        };
        self.tokens.put(res.clone());
        res
    }

    pub async fn execute_native_batch(
        self: &Arc<Self>,
        items: &[(usize, DecodedSubmission)],
        out_slots: &mut [Option<InternalResult>],
    ) {
        // Group identical (language_id, source_code, compiler_options) preserving indices.
        let mut groups: BTreeMap<(u32, String, String), Vec<usize>> = BTreeMap::new();
        for (orig_idx, sub) in items {
            let key = (
                sub.language_id,
                sub.source_code.clone(),
                sub.compiler_options.clone(),
            );
            groups.entry(key).or_default().push(*orig_idx);
        }

        let mut by_orig: BTreeMap<usize, &DecodedSubmission> = BTreeMap::new();
        for (orig_idx, sub) in items {
            by_orig.insert(*orig_idx, sub);
        }

        let mut futs = Vec::with_capacity(groups.len());
        for ((lang_id, _, _), group_indices) in groups {
            let spec = lookup_native_language(lang_id).expect("native language");
            let subs: Vec<DecodedSubmission> = group_indices
                .iter()
                .map(|idx| by_orig[idx].clone())
                .collect();
            let this = Arc::clone(self);
            futs.push(async move {
                let res = this.execute_program_group(&spec, &subs).await;
                (group_indices, res)
            });
        }

        let completed = futures_join_all(futs).await;
        for (indices, group_results) in completed {
            for (orig_idx, mut r) in indices.into_iter().zip(group_results) {
                if r.token.is_empty() {
                    r.token = TokenStore::new_token();
                }
                self.tokens.put(r.clone());
                out_slots[orig_idx] = Some(r);
            }
        }
    }

    async fn execute_program_group(
        self: &Arc<Self>,
        spec: &LanguageSpec,
        subs: &[DecodedSubmission],
    ) -> Vec<InternalResult> {
        let first = &subs[0];
        let created_at = utc_now_iso();

        // 1. Compiled languages: compile ONCE via content-addressed CompileCache.
        let compiled_dir = if spec.is_compiled {
            let ckey = CompileCache::key_for(spec.id, &first.source_code, &first.compiler_options);
            let cache_res = self
                .compile_cache
                .get_or_compile(&ckey, || self.compile_once(spec, first, &ckey))
                .await;

            match cache_res {
                Err(e) => {
                    return vec![
                        self.internal_error(spec.id, &format!("compile error: {}", e));
                        subs.len()
                    ];
                }
                Ok((artifact, hit)) => {
                    if hit {
                        self.metrics
                            .compile_cache_hits
                            .fetch_add(1, Ordering::Relaxed);
                    } else {
                        self.metrics
                            .compile_cache_misses
                            .fetch_add(1, Ordering::Relaxed);
                    }
                    match &*artifact {
                        CompileArtifact::CompileError { message } => {
                            let finished_at = utc_now_iso();
                            return subs
                                .iter()
                                .map(|_| InternalResult {
                                    token: TokenStore::new_token(),
                                    language_id: spec.id,
                                    status: Judge0Status::COMPILATION_ERROR,
                                    stdout: None,
                                    stderr: None,
                                    compile_output: Some(message.clone()),
                                    message: None,
                                    time: None,
                                    wall_time: None,
                                    memory: None,
                                    exit_code: None,
                                    created_at: created_at.clone(),
                                    finished_at: finished_at.clone(),
                                })
                                .collect();
                        }
                        CompileArtifact::Success { dir } => Some(dir.clone()),
                    }
                }
            }
        } else {
            None
        };

        // 2. If >= 2 cases, harness enabled, and language supports multi-case batch harness,
        //    run all cases inside ONE isolate sandbox (falling back per case only if needed).
        let supports_harness = matches!(
            spec.kind,
            NativeKind::Java
                | NativeKind::Python
                | NativeKind::C
                | NativeKind::Cpp
                | NativeKind::Go
                | NativeKind::Rust
                | NativeKind::Sql
        );
        if self.cfg.batch_harness_enabled
            && subs.len() >= 2
            && supports_harness
            && first.command_line_arguments.trim().is_empty()
        {
            if let Some(batch_results) = self
                .try_run_harness_batch(spec, subs, compiled_dir.as_deref(), &created_at)
                .await
            {
                return batch_results;
            }
        }

        // 3. Single case, strict per-case mode, or Bash/JS: execute per case concurrently
        //    across pre-warmed isolate boxes.
        let mut case_futs = Vec::with_capacity(subs.len());
        for sub in subs {
            let cd = compiled_dir.clone();
            let this = Arc::clone(self);
            let spec_c = spec.clone();
            let sub_c = sub.clone();
            let ca = created_at.clone();
            case_futs.push(async move {
                this.run_single_case(&spec_c, &sub_c, cd.as_deref(), &ca)
                    .await
            });
        }
        futures_join_all(case_futs).await
    }

    async fn compile_once(
        &self,
        spec: &LanguageSpec,
        sub: &DecodedSubmission,
        cache_key: &str,
    ) -> Result<(CompileArtifact, bool), String> {
        let mut lease = self.pool.acquire().await?;
        let box_dir = &lease.box_dir;

        let src_path = box_dir.join(spec.source_file);
        fs::write(&src_path, sub.source_code.as_bytes())
            .map_err(|e| format!("write source: {}", e))?;
        let _ = fs::set_permissions(&src_path, fs::Permissions::from_mode(0o644));

        let cerr_rel = "_compile_err.txt";
        let cout_rel = "_compile_out.txt";

        let opts_parts: Vec<String> = sub
            .compiler_options
            .split_whitespace()
            .map(|s| s.to_string())
            .collect();

        let owned_argv: Vec<String> = match spec.kind {
            NativeKind::Java => {
                let mut v = vec![
                    format!("{}/javac", JAVA_HOME_BIN),
                    "-J-XX:TieredStopAtLevel=1".to_string(),
                    "-J-Xshare:auto".to_string(),
                ];
                v.extend(opts_parts);
                v.push(spec.source_file.to_string());
                v
            }
            NativeKind::C => {
                let mut v = vec!["/usr/local/gcc-9.2.0/bin/gcc".to_string()];
                v.extend(opts_parts);
                v.push(spec.source_file.to_string());
                v
            }
            NativeKind::Cpp => {
                let mut v = vec!["/usr/local/gcc-9.2.0/bin/g++".to_string()];
                v.extend(opts_parts);
                v.push(spec.source_file.to_string());
                v
            }
            NativeKind::Go => {
                let mut v = vec![
                    "/usr/local/go-1.13.5/bin/go".to_string(),
                    "build".to_string(),
                ];
                v.extend(opts_parts);
                v.push(spec.source_file.to_string());
                v
            }
            NativeKind::Rust => {
                let mut v = vec!["/usr/local/rust-1.40.0/bin/rustc".to_string()];
                v.extend(opts_parts);
                v.push(spec.source_file.to_string());
                v
            }
            NativeKind::TypeScript => {
                let mut v = vec!["/usr/bin/tsc".to_string()];
                v.extend(opts_parts);
                v.push(spec.source_file.to_string());
                v
            }
            _ => return Err("not a compiled language".to_string()),
        };

        let argv_refs: Vec<&str> = owned_argv.iter().map(|s| s.as_str()).collect();
        let meta = run_isolate(IsolateRunOpts {
            box_id: lease.box_id,
            box_dir,
            cpu_time_s: 15.0,
            cpu_extra_time_s: 1.0,
            wall_time_s: 20.0,
            memory_kb: 512_000,
            stack_kb: 64_000,
            max_procs: 60,
            max_file_size_kb: 32_768,
            stdin_rel: None,
            stdout_rel: Some(cout_rel),
            stderr_rel: Some(cerr_rel),
            extra_env: &[
                (
                    "LD_LIBRARY_PATH",
                    "/usr/local/gcc-9.2.0/lib64:/usr/local/gcc-9.2.0/lib",
                ),
                ("GOCACHE", "/tmp/.cache/go-build"),
                ("GOPATH", "/tmp/go"),
            ],
            argv: &argv_refs,
        })
        .await;

        let meta = match meta {
            Ok(m) => m,
            Err(e) => {
                lease.dirty_reinit = true;
                return Err(e);
            }
        };

        // Compile timeout: NEVER cache as a permanent compile error!
        if meta.status.as_deref() == Some("TO") {
            return Ok((
                CompileArtifact::CompileError {
                    message: "Compilation time limit exceeded.".to_string(),
                },
                false,
            ));
        }

        let err_txt = fs::read_to_string(box_dir.join(cerr_rel)).unwrap_or_default();
        let out_txt = fs::read_to_string(box_dir.join(cout_rel)).unwrap_or_default();

        if meta.exit_code != Some(0) || meta.status.is_some() {
            let mut combined = String::new();
            if !out_txt.is_empty() {
                combined.push_str(&out_txt);
            }
            if !err_txt.is_empty() {
                if !combined.is_empty() {
                    combined.push('\n');
                }
                combined.push_str(&err_txt);
            }
            if combined.is_empty() {
                combined = meta
                    .message
                    .unwrap_or_else(|| "Compilation failed".to_string());
            }
            return Ok((CompileArtifact::CompileError { message: combined }, true));
        }

        let dest = self.compile_cache.artifact_dir(cache_key);
        let tmp_dest = dest.with_extension("tmp");
        let _ = fs::remove_dir_all(&tmp_dest);
        fs::create_dir_all(&tmp_dest).map_err(|e| format!("create cache dir: {}", e))?;

        for entry in fs::read_dir(box_dir).map_err(|e| format!("read box: {}", e))? {
            let entry = entry.map_err(|e| format!("entry: {}", e))?;
            let p = entry.path();
            if !p.is_file() {
                continue;
            }
            let fname = entry.file_name();
            let name = fname.to_string_lossy();
            if name == cout_rel || name == cerr_rel || name == spec.source_file {
                continue;
            }
            let target = tmp_dest.join(&fname);
            fs::copy(&p, &target).map_err(|e| format!("copy artifact: {}", e))?;
            let perm = if name == "a.out" || name == "main" {
                0o755
            } else {
                0o644
            };
            let _ = fs::set_permissions(&target, fs::Permissions::from_mode(perm));
        }
        let _ = fs::set_permissions(&tmp_dest, fs::Permissions::from_mode(0o755));
        if fs::rename(&tmp_dest, &dest).is_err() {
            let _ = fs::remove_dir_all(&tmp_dest);
        }

        Ok((CompileArtifact::Success { dir: dest }, true))
    }

    async fn try_run_harness_batch(
        self: &Arc<Self>,
        spec: &LanguageSpec,
        subs: &[DecodedSubmission],
        compiled_dir: Option<&Path>,
        created_at: &str,
    ) -> Option<Vec<InternalResult>> {
        let mut lease = self.pool.acquire().await.ok()?;
        let box_dir = &lease.box_dir;

        let in_dir = box_dir.join("_fj_in");
        let out_dir = box_dir.join("_fj_out");
        if fs::create_dir_all(&in_dir).is_err() || fs::create_dir_all(&out_dir).is_err() {
            return None;
        }
        let _ = fs::set_permissions(&in_dir, fs::Permissions::from_mode(0o755));
        let _ = fs::set_permissions(&out_dir, fs::Permissions::from_mode(0o777));

        for (i, sub) in subs.iter().enumerate() {
            let in_file = in_dir.join(format!("in_{}.txt", i));
            if fs::write(&in_file, sub.stdin.as_bytes()).is_err() {
                return None;
            }
            let _ = fs::set_permissions(&in_file, fs::Permissions::from_mode(0o644));
        }

        if let Some(cdir) = compiled_dir {
            if copy_dir_files(cdir, box_dir).is_err() {
                return None;
            }
            for bin in ["a.out", "main"] {
                if fs::metadata(box_dir.join(bin)).is_ok() {
                    let _ =
                        fs::set_permissions(box_dir.join(bin), fs::Permissions::from_mode(0o755));
                }
            }
        } else {
            let src_path = box_dir.join(spec.source_file);
            if fs::write(&src_path, subs[0].source_code.as_bytes()).is_err() {
                return None;
            }
            let _ = fs::set_permissions(&src_path, fs::Permissions::from_mode(0o644));
        }

        let per_cpu = subs.iter().map(|s| s.cpu_time_limit).fold(5.0f64, f64::max);
        let per_extra = subs.iter().map(|s| s.cpu_extra_time).fold(1.0f64, f64::max);
        let per_wall = subs
            .iter()
            .map(|s| s.wall_time_limit)
            .fold(10.0f64, f64::max);
        let max_mem = subs
            .iter()
            .map(|s| s.memory_limit_kb)
            .max()
            .unwrap_or(128_000);
        let max_stack = subs
            .iter()
            .map(|s| s.stack_limit_kb)
            .max()
            .unwrap_or(64_000);
        let max_fsize = subs
            .iter()
            .map(|s| s.max_file_size_kb)
            .max()
            .unwrap_or(4096);
        let req_procs = subs.iter().map(|s| s.max_procs).max().unwrap_or(60);

        let n_str = subs.len().to_string();
        let per_wall_ms = ((per_wall * 1000.0) as u64).to_string();
        let cpu_s_str = format!("{:.3}", per_cpu);
        let wall_s_str = format!("{:.3}", per_wall);

        let mut agg_wall = (subs.len() as f64 * per_wall).min(45.0).max(per_wall + 2.0);
        let agg_cpu = (subs.len() as f64 * per_cpu).min(45.0).max(per_cpu + 2.0);
        let mut box_mem = max_mem;

        let (argv_owned, max_procs): (Vec<String>, u32) = match spec.kind {
            NativeKind::Java => {
                box_mem = max_mem.max(262_144);
                agg_wall = (subs.len() as f64 * per_wall + 2.0).min(45.0);
                (
                    vec![
                        format!("{}/java", JAVA_HOME_BIN),
                        "-XX:TieredStopAtLevel=1".to_string(),
                        "-Xshare:auto".to_string(),
                        "-XX:+UseSerialGC".to_string(),
                        "-Xss256k".to_string(),
                        "-cp".to_string(),
                        format!("{}:.", HARNESS_DIR),
                        "BatchRunner".to_string(),
                        ".".to_string(),
                        "_fj_in".to_string(),
                        "_fj_out".to_string(),
                        n_str,
                        per_wall_ms,
                    ],
                    req_procs.max(80),
                )
            }
            NativeKind::Python => (
                vec![
                    "/usr/local/python-3.8.1/bin/python3".to_string(),
                    format!("{}/batch_runner.py", HARNESS_DIR),
                    spec.source_file.to_string(),
                    "_fj_in".to_string(),
                    "_fj_out".to_string(),
                    n_str,
                    cpu_s_str,
                    wall_s_str,
                ],
                req_procs,
            ),
            NativeKind::C | NativeKind::Cpp => (
                vec![
                    "/usr/local/python-3.8.1/bin/python3".to_string(),
                    format!("{}/batch_exec.py", HARNESS_DIR),
                    "bin".to_string(),
                    "./a.out".to_string(),
                    "_fj_in".to_string(),
                    "_fj_out".to_string(),
                    n_str,
                    cpu_s_str,
                    wall_s_str,
                ],
                req_procs,
            ),
            NativeKind::Go | NativeKind::Rust => (
                vec![
                    "/usr/local/python-3.8.1/bin/python3".to_string(),
                    format!("{}/batch_exec.py", HARNESS_DIR),
                    "bin".to_string(),
                    "./main".to_string(),
                    "_fj_in".to_string(),
                    "_fj_out".to_string(),
                    n_str,
                    cpu_s_str,
                    wall_s_str,
                ],
                if spec.kind == NativeKind::Go {
                    req_procs.max(80)
                } else {
                    req_procs
                },
            ),
            NativeKind::Sql => (
                vec![
                    "/usr/local/python-3.8.1/bin/python3".to_string(),
                    format!("{}/batch_exec.py", HARNESS_DIR),
                    "sql".to_string(),
                    spec.source_file.to_string(),
                    "_fj_in".to_string(),
                    "_fj_out".to_string(),
                    n_str,
                    cpu_s_str,
                    wall_s_str,
                ],
                req_procs,
            ),
            _ => return None,
        };

        let argv_refs: Vec<&str> = argv_owned.iter().map(|s| s.as_str()).collect();
        let meta = run_isolate(IsolateRunOpts {
            box_id: lease.box_id,
            box_dir,
            cpu_time_s: agg_cpu,
            cpu_extra_time_s: per_extra,
            wall_time_s: agg_wall,
            memory_kb: box_mem,
            stack_kb: max_stack,
            max_procs,
            max_file_size_kb: max_fsize.max(8192),
            stdin_rel: None,
            stdout_rel: Some("_harness_out.txt"),
            stderr_rel: Some("_harness_err.txt"),
            extra_env: &[(
                "LD_LIBRARY_PATH",
                "/usr/local/gcc-9.2.0/lib64:/usr/local/gcc-9.2.0/lib",
            )],
            argv: &argv_refs,
        })
        .await;

        if let Err(e) = meta {
            warn!("batch harness isolate failed ({}): {}", spec.name, e);
            lease.dirty_reinit = true;
            return None;
        }
        let harness_meta = meta.unwrap();
        self.metrics
            .batch_harness_runs
            .fetch_add(1, Ordering::Relaxed);

        let mut results: Vec<Option<InternalResult>> = vec![None; subs.len()];
        let mut fallback_indices = Vec::new();
        let finished_at = utc_now_iso();

        for (i, sub) in subs.iter().enumerate() {
            let meta_path = out_dir.join(format!("meta_{}.txt", i));
            let Ok(meta_txt) = fs::read_to_string(&meta_path) else {
                fallback_indices.push(i);
                continue;
            };
            let parsed = parse_harness_meta(&meta_txt);
            if parsed.status == "FALLBACK" {
                fallback_indices.push(i);
                continue;
            }

            let stdout_raw = fs::read(out_dir.join(format!("out_{}.bin", i))).unwrap_or_default();
            let stderr_raw = fs::read(out_dir.join(format!("err_{}.bin", i))).unwrap_or_default();
            let (stdout_str, stderr_str) = apply_redirect_stderr(
                String::from_utf8_lossy(&stdout_raw).into_owned(),
                String::from_utf8_lossy(&stderr_raw).into_owned(),
                sub.redirect_stderr_to_stdout,
            );

            let exec_status = match parsed.status.as_str() {
                "OK" => Judge0Status::ACCEPTED,
                "TLE" => Judge0Status::TIME_LIMIT_EXCEEDED,
                "SG" => Judge0Status::from_signal(parsed.signal),
                "NZEC" => Judge0Status::RUNTIME_NZEC,
                _ => {
                    fallback_indices.push(i);
                    continue;
                }
            };

            let final_status = judge_status_with_expected(
                exec_status,
                &stdout_str,
                sub.expected_output.as_deref(),
            );
            let wall_ms = parsed.wall_ms.max(1);
            let cpu_ms = parsed.cpu_ms.max(1);
            let mem_kb = if parsed.rss_kb > 0 {
                parsed.rss_kb
            } else {
                harness_meta.cg_mem_kb.max(1024)
            };

            results[i] = Some(InternalResult {
                token: TokenStore::new_token(),
                language_id: spec.id,
                status: final_status,
                stdout: if stdout_str.is_empty() {
                    None
                } else {
                    Some(stdout_str)
                },
                stderr: if stderr_str.is_empty() {
                    None
                } else {
                    Some(stderr_str)
                },
                compile_output: None,
                message: None,
                time: Some(format!("{:.3}", (cpu_ms as f64) / 1000.0)),
                wall_time: Some(format!("{:.3}", (wall_ms as f64) / 1000.0)),
                memory: Some(mem_kb),
                exit_code: Some(parsed.exit),
                created_at: created_at.to_string(),
                finished_at: finished_at.clone(),
            });
        }

        drop(lease);

        if !fallback_indices.is_empty() {
            self.metrics
                .per_case_fallback_runs
                .fetch_add(fallback_indices.len() as u64, Ordering::Relaxed);
            let mut fb_futs = Vec::with_capacity(fallback_indices.len());
            let cd_owned: Option<PathBuf> = compiled_dir.map(|p| p.to_path_buf());
            for &idx in &fallback_indices {
                let sub = subs[idx].clone();
                let this = Arc::clone(self);
                let spec_c = spec.clone();
                let cd_c = cd_owned.clone();
                let ca = created_at.to_string();
                fb_futs.push(async move {
                    let r = this
                        .run_single_case(&spec_c, &sub, cd_c.as_deref(), &ca)
                        .await;
                    (idx, r)
                });
            }
            for (idx, r) in futures_join_all(fb_futs).await {
                results[idx] = Some(r);
            }
        }

        Some(results.into_iter().map(|r| r.unwrap()).collect())
    }

    async fn run_single_case(
        &self,
        spec: &LanguageSpec,
        sub: &DecodedSubmission,
        compiled_dir: Option<&Path>,
        created_at: &str,
    ) -> InternalResult {
        let mut lease: BoxLease = match self.pool.acquire().await {
            Ok(l) => l,
            Err(e) => return self.internal_error(spec.id, &e),
        };
        let box_dir = &lease.box_dir;

        if let Some(cdir) = compiled_dir {
            if let Err(e) = copy_dir_files(cdir, box_dir) {
                return self.internal_error(spec.id, &format!("copy compiled artifacts: {}", e));
            }
            for bin in ["a.out", "main"] {
                if fs::metadata(box_dir.join(bin)).is_ok() {
                    let _ =
                        fs::set_permissions(box_dir.join(bin), fs::Permissions::from_mode(0o755));
                }
            }
        } else {
            let src_path = box_dir.join(spec.source_file);
            if let Err(e) = fs::write(&src_path, sub.source_code.as_bytes()) {
                return self.internal_error(spec.id, &format!("write source: {}", e));
            }
            let _ = fs::set_permissions(&src_path, fs::Permissions::from_mode(0o644));
        }

        let in_rel = "_stdin.txt";
        let out_rel = "_stdout.txt";
        let err_rel = "_stderr.txt";
        if let Err(e) = fs::write(box_dir.join(in_rel), sub.stdin.as_bytes()) {
            return self.internal_error(spec.id, &format!("write stdin: {}", e));
        }
        let _ = fs::set_permissions(box_dir.join(in_rel), fs::Permissions::from_mode(0o644));

        let cmd_args: Vec<String> = sub
            .command_line_arguments
            .split_whitespace()
            .map(|s| s.to_string())
            .collect();

        let (argv_owned, stdin_choice): (Vec<String>, &str) = match spec.kind {
            NativeKind::Bash => {
                let mut v = vec![
                    "/usr/local/bash-5.0/bin/bash".to_string(),
                    spec.source_file.to_string(),
                ];
                v.extend(cmd_args);
                (v, in_rel)
            }
            NativeKind::C | NativeKind::Cpp => {
                let mut v = vec!["./a.out".to_string()];
                v.extend(cmd_args);
                (v, in_rel)
            }
            NativeKind::Go | NativeKind::Rust => {
                let mut v = vec!["./main".to_string()];
                v.extend(cmd_args);
                (v, in_rel)
            }
            NativeKind::Java => {
                let mut v = vec![
                    format!("{}/java", JAVA_HOME_BIN),
                    "-XX:TieredStopAtLevel=1".to_string(),
                    "-Xshare:auto".to_string(),
                    "-XX:+UseSerialGC".to_string(),
                    "Main".to_string(),
                ];
                v.extend(cmd_args);
                (v, in_rel)
            }
            NativeKind::JavaScript => {
                let mut v = vec![
                    "/usr/local/node-12.14.0/bin/node".to_string(),
                    spec.source_file.to_string(),
                ];
                v.extend(cmd_args);
                (v, in_rel)
            }
            NativeKind::Php => {
                let mut v = vec![
                    "/usr/local/php-7.4.1/bin/php".to_string(),
                    spec.source_file.to_string(),
                ];
                v.extend(cmd_args);
                (v, in_rel)
            }
            NativeKind::Python => {
                let mut v = vec![
                    "/usr/local/python-3.8.1/bin/python3".to_string(),
                    spec.source_file.to_string(),
                ];
                v.extend(cmd_args);
                (v, in_rel)
            }
            NativeKind::TypeScript => {
                let mut v = vec![
                    "/usr/local/node-12.14.0/bin/node".to_string(),
                    "script.js".to_string(),
                ];
                v.extend(cmd_args);
                (v, in_rel)
            }
            NativeKind::Sql => {
                let _ = fs::remove_file(box_dir.join("db.sqlite"));
                (
                    vec!["/usr/bin/sqlite3".to_string(), "db.sqlite".to_string()],
                    spec.source_file,
                )
            }
        };

        let max_procs = if spec.kind == NativeKind::Go {
            sub.max_procs.max(64)
        } else {
            sub.max_procs
        };
        let argv_refs: Vec<&str> = argv_owned.iter().map(|s| s.as_str()).collect();
        let meta = match run_isolate(IsolateRunOpts {
            box_id: lease.box_id,
            box_dir,
            cpu_time_s: sub.cpu_time_limit,
            cpu_extra_time_s: sub.cpu_extra_time,
            wall_time_s: sub.wall_time_limit,
            memory_kb: sub.memory_limit_kb,
            stack_kb: sub.stack_limit_kb,
            max_procs,
            max_file_size_kb: sub.max_file_size_kb,
            stdin_rel: Some(stdin_choice),
            stdout_rel: Some(out_rel),
            stderr_rel: Some(err_rel),
            extra_env: &[(
                "LD_LIBRARY_PATH",
                "/usr/local/gcc-9.2.0/lib64:/usr/local/gcc-9.2.0/lib",
            )],
            argv: &argv_refs,
        })
        .await
        {
            Ok(m) => m,
            Err(e) => {
                lease.dirty_reinit = true;
                return self.internal_error(spec.id, &e);
            }
        };

        let stdout_raw = fs::read(box_dir.join(out_rel)).unwrap_or_default();
        let stderr_raw = fs::read(box_dir.join(err_rel)).unwrap_or_default();
        let (stdout_str, stderr_str) = apply_redirect_stderr(
            String::from_utf8_lossy(&stdout_raw).into_owned(),
            String::from_utf8_lossy(&stderr_raw).into_owned(),
            sub.redirect_stderr_to_stdout,
        );

        let exec_status = map_isolate_status(&meta);
        let final_status =
            judge_status_with_expected(exec_status, &stdout_str, sub.expected_output.as_deref());

        InternalResult {
            token: TokenStore::new_token(),
            language_id: spec.id,
            status: final_status,
            stdout: if stdout_str.is_empty() {
                None
            } else {
                Some(stdout_str)
            },
            stderr: if stderr_str.is_empty() {
                None
            } else {
                Some(stderr_str)
            },
            compile_output: None,
            message: meta.message,
            time: Some(format!("{:.3}", meta.time_s)),
            wall_time: Some(format!("{:.3}", meta.wall_s)),
            memory: Some(meta.cg_mem_kb),
            exit_code: meta.exit_code,
            created_at: created_at.to_string(),
            finished_at: utc_now_iso(),
        }
    }
}

fn map_isolate_status(meta: &IsolateMeta) -> Judge0Status {
    match meta.status.as_deref() {
        None => {
            if meta.exit_code == Some(0) {
                Judge0Status::ACCEPTED
            } else {
                Judge0Status::RUNTIME_NZEC
            }
        }
        Some("TO") => Judge0Status::TIME_LIMIT_EXCEEDED,
        Some("SG") => Judge0Status::from_signal(meta.exit_sig.unwrap_or(0)),
        Some("RE") => Judge0Status::RUNTIME_NZEC,
        Some("XX") => Judge0Status::INTERNAL_ERROR,
        Some(_) => Judge0Status::RUNTIME_OTHER,
    }
}

#[derive(Default)]
struct HarnessCaseMeta {
    status: String,
    exit: i32,
    signal: i32,
    cpu_ms: u64,
    wall_ms: u64,
    rss_kb: u64,
}

fn parse_harness_meta(s: &str) -> HarnessCaseMeta {
    let mut m = HarnessCaseMeta::default();
    for line in s.lines() {
        if let Some((k, v)) = line.split_once('=') {
            match k.trim() {
                "status" => m.status = v.trim().to_string(),
                "exit" => m.exit = v.trim().parse().unwrap_or(0),
                "signal" => m.signal = v.trim().parse().unwrap_or(0),
                "cpu_ms" => m.cpu_ms = v.trim().parse().unwrap_or(1),
                "wall_ms" => m.wall_ms = v.trim().parse().unwrap_or(1),
                "ms" => {
                    let ms = v.trim().parse().unwrap_or(1);
                    m.wall_ms = ms;
                    if m.cpu_ms == 0 {
                        m.cpu_ms = ms;
                    }
                }
                "rss_kb" => m.rss_kb = v.trim().parse().unwrap_or(0),
                _ => {}
            }
        }
    }
    m
}

async fn futures_join_all<F>(futs: Vec<F>) -> Vec<F::Output>
where
    F: std::future::Future + Send + 'static,
    F::Output: Send + 'static,
{
    let mut handles = Vec::with_capacity(futs.len());
    for fut in futs {
        handles.push(tokio::spawn(fut));
    }
    let mut out = Vec::with_capacity(handles.len());
    for h in handles {
        out.push(h.await.expect("task panicked"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isolate_status_mapping_matches_judge0() {
        assert_eq!(
            map_isolate_status(&IsolateMeta {
                exit_code: Some(0),
                ..Default::default()
            }),
            Judge0Status::ACCEPTED
        );
        assert_eq!(
            map_isolate_status(&IsolateMeta {
                status: Some("TO".to_string()),
                ..Default::default()
            }),
            Judge0Status::TIME_LIMIT_EXCEEDED
        );
        assert_eq!(
            map_isolate_status(&IsolateMeta {
                status: Some("SG".to_string()),
                exit_sig: Some(11),
                ..Default::default()
            }),
            Judge0Status::RUNTIME_SIGSEGV
        );
        assert_eq!(
            map_isolate_status(&IsolateMeta {
                status: Some("RE".to_string()),
                exit_code: Some(1),
                ..Default::default()
            }),
            Judge0Status::RUNTIME_NZEC
        );
        assert_eq!(
            map_isolate_status(&IsolateMeta {
                status: Some("SG".to_string()),
                exit_sig: Some(9),
                cg_oom_killed: true,
                ..Default::default()
            }),
            Judge0Status::RUNTIME_OTHER
        );
    }

    #[test]
    fn harness_meta_parsing() {
        let m = parse_harness_meta("status=OK\nexit=0\nms=14\n");
        assert_eq!(m.status, "OK");
        assert_eq!(m.exit, 0);
        assert_eq!(m.wall_ms, 14);
        assert_eq!(m.cpu_ms, 14);
    }
}

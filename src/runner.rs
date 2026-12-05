use crate::archive::{
    extract_additional_files_safe, fingerprint_multi_files, write_inline_files_safe,
};
use crate::cache::{
    copy_dir_regular_files_safe, ArtifactDir, CompileArtifact, CompileCache, TokenStore,
};
use crate::config::Config;
use crate::isolate::{
    run_isolate, safe_read_regular_file_capped, BoxLease, BoxPool, IsolateMeta, IsolateRunOpts,
};
use crate::languages::{lookup_native_language, toolchains, LanguageSpec, NativeKind};
use crate::metrics::Metrics;
use crate::types::{
    apply_redirect_stderr_bytes, judge_status_with_expected_bytes, utc_now_iso, DecodedSubmission,
    InternalResult, Judge0Status,
};
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use tokio::sync::Semaphore;
use tracing::warn;

const HARNESS_DIR: &str = "/usr/local/share/fastjudge0";

pub struct Engine {
    pub cfg: Config,
    pub pool: Arc<BoxPool>,
    pub compile_cache: Arc<CompileCache>,
    pub tokens: Arc<TokenStore>,
    pub metrics: Arc<Metrics>,
    pub admission_sem: Arc<Semaphore>,
    pub http: reqwest::Client,
}

/// Reject dangerous compiler flags (`-wrapper`, `-fplugin`, `@file`, path escapes,
/// `-o` overrides, control characters) before invoking compilers inside `isolate`.
pub fn validate_compiler_options(opts: &str) -> Result<Vec<String>, String> {
    if opts.len() > 512 {
        return Err("compiler_options exceeds 512 byte limit".to_string());
    }
    if opts.bytes().any(|b| b == 0 || b == b'\n' || b == b'\r') {
        return Err("compiler_options contains forbidden control characters".to_string());
    }
    let mut out = Vec::new();
    let mut skip_check = false;
    for tok in opts.split_whitespace() {
        if skip_check {
            return Err(
                "compiler_options cannot supply file arguments to blocked flags".to_string(),
            );
        }
        let lower = tok.to_ascii_lowercase();
        if tok.starts_with('@')
            || tok.starts_with('/')
            || tok.contains("..")
            || lower == "-wrapper"
            || lower.starts_with("-wrapper=")
            || lower.starts_with("-fplugin")
            || lower.starts_with("-specs")
            || lower.starts_with("--specs")
            || lower == "-b"
            || lower.starts_with("-b")
            || lower == "-include"
            || lower == "-imacros"
            || lower == "-o"
            || lower.starts_with("-o/")
        {
            skip_check = true;
            let _ = skip_check;
            return Err(format!("disallowed compiler option '{}'", tok));
        }
        out.push(tok.to_string());
    }
    Ok(out)
}

fn uniform_batch_limits(subs: &[DecodedSubmission]) -> bool {
    let first = &subs[0];
    subs.iter().all(|s| {
        s.command_line_arguments.trim().is_empty()
            && s.additional_files_zip.is_none()
            && s.inline_files.is_empty()
            && (s.cpu_time_limit - first.cpu_time_limit).abs() < 1e-6
            && (s.cpu_extra_time - first.cpu_extra_time).abs() < 1e-6
            && (s.wall_time_limit - first.wall_time_limit).abs() < 1e-6
            && s.memory_limit_kb == first.memory_limit_kb
            && s.stack_limit_kb == first.stack_limit_kb
            && s.max_procs == first.max_procs
            && s.max_file_size_kb == first.max_file_size_kb
            && s.redirect_stderr_to_stdout == first.redirect_stderr_to_stdout
    })
}

impl Engine {
    pub fn internal_error(&self, language_id: u32, msg: &str) -> InternalResult {
        self.metrics.internal_errors.fetch_add(1, Ordering::Relaxed);
        let now = utc_now_iso();
        let tok = TokenStore::new_token();
        InternalResult {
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
            exit_signal: None,
            created_at: now.clone(),
            finished_at: now,
        }
    }

    pub async fn execute_native_batch(
        self: &Arc<Self>,
        items: &[(usize, DecodedSubmission)],
        out_slots: &mut [Option<InternalResult>],
        stop_on_first_failure: bool,
    ) {
        if items.is_empty() {
            return;
        }

        if stop_on_first_failure && items.len() > 1 {
            for (pos, (orig_idx, sub)) in items.iter().enumerate() {
                let spec = lookup_native_language(sub.language_id).expect("native language");
                let mut one = self
                    .execute_program_group(&spec, std::slice::from_ref(sub), false)
                    .await;
                let mut r = one
                    .pop()
                    .unwrap_or_else(|| self.internal_error(spec.id, "missing execution result"));
                if r.token.is_empty() {
                    r.token = TokenStore::new_token();
                }
                let failed = r.status != Judge0Status::ACCEPTED;
                self.tokens.put(r.clone()).await;
                out_slots[*orig_idx] = Some(r);

                if failed {
                    let skipped_at = utc_now_iso();
                    for (rem_idx, rem_sub) in &items[(pos + 1)..] {
                        let skip = InternalResult {
                            token: TokenStore::new_token(),
                            language_id: rem_sub.language_id,
                            status: Judge0Status::RUNTIME_OTHER,
                            stdout: None,
                            stderr: None,
                            compile_output: None,
                            message: Some("Skipped (stop_on_first_failure)".to_string()),
                            time: None,
                            wall_time: None,
                            memory: None,
                            exit_code: None,
                            exit_signal: None,
                            created_at: skipped_at.clone(),
                            finished_at: skipped_at.clone(),
                        };
                        self.tokens.put(skip.clone()).await;
                        out_slots[*rem_idx] = Some(skip);
                    }
                    break;
                }
            }
            return;
        }

        let mut groups: BTreeMap<(u32, String, String, String), Vec<usize>> = BTreeMap::new();
        for (orig_idx, sub) in items {
            let key = (
                sub.language_id,
                sub.source_code.clone(),
                sub.compiler_options.clone(),
                fingerprint_multi_files(sub.additional_files_zip.as_deref(), &sub.inline_files),
            );
            groups.entry(key).or_default().push(*orig_idx);
        }

        let mut by_orig: BTreeMap<usize, &DecodedSubmission> = BTreeMap::new();
        for (orig_idx, sub) in items {
            by_orig.insert(*orig_idx, sub);
        }

        let mut futs = Vec::with_capacity(groups.len());
        for ((lang_id, _, _, _), group_indices) in groups {
            let spec = lookup_native_language(lang_id).expect("native language");
            let subs: Vec<DecodedSubmission> = group_indices
                .iter()
                .map(|idx| by_orig[idx].clone())
                .collect();
            let this = Arc::clone(self);
            futs.push(async move {
                let res = this
                    .execute_program_group(&spec, &subs, stop_on_first_failure)
                    .await;
                (group_indices, res)
            });
        }

        let completed = futures_join_all(futs).await;
        for (indices, group_results) in completed {
            for (orig_idx, mut r) in indices.into_iter().zip(group_results) {
                if r.token.is_empty() {
                    r.token = TokenStore::new_token();
                }
                self.tokens.put(r.clone()).await;
                out_slots[orig_idx] = Some(r);
            }
        }
    }

    async fn execute_program_group(
        self: &Arc<Self>,
        spec: &LanguageSpec,
        subs: &[DecodedSubmission],
        stop_on_first_failure: bool,
    ) -> Vec<InternalResult> {
        let first = &subs[0];
        let created_at = utc_now_iso();
        let tc = toolchains();

        let compiled_art: Option<Arc<CompileArtifact>> = if spec.is_compiled {
            let files_fp =
                fingerprint_multi_files(first.additional_files_zip.as_deref(), &first.inline_files);
            let ckey = CompileCache::key_for(
                &tc.fingerprint,
                spec.id,
                &first.source_code,
                &first.compiler_options,
                &files_fp,
            );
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
                                    exit_signal: None,
                                    created_at: created_at.clone(),
                                    finished_at: finished_at.clone(),
                                })
                                .collect();
                        }
                        CompileArtifact::Success { .. } => Some(Arc::clone(&artifact)),
                    }
                }
            }
        } else {
            None
        };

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
            && !stop_on_first_failure
            && subs.len() >= 2
            && supports_harness
            && uniform_batch_limits(subs)
            && !subs
                .iter()
                .any(|s| s.additional_files_zip.is_some() || !s.inline_files.is_empty())
        {
            if let Some(batch_results) = self
                .try_run_harness_batch(spec, subs, compiled_art.as_ref(), &created_at)
                .await
            {
                return batch_results;
            }
        }

        if stop_on_first_failure && subs.len() > 1 {
            let mut results = Vec::with_capacity(subs.len());
            for (idx, sub) in subs.iter().enumerate() {
                let res = self
                    .run_single_case(spec, sub, compiled_art.as_ref(), &created_at)
                    .await;
                let failed = res.status != Judge0Status::ACCEPTED;
                results.push(res);
                if failed {
                    let skipped_at = utc_now_iso();
                    for _ in (idx + 1)..subs.len() {
                        results.push(InternalResult {
                            token: TokenStore::new_token(),
                            language_id: spec.id,
                            status: Judge0Status::RUNTIME_OTHER,
                            stdout: None,
                            stderr: None,
                            compile_output: None,
                            message: Some("Skipped (stop_on_first_failure)".to_string()),
                            time: None,
                            wall_time: None,
                            memory: None,
                            exit_code: None,
                            exit_signal: None,
                            created_at: created_at.clone(),
                            finished_at: skipped_at.clone(),
                        });
                    }
                    break;
                }
            }
            return results;
        }

        let mut case_futs = Vec::with_capacity(subs.len());
        for sub in subs {
            let art = compiled_art.clone();
            let this = Arc::clone(self);
            let spec_c = spec.clone();
            let sub_c = sub.clone();
            let ca = created_at.clone();
            case_futs.push(async move {
                this.run_single_case(&spec_c, &sub_c, art.as_ref(), &ca)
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
        let opts_parts = match validate_compiler_options(&sub.compiler_options) {
            Ok(p) => p,
            Err(msg) => return Ok((CompileArtifact::CompileError { message: msg }, true)),
        };

        let mut lease = self.pool.acquire().await?;
        let box_dir = &lease.box_dir;

        if let Some(zip_bytes) = sub.additional_files_zip.as_deref() {
            extract_additional_files_safe(zip_bytes, box_dir)?;
        }
        if !sub.inline_files.is_empty() {
            write_inline_files_safe(&sub.inline_files, box_dir)?;
        }

        if !spec.source_file.is_empty() {
            let src_path = box_dir.join(spec.source_file);
            fs::write(&src_path, sub.source_code.as_bytes())
                .map_err(|e| format!("write source: {}", e))?;
            let _ = fs::set_permissions(&src_path, fs::Permissions::from_mode(0o644));
        }

        // Recursively snapshot pre-existing input relative paths so static attachments
        // (e.g. helper.h, pkg/Helper.java) are not republished, while preserving nested
        // compiler outputs (e.g. pkg/Helper.class, lib/helper.js, a.out, main).
        fn collect_staged_inputs(
            dir: &std::path::Path,
            rel_prefix: &str,
            kind: NativeKind,
            out: &mut Vec<String>,
        ) {
            let Ok(rd) = fs::read_dir(dir) else { return };
            for ent in rd.flatten() {
                let path = ent.path();
                let Ok(meta) = fs::symlink_metadata(&path) else {
                    continue;
                };
                if meta.file_type().is_symlink() {
                    continue;
                }
                let name = ent.file_name().to_string_lossy().into_owned();
                let rel = if rel_prefix.is_empty() {
                    name.clone()
                } else {
                    format!("{}/{}", rel_prefix, name)
                };
                if meta.file_type().is_dir() {
                    collect_staged_inputs(&path, &rel, kind, out);
                    continue;
                }
                if meta.file_type().is_file() {
                    let is_comp_out = matches!(
                        rel.as_str(),
                        "a.out" | "main" | "Main" | "Main.exe" | "luac.out" | "script.js"
                    ) || ((kind == NativeKind::Java
                        || kind == NativeKind::Extra)
                        && rel.ends_with(".class"))
                        || (kind == NativeKind::TypeScript && rel.ends_with(".js"));
                    if !is_comp_out && !out.contains(&rel) {
                        out.push(rel);
                    }
                }
            }
        }
        let mut staged_inputs: Vec<String> = Vec::new();
        if !spec.source_file.is_empty()
            && !matches!(spec.source_file, "a.out" | "main" | "script.js")
        {
            staged_inputs.push(spec.source_file.to_string());
        }
        collect_staged_inputs(box_dir, "", spec.kind, &mut staged_inputs);

        let tc = toolchains();
        let owned_argv: Vec<String> = match spec.kind {
            NativeKind::Java => {
                let mut v = vec![tc.javac.to_string()];
                v.extend(opts_parts);
                v.push(spec.source_file.to_string());
                v
            }
            NativeKind::C => {
                let mut v = vec![tc.gcc.to_string()];
                v.extend(opts_parts);
                v.push(spec.source_file.to_string());
                v
            }
            NativeKind::Cpp => {
                let mut v = vec![tc.gxx.to_string()];
                v.extend(opts_parts);
                v.push(spec.source_file.to_string());
                v
            }
            NativeKind::Go => {
                let mut v = vec![tc.go.to_string(), "build".to_string()];
                v.extend(opts_parts);
                v.push(spec.source_file.to_string());
                v
            }
            NativeKind::Rust => {
                let mut v = vec![tc.rustc.to_string()];
                v.extend(opts_parts);
                v.push(spec.source_file.to_string());
                v
            }
            NativeKind::TypeScript => {
                let mut v = vec![tc.tsc.to_string()];
                v.extend(opts_parts);
                v.push(spec.source_file.to_string());
                v
            }
            NativeKind::Extra => {
                let Some(ex) = spec.extra else {
                    return Err("missing extra language spec".to_string());
                };
                if ex.compile_argv.is_empty() {
                    return Err("not a compiled language".to_string());
                }
                let mut v: Vec<String> = ex.compile_argv.iter().map(|s| s.to_string()).collect();
                v.extend(opts_parts);
                if !ex.compile_is_shell_wrapper {
                    v.push(spec.source_file.to_string());
                }
                v
            }
            _ => return Err("not a compiled language".to_string()),
        };

        let mut comp_env: Vec<(&str, &str)> = vec![
            ("LD_LIBRARY_PATH", tc.ld_library_path),
            ("GOCACHE", "/tmp/.cache/go-build"),
            ("GOPATH", "/tmp/go"),
        ];
        if let Some(ex) = spec.extra {
            for &(k, v) in ex.extra_env {
                if let Some(existing) = comp_env.iter_mut().find(|(ek, _)| *ek == k) {
                    existing.1 = v;
                } else {
                    comp_env.push((k, v));
                }
            }
        }
        let compile_mem_kb = spec.extra.map_or(512_000, |e| e.compile_mem_kb);
        let compile_wall_s = if spec.extra.is_some() { 30.0 } else { 20.0 };
        let compile_max_procs = if spec.extra.is_some() { 120 } else { 80 };

        let argv_refs: Vec<&str> = owned_argv.iter().map(|s| s.as_str()).collect();
        lease.dirty_reinit = true;
        let run_res = run_isolate(IsolateRunOpts {
            box_id: lease.box_id,
            use_cg: lease.use_cg,
            cpu_time_s: 15.0,
            cpu_extra_time_s: 1.0,
            wall_time_s: compile_wall_s,
            memory_kb: compile_mem_kb,
            stack_kb: 64_000,
            max_procs: compile_max_procs,
            max_file_size_kb: 32_768,
            max_output_bytes: 262_144,
            allow_fcntl_locks: spec.kind == NativeKind::Go,
            stdin_bytes: &[],
            redirect_stderr_to_stdout: false,
            extra_env: &comp_env,
            argv: &argv_refs,
        })
        .await;
        lease.dirty_reinit = false;
        let (meta, out_bytes, err_bytes) = match run_res {
            Ok(v) => v,
            Err(e) => {
                lease.quarantined = true;
                return Err(e);
            }
        };

        // Never cache compile timeout (TO), signal/OOM (SG), or isolate internal error (XX).
        match meta.status.as_deref() {
            Some("TO") => {
                return Ok((
                    CompileArtifact::CompileError {
                        message: "Compilation time limit exceeded.".to_string(),
                    },
                    false,
                ));
            }
            Some("SG") => {
                let msg = meta
                    .message
                    .unwrap_or_else(|| "Compiler terminated by signal.".to_string());
                return Ok((CompileArtifact::CompileError { message: msg }, false));
            }
            Some("XX") => {
                lease.quarantined = true;
                return Err(meta
                    .message
                    .unwrap_or_else(|| "isolate internal error during compilation".to_string()));
            }
            _ => {}
        }

        let err_txt = String::from_utf8_lossy(&err_bytes);
        let out_txt = String::from_utf8_lossy(&out_bytes);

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

        let ignore_refs: Vec<&str> = staged_inputs.iter().map(|s| s.as_str()).collect();
        let total_bytes =
            copy_dir_regular_files_safe(box_dir, &tmp_dest, 32 * 1024 * 1024, &ignore_refs)
                .inspect_err(|_| {
                    let _ = fs::remove_dir_all(&tmp_dest);
                })?;

        for bin in ["a.out", "main", "Main"] {
            let p = tmp_dest.join(bin);
            if p.exists() {
                let _ = fs::set_permissions(&p, fs::Permissions::from_mode(0o755));
            }
        }
        let _ = fs::set_permissions(&tmp_dest, fs::Permissions::from_mode(0o755));
        if let Err(e) = fs::rename(&tmp_dest, &dest) {
            let _ = fs::remove_dir_all(&tmp_dest);
            if !dest.exists() {
                return Err(format!("publish compile artifact failed: {}", e));
            }
        }

        Ok((
            CompileArtifact::Success {
                dir: ArtifactDir::new(dest, total_bytes),
            },
            true,
        ))
    }

    async fn try_run_harness_batch(
        self: &Arc<Self>,
        spec: &LanguageSpec,
        subs: &[DecodedSubmission],
        compiled_art: Option<&Arc<CompileArtifact>>,
        created_at: &str,
    ) -> Option<Vec<InternalResult>> {
        let tc = toolchains();
        let mut lease = self.pool.acquire().await.ok()?;
        let box_dir = &lease.box_dir;

        let in_dir = box_dir.join("_fj_in");
        let out_dir = box_dir.join("_fj_out");
        if fs::create_dir_all(&in_dir).is_err() || fs::create_dir_all(&out_dir).is_err() {
            lease.quarantined = true;
            return None;
        }
        let _ = fs::set_permissions(&in_dir, fs::Permissions::from_mode(0o755));
        let _ = fs::set_permissions(&out_dir, fs::Permissions::from_mode(0o777));

        for (i, sub) in subs.iter().enumerate() {
            let in_file = in_dir.join(format!("in_{}.txt", i));
            if fs::write(&in_file, &sub.stdin_bytes).is_err() {
                return None;
            }
            let _ = fs::set_permissions(&in_file, fs::Permissions::from_mode(0o644));
        }

        if let Some(art) = compiled_art {
            let CompileArtifact::Success { dir } = &**art else {
                return None;
            };
            if copy_dir_regular_files_safe(&dir.path, box_dir, 32 * 1024 * 1024, &[]).is_err() {
                return None;
            }
            for bin in ["a.out", "main", "Main"] {
                if box_dir.join(bin).exists() {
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

        let per_cpu = subs[0].cpu_time_limit;
        let per_extra = subs[0].cpu_extra_time;
        let per_wall = subs[0].wall_time_limit;
        let max_mem = subs[0].memory_limit_kb;
        let max_stack = subs[0].stack_limit_kb;
        let max_fsize = subs[0].max_file_size_kb;
        let req_procs = subs[0].max_procs;

        let n_str = subs.len().to_string();
        let per_wall_ms = ((per_wall * 1000.0).round() as u64).max(100).to_string();
        let cpu_s_str = format!("{:.3}", per_cpu);
        let wall_s_str = format!("{:.3}", per_wall);
        let max_cap_str = self.cfg.max_output_bytes.to_string();

        let agg_wall = (subs.len() as f64 * per_wall).min(45.0).max(per_wall + 1.0);
        let agg_cpu = (subs.len() as f64 * per_cpu).min(45.0).max(per_cpu + 1.0);
        let mut box_mem = max_mem;

        let (argv_owned, max_procs): (Vec<String>, u32) = match spec.kind {
            NativeKind::Java => {
                box_mem = max_mem.max(262_144);
                (
                    vec![
                        tc.java.to_string(),
                        "-Xshare:auto".to_string(),
                        "-XX:+UseSerialGC".to_string(),
                        "-cp".to_string(),
                        format!("{}:.", HARNESS_DIR),
                        "BatchRunner".to_string(),
                        ".".to_string(),
                        "_fj_in".to_string(),
                        "_fj_out".to_string(),
                        n_str,
                        per_wall_ms,
                        max_cap_str,
                    ],
                    req_procs.max(80),
                )
            }
            NativeKind::Python => (
                vec![
                    tc.python3.to_string(),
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
                    tc.python3.to_string(),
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
                    tc.python3.to_string(),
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
                    tc.python3.to_string(),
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
        lease.dirty_reinit = true;
        let run_res = run_isolate(IsolateRunOpts {
            box_id: lease.box_id,
            use_cg: lease.use_cg,
            cpu_time_s: agg_cpu,
            cpu_extra_time_s: per_extra,
            wall_time_s: agg_wall,
            memory_kb: box_mem,
            stack_kb: max_stack,
            max_procs,
            max_file_size_kb: max_fsize.max(8192),
            max_output_bytes: 65_536,
            allow_fcntl_locks: false,
            stdin_bytes: &[],
            redirect_stderr_to_stdout: false,
            extra_env: &[("LD_LIBRARY_PATH", tc.ld_library_path)],
            argv: &argv_refs,
        })
        .await;
        lease.dirty_reinit = false;
        let (harness_meta, _, _) = match run_res {
            Ok(v) => v,
            Err(e) => {
                warn!("batch harness isolate failed ({}): {}", spec.name, e);
                lease.quarantined = true;
                return None;
            }
        };

        if harness_meta.status.as_deref() == Some("XX") {
            lease.quarantined = true;
            return None;
        }

        self.metrics
            .batch_harness_runs
            .fetch_add(1, Ordering::Relaxed);

        let max_out_bytes = self.cfg.max_output_bytes;
        let n_cases = subs.len();
        let out_dir_c = out_dir.clone();
        let parsed_files = tokio::task::spawn_blocking(move || {
            let mut rows = Vec::with_capacity(n_cases);
            for i in 0..n_cases {
                let meta_bytes =
                    safe_read_regular_file_capped(&out_dir_c.join(format!("meta_{}.txt", i)), 8192)
                        .ok();
                let out_b = safe_read_regular_file_capped(
                    &out_dir_c.join(format!("out_{}.bin", i)),
                    max_out_bytes,
                )
                .unwrap_or_default();
                let err_b = safe_read_regular_file_capped(
                    &out_dir_c.join(format!("err_{}.bin", i)),
                    max_out_bytes,
                )
                .unwrap_or_default();
                rows.push((meta_bytes, out_b, err_b));
            }
            rows
        })
        .await
        .ok()?;

        let mut results: Vec<Option<InternalResult>> = vec![None; subs.len()];
        let mut fallback_indices = Vec::new();
        let finished_at = utc_now_iso();

        for (i, ((meta_opt, stdout_raw, stderr_raw), sub)) in
            parsed_files.into_iter().zip(subs.iter()).enumerate()
        {
            let Some(meta_bytes) = meta_opt else {
                fallback_indices.push(i);
                continue;
            };
            let meta_txt = String::from_utf8_lossy(&meta_bytes);
            let parsed = parse_harness_meta(&meta_txt);
            if parsed.status == "FALLBACK" {
                fallback_indices.push(i);
                continue;
            }

            let (stdout_b, stderr_b) =
                apply_redirect_stderr_bytes(stdout_raw, stderr_raw, sub.redirect_stderr_to_stdout);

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

            let final_status = judge_status_with_expected_bytes(
                exec_status,
                &stdout_b,
                sub.expected_output_bytes.as_deref(),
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
                stdout: if stdout_b.is_empty() {
                    None
                } else {
                    Some(stdout_b)
                },
                stderr: if stderr_b.is_empty() {
                    None
                } else {
                    Some(stderr_b)
                },
                compile_output: None,
                message: None,
                time: Some(format!("{:.3}", (cpu_ms as f64) / 1000.0)),
                wall_time: Some(format!("{:.3}", (wall_ms as f64) / 1000.0)),
                memory: Some(mem_kb),
                exit_code: Some(parsed.exit),
                exit_signal: (parsed.signal != 0).then_some(parsed.signal),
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
            for idx in fallback_indices {
                let this = Arc::clone(self);
                let spec_c = spec.clone();
                let sub_c = subs[idx].clone();
                let art_c = compiled_art.cloned();
                let ca = created_at.to_string();
                fb_futs.push(async move {
                    let r = this
                        .run_single_case(&spec_c, &sub_c, art_c.as_ref(), &ca)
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
        compiled_art: Option<&Arc<CompileArtifact>>,
        created_at: &str,
    ) -> InternalResult {
        let tc = toolchains();
        let mut lease: BoxLease = match self.pool.acquire().await {
            Ok(l) => l,
            Err(e) => return self.internal_error(spec.id, &e),
        };
        let box_dir = &lease.box_dir;

        if let Some(zip_bytes) = sub.additional_files_zip.as_deref() {
            if let Err(e) = extract_additional_files_safe(zip_bytes, box_dir) {
                return self.internal_error(spec.id, &e);
            }
        }
        if !sub.inline_files.is_empty() {
            if let Err(e) = write_inline_files_safe(&sub.inline_files, box_dir) {
                return self.internal_error(spec.id, &e);
            }
        }

        if let Some(art) = compiled_art {
            let CompileArtifact::Success { dir } = &**art else {
                return self.internal_error(spec.id, "invalid compile artifact");
            };
            if let Err(e) = copy_dir_regular_files_safe(&dir.path, box_dir, 32 * 1024 * 1024, &[]) {
                return self.internal_error(spec.id, &format!("copy compiled artifacts: {}", e));
            }
            for bin in ["a.out", "main", "Main"] {
                if box_dir.join(bin).exists() {
                    let _ =
                        fs::set_permissions(box_dir.join(bin), fs::Permissions::from_mode(0o755));
                }
            }
        } else if !spec.source_file.is_empty() {
            let src_path = box_dir.join(spec.source_file);
            if let Err(e) = fs::write(&src_path, sub.source_code.as_bytes()) {
                return self.internal_error(spec.id, &format!("write source: {}", e));
            }
            let _ = fs::set_permissions(&src_path, fs::Permissions::from_mode(0o644));
        }

        if spec.kind == NativeKind::MultiFile {
            let compile_script = box_dir.join("compile");
            if compile_script.exists() {
                let comp_argv = [tc.bash, "compile"];
                lease.dirty_reinit = true;
                let comp_res = run_isolate(IsolateRunOpts {
                    box_id: lease.box_id,
                    use_cg: lease.use_cg,
                    cpu_time_s: 15.0,
                    cpu_extra_time_s: 1.0,
                    wall_time_s: 20.0,
                    memory_kb: 512_000,
                    stack_kb: 64_000,
                    max_procs: 80,
                    max_file_size_kb: 32_768,
                    max_output_bytes: 262_144,
                    allow_fcntl_locks: false,
                    stdin_bytes: &[],
                    redirect_stderr_to_stdout: false,
                    extra_env: &[
                        ("LD_LIBRARY_PATH", tc.ld_library_path),
                        ("GOCACHE", "/tmp/.cache/go-build"),
                        ("GOPATH", "/tmp/go"),
                    ],
                    argv: &comp_argv,
                })
                .await;
                lease.dirty_reinit = false;
                let (cmeta, cout_b, cerr_b) = match comp_res {
                    Ok(v) => v,
                    Err(e) => {
                        lease.quarantined = true;
                        return self.internal_error(spec.id, &e);
                    }
                };
                if cmeta.status.as_deref() == Some("XX") {
                    lease.quarantined = true;
                    return self.internal_error(
                        spec.id,
                        "isolate internal error during multi-file compile",
                    );
                }
                if cmeta.exit_code != Some(0) || cmeta.status.is_some() {
                    let mut combined = String::from_utf8_lossy(&cout_b).into_owned();
                    let err_txt = String::from_utf8_lossy(&cerr_b);
                    if !err_txt.is_empty() {
                        if !combined.is_empty() {
                            combined.push('\n');
                        }
                        combined.push_str(&err_txt);
                    }
                    return InternalResult {
                        token: TokenStore::new_token(),
                        language_id: spec.id,
                        status: Judge0Status::COMPILATION_ERROR,
                        stdout: None,
                        stderr: None,
                        compile_output: Some(combined),
                        message: cmeta.message,
                        time: None,
                        wall_time: None,
                        memory: None,
                        exit_code: cmeta.exit_code,
                        exit_signal: cmeta.exit_sig,
                        created_at: created_at.to_string(),
                        finished_at: utc_now_iso(),
                    };
                }
            }
            match fs::symlink_metadata(box_dir.join("run")) {
                Ok(m) if !m.file_type().is_symlink() && m.file_type().is_file() => {}
                Ok(_) => {
                    return InternalResult {
                        token: TokenStore::new_token(),
                        language_id: spec.id,
                        status: Judge0Status::COMPILATION_ERROR,
                        stdout: None,
                        stderr: None,
                        compile_output: Some(
                            "Multi-file 'run' entrypoint must be a regular file (symlinks and special files are blocked)".to_string(),
                        ),
                        message: None,
                        time: None,
                        wall_time: None,
                        memory: None,
                        exit_code: None,
                        exit_signal: None,
                        created_at: created_at.to_string(),
                        finished_at: utc_now_iso(),
                    };
                }
                Err(_) => {
                    return InternalResult {
                        token: TokenStore::new_token(),
                        language_id: spec.id,
                        status: Judge0Status::COMPILATION_ERROR,
                        stdout: None,
                        stderr: None,
                        compile_output: Some(
                            "Multi-file program (language_id=89) requires a regular 'run' file inside additional_files or files".to_string(),
                        ),
                        message: None,
                        time: None,
                        wall_time: None,
                        memory: None,
                        exit_code: None,
                        exit_signal: None,
                        created_at: created_at.to_string(),
                        finished_at: utc_now_iso(),
                    };
                }
            }
        }

        let cmd_args: Vec<String> = sub
            .command_line_arguments
            .split_whitespace()
            .map(|s| s.to_string())
            .collect();

        let (argv_owned, use_sql_stdin): (Vec<String>, bool) = match spec.kind {
            NativeKind::Bash => {
                let mut v = vec![tc.bash.to_string(), spec.source_file.to_string()];
                v.extend(cmd_args);
                (v, false)
            }
            NativeKind::C | NativeKind::Cpp => {
                let mut v = vec!["./a.out".to_string()];
                v.extend(cmd_args);
                (v, false)
            }
            NativeKind::Go | NativeKind::Rust => {
                let mut v = vec!["./main".to_string()];
                v.extend(cmd_args);
                (v, false)
            }
            NativeKind::Java => {
                // Keep full C2 JIT active for single-case Java parity with Judge0.
                let mut v = vec![
                    tc.java.to_string(),
                    "-Xshare:auto".to_string(),
                    "-XX:+UseSerialGC".to_string(),
                    "Main".to_string(),
                ];
                v.extend(cmd_args);
                (v, false)
            }
            NativeKind::JavaScript => {
                let mut v = vec![tc.node.to_string(), spec.source_file.to_string()];
                v.extend(cmd_args);
                (v, false)
            }
            NativeKind::Php => {
                let mut v = vec![tc.php.to_string(), spec.source_file.to_string()];
                v.extend(cmd_args);
                (v, false)
            }
            NativeKind::Python => {
                let mut v = vec![tc.python3.to_string(), spec.source_file.to_string()];
                v.extend(cmd_args);
                (v, false)
            }
            NativeKind::TypeScript => {
                let mut v = vec![tc.node.to_string(), "script.js".to_string()];
                v.extend(cmd_args);
                (v, false)
            }
            NativeKind::Sql => {
                let _ = fs::remove_file(box_dir.join("db.sqlite"));
                (vec![tc.sqlite3.to_string(), "db.sqlite".to_string()], true)
            }
            NativeKind::MultiFile => {
                let mut v = vec![
                    tc.bash.to_string(),
                    "-c".to_string(),
                    "if [ ! -x ./run ]; then chmod 0755 ./run 2>/dev/null || true; fi; LC_ALL=C IFS= read -r -n 4 hdr < ./run 2>/dev/null || true; case \"$hdr\" in $'\\x7fELF'*|'#'\"!\"*) exec ./run \"$@\";; *) exec \"$0\" ./run \"$@\";; esac".to_string(),
                    tc.bash.to_string(),
                ];
                v.extend(cmd_args);
                (v, false)
            }
            NativeKind::Extra => {
                let Some(ex) = spec.extra else {
                    return self.internal_error(spec.id, "missing extra language spec");
                };
                let mut v: Vec<String> = ex.run_argv.iter().map(|s| s.to_string()).collect();
                v.extend(cmd_args);
                (v, false)
            }
        };

        let stdin_slice: &[u8] = if use_sql_stdin {
            sub.source_code.as_bytes()
        } else {
            &sub.stdin_bytes
        };

        let max_procs = if spec.kind == NativeKind::Go {
            sub.max_procs.max(64)
        } else if let Some(ex) = spec.extra {
            if ex.min_run_procs > 0 {
                sub.max_procs.max(ex.min_run_procs)
            } else {
                sub.max_procs
            }
        } else {
            sub.max_procs
        };
        let memory_kb = if let Some(ex) = spec.extra {
            sub.memory_limit_kb.max(ex.min_run_mem_kb)
        } else {
            sub.memory_limit_kb
        };
        let max_file_size_kb = if let Some(ex) = spec.extra {
            sub.max_file_size_kb.max(ex.min_run_file_size_kb)
        } else {
            sub.max_file_size_kb
        };
        let mut run_env: Vec<(&str, &str)> = vec![("LD_LIBRARY_PATH", tc.ld_library_path)];
        if let Some(ex) = spec.extra {
            for &(k, v) in ex.extra_env {
                if let Some(existing) = run_env.iter_mut().find(|(ek, _)| *ek == k) {
                    existing.1 = v;
                } else {
                    run_env.push((k, v));
                }
            }
        }
        let argv_refs: Vec<&str> = argv_owned.iter().map(|s| s.as_str()).collect();
        lease.dirty_reinit = true;
        let run_res = run_isolate(IsolateRunOpts {
            box_id: lease.box_id,
            use_cg: lease.use_cg,
            cpu_time_s: sub.cpu_time_limit,
            cpu_extra_time_s: sub.cpu_extra_time,
            wall_time_s: sub.wall_time_limit,
            memory_kb,
            stack_kb: sub.stack_limit_kb,
            max_procs,
            max_file_size_kb,
            max_output_bytes: self.cfg.max_output_bytes,
            allow_fcntl_locks: false,
            stdin_bytes: stdin_slice,
            redirect_stderr_to_stdout: sub.redirect_stderr_to_stdout,
            extra_env: &run_env,
            argv: &argv_refs,
        })
        .await;
        lease.dirty_reinit = false;
        let (meta, stdout_b, stderr_b) = match run_res {
            Ok(v) => v,
            Err(e) => {
                lease.quarantined = true;
                return self.internal_error(spec.id, &e);
            }
        };

        if meta.status.as_deref() == Some("XX") {
            lease.quarantined = true;
        }

        let exec_status = map_isolate_status(&meta);
        let final_status = judge_status_with_expected_bytes(
            exec_status,
            &stdout_b,
            sub.expected_output_bytes.as_deref(),
        );

        InternalResult {
            token: TokenStore::new_token(),
            language_id: spec.id,
            status: final_status,
            stdout: if stdout_b.is_empty() {
                None
            } else {
                Some(stdout_b)
            },
            stderr: if stderr_b.is_empty() {
                None
            } else {
                Some(stderr_b)
            },
            compile_output: None,
            message: meta.message,
            time: Some(format!("{:.3}", meta.time_s)),
            wall_time: Some(format!("{:.3}", meta.wall_s)),
            memory: Some(meta.cg_mem_kb),
            exit_code: meta.exit_code,
            exit_signal: meta.exit_sig,
            created_at: created_at.to_string(),
            finished_at: utc_now_iso(),
        }
    }
}

fn map_isolate_status(meta: &IsolateMeta) -> Judge0Status {
    match meta.status.as_deref() {
        None => Judge0Status::ACCEPTED,
        Some("TO") => Judge0Status::TIME_LIMIT_EXCEEDED,
        Some("RE") => Judge0Status::RUNTIME_NZEC,
        Some("SG") => {
            if meta.cg_oom_killed {
                return Judge0Status::RUNTIME_OTHER;
            }
            Judge0Status::from_signal(meta.exit_sig.unwrap_or(0))
        }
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

struct AbortOnDrop<T>(Vec<tokio::task::JoinHandle<T>>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        for h in &self.0 {
            h.abort();
        }
    }
}

async fn futures_join_all<F>(futs: Vec<F>) -> Vec<F::Output>
where
    F: std::future::Future + Send + 'static,
    F::Output: Send + 'static,
{
    let mut guard = AbortOnDrop(Vec::with_capacity(futs.len()));
    for fut in futs {
        guard.0.push(tokio::spawn(fut));
    }
    let mut out = Vec::with_capacity(guard.0.len());
    for h in &mut guard.0 {
        out.push(h.await.expect("task panicked"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compiler_options_blocks_dangerous_flags() {
        assert_eq!(
            validate_compiler_options("-O2 -std=c++17").unwrap(),
            vec!["-O2", "-std=c++17"]
        );
        assert!(validate_compiler_options("-wrapper /bin/sh,-c,id").is_err());
        assert!(validate_compiler_options("-fplugin=/tmp/evil.so").is_err());
        assert!(validate_compiler_options("@/etc/passwd").is_err());
        assert!(validate_compiler_options("-o /etc/shadow").is_err());
        assert!(validate_compiler_options("-specs=/tmp/x").is_err());
        assert!(validate_compiler_options("-O2\nid").is_err());
    }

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
                status: Some("XX".to_string()),
                ..Default::default()
            }),
            Judge0Status::INTERNAL_ERROR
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

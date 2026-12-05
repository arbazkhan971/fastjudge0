use crate::types::InlineFile;
use sha2::{Digest, Sha256};
use std::fs::OpenOptions;
use std::io::{Cursor, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use zip::ZipArchive;

pub const MAX_ZIP_COMPRESSED_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_ZIP_TOTAL_EXTRACTED: usize = 32 * 1024 * 1024;
pub const MAX_ZIP_SINGLE_FILE: usize = 8 * 1024 * 1024;
pub const MAX_ZIP_FILES: usize = 256;

pub fn sanitize_relative_path(raw: &str) -> Result<PathBuf, String> {
    if raw.is_empty() || raw.len() > 240 || raw.contains('\0') {
        return Err("invalid file path".to_string());
    }
    let norm = raw.replace('\\', "/");
    if norm.starts_with('/') {
        return Err(format!("absolute path not allowed: '{}'", raw));
    }
    let mut out = PathBuf::new();
    for comp in Path::new(&norm).components() {
        match comp {
            Component::Normal(seg) => {
                if seg.is_empty() {
                    continue;
                }
                out.push(seg);
            }
            _ => return Err(format!("unsafe path component in '{}'", raw)),
        }
    }
    if out.as_os_str().is_empty() {
        return Err("empty relative path".to_string());
    }
    Ok(out)
}

fn ensure_safe_parent_dirs(base: &Path, rel_parent: &Path) -> Result<(), String> {
    let mut cur = base.to_path_buf();
    for comp in rel_parent.components() {
        cur.push(comp);
        match std::fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                    return Err(format!(
                        "refusing to traverse non-directory or symlink '{}'",
                        cur.display()
                    ));
                }
            }
            Err(_) => {
                std::fs::create_dir(&cur)
                    .map_err(|e| format!("create dir '{}': {}", cur.display(), e))?;
                let _ = std::fs::set_permissions(&cur, std::fs::Permissions::from_mode(0o755));
            }
        }
    }
    Ok(())
}

fn write_regular_file_safe(
    dst_dir: &Path,
    rel: &Path,
    bytes: &[u8],
    executable: bool,
) -> Result<(), String> {
    if let Some(parent) = rel.parent() {
        if !parent.as_os_str().is_empty() {
            ensure_safe_parent_dirs(dst_dir, parent)?;
        }
    }
    let target = dst_dir.join(rel);
    if let Ok(meta) = std::fs::symlink_metadata(&target) {
        if meta.file_type().is_symlink() {
            return Err(format!("refusing to overwrite symlink '{}'", rel.display()));
        }
        let _ = std::fs::remove_file(&target);
    }

    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&target)
        .map_err(|e| format!("create '{}': {}", rel.display(), e))?;
    f.write_all(bytes)
        .map_err(|e| format!("write '{}': {}", rel.display(), e))?;
    let perm = if executable { 0o755 } else { 0o644 };
    let _ = std::fs::set_permissions(&target, std::fs::Permissions::from_mode(perm));
    Ok(())
}

/// Extract a base64-decoded `additional_files` ZIP archive safely into `dst_dir`
/// enforcing file count, zip-slip, symlink, and zip-bomb extraction byte limits.
pub fn extract_additional_files_safe(zip_bytes: &[u8], dst_dir: &Path) -> Result<usize, String> {
    if zip_bytes.len() > MAX_ZIP_COMPRESSED_BYTES {
        return Err("additional_files ZIP exceeds 8 MiB compressed limit".to_string());
    }
    let mut archive = ZipArchive::new(Cursor::new(zip_bytes))
        .map_err(|e| format!("invalid additional_files zip: {}", e))?;
    if archive.len() > MAX_ZIP_FILES {
        return Err(format!(
            "additional_files zip contains {} entries (max {})",
            archive.len(),
            MAX_ZIP_FILES
        ));
    }

    let mut total_written: usize = 0;
    let mut files_count: usize = 0;

    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| format!("read zip entry {}: {}", i, e))?;
        if entry.is_symlink() {
            return Err(format!("symlinks blocked in zip: '{}'", entry.name()));
        }
        if let Some(mode) = entry.unix_mode() {
            if (mode & 0o170000) == 0o120000 {
                return Err(format!("symlink mode blocked in zip: '{}'", entry.name()));
            }
        }
        let Some(enclosed) = entry.enclosed_name() else {
            return Err(format!("unsafe path in zip: '{}'", entry.name()));
        };
        let rel = sanitize_relative_path(&enclosed.to_string_lossy())?;

        if entry.is_dir() {
            ensure_safe_parent_dirs(dst_dir, &rel)?;
            continue;
        }

        let mut buf = Vec::new();
        let read_limit = (MAX_ZIP_SINGLE_FILE as u64) + 1;
        (&mut entry)
            .take(read_limit)
            .read_to_end(&mut buf)
            .map_err(|e| format!("extract '{}': {}", rel.display(), e))?;
        if buf.len() > MAX_ZIP_SINGLE_FILE {
            return Err(format!(
                "file '{}' exceeds 8 MiB single-file cap",
                rel.display()
            ));
        }
        total_written = total_written.saturating_add(buf.len());
        if total_written > MAX_ZIP_TOTAL_EXTRACTED {
            return Err("additional_files extracted size exceeds 32 MiB limit".to_string());
        }

        let exec_flag = entry.unix_mode().is_some_and(|m| (m & 0o111) != 0)
            || rel == Path::new("run")
            || rel == Path::new("compile");
        write_regular_file_safe(dst_dir, &rel, &buf, exec_flag)?;
        files_count += 1;
    }

    Ok(files_count)
}

/// Write inline JSON `files: [{path, content}]` entries safely into `dst_dir`.
pub fn write_inline_files_safe(files: &[InlineFile], dst_dir: &Path) -> Result<usize, String> {
    if files.len() > MAX_ZIP_FILES {
        return Err(format!("too many inline files (max {})", MAX_ZIP_FILES));
    }
    let mut total = 0usize;
    for f in files {
        let rel = sanitize_relative_path(&f.path)?;
        let bytes = f.content.as_bytes();
        if bytes.len() > MAX_ZIP_SINGLE_FILE {
            return Err(format!("inline file '{}' exceeds size cap", rel.display()));
        }
        total = total.saturating_add(bytes.len());
        if total > MAX_ZIP_TOTAL_EXTRACTED {
            return Err("total inline files exceed 32 MiB cap".to_string());
        }
        let exec_flag = rel == Path::new("run") || rel == Path::new("compile");
        write_regular_file_safe(dst_dir, &rel, bytes, exec_flag)?;
    }
    Ok(files.len())
}

pub fn fingerprint_multi_files(zip: Option<&[u8]>, inline: &[InlineFile]) -> String {
    if zip.is_none() && inline.is_empty() {
        return String::new();
    }
    let mut h = Sha256::new();
    if let Some(z) = zip {
        h.update(b"ZIP");
        h.update((z.len() as u64).to_le_bytes());
        h.update(z);
    }
    for f in inline {
        h.update(b"FILE");
        h.update((f.path.len() as u64).to_le_bytes());
        h.update(f.path.as_bytes());
        h.update((f.content.len() as u64).to_le_bytes());
        h.update(f.content.as_bytes());
    }
    hex::encode(h.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use uuid::Uuid;
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    fn make_zip(entries: &[(&str, &[u8], Option<u32>)]) -> Vec<u8> {
        let mut buf = Cursor::new(Vec::new());
        {
            let mut zw = ZipWriter::new(&mut buf);
            for (name, data, mode) in entries {
                let mut opts =
                    SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
                if let Some(m) = mode {
                    opts = opts.unix_permissions(*m);
                }
                zw.start_file(*name, opts).unwrap();
                zw.write_all(data).unwrap();
            }
            zw.finish().unwrap();
        }
        buf.into_inner()
    }

    #[test]
    fn extracts_valid_multifile_zip_and_sets_exec() {
        let dir = std::env::temp_dir().join(format!("fj0-zip-ok-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let z = make_zip(&[
            ("helper/mod.py", b"VAL=42\n", None),
            ("run", b"#!/bin/bash\necho ok\n", Some(0o755)),
        ]);
        let count = extract_additional_files_safe(&z, &dir).unwrap();
        assert_eq!(count, 2);
        assert_eq!(
            std::fs::read_to_string(dir.join("helper/mod.py")).unwrap(),
            "VAL=42\n"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn blocks_zip_slip_and_symlinks() {
        let dir = std::env::temp_dir().join(format!("fj0-zip-bad-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();

        let slip = make_zip(&[("../../etc/evil", b"pwn", None)]);
        assert!(extract_additional_files_safe(&slip, &dir).is_err());

        let mut sym_buf = Cursor::new(Vec::new());
        {
            let mut zw = ZipWriter::new(&mut sym_buf);
            zw.add_symlink("leak", "/etc/passwd", SimpleFileOptions::default())
                .unwrap();
            zw.finish().unwrap();
        }
        assert!(extract_additional_files_safe(&sym_buf.into_inner(), &dir).is_err());

        assert!(sanitize_relative_path("../escape").is_err());
        assert!(sanitize_relative_path("/etc/passwd").is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }
}

//! Best-effort archive capacity guard.
//!
//! Only directories whose name is a `YYYY-MM-DD` date are considered, so a
//! configured cap can never delete unrelated user files. The current download
//! directory is always protected.

use std::{
    fs,
    path::{Path, PathBuf},
};

use chrono::NaiveDate;

use crate::error::{AppError, Result};

#[derive(Debug, Default)]
pub struct CleanupReport {
    pub removed: Vec<PathBuf>,
    pub freed_bytes: u64,
}

pub fn enforce_capacity(
    root: &Path,
    max_bytes: u64,
    protected: Option<&Path>,
) -> Result<CleanupReport> {
    if max_bytes == 0 || !root.is_dir() {
        return Ok(CleanupReport::default());
    }

    let mut archives = Vec::new();
    collect_date_dirs(root, 0, &mut archives)?;
    let mut total: u64 = archives.iter().map(|(_, _, size)| *size).sum();
    archives.sort_by_key(|(date, _, _)| *date);

    let mut report = CleanupReport::default();
    for (_, path, size) in archives {
        if total <= max_bytes {
            break;
        }
        if protected
            .map(|protected| protected.starts_with(&path))
            .unwrap_or(false)
        {
            continue;
        }
        fs::remove_dir_all(&path).map_err(AppError::Io)?;
        total = total.saturating_sub(size);
        report.freed_bytes += size;
        report.removed.push(path);
    }
    Ok(report)
}

fn collect_date_dirs(
    dir: &Path,
    depth: usize,
    out: &mut Vec<(NaiveDate, PathBuf, u64)>,
) -> Result<()> {
    if depth > 16 {
        return Ok(());
    }
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => return Ok(()),
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() || !file_type.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if let Ok(date) = NaiveDate::parse_from_str(&name, "%Y-%m-%d") {
            let size = dir_size(&path);
            out.push((date, path, size));
        } else {
            collect_date_dirs(&path, depth + 1, out)?;
        }
    }
    Ok(())
}

fn dir_size(dir: &Path) -> u64 {
    let mut size = 0;
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() {
            continue;
        }
        if file_type.is_file() {
            size += entry.metadata().map(|meta| meta.len()).unwrap_or(0);
        } else if file_type.is_dir() {
            size += dir_size(&entry.path());
        }
    }
    size
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_file(path: &Path, bytes: usize) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, vec![0u8; bytes]).unwrap();
    }

    #[test]
    fn removes_oldest_date_archives_only() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_file(&root.join("2026-01-01/old.bin"), 1024);
        write_file(&root.join("2026-01-02/new.bin"), 1024);
        write_file(&root.join("keep/notes.txt"), 4096);

        let report = enforce_capacity(root, 1200, None).unwrap();
        assert_eq!(report.removed.len(), 1);
        assert!(!root.join("2026-01-01").exists());
        assert!(root.join("2026-01-02").exists());
        assert!(root.join("keep/notes.txt").exists());
    }

    #[test]
    fn protects_current_directory() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_file(&root.join("2026-01-01/old.bin"), 1024);
        write_file(&root.join("2026-01-02/current.bin"), 1024);
        let protected = root.join("2026-01-01");
        let report = enforce_capacity(root, 1200, Some(&protected)).unwrap();
        assert_eq!(report.removed.len(), 1);
        assert!(root.join("2026-01-01").exists());
        assert!(!root.join("2026-01-02").exists());
    }
}

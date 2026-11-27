//! Safe cleanup of interrupted resource-cache work.
//!
//! Only two things are removed: everything under `temporary/`, and the
//! staging/quarantine files the index leaves beside itself. Persistent
//! metadata, the title installation and every original resource are left
//! alone. Each entry is checked with `symlink_metadata`, so a symlink is
//! removed as a link and never followed out of the cache.

use std::fs::{self, Metadata};
use std::path::Path;

/// What one cleanup pass removed from the cache root.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CleanupReport {
    pub files: u64,
    pub directories: u64,
    pub bytes: u64,
}

/// Removes temporary entries and stale index staging files.
pub fn clean(persistent: &Path, temporary: &Path) -> CleanupReport {
    let mut report = CleanupReport::default();
    remove_children(temporary, &mut report);
    if let Ok(entries) = fs::read_dir(persistent) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let stale = name.ends_with(".tmp") || name.ends_with(".old");
            if !stale {
                continue;
            }
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            remove_entry(&path, &meta, &mut report);
        }
    }
    report
}

fn remove_children(dir: &Path, report: &mut CleanupReport) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        remove_entry(&path, &meta, report);
    }
}

fn remove_entry(path: &Path, meta: &Metadata, report: &mut CleanupReport) {
    if meta.file_type().is_dir() {
        if fs::remove_dir_all(path).is_ok() {
            report.directories += 1;
        }
        return;
    }
    if fs::remove_file(path).is_ok() {
        report.files += 1;
        report.bytes = report.bytes.saturating_add(meta.len());
    }
}

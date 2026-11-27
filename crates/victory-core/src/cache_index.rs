//! Small persistent index for rebuildable cache entries.
//!
//! The index stores only relative paths, sizes, modification times and
//! optional content hashes: never resource bytes or title files. A source is
//! reused when its size and modification time still match; a full hash is
//! read only when a caller asks for deep verification. The file is published
//! by write-then-rename, and an unreadable or older index is set aside so a
//! launch can rebuild it from the original resources.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::resource_cache::FORMAT_VERSION;

const INDEX_NAME: &str = "index.toml";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RawIndex {
    version: u32,
    #[serde(default)]
    entries: BTreeMap<String, CacheEntry>,
}

/// One published cache entry. `source` and `entry` are relative paths.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CacheEntry {
    pub source: String,
    pub source_size: u64,
    pub source_modified: u64,
    pub entry: String,
    pub entry_size: u64,
    #[serde(default)]
    pub hash: Option<String>,
}

/// The index of one cache root.
#[derive(Debug, Clone)]
pub struct CacheIndex {
    path: PathBuf,
    entries: BTreeMap<String, CacheEntry>,
}

impl CacheIndex {
    /// Loads the index, or starts a fresh one. An old or unreadable file is
    /// renamed inside the same cache folder rather than deleted.
    pub fn open(persistent: &Path) -> Self {
        let path = persistent.join(INDEX_NAME);
        let loaded = fs::read_to_string(&path)
            .ok()
            .and_then(|text| toml::from_str::<RawIndex>(&text).ok());
        match loaded {
            Some(raw) if raw.version == FORMAT_VERSION => Self {
                path,
                entries: raw.entries,
            },
            Some(raw) => {
                quarantine(&path, &format!("v{}", raw.version));
                tracing::warn!(
                    found = raw.version,
                    expected = FORMAT_VERSION,
                    "resource cache index version changed"
                );
                Self {
                    path,
                    entries: BTreeMap::new(),
                }
            }
            None => {
                if path.exists() {
                    quarantine(&path, "corrupt");
                    tracing::warn!("resource cache index could not be read; rebuilding it");
                }
                Self {
                    path,
                    entries: BTreeMap::new(),
                }
            }
        }
    }

    /// Number of entries known to be published.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Whether the source still has the size and modification time recorded
    /// when the entry was made.
    pub fn source_matches(&self, key: &str, source: &Path) -> bool {
        let Some(entry) = self.entries.get(key) else {
            return false;
        };
        let Ok(meta) = source.metadata() else {
            return false;
        };
        entry.source_size == meta.len() && entry.source_modified == modified_ns(&meta)
    }

    /// Whether the published entry has the recorded size. With `deep`, also
    /// hashes it when a hash was recorded; a large entry is only read if the
    /// caller asks for that cost.
    pub fn entry_ready(&self, root: &Path, key: &str, deep: bool) -> bool {
        let Some(entry) = self.entries.get(key) else {
            return false;
        };
        let Ok(relative) = safe_relative(&entry.entry) else {
            return false;
        };
        let path = root.join(relative);
        let Ok(meta) = path.metadata() else {
            return false;
        };
        if !meta.is_file() || meta.len() != entry.entry_size {
            return false;
        }
        if !deep {
            return true;
        }
        match (&entry.hash, fs::read(&path)) {
            (Some(expected), Ok(bytes)) => blake3::hash(&bytes).to_hex().as_str() == expected,
            (None, Ok(_)) => true,
            _ => false,
        }
    }

    /// Records an entry as ready. Relative paths are checked so a damaged
    /// index can never point outside the cache or back to a title file.
    pub fn insert_ready(
        &mut self,
        key: &str,
        source: &str,
        source_meta: &fs::Metadata,
        entry: &str,
        entry_size: u64,
        hash: Option<String>,
    ) -> Result<()> {
        safe_relative(key)?;
        safe_relative(source)?;
        safe_relative(entry)?;
        self.entries.insert(
            key.to_owned(),
            CacheEntry {
                source: source.to_owned(),
                source_size: source_meta.len(),
                source_modified: modified_ns(source_meta),
                entry: entry.to_owned(),
                entry_size,
                hash,
            },
        );
        Ok(())
    }

    /// Drops one entry and its published file, leaving the original source
    /// untouched.
    pub fn invalidate(&mut self, root: &Path, key: &str) -> bool {
        let Some(entry) = self.entries.remove(key) else {
            return false;
        };
        if let Ok(relative) = safe_relative(&entry.entry) {
            let _ = fs::remove_file(root.join(relative));
        }
        true
    }

    /// Removes entries whose published file is missing or the wrong size.
    pub fn prune_broken(&mut self, root: &Path) -> usize {
        let before = self.entries.len();
        self.entries.retain(|_, entry| {
            safe_relative(&entry.entry).is_ok_and(|relative| {
                root.join(relative)
                    .metadata()
                    .is_ok_and(|meta| meta.is_file() && meta.len() == entry.entry_size)
            })
        });
        before - self.entries.len()
    }

    /// Writes the index to a temporary file, flushes it, then renames it into
    /// place. Readers therefore see either the old index or the new one.
    pub fn save(&self) -> Result<()> {
        let raw = RawIndex {
            version: FORMAT_VERSION,
            entries: self.entries.clone(),
        };
        let text = toml::to_string_pretty(&raw).context("serializing resource cache index")?;
        let parent = self.path.parent().context("resource cache index has no parent")?;
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let temp = parent.join(format!(
            ".{}.{}-{}.tmp",
            self.path.file_name().unwrap_or_default().to_string_lossy(),
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let written = (|| -> Result<()> {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp)
                .with_context(|| format!("creating {}", temp.display()))?;
            file.write_all(text.as_bytes())
                .with_context(|| format!("writing {}", temp.display()))?;
            file.sync_all()
                .with_context(|| format!("flushing {}", temp.display()))?;
            drop(file);
            fs::rename(&temp, &self.path)
                .with_context(|| format!("publishing {}", self.path.display()))?;
            if let Ok(dir) = File::open(parent) {
                let _ = dir.sync_all();
            }
            Ok(())
        })();
        if written.is_err() {
            let _ = fs::remove_file(&temp);
        }
        written
    }
}

fn quarantine(path: &Path, reason: &str) {
    let name = format!(
        "{}.{}-{}.old",
        path.file_name().unwrap_or_default().to_string_lossy(),
        reason,
        std::process::id()
    );
    let _ = fs::rename(path, path.with_file_name(name));
}

fn modified_ns(meta: &fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos().min(u64::MAX as u128) as u64)
        .unwrap_or(0)
}

fn safe_relative(value: &str) -> Result<&Path> {
    let path = Path::new(value);
    if path.as_os_str().is_empty()
        || path
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::RootDir | Component::Prefix(_)))
    {
        bail!("cache index path is not relative: {value}");
    }
    Ok(path)
}

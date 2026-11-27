//! A dedicated, rebuildable cache root for prepared resources.
//!
//! This is storage bookkeeping only: it chooses a folder outside the source
//! tree, separates persistent metadata from temporary data, and caps what may
//! be written using the space the volume actually has free. Later phases put
//! entries through the existing content-addressed store; this module never
//! opens a title file and never changes the title's own storage.

use std::env;
use std::ffi::OsStr;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(target_os = "macos")]
use std::sync::Once;
use std::sync::OnceLock;

use anyhow::{Context, Result};

use crate::cache_index::CacheIndex;
use crate::policy::ensure_outside_repo;

/// Bumped when the layout or an entry encoding changes.
pub const FORMAT_VERSION: u32 = 1;
/// Metadata small enough to keep between launches.
pub const PERSISTENT_DIR: &str = "persistent";
/// Large intermediate data that is safe to delete on exit.
pub const TEMPORARY_DIR: &str = "temporary";
/// Sixty percent of free space, less this margin for changes made meanwhile.
pub const SAFETY_MARGIN_BYTES: u64 = 512 * 1024 * 1024;
const BUDGET_PERCENT: u128 = 60;

/// The cache opened by this process, if any. Later phases ask for a scoped
/// folder instead of keeping their own copy of the root.
static ACTIVE: OnceLock<Option<ResourceCache>> = OnceLock::new();

/// Cleared before the exit cleanup so a worker cannot publish a new entry
/// after `temporary/` has been emptied.
static WRITES_OPEN: AtomicBool = AtomicBool::new(true);

/// Whether cache entries may still be published. Checked by the small,
/// in-memory consumers that write into the temporary half.
pub fn writes_open() -> bool {
    WRITES_OPEN.load(Ordering::Acquire)
}

#[cfg(target_os = "macos")]
#[derive(Clone)]
struct ExitCleanup {
    persistent: PathBuf,
    temporary: PathBuf,
}

#[cfg(target_os = "macos")]
static EXIT_CLEANUP: OnceLock<ExitCleanup> = OnceLock::new();

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn atexit(f: extern "C" fn()) -> i32;
}

/// Title exits and window close can call `process::exit`, which skips `Drop`.
/// Registering a C exit handler is the only way to clean temporary data on
/// those paths. It touches only the two cache folders.
#[cfg(target_os = "macos")]
fn register_exit_cleanup(persistent: &Path, temporary: &Path) {
    let _ = EXIT_CLEANUP.set(ExitCleanup {
        persistent: persistent.to_path_buf(),
        temporary: temporary.to_path_buf(),
    });
    static REGISTERED: Once = Once::new();
    // SAFETY: registers a zero-argument function with the host CRT.
    REGISTERED.call_once(|| unsafe {
        atexit(cleanup_at_exit);
    });
}

#[cfg(target_os = "macos")]
extern "C" fn cleanup_at_exit() {
    let Some(paths) = EXIT_CLEANUP.get() else {
        return;
    };
    // No logging here: tracing's thread-local state may already be destroyed,
    // and touching it during exit turns a normal close into a panic abort.
    WRITES_OPEN.store(false, Ordering::Release);
    let _ = crate::cache_cleanup::clean(&paths.persistent, &paths.temporary);
}

#[cfg(not(target_os = "macos"))]
fn register_exit_cleanup(_persistent: &Path, _temporary: &Path) {}

/// Whether the resource cache is wanted. `VICTORY_RESOURCE_CACHE=0` disables
/// it without changing any other cache.
pub fn enabled() -> bool {
    env::var_os("VICTORY_RESOURCE_CACHE").is_none_or(|v| v != OsStr::new("0"))
}

/// Whether to print the cache's folder/usage status at startup. Off by
/// default; `used_bytes` walks the cache tree only when this is set.
pub fn status_enabled() -> bool {
    env::var_os("VICTORY_RESOURCE_CACHE_STATUS").is_some_and(|v| v == OsStr::new("1"))
}

/// The cache root: an explicit override, else a macOS user cache folder.
///
/// The title installation and its persistent storage are never touched. The
/// result is checked against the repository policy before it is created.
pub fn root() -> Result<PathBuf> {
    if let Some(dir) = env::var_os("VICTORY_RESOURCE_CACHE_DIR").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    #[cfg(target_os = "macos")]
    {
        let home = env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .context("HOME is not set; set VICTORY_RESOURCE_CACHE_DIR")?;
        return Ok(PathBuf::from(home)
            .join("Library")
            .join("Caches")
            .join("AmericasNative"));
    }
    #[cfg(not(target_os = "macos"))]
    {
        let base = env::var_os("LOCALAPPDATA")
            .filter(|v| !v.is_empty())
            .or_else(|| env::var_os("XDG_CACHE_HOME").filter(|v| !v.is_empty()))
            .or_else(|| {
                env::var_os("HOME")
                    .filter(|v| !v.is_empty())
                    .map(|h| PathBuf::from(h).join(".cache"))
            })
            .context("no user cache directory; set VICTORY_RESOURCE_CACHE_DIR")?;
        Ok(PathBuf::from(base).join("AmericasNative"))
    }
}

/// Bytes any user or process can still write on the volume holding `dir`.
///
/// On macOS this is `statfs` (`f_bavail * f_bsize`), the same limit the
/// Finder uses for available space; it is queried again on every refresh.
#[cfg(target_os = "macos")]
pub fn free_space(dir: &Path) -> Result<u64> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let path = CString::new(dir.as_os_str().as_bytes())
        .context("cache path contains a NUL byte")?;
    let mut info: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: a NUL-terminated path and an output of the right type.
    if unsafe { libc::statfs(path.as_ptr(), &mut info) } == 0 {
        let bytes = (info.f_bavail as u128).saturating_mul(info.f_bsize as u128);
        Ok(bytes.min(u64::MAX as u128) as u64)
    } else {
        Err(std::io::Error::last_os_error())
            .with_context(|| format!("querying free space under {}", dir.display()))
    }
}

#[cfg(not(target_os = "macos"))]
pub fn free_space(_dir: &Path) -> Result<u64> {
    Ok(u64::MAX)
}

/// Maximum cache size for a volume with `free` bytes available: 60 % of free
/// space, minus a safety margin, never negative and never above `u64::MAX`.
pub fn budget(free: u64) -> u64 {
    let raw = ((free as u128 * BUDGET_PERCENT) / 100).min(u64::MAX as u128) as u64;
    raw.saturating_sub(SAFETY_MARGIN_BYTES)
}

fn used_bytes(dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    entries.flatten().fold(0u64, |total, entry| {
        let path = entry.path();
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_dir() => total.saturating_add(used_bytes(&path)),
            Ok(meta) => total.saturating_add(meta.len()),
            Err(_) => total,
        }
    })
}

/// The opened cache layout and the budget measured when it was opened.
#[derive(Debug, Clone)]
pub struct ResourceCache {
    pub root: PathBuf,
    pub persistent: PathBuf,
    pub temporary: PathBuf,
    pub version: u32,
    pub free_bytes: u64,
    pub budget_bytes: u64,
    pub index: CacheIndex,
}

impl ResourceCache {
    /// Creates the two categories of storage and measures the volume. Any
    /// failure disables the cache; callers must keep using the original path.
    pub fn open() -> Result<Self> {
        if !enabled() {
            anyhow::bail!("resource cache disabled by VICTORY_RESOURCE_CACHE=0");
        }
        let root = root()?;
        ensure_outside_repo(&root)?;
        let persistent = root.join(PERSISTENT_DIR);
        let temporary = root.join(TEMPORARY_DIR);
        for dir in [&root, &persistent, &temporary] {
            fs::create_dir_all(dir)
                .with_context(|| format!("creating {}", dir.display()))?;
        }
        register_exit_cleanup(&persistent, &temporary);
        let cleaned = crate::cache_cleanup::clean(&persistent, &temporary);
        if cleaned != Default::default() {
            tracing::info!(
                files = cleaned.files,
                directories = cleaned.directories,
                bytes = cleaned.bytes,
                "cleaned interrupted resource cache work"
            );
        }
        let mut index = CacheIndex::open(&persistent);
        let pruned = index.prune_broken(&root);
        if pruned != 0 {
            tracing::info!(pruned, "dropped incomplete resource cache entries");
        }
        if let Err(e) = index.save() {
            tracing::warn!(error = %e, "resource cache index could not be published");
        }
        let free_bytes = free_space(&root)?;
        let budget_bytes = budget(free_bytes);
        let cache = Self {
            root,
            persistent,
            temporary,
            version: FORMAT_VERSION,
            free_bytes,
            budget_bytes,
            index,
        };
        let _ = ACTIVE.set(Some(cache.clone()));
        tracing::info!(
            root = %cache.root.display(),
            version = cache.version,
            free_bytes = cache.free_bytes,
            budget_bytes = cache.budget_bytes,
            "resource cache"
        );
        if status_enabled() {
            tracing::info!(
                root = %cache.root.display(),
                persistent = %cache.persistent.display(),
                temporary = %cache.temporary.display(),
                version = cache.version,
                entries = cache.index.len(),
                used_bytes = cache.used_bytes(),
                remaining_bytes = cache.remaining_bytes(),
                "resource cache status"
            );
        }
        Ok(cache)
    }

    /// The opened cache, when one is available in this process.
    pub fn active() -> Option<&'static ResourceCache> {
        ACTIVE.get().and_then(Option::as_ref)
    }

    /// A single-name folder under `temporary/`, for entries that may be
    /// deleted on exit. A name that could escape the folder is refused.
    pub fn temporary_subdir(name: &str) -> Option<PathBuf> {
        let path = Path::new(name);
        let mut parts = path.components();
        match (parts.next(), parts.next()) {
            (Some(Component::Normal(_)), None) => {
                Self::active().map(|cache| cache.temporary.join(path))
            }
            _ => None,
        }
    }

    /// Recomputes the budget, for use before a long preparation phase.
    pub fn refresh(&mut self) -> Result<()> {
        self.free_bytes = free_space(&self.root)?;
        self.budget_bytes = budget(self.free_bytes);
        Ok(())
    }

    /// Publishes the current index atomically. Later phases call this after a
    /// batch of entries is ready, never from a render or submit path.
    pub fn save_index(&self) -> Result<()> {
        self.index.save()
    }

    /// Removes temporary entries and stale staging files now. This is safe to
    /// call on shutdown, after workers have been stopped.
    pub fn clean_now(&self) -> crate::cache_cleanup::CleanupReport {
        crate::cache_cleanup::clean(&self.persistent, &self.temporary)
    }

    /// Bytes currently held by this cache, including both categories.
    pub fn used_bytes(&self) -> u64 {
        used_bytes(&self.root)
    }

    /// Bytes that may still be written without exceeding the budget.
    pub fn remaining_bytes(&self) -> u64 {
        self.budget_bytes.saturating_sub(self.used_bytes())
    }

    /// Whether an entry of `bytes` fits under the current budget.
    pub fn can_admit(&self, bytes: u64) -> bool {
        bytes <= self.remaining_bytes()
    }
}

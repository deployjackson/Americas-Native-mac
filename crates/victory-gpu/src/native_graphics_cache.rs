//! Native cache for the inferred GFX10 vertex and pixel containers.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use victory_pipeline::{Cache, Converter};
use victory_shader::HwStage;

static CACHE: OnceLock<Option<Cache>> = OnceLock::new();
static MEMORY: OnceLock<
    std::sync::Mutex<HashMap<[u8; 32], std::sync::Arc<OnceLock<Result<std::sync::Arc<[u8]>, String>>>>>,
> = OnceLock::new();
static HITS: AtomicU64 = AtomicU64::new(0);
static MISSES: AtomicU64 = AtomicU64::new(0);

/// Opens a disk cache for inferred graphics containers, versioned by the shader translator build.
pub fn use_cache(dir: PathBuf) -> Option<PathBuf> {
    let dir = dir.join(&blake3::Hash::from(*build()).to_hex()[..16]);
    match Cache::open(&dir) {
        Ok(cache) => {
            tracing::info!(dir = %dir.display(), "native graphics inference cache");
            let _ = CACHE.set(Some(cache));
            Some(dir)
        }
        Err(e) => {
            tracing::warn!(error = %e, "no native graphics inference cache");
            let _ = CACHE.set(None);
            None
        }
    }
}

/// Infers a guessed graphics container once per code and metadata pair, within and across runs.
pub(crate) fn container(
    stage: HwStage,
    code: &[u8],
    meta: &[u8],
) -> Result<std::sync::Arc<[u8]>, String> {
    let stage_code = match stage {
        HwStage::Vs => 0u32,
        HwStage::Ps => 1u32,
        _ => return Err("only vertex and pixel stages can be inferred".into()),
    };
    let mut input = Vec::with_capacity(44 + code.len() + meta.len());
    input.extend_from_slice(build());
    input.extend_from_slice(&stage_code.to_le_bytes());
    input.extend_from_slice(&(code.len() as u32).to_le_bytes());
    input.extend_from_slice(&(meta.len() as u32).to_le_bytes());
    input.extend_from_slice(code);
    input.extend_from_slice(meta);
    let key = *blake3::hash(&input).as_bytes();
    let slot = MEMORY
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(key)
        .or_insert_with(|| std::sync::Arc::new(OnceLock::new()))
        .clone();
    let already_loaded = slot.get().is_some();
    let converter = Inference {
        ran: AtomicBool::new(false),
    };
    let result = slot
        .get_or_init(|| {
            let bytes = if let Some(cache) = CACHE.get().and_then(Option::as_ref) {
                cache
                    .get_or_convert(&converter, &input)
                    .map_err(|e| format!("{e:#}"))
                    .and_then(|path| std::fs::read(path).map_err(|e| e.to_string()))
            } else {
                converter.convert(&input).map_err(|e| format!("{e:#}"))
            };
            if converter.ran.load(Ordering::Relaxed) {
                MISSES.fetch_add(1, Ordering::Relaxed);
            } else {
                HITS.fetch_add(1, Ordering::Relaxed);
            }
            bytes.map(std::sync::Arc::from)
        })
        .clone();
    if already_loaded {
        HITS.fetch_add(1, Ordering::Relaxed);
    }
    result
}

pub(crate) fn counts() -> (u64, u64) {
    (HITS.load(Ordering::Relaxed), MISSES.load(Ordering::Relaxed))
}

fn build() -> &'static [u8; 32] {
    static BUILD: OnceLock<[u8; 32]> = OnceLock::new();
    BUILD.get_or_init(|| {
        let mut h = blake3::Hasher::new();
        h.update(victory_shader::SOURCE_HASH.as_bytes());
        h.update(b"native graphics inference container v1");
        *h.finalize().as_bytes()
    })
}

struct Inference {
    ran: AtomicBool,
}

impl Converter for Inference {
    fn id(&self) -> &'static str {
        "shader.graphics-inference"
    }

    fn version(&self) -> u32 {
        1
    }

    fn convert(&self, input: &[u8]) -> anyhow::Result<Vec<u8>> {
        self.ran.store(true, Ordering::Relaxed);
        let data = input
            .get(32..)
            .ok_or_else(|| anyhow::anyhow!("short graphics inference cache key"))?;
        let word = |at: usize| -> anyhow::Result<u32> {
            Ok(u32::from_le_bytes(
                data.get(at..at + 4)
                    .ok_or_else(|| anyhow::anyhow!("short graphics inference cache key"))?
                    .try_into()?,
            ))
        };
        let stage = match word(0)? {
            0 => HwStage::Vs,
            1 => HwStage::Ps,
            _ => anyhow::bail!("invalid graphics inference stage"),
        };
        let code_len = word(4)? as usize;
        let meta_len = word(8)? as usize;
        let code_end = 12usize
            .checked_add(code_len)
            .ok_or_else(|| anyhow::anyhow!("graphics code length overflow"))?;
        let end = code_end
            .checked_add(meta_len)
            .ok_or_else(|| anyhow::anyhow!("graphics metadata length overflow"))?;
        anyhow::ensure!(end == data.len(), "invalid graphics inference lengths");
        victory_shader::emit::graphics::container(stage, &data[12..code_end], &data[code_end..end])
            .map_err(|e| anyhow::anyhow!("{e}"))
    }
}

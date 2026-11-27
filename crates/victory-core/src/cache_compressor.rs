//! Compression decision for prepared cache entries.
//!
//! This is a building block, not an active optimisation: no resource path
//! calls it yet. It deliberately uses the zlib implementation already in the
//! tree. A candidate is kept only when a fast pass actually makes it smaller
//! by a measurable margin; already compressed or tiny inputs are left alone.
//! Deep decompression is bounded by the expected size, so a damaged entry
//! cannot expand without limit.

use anyhow::{Result, anyhow};

/// Fast zlib level. Higher levels were not adopted without a measurement.
pub const FAST_LEVEL: u8 = 1;
/// Below this a compressed entry is not worth the read/decompress round trip.
pub const MIN_INPUT: usize = 4096;
/// Keep only a saving of at least one tenth of the original size.
pub const MIN_SAVING_NUMERATOR: usize = 1;
pub const MIN_SAVING_DENOMINATOR: usize = 10;

/// Result of measuring one candidate. `bytes` is always the form to publish.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompressionOutcome {
    pub original_bytes: usize,
    pub stored_bytes: usize,
    pub compressed: bool,
    pub bytes: Vec<u8>,
}

impl CompressionOutcome {
    /// Fraction of the original size saved when the compressed form was kept.
    pub fn saving(&self) -> f64 {
        if !self.compressed || self.original_bytes == 0 {
            return 0.0;
        }
        1.0 - self.stored_bytes as f64 / self.original_bytes as f64
    }
}

/// Compresses one prepared entry if the fast pass beats the threshold.
pub fn prepare(input: &[u8]) -> CompressionOutcome {
    if input.len() < MIN_INPUT {
        return CompressionOutcome {
            original_bytes: input.len(),
            stored_bytes: input.len(),
            compressed: false,
            bytes: input.to_vec(),
        };
    }
    let packed = miniz_oxide::deflate::compress_to_vec_zlib(input, FAST_LEVEL);
    let needed = input.len() * MIN_SAVING_NUMERATOR / MIN_SAVING_DENOMINATOR;
    let worthwhile = packed.len() + needed <= input.len();
    if worthwhile {
        CompressionOutcome {
            original_bytes: input.len(),
            stored_bytes: packed.len(),
            compressed: true,
            bytes: packed,
        }
    } else {
        CompressionOutcome {
            original_bytes: input.len(),
            stored_bytes: input.len(),
            compressed: false,
            bytes: input.to_vec(),
        }
    }
}

/// Restores an entry published by [`prepare`], refusing to grow past
/// `expected_bytes`.
pub fn restore(input: &[u8], expected_bytes: usize) -> Result<Vec<u8>> {
    miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(input, expected_bytes)
        .map_err(|error| anyhow!("decompressing a resource cache entry: {error:?}"))
}

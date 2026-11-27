//! Shared plumbing for every the emulator crate and tool.
//!
//! * [`config`]: where the user's files live (never inside the repository).
//! * [`policy`]: the runtime half of rule #1, refusing to write
//!   game-derived data into the source tree.
//! * [`logging`]: one tracing setup for all binaries.
//! * [`resource_cache`]: the dedicated cache root and its disk budget.
//! * [`cache_index`]: the small persistent index of published entries.
//! * [`cache_cleanup`]: safe removal of temporary and interrupted entries.
//! * [`cache_compressor`]: conservative compression decision for prepared entries.

pub mod cache_cleanup;
pub mod cache_compressor;
pub mod cache_index;
pub mod config;
pub mod crash;
pub mod logging;
pub mod policy;
pub mod resource_cache;

pub use config::Config;
pub use policy::{PolicyError, ensure_outside_repo};

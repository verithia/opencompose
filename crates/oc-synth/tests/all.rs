//! Integration cases that share one test binary.
//!
//! `autotests = false` keeps cargo from linking every file under `tests/` as
//! its own executable; the files listed here are modules of this binary.
//! The shared allocator counts heap operations on the measuring thread only.
//!
//! Run a subset with the libtest filter:
//! `cargo test -p oc-synth --test all -- <name>`.

#[global_allocator]
static ALLOCATOR: oc_test_support::CountingAllocator = oc_test_support::CountingAllocator;

#[path = "checks.rs"]
mod checks;
#[path = "drumkit_synth_alloc.rs"]
mod drumkit_synth_alloc;
#[path = "fx_parallel_alloc.rs"]
mod fx_parallel_alloc;
#[path = "source_render_alloc.rs"]
mod source_render_alloc;

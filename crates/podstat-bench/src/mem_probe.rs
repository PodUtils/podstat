// SPDX-License-Identifier: 0BSD
//! Working-set pointer-chasing memory-latency probe using a Sattolo cycle.

use crate::stats::{percentile_sorted, sorted_finite};
use podstat_schema::bench::MemLatencyProbe;
use std::alloc::{Layout, alloc_zeroed, dealloc, handle_alloc_error};
use std::ptr::NonNull;
use std::time::{Duration, Instant};

/// Cache-line stride in bytes for pointer-chasing nodes.
pub const CACHE_LINE_BYTES: usize = 64;

/// Default deterministic seed for Sattolo ring generation.
pub const DEFAULT_MEM_SEED: u64 = 0xd1b5_4a32_d192_ed03;

/// Single 64-byte cache-line-aligned node in the pointer-chasing ring.
#[repr(C, align(64))]
pub struct CacheNode {
    pub next: usize,
    _pad: [u8; CACHE_LINE_BYTES - core::mem::size_of::<usize>()],
}

const _: () = assert!(core::mem::size_of::<CacheNode>() == CACHE_LINE_BYTES);
const _: () = assert!(core::mem::align_of::<CacheNode>() == CACHE_LINE_BYTES);

/// Transparent Huge Page advice mode for Linux `madvise`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThpPreference {
    HugePage,
    NoHugePage,
    Default,
}

/// Configuration for `run_mem_probe`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemProbeConfig {
    pub working_set_bytes: usize,
    pub batches: usize,
    pub hops_per_batch: usize,
    pub max_wall_ms: u64,
    pub seed: u64,
    pub thp_preference: ThpPreference,
}

impl MemProbeConfig {
    /// Micro-canary preset: 16 MiB working set, 80k hops, 20 ms cap.
    pub const fn micro_canary() -> Self {
        Self {
            working_set_bytes: 16 * 1024 * 1024,
            batches: 20,
            hops_per_batch: 4_000,
            max_wall_ms: 20,
            seed: DEFAULT_MEM_SEED,
            thp_preference: ThpPreference::HugePage,
        }
    }

    /// Quick benchmark preset: 16 MiB working set, 200k hops.
    pub const fn quick() -> Self {
        Self {
            working_set_bytes: 16 * 1024 * 1024,
            batches: 25,
            hops_per_batch: 8_000,
            max_wall_ms: 500,
            seed: DEFAULT_MEM_SEED,
            thp_preference: ThpPreference::HugePage,
        }
    }

    /// Full benchmark preset: 32 MiB working set, 500k hops.
    pub const fn full() -> Self {
        Self {
            working_set_bytes: 32 * 1024 * 1024,
            batches: 50,
            hops_per_batch: 10_000,
            max_wall_ms: 2_000,
            seed: DEFAULT_MEM_SEED,
            thp_preference: ThpPreference::HugePage,
        }
    }

    /// Compact 256 KiB preset for fast unit tests.
    pub const fn small_for_test() -> Self {
        Self {
            working_set_bytes: 256 * 1024,
            batches: 10,
            hops_per_batch: 2_000,
            max_wall_ms: 50,
            seed: DEFAULT_MEM_SEED,
            thp_preference: ThpPreference::HugePage,
        }
    }
}

impl Default for MemProbeConfig {
    fn default() -> Self {
        Self::micro_canary()
    }
}

#[inline]
fn splitmix64_next(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// Builds a guaranteed single-cycle permutation of `0..n` using Sattolo's algorithm.
pub fn build_sattolo_cycle(n: usize, seed: u64) -> Vec<usize> {
    let mut perm: Vec<usize> = (0..n).collect();
    if n <= 1 {
        return perm;
    }
    let mut state = if seed == 0 { DEFAULT_MEM_SEED } else { seed };
    for i in (1..n).rev() {
        let j = (splitmix64_next(&mut state) as usize) % i;
        perm.swap(i, j);
    }
    perm
}

/// Initializes a `CacheNode` slice in place with a Sattolo single-cycle permutation.
///
/// Touching every node also pre-faults every page before timing begins.
fn init_ring_sattolo(ring: &mut [CacheNode], seed: u64) {
    for (i, node) in ring.iter_mut().enumerate() {
        node.next = i;
    }
    let n = ring.len();
    if n <= 1 {
        return;
    }
    let mut state = if seed == 0 { DEFAULT_MEM_SEED } else { seed };
    for i in (1..n).rev() {
        let j = (splitmix64_next(&mut state) as usize) % i;
        ring.swap(i, j);
    }
}

fn system_page_size() -> usize {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: `sysconf(_SC_PAGESIZE)` has no preconditions.
        let size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        if size > 0 {
            let usize_val = size as usize;
            if usize_val.is_power_of_two() && (4096..=65536).contains(&usize_val) {
                return usize_val;
            }
        }
    }
    4096
}

fn round_up_page(bytes: usize, page_size: usize) -> usize {
    let mask = page_size.saturating_sub(1);
    bytes.checked_add(mask).expect("memory probe allocation size overflow") & !mask
}

struct AlignedNodeRing {
    ptr: NonNull<CacheNode>,
    len: usize,
    layout: Layout,
    thp_mode: &'static str,
}

impl AlignedNodeRing {
    fn allocate(node_count: usize, thp_pref: ThpPreference) -> Self {
        let len = node_count.max(1);
        let raw_bytes = len.checked_mul(CACHE_LINE_BYTES).expect("memory probe working set overflow");
        let align = system_page_size().max(4096).max(CACHE_LINE_BYTES);
        // Round allocation size to whole pages so `madvise` spans only this allocation.
        let alloc_bytes = round_up_page(raw_bytes, align);
        let layout = Layout::from_size_align(alloc_bytes, align).expect("valid ring layout");

        // SAFETY: `layout.size() > 0` because `len >= 1` and `alloc_bytes >= align`.
        let raw = unsafe { alloc_zeroed(layout) };
        let Some(ptr) = NonNull::new(raw.cast::<CacheNode>()) else {
            handle_alloc_error(layout);
        };
        let thp_mode = apply_madvise(ptr.as_ptr(), alloc_bytes, thp_pref);
        Self { ptr, len, layout, thp_mode }
    }

    fn as_slice(&self) -> &[CacheNode] {
        // SAFETY: `self.ptr` points to `self.len` initialized `CacheNode` values.
        unsafe { core::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }

    fn as_mut_slice(&mut self) -> &mut [CacheNode] {
        // SAFETY: `self.ptr` is uniquely owned and valid for `self.len` elements.
        unsafe { core::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
    }
}

impl Drop for AlignedNodeRing {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` was allocated by `alloc_zeroed` with `self.layout`.
        unsafe {
            dealloc(self.ptr.as_ptr().cast::<u8>(), self.layout);
        }
    }
}

#[cfg(target_os = "linux")]
fn apply_madvise(ptr: *mut CacheNode, byte_len: usize, pref: ThpPreference) -> &'static str {
    let (advice, label) = match pref {
        ThpPreference::HugePage => (libc::MADV_HUGEPAGE, "madv_hugepage"),
        ThpPreference::NoHugePage => (libc::MADV_NOHUGEPAGE, "madv_nohugepage"),
        ThpPreference::Default => return "default",
    };
    // SAFETY: `ptr` is page-aligned and spans `byte_len` allocated bytes.
    let rc = unsafe { libc::madvise(ptr.cast::<libc::c_void>(), byte_len, advice) };
    if rc == 0 { label } else { "default" }
}

#[cfg(not(target_os = "linux"))]
fn apply_madvise(_ptr: *mut CacheNode, _byte_len: usize, _pref: ThpPreference) -> &'static str {
    "default"
}

/// Runs the pointer-chasing memory-latency probe and returns tail quantiles.
pub fn run_mem_probe(cfg: &MemProbeConfig) -> MemLatencyProbe {
    let probe_start = Instant::now();
    let node_count = (cfg.working_set_bytes / CACHE_LINE_BYTES).max(1);
    let working_set_bytes = node_count * CACHE_LINE_BYTES;
    let batches = cfg.batches.max(1);
    let hops_per_batch = cfg.hops_per_batch.max(1);
    let budget = if cfg.max_wall_ms > 0 { Some(Duration::from_millis(cfg.max_wall_ms)) } else { None };

    let mut ring = AlignedNodeRing::allocate(node_count, cfg.thp_preference);
    init_ring_sattolo(ring.as_mut_slice(), cfg.seed);

    let nodes = ring.as_slice();
    let mut cur: usize = 0;

    // Warm up TLB and ring cursor before measuring.
    let warmup_hops = node_count.min(1024);
    for _ in 0..warmup_hops {
        cur = nodes[cur].next;
    }
    cur = core::hint::black_box(cur);

    let mut batch_ns = Vec::with_capacity(batches);
    let mut total_hops: usize = 0;

    for _ in 0..batches {
        let t0 = Instant::now();
        let mut idx = cur;
        for _ in 0..hops_per_batch {
            idx = nodes[idx].next;
        }
        cur = core::hint::black_box(idx);
        let ns_per_hop = (t0.elapsed().as_nanos() as f64) / (hops_per_batch as f64);
        batch_ns.push(ns_per_hop);
        total_hops += hops_per_batch;

        if let Some(limit) = budget
            && probe_start.elapsed() >= limit
        {
            break;
        }
    }

    let sorted = sorted_finite(&batch_ns);
    let p50_ns = percentile_sorted(&sorted, 0.50);
    let p95_ns = percentile_sorted(&sorted, 0.95);
    let p99_ns = percentile_sorted(&sorted, 0.99);
    let max_ns = sorted.last().copied().unwrap_or(0.0);
    let spread_p95_p50 = p95_ns / p50_ns.max(0.01);

    MemLatencyProbe {
        working_set_bytes,
        stride_bytes: CACHE_LINE_BYTES,
        hops: total_hops,
        thp_mode: ring.thp_mode.to_string(),
        p50_ns,
        p95_ns,
        p99_ns,
        max_ns,
        spread_p95_p50,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sattolo_cycle_visits_every_node_exactly_once() {
        for n in [1, 2, 3, 17, 257, 4096] {
            let perm = build_sattolo_cycle(n, DEFAULT_MEM_SEED);
            assert_eq!(perm.len(), n);

            let mut visited = vec![false; n];
            let mut cur = 0;
            for _ in 0..n {
                assert!(!visited[cur], "revisited node {cur} early for n={n}");
                visited[cur] = true;
                cur = perm[cur];
            }
            assert_eq!(cur, 0, "cycle did not close at 0 for n={n}");
            assert!(visited.into_iter().all(|v| v));
        }
    }

    #[test]
    fn in_place_ring_matches_build_sattolo_cycle() {
        let n = 512;
        let expected = build_sattolo_cycle(n, 42);
        let mut ring = AlignedNodeRing::allocate(n, ThpPreference::Default);
        init_ring_sattolo(ring.as_mut_slice(), 42);
        let actual: Vec<usize> = ring.as_slice().iter().map(|node| node.next).collect();
        assert_eq!(actual, expected);
    }

    #[test]
    fn small_mem_probe_produces_ordered_quantiles() {
        let cfg = MemProbeConfig::small_for_test();
        let res = run_mem_probe(&cfg);
        assert_eq!(res.working_set_bytes, 256 * 1024);
        assert_eq!(res.stride_bytes, CACHE_LINE_BYTES);
        assert!(res.hops >= cfg.hops_per_batch);
        assert!(res.p50_ns >= 0.0);
        assert!(res.p95_ns >= res.p50_ns);
        assert!(res.p99_ns >= res.p95_ns);
        assert!(res.max_ns >= res.p99_ns);
        assert!(res.spread_p95_p50.is_finite());
    }

    #[test]
    fn node_ring_rounds_allocation_up_to_page_multiple() {
        let page = system_page_size().max(4096);
        for n in [1usize, 17, 64, 65] {
            let ring = AlignedNodeRing::allocate(n, ThpPreference::Default);
            assert_eq!(ring.len, n);
            assert_eq!(ring.layout.size() % page, 0);
            assert!(ring.layout.size() >= n * CACHE_LINE_BYTES);
        }
    }
}

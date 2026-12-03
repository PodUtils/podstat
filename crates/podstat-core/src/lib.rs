// SPDX-License-Identifier: 0BSD
//! Pure sans-IO engines for dual-clock evaluation, streaming quantiles,
//! counter deltas, alert hysteresis, and pluggable collector and sink traits.

#![forbid(unsafe_code)]

pub mod alerts;
pub mod delta;
pub mod dual_clock;
pub mod plugins;
pub mod quantiles;

pub use podstat_schema as schema;

pub use alerts::{AlertEngine, AlertPolicy, HostThresholdConfig, detect_vantage_disagreements, evaluate_host_alerts};
pub use delta::{CounterDeltaTracker, DEFAULT_MAX_RATE_BPS, NetDeltaSample, NetRawCounters, counter_delta};
pub use dual_clock::{
    CanaryVerifier, DualClockConfig, MockCanaryVerifier, NodeClockState, dead_after_s, donor_dead_after_ms, evaluate,
    evaluate_with_canary,
};
pub use plugins::{
    CircuitBreaker, TelemetryCollector, TelemetrySink, bucket_floor, format_bytes, format_rate_bps, glob_match,
    month_start_utc, year_start_utc,
};
pub use quantiles::{DDSKETCH_ALPHA, DDSKETCH_GAMMA, DdSketch, MAX_BINS, QuantileSummary, SmallRing};

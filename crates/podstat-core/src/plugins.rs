// SPDX-License-Identifier: 0BSD
//! Pluggable collector and sink traits, circuit breaker, glob matching, and time utilities.

use podstat_schema::CollectorStatus;
use podstat_schema::telemetry::TelemetryFrame;

/// Pluggable telemetry collector contract.
pub trait TelemetryCollector {
    fn name(&self) -> &'static str;
    fn collect(&mut self, frame: &mut TelemetryFrame) -> CollectorStatus;
}

/// Pluggable telemetry sink contract for exporters, stores, and hub streams.
pub trait TelemetrySink {
    fn name(&self) -> &'static str;
    fn emit(&mut self, frame: &TelemetryFrame) -> Result<(), String>;
}

/// Failure circuit breaker that opens after `max_failures` consecutive errors and resets after cooldown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CircuitBreaker {
    max_failures: u32,
    cooldown_s: i64,
    consecutive_failures: u32,
    opened_at_s: Option<i64>,
}

impl Default for CircuitBreaker {
    fn default() -> Self {
        Self::new(3, 60)
    }
}

impl CircuitBreaker {
    /// Creates a circuit breaker with `max_failures` (minimum 1) and cooldown in seconds.
    pub fn new(max_failures: u32, cooldown_s: i64) -> Self {
        Self {
            max_failures: max_failures.max(1),
            cooldown_s: cooldown_s.max(0),
            consecutive_failures: 0,
            opened_at_s: None,
        }
    }

    /// Returns `true` if a call is allowed at `now_s`.
    ///
    /// Transitions from open to half-open once `cooldown_s` elapses.
    pub fn allow(&mut self, now_s: i64) -> bool {
        let Some(opened_at) = self.opened_at_s else {
            return true;
        };
        if now_s.saturating_sub(opened_at) >= self.cooldown_s {
            self.opened_at_s = None;
            self.consecutive_failures = self.max_failures.saturating_sub(1);
            true
        } else {
            false
        }
    }

    /// Returns `true` while the breaker is open and still inside its cooldown window.
    pub fn is_open(&self, now_s: i64) -> bool {
        self.opened_at_s.is_some_and(|opened_at| now_s.saturating_sub(opened_at) < self.cooldown_s)
    }

    /// Resets failure count and closes the circuit after a successful operation.
    pub fn record_success(&mut self) {
        self.consecutive_failures = 0;
        self.opened_at_s = None;
    }

    /// Records a failure at `now_s` and opens the circuit when `max_failures` is reached.
    pub fn record_failure(&mut self, now_s: i64) {
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        if self.consecutive_failures >= self.max_failures {
            self.opened_at_s = Some(now_s);
        }
    }

    /// Returns the current consecutive failure count.
    pub fn consecutive_failures(&self) -> u32 {
        self.consecutive_failures
    }
}

/// Matches `text` against a wildcard glob pattern supporting `*` and `?`.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_pi, mut star_ti) = (None, 0usize);

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }

    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// Formats a byte count using binary IEC units (`B`, `KiB`, `MiB`, `GiB`, `TiB`, `PiB`).
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    if bytes < 1_024 {
        return format!("{bytes} B");
    }
    let mut val = bytes as f64;
    let mut unit = 0usize;
    while val >= 1_024.0 && unit + 1 < UNITS.len() {
        val /= 1_024.0;
        unit += 1;
    }
    format!("{val:.2} {}", UNITS[unit])
}

/// Formats a byte-per-second rate using binary IEC units (`B/s`, `KiB/s`, `MiB/s`, `GiB/s`, `TiB/s`).
pub fn format_rate_bps(bps: f64) -> String {
    const UNITS: [&str; 5] = ["B/s", "KiB/s", "MiB/s", "GiB/s", "TiB/s"];
    if !bps.is_finite() || bps <= 0.0 {
        return "0 B/s".to_string();
    }
    if bps < 1_024.0 {
        return format!("{bps:.1} B/s");
    }
    let mut val = bps;
    let mut unit = 0usize;
    while val >= 1_024.0 && unit + 1 < UNITS.len() {
        val /= 1_024.0;
        unit += 1;
    }
    format!("{val:.2} {}", UNITS[unit])
}

/// Floors Unix timestamp `ts_s` to the start of its `span_s` bucket.
pub fn bucket_floor(ts_s: i64, span_s: i64) -> i64 {
    if span_s <= 0 {
        return ts_s;
    }
    ts_s.div_euclid(span_s).saturating_mul(span_s)
}

/// Returns the UTC Unix timestamp for the first second of the month containing `ts_s`.
pub fn month_start_utc(ts_s: i64) -> i64 {
    let days = ts_s.div_euclid(86_400);
    let (year, month, _) = civil_from_days(days);
    days_from_civil(year, month, 1).saturating_mul(86_400)
}

/// Returns the UTC Unix timestamp for the first second of the year containing `ts_s`.
pub fn year_start_utc(ts_s: i64) -> i64 {
    let days = ts_s.div_euclid(86_400);
    let (year, _, _) = civil_from_days(days);
    days_from_civil(year, 1, 1).saturating_mul(86_400)
}

fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(month <= 2);
    (year, month as u32, day as u32)
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400) as u64;
    let m_adj = if month > 2 { u64::from(month - 3) } else { u64::from(month + 9) };
    let doy = (153 * m_adj + 2) / 5 + u64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn circuit_breaker_opens_after_three_failures_and_resets_after_cooldown() {
        let mut cb = CircuitBreaker::new(3, 60);
        assert!(cb.allow(100));
        cb.record_failure(100);
        cb.record_failure(105);
        assert!(cb.allow(110));
        cb.record_failure(110);
        assert!(cb.is_open(120));
        assert!(!cb.allow(169));

        // Cooldown expires at 110 + 60 = 170 -> half-open probe allowed.
        assert!(cb.allow(170));
        cb.record_failure(170);
        assert!(cb.is_open(171));

        // After second cooldown, success fully closes the breaker.
        assert!(cb.allow(230));
        cb.record_success();
        assert!(!cb.is_open(231));
        assert_eq!(cb.consecutive_failures(), 0);
    }

    #[test]
    fn glob_match_table_cases() {
        let cases = [
            ("veth*", "veth1a2b", true),
            ("veth*", "eth0", false),
            ("eth?", "eth0", true),
            ("eth?", "eth10", false),
            ("*br*", "virbr0", true),
            ("tailscale*", "tailscale0", true),
            ("*", "", true),
            ("", "", true),
            ("", "x", false),
            ("a*b*c", "axxxbyyyc", true),
            ("a*b*c", "axxxbyyy", false),
        ];
        for (pat, text, expected) in cases {
            assert_eq!(glob_match(pat, text), expected, "pat={pat} text={text}");
        }
    }

    #[test]
    fn formatting_and_time_bucket_helpers() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(1_024), "1.00 KiB");
        assert_eq!(format_bytes(1_048_576), "1.00 MiB");
        assert_eq!(format_rate_bps(0.0), "0 B/s");
        assert_eq!(format_rate_bps(2_048.0), "2.00 KiB/s");

        assert_eq!(bucket_floor(305, 300), 300);
        assert_eq!(bucket_floor(300, 300), 300);
        assert_eq!(bucket_floor(299, 300), 0);

        // 2024-02-29T12:34:56Z -> month start 2024-02-01T00:00:00Z, year start 2024-01-01T00:00:00Z.
        let leap_ts = 1_709_210_096;
        assert_eq!(month_start_utc(leap_ts), 1_706_745_600);
        assert_eq!(year_start_utc(leap_ts), 1_704_067_200);
    }

    #[test]
    fn custom_telemetry_collector_writes_into_frame_ext() {
        use podstat_schema::SCHEMA_SNAPSHOT_V1;
        use podstat_schema::telemetry::HealthSummary;
        use std::collections::BTreeMap;

        struct ExtCollector;

        impl TelemetryCollector for ExtCollector {
            fn name(&self) -> &'static str {
                "custom_ext"
            }

            fn collect(&mut self, frame: &mut TelemetryFrame) -> CollectorStatus {
                frame.ext.insert(self.name().to_string(), serde_json::json!({ "ok": true }));
                CollectorStatus::Ok
            }
        }

        let mut frame = TelemetryFrame {
            schema: SCHEMA_SNAPSHOT_V1.to_string(),
            node_id: "node-1".to_string(),
            seq: 1,
            ts_ms: 1_000,
            uptime_s: 60.0,
            collectors: BTreeMap::new(),
            net: Vec::new(),
            cpu: None,
            psi: None,
            disks: Vec::new(),
            mounts: Vec::new(),
            mem: None,
            canary: None,
            health: HealthSummary::default(),
            ext: BTreeMap::new(),
        };
        let mut collector = ExtCollector;
        assert_eq!(collector.collect(&mut frame), CollectorStatus::Ok);
        assert_eq!(frame.ext.get("custom_ext"), Some(&serde_json::json!({ "ok": true })));
    }
}

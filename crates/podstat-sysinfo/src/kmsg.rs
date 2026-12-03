// SPDX-License-Identifier: 0BSD
//! Non-blocking `/dev/kmsg` kernel stall watchdog and fault pattern classifier.

use podstat_schema::telemetry::{KmsgEvent, KmsgKind};
#[cfg(target_os = "linux")]
use std::io;

/// Parsed record from one `/dev/kmsg` line (`<pri>,<seq>,<ts_us>,<flags>[,extra];<msg>`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawKmsgRecord {
    pub severity: u8,
    pub seq: u64,
    pub ts_us: u64,
    pub ts_unix_s: i64,
    pub message: String,
}

/// Parse one `/dev/kmsg` record line. Continuation lines starting with a space return `None`.
pub fn parse_kmsg_line(line: &str, boot_time_s: i64) -> Option<RawKmsgRecord> {
    if line.is_empty() || line.starts_with(' ') {
        return None;
    }
    let (header, raw_msg) = line.split_once(';')?;
    let mut parts = header.split(',');
    let pri = parts.next()?.trim().parse::<u32>().ok()?;
    let seq = parts.next()?.trim().parse::<u64>().ok()?;
    let ts_us = parts.next()?.trim().parse::<u64>().ok()?;
    let severity = (pri & 7) as u8;
    let delta_s = i64::try_from(ts_us / 1_000_000).unwrap_or(0);
    let ts_unix_s = boot_time_s.saturating_add(delta_s);
    let message = raw_msg.trim_end_matches(['\r', '\n']).to_string();
    Some(RawKmsgRecord { severity, seq, ts_us, ts_unix_s, message })
}

fn extract_hrtimer_ns(msg: &str) -> Option<u64> {
    let marker = "hrtimer: interrupt took ";
    let idx = msg.find(marker)?;
    let rest = &msg[idx + marker.len()..];
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    let after = rest[digits.len()..].trim_start();
    if after.starts_with("ns") { digits.parse::<u64>().ok() } else { None }
}

const HRTIMER_STALL_MIN_NS: u64 = 1_000_000;

/// Classify a kernel message into a watched stall or error class `(kind, severity, duration_ns)`.
pub fn classify_kmsg_message(msg: &str) -> Option<(KmsgKind, u8, Option<u64>)> {
    if msg.contains("BUG: soft lockup") {
        return Some((KmsgKind::SoftLockup, 2, None));
    }
    if msg.contains("hrtimer: interrupt took ") {
        let dur = extract_hrtimer_ns(msg)?;
        if dur >= HRTIMER_STALL_MIN_NS {
            return Some((KmsgKind::HrtimerStall, 3, Some(dur)));
        }
        return None;
    }
    if (msg.contains("rcu_sched") || msg.contains("rcu_preempt") || msg.contains("rcu: INFO:")) && msg.contains("stall")
    {
        return Some((KmsgKind::RcuStall, 2, None));
    }
    if msg.contains("Out of memory:")
        || msg.contains("oom-killer")
        || msg.contains("Killed process ")
        || msg.contains("earlyoom")
    {
        return Some((KmsgKind::OomKill, 2, None));
    }
    let lower = msg.to_ascii_lowercase();
    let is_xfs_err = msg.contains("XFS (") && lower.contains("error");
    let is_nvme_err = lower.contains("nvme")
        && (lower.contains("reset") || lower.contains("i/o tag") || lower.contains("aborting command"));
    if msg.contains("I/O error")
        || msg.contains("EXT4-fs error")
        || msg.contains("BTRFS error")
        || is_xfs_err
        || is_nvme_err
    {
        return Some((KmsgKind::StorageError, 2, None));
    }
    None
}

/// Scan injected `/dev/kmsg`-formatted lines and return all matched watchdog events.
pub fn scan_lines(lines: &[&str], boot_time_s: i64) -> Vec<KmsgEvent> {
    let mut events = Vec::new();
    for line in lines {
        if let Some(rec) = parse_kmsg_line(line, boot_time_s)
            && let Some((kind, severity, duration_ns)) = classify_kmsg_message(&rec.message)
        {
            events.push(KmsgEvent {
                kind,
                severity,
                seq: rec.seq,
                ts_unix_s: rec.ts_unix_s,
                duration_ns,
                message: rec.message,
            });
        }
    }
    events
}

/// Non-blocking `/dev/kmsg` ring-buffer watcher with privilege-safe degradation.
pub struct KmsgWatcher {
    #[cfg(target_os = "linux")]
    fd: Option<libc::c_int>,
    available: bool,
    note: Option<String>,
    #[cfg(target_os = "linux")]
    boot_time_s: i64,
    overruns: u64,
}

impl KmsgWatcher {
    /// Open `/dev/kmsg` with `O_RDONLY | O_NONBLOCK | O_CLOEXEC`.
    ///
    /// Seeks to `SEEK_END` when `seek_end` is true, or `SEEK_DATA` for initial backlog scan.
    #[cfg(target_os = "linux")]
    pub fn open(boot_time_s: i64, seek_end: bool) -> Self {
        const SEEK_DATA: libc::c_int = 3;
        // SAFETY: Opening `/dev/kmsg` with valid C string literal and standard flags.
        let fd = unsafe { libc::open(c"/dev/kmsg".as_ptr(), libc::O_RDONLY | libc::O_NONBLOCK | libc::O_CLOEXEC) };
        if fd < 0 {
            let err = io::Error::last_os_error();
            let note = match err.raw_os_error() {
                Some(code) if code == libc::EPERM || code == libc::EACCES => {
                    "permission denied opening /dev/kmsg (dmesg_restrict=1 or unprivileged)".to_string()
                }
                Some(code) if code == libc::ENOENT => "/dev/kmsg not present".to_string(),
                _ => format!("cannot open /dev/kmsg: {err}"),
            };
            return Self { fd: None, available: false, note: Some(note), boot_time_s, overruns: 0 };
        }
        let whence = if seek_end { libc::SEEK_END } else { SEEK_DATA };
        // SAFETY: `fd` is an open file descriptor to `/dev/kmsg`.
        unsafe {
            libc::lseek(fd, 0, whence);
        }
        Self { fd: Some(fd), available: true, note: None, boot_time_s, overruns: 0 }
    }

    /// Non-Linux stub marking `/dev/kmsg` cleanly unavailable.
    #[cfg(not(target_os = "linux"))]
    pub fn open(_boot_time_s: i64, _seek_end: bool) -> Self {
        Self { available: false, note: Some("/dev/kmsg requires linux".to_string()), overruns: 0 }
    }

    /// Return whether `/dev/kmsg` is open and readable.
    pub fn is_available(&self) -> bool {
        self.available
    }

    /// Return the human-readable reason when `/dev/kmsg` is unavailable.
    pub fn note(&self) -> Option<&str> {
        self.note.as_deref()
    }

    /// Return the count of ring-buffer overrun (`-EPIPE`) recoveries observed.
    pub fn overruns(&self) -> u64 {
        self.overruns
    }

    /// Drain pending `/dev/kmsg` records using an 8192-byte buffer until `-EAGAIN`.
    #[cfg(target_os = "linux")]
    pub fn poll(&mut self) -> Vec<KmsgEvent> {
        const MAX_RECORDS_PER_TICK: usize = 4096;
        let Some(fd) = self.fd else {
            return Vec::new();
        };
        let mut buf = [0u8; 8192];
        let mut events = Vec::new();

        for _ in 0..MAX_RECORDS_PER_TICK {
            // SAFETY: `fd` is open and `buf` is a valid 8192-byte writable slice.
            let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
            if n > 0 {
                let raw = String::from_utf8_lossy(&buf[..n as usize]);
                for line in raw.lines() {
                    if let Some(rec) = parse_kmsg_line(line, self.boot_time_s)
                        && let Some((kind, severity, duration_ns)) = classify_kmsg_message(&rec.message)
                    {
                        events.push(KmsgEvent {
                            kind,
                            severity,
                            seq: rec.seq,
                            ts_unix_s: rec.ts_unix_s,
                            duration_ns,
                            message: rec.message,
                        });
                    }
                }
                continue;
            }
            if n == 0 {
                break;
            }
            let err = io::Error::last_os_error();
            match err.raw_os_error() {
                Some(code) if code == libc::EAGAIN || code == libc::EWOULDBLOCK => break,
                Some(code) if code == libc::EINTR => continue,
                Some(code) if code == libc::EPIPE => {
                    // Kernel advances reader past overwritten records on EPIPE; keep fd open.
                    self.overruns = self.overruns.saturating_add(1);
                    continue;
                }
                Some(code) if code == libc::EPERM || code == libc::EACCES => {
                    // SAFETY: Closing owned file descriptor once on permission revocation.
                    unsafe {
                        libc::close(fd);
                    }
                    self.fd = None;
                    self.available = false;
                    self.note = Some("permission denied reading /dev/kmsg".to_string());
                    break;
                }
                _ => break,
            }
        }
        events
    }

    /// Non-Linux poll returns no events.
    #[cfg(not(target_os = "linux"))]
    pub fn poll(&mut self) -> Vec<KmsgEvent> {
        Vec::new()
    }
}

#[cfg(target_os = "linux")]
impl Drop for KmsgWatcher {
    fn drop(&mut self) {
        if let Some(fd) = self.fd.take() {
            // SAFETY: `fd` is owned by this `KmsgWatcher`.
            unsafe {
                libc::close(fd);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type KmsgCase<'a> = (&'a str, Option<(KmsgKind, u8, Option<u64>)>);

    #[test]
    fn table_driven_kmsg_fault_classification() {
        let cases: &[KmsgCase<'_>] = &[
            (
                "3,100,12000000,-;watchdog: BUG: soft lockup - CPU#0 stuck for 23s! [worker:42]",
                Some((KmsgKind::SoftLockup, 2, None)),
            ),
            ("4,101,13000000,-;hrtimer: interrupt took 4819200 ns", Some((KmsgKind::HrtimerStall, 3, Some(4_819_200)))),
            ("4,101,13000000,-;hrtimer: interrupt took 1000000 ns", Some((KmsgKind::HrtimerStall, 3, Some(1_000_000)))),
            ("4,101,13000000,-;hrtimer: interrupt took 500000 ns", None),
            ("3,102,14000000,-;rcu: INFO: rcu_sched self-detected stall on CPU", Some((KmsgKind::RcuStall, 2, None))),
            ("3,103,15000000,-;rcu_preempt detected stalls on CPUs/tasks:", Some((KmsgKind::RcuStall, 2, None))),
            (
                "3,104,16000000,-;Out of memory: Killed process 1234 (java) total-vm:4GB",
                Some((KmsgKind::OomKill, 2, None)),
            ),
            ("4,105,17000000,-;earlyoom: sending SIGTERM to process 999", Some((KmsgKind::OomKill, 2, None))),
            (
                "3,106,18000000,-;blk_update_request: I/O error, dev nvme0n1, sector 2048",
                Some((KmsgKind::StorageError, 2, None)),
            ),
            (
                "2,107,19000000,-;EXT4-fs error (device sda1): ext4_journal_check_start",
                Some((KmsgKind::StorageError, 2, None)),
            ),
            (
                "2,108,20000000,-;BTRFS error (device nvme0n1p2): bdev /dev/nvme0n1p2 errs",
                Some((KmsgKind::StorageError, 2, None)),
            ),
            (
                "2,109,21000000,-;XFS (nvme1n1): Internal error xfs_trans_cancel",
                Some((KmsgKind::StorageError, 2, None)),
            ),
            (
                "3,110,22000000,-;nvme nvme0: I/O tag 12 (000c) QID 1 timeout, reset controller",
                Some((KmsgKind::StorageError, 2, None)),
            ),
            ("6,111,23000000,-;systemd[1]: Started Podstat daemon.", None),
            (" SUBSYSTEM=block", None),
        ];

        for (line, expected) in cases {
            let events = scan_lines(&[line], 1_700_000_000);
            match expected {
                Some((kind, sev, dur)) => {
                    assert_eq!(events.len(), 1, "expected match for: {line}");
                    assert_eq!(events[0].kind, *kind);
                    assert_eq!(events[0].severity, *sev);
                    assert_eq!(events[0].duration_ns, *dur);
                    assert!(events[0].ts_unix_s > 1_700_000_000);
                }
                None => assert!(events.is_empty(), "expected no match for: {line}"),
            }
        }
    }

    #[test]
    fn parse_kmsg_line_handles_continuation_and_boot_offset() {
        assert!(parse_kmsg_line(" DEVICE=+pci:0000:00:01.0", 1_700_000_000).is_none());
        let rec = parse_kmsg_line("4,55,2500000,-;hrtimer: interrupt took 999 ns", 1_700_000_000).expect("valid kmsg");
        assert_eq!(rec.severity, 4);
        assert_eq!(rec.seq, 55);
        assert_eq!(rec.ts_unix_s, 1_700_000_002);
    }
}

// SPDX-License-Identifier: 0BSD
//! Block I/O telemetry (`/proc/diskstats`), `iostat` math, and sysfs whole-disk filtering.

#[path = "disk_inventory.rs"]
mod inventory;

pub use inventory::{
    RawMount, classify_transport, collect_block_devices, collect_mounts, is_pool_mount, is_real_filesystem,
    parse_mountinfo, parse_proc_mounts, unescape_mount_path,
};

use podstat_schema::telemetry::DiskSample;
#[cfg(target_os = "linux")]
use std::fs;
use std::io;
#[cfg(target_os = "linux")]
use std::path::Path;

/// Raw counters from one row of `/proc/diskstats` (supports 14, 18, and 20 fields).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RawDiskStat {
    pub major: u32,
    pub minor: u32,
    pub name: String,
    pub reads_completed: u64,
    pub reads_merged: u64,
    pub sectors_read: u64,
    pub time_reading_ms: u64,
    pub writes_completed: u64,
    pub writes_merged: u64,
    pub sectors_written: u64,
    pub time_writing_ms: u64,
    pub ios_in_progress: u64,
    pub time_io_ms: u64,
    pub weighted_time_io_ms: u64,
    pub discards_completed: u64,
    pub discards_merged: u64,
    pub sectors_discarded: u64,
    pub time_discarding_ms: u64,
    pub flushes_completed: u64,
    pub time_flushing_ms: u64,
}

/// Parse `/proc/diskstats` rows with 14, 18 (kernel 4.18+), or 20 (kernel 5.5+) fields.
pub fn parse_proc_diskstats(text: &str) -> Vec<RawDiskStat> {
    let mut out = Vec::new();
    for line in text.lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 14 {
            continue;
        }
        let Ok(major) = cols[0].parse::<u32>() else {
            continue;
        };
        let Ok(minor) = cols[1].parse::<u32>() else {
            continue;
        };
        let name = cols[2].to_string();
        let u = |idx: usize| -> Option<u64> { cols.get(idx)?.parse::<u64>().ok() };
        let u_opt = |idx: usize| -> u64 { cols.get(idx).and_then(|s| s.parse::<u64>().ok()).unwrap_or(0) };

        let (Some(reads_completed), Some(reads_merged), Some(sectors_read), Some(time_reading_ms)) =
            (u(3), u(4), u(5), u(6))
        else {
            continue;
        };
        let (Some(writes_completed), Some(writes_merged), Some(sectors_written), Some(time_writing_ms)) =
            (u(7), u(8), u(9), u(10))
        else {
            continue;
        };
        let (Some(ios_in_progress), Some(time_io_ms), Some(weighted_time_io_ms)) = (u(11), u(12), u(13)) else {
            continue;
        };

        out.push(RawDiskStat {
            major,
            minor,
            name,
            reads_completed,
            reads_merged,
            sectors_read,
            time_reading_ms,
            writes_completed,
            writes_merged,
            sectors_written,
            time_writing_ms,
            ios_in_progress,
            time_io_ms,
            weighted_time_io_ms,
            discards_completed: u_opt(14),
            discards_merged: u_opt(15),
            sectors_discarded: u_opt(16),
            time_discarding_ms: u_opt(17),
            flushes_completed: u_opt(18),
            time_flushing_ms: u_opt(19),
        });
    }
    out
}

/// Compute `iostat`-equivalent IOPS, throughput, await, queue depth, and utilization.
pub fn compute_disk_sample(prev: &RawDiskStat, curr: &RawDiskStat, dt_s: f64) -> DiskSample {
    let d_reads = curr.reads_completed.saturating_sub(prev.reads_completed);
    let d_writes = curr.writes_completed.saturating_sub(prev.writes_completed);
    let d_read_sectors = curr.sectors_read.saturating_sub(prev.sectors_read);
    let d_write_sectors = curr.sectors_written.saturating_sub(prev.sectors_written);
    let d_read_ms = curr.time_reading_ms.saturating_sub(prev.time_reading_ms);
    let d_write_ms = curr.time_writing_ms.saturating_sub(prev.time_writing_ms);
    let d_io_ms = curr.time_io_ms.saturating_sub(prev.time_io_ms);
    let d_weighted_ms = curr.weighted_time_io_ms.saturating_sub(prev.weighted_time_io_ms);
    let d_discards = curr.discards_completed.saturating_sub(prev.discards_completed);
    let d_flushes = curr.flushes_completed.saturating_sub(prev.flushes_completed);

    let r_await_ms = if d_reads > 0 { d_read_ms as f64 / d_reads as f64 } else { 0.0 };
    let w_await_ms = if d_writes > 0 { d_write_ms as f64 / d_writes as f64 } else { 0.0 };
    let total_ios = d_reads.saturating_add(d_writes);
    let await_ms = if total_ios > 0 { d_read_ms.saturating_add(d_write_ms) as f64 / total_ios as f64 } else { 0.0 };

    let (read_iops, write_iops, read_bps, write_bps, avg_queue_depth, util_pct, discard_iops, flush_iops) =
        if dt_s > 0.0 {
            let dt_ms = dt_s * 1000.0;
            (
                d_reads as f64 / dt_s,
                d_writes as f64 / dt_s,
                (d_read_sectors as f64 * 512.0) / dt_s,
                (d_write_sectors as f64 * 512.0) / dt_s,
                d_weighted_ms as f64 / dt_ms,
                (100.0 * d_io_ms as f64 / dt_ms).clamp(0.0, 100.0),
                d_discards as f64 / dt_s,
                d_flushes as f64 / dt_s,
            )
        } else {
            (0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0)
        };

    DiskSample {
        name: curr.name.clone(),
        major: curr.major,
        minor: curr.minor,
        read_iops,
        write_iops,
        read_bps,
        write_bps,
        r_await_ms,
        w_await_ms,
        await_ms,
        avg_queue_depth,
        util_pct,
        in_flight: curr.ios_in_progress,
        discard_iops,
        flush_iops,
    }
}

/// Return true for virtual/pseudo block devices excluded from physical disk telemetry.
pub fn is_virtual_block_name(name: &str) -> bool {
    name.starts_with("loop")
        || name.starts_with("ram")
        || name.starts_with("zram")
        || name.starts_with("fd")
        || name.starts_with("sr")
}

/// Check sysfs to keep only whole, unstacked physical disks (no partitions, no slaves).
#[cfg(target_os = "linux")]
pub fn is_whole_physical_disk(stat: &RawDiskStat) -> bool {
    if is_virtual_block_name(&stat.name) {
        return false;
    }
    let dev_dir = format!("/sys/dev/block/{}:{}", stat.major, stat.minor);
    if Path::new(&format!("{dev_dir}/partition")).exists() {
        return false;
    }
    if let Ok(mut entries) = fs::read_dir(format!("{dev_dir}/slaves"))
        && entries.next().is_some()
    {
        return false;
    }
    true
}

#[cfg(not(target_os = "linux"))]
pub fn is_whole_physical_disk(stat: &RawDiskStat) -> bool {
    !is_virtual_block_name(&stat.name)
}

/// Read `/proc/diskstats` on Linux and keep only whole, unstacked physical disks.
#[cfg(target_os = "linux")]
pub fn collect_disk_raw() -> io::Result<Vec<RawDiskStat>> {
    let text = fs::read_to_string("/proc/diskstats")?;
    Ok(parse_proc_diskstats(&text).into_iter().filter(is_whole_physical_disk).collect())
}

#[cfg(not(target_os = "linux"))]
pub fn collect_disk_raw() -> io::Result<Vec<RawDiskStat>> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "diskstats requires linux"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_14_18_and_20_field_diskstats() {
        let fixture = "\
   8       0 sda 100 10 2000 500 200 20 4000 1200 1 800 1700
 259       0 nvme0n1 1000 0 16000 2500 500 0 8000 1500 2 1000 4000 50 0 400 25
 259       1 nvme1n1 2000 5 32000 3000 1000 10 16000 2000 0 1500 5000 100 0 800 40 20 15
";
        let rows = parse_proc_diskstats(fixture);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].name, "sda");
        assert_eq!(rows[0].discards_completed, 0);
        assert_eq!(rows[1].name, "nvme0n1");
        assert_eq!(rows[1].discards_completed, 50);
        assert_eq!(rows[1].flushes_completed, 0);
        assert_eq!(rows[2].name, "nvme1n1");
        assert_eq!(rows[2].flushes_completed, 20);
        assert_eq!(rows[2].time_flushing_ms, 15);
    }

    #[test]
    fn iostat_math_exact_formulas() {
        let prev = RawDiskStat {
            major: 259,
            minor: 0,
            name: "nvme0n1".into(),
            reads_completed: 1000,
            sectors_read: 10_000,
            time_reading_ms: 2000,
            writes_completed: 500,
            sectors_written: 4000,
            time_writing_ms: 1000,
            ios_in_progress: 0,
            time_io_ms: 1000,
            weighted_time_io_ms: 3000,
            discards_completed: 10,
            flushes_completed: 5,
            ..RawDiskStat::default()
        };
        let curr = RawDiskStat {
            major: 259,
            minor: 0,
            name: "nvme0n1".into(),
            reads_completed: 1200,
            sectors_read: 12_000,
            time_reading_ms: 2400,
            writes_completed: 600,
            sectors_written: 6000,
            time_writing_ms: 1500,
            ios_in_progress: 3,
            time_io_ms: 2500,
            weighted_time_io_ms: 6000,
            discards_completed: 20,
            flushes_completed: 15,
            ..RawDiskStat::default()
        };
        let s = compute_disk_sample(&prev, &curr, 2.0);
        assert!((s.read_iops - 100.0).abs() < 1e-6);
        assert!((s.write_iops - 50.0).abs() < 1e-6);
        assert!((s.read_bps - (2000.0 * 512.0 / 2.0)).abs() < 1e-6);
        assert!((s.write_bps - (2000.0 * 512.0 / 2.0)).abs() < 1e-6);
        assert!((s.r_await_ms - 2.0).abs() < 1e-6);
        assert!((s.w_await_ms - 5.0).abs() < 1e-6);
        assert!((s.await_ms - 3.0).abs() < 1e-6);
        assert!((s.avg_queue_depth - 1.5).abs() < 1e-6);
        assert!((s.util_pct - 75.0).abs() < 1e-6);
        assert_eq!(s.in_flight, 3);
        assert!((s.discard_iops - 5.0).abs() < 1e-6);
        assert!((s.flush_iops - 5.0).abs() < 1e-6);
    }
}

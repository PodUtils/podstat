// SPDX-License-Identifier: 0BSD
//! Storage 4 KiB `O_DIRECT` + `fdatasync` latency probe with automatic cleanup.

use crate::stats::{now_unix_nanos, percentile_sorted, sorted_finite};
use podstat_schema::bench::FsyncProbe;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Fixed 4 KiB block size for aligned storage writes.
pub const FSYNC_BLOCK_BYTES: usize = 4096;

/// Linux `statfs` magic number for `tmpfs`.
pub const TMPFS_MAGIC: u64 = 0x0102_1994;

/// Linux `statfs` magic number for `ramfs`.
pub const RAMFS_MAGIC: u64 = 0x8584_58f6;

/// Warning emitted when the fsync scratch directory resides on memory-backed storage.
pub const TMPFS_WARNING: &str = "scratch path is on tmpfs/ramfs; latency reflects RAM, not disk";

static SCRATCH_SEQ: AtomicU64 = AtomicU64::new(0);

/// 4096-byte buffer aligned to a 4096-byte page boundary for `O_DIRECT`.
#[repr(C, align(4096))]
struct AlignedBlock([u8; FSYNC_BLOCK_BYTES]);

const _: () = assert!(core::mem::size_of::<AlignedBlock>() == FSYNC_BLOCK_BYTES);
const _: () = assert!(core::mem::align_of::<AlignedBlock>() == FSYNC_BLOCK_BYTES);

/// Configuration for `run_fsync_probe`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FsyncProbeConfig {
    pub scratch_dir: Option<PathBuf>,
    pub samples: usize,
    pub slots: usize,
    pub max_wall_ms: u64,
}

impl FsyncProbeConfig {
    /// Micro-canary preset: 5 samples with a strict wall-time budget.
    pub fn micro_canary(scratch_dir: Option<PathBuf>, max_wall_ms: u64) -> Self {
        Self { scratch_dir, samples: 5, slots: 4, max_wall_ms }
    }

    /// Quick benchmark preset: 16 samples.
    pub fn quick(scratch_dir: Option<PathBuf>) -> Self {
        Self { scratch_dir, samples: 16, slots: 4, max_wall_ms: 1_000 }
    }

    /// Full benchmark preset: 32 samples.
    pub fn full(scratch_dir: Option<PathBuf>) -> Self {
        Self { scratch_dir, samples: 32, slots: 8, max_wall_ms: 5_000 }
    }
}

impl Default for FsyncProbeConfig {
    fn default() -> Self {
        Self::micro_canary(None, 25)
    }
}

/// Removes the temporary scratch file unconditionally when dropped.
struct ScratchFileGuard {
    path: PathBuf,
}

impl Drop for ScratchFileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Resolves the scratch directory, preferring disk-backed paths over `/tmp` tmpfs.
pub fn resolve_scratch_dir(preferred: Option<&Path>) -> PathBuf {
    if let Some(dir) = preferred {
        return dir.to_path_buf();
    }
    if let Some(xdg) = std::env::var_os("XDG_STATE_HOME")
        && !xdg.is_empty()
    {
        return PathBuf::from(xdg).join("podstat");
    }
    #[cfg(unix)]
    {
        let var_tmp = Path::new("/var/tmp");
        if var_tmp.is_dir() {
            return var_tmp.to_path_buf();
        }
    }
    std::env::temp_dir()
}

/// Returns a warning if `fs_magic` matches Linux `TMPFS_MAGIC` or `RAMFS_MAGIC`.
pub fn warning_for_fs_magic(fs_magic: u64) -> Option<String> {
    let magic32 = fs_magic & 0xffff_ffff;
    if magic32 == TMPFS_MAGIC || magic32 == RAMFS_MAGIC { Some(TMPFS_WARNING.to_string()) } else { None }
}

#[cfg(target_os = "linux")]
fn detect_fs_warning(path: &Path) -> Option<String> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let c_path = CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: `st` is a POD C struct zero-initialized before `statfs`.
    let mut st: libc::statfs = unsafe { core::mem::zeroed() };
    let rc = unsafe { libc::statfs(c_path.as_ptr(), &mut st) };
    if rc != 0 {
        return None;
    }
    #[allow(clippy::unnecessary_cast)]
    let magic = st.f_type as u64;
    warning_for_fs_magic(magic)
}

#[cfg(not(target_os = "linux"))]
fn detect_fs_warning(_path: &Path) -> Option<String> {
    None
}

#[cfg(target_os = "linux")]
fn is_direct_io_unsupported(err: &io::Error) -> bool {
    matches!(err.raw_os_error(), Some(libc::EINVAL | libc::EOPNOTSUPP))
        || matches!(err.kind(), io::ErrorKind::InvalidInput | io::ErrorKind::Unsupported)
}

fn open_buffered(path: &Path, truncate: bool) -> io::Result<File> {
    OpenOptions::new().read(true).write(true).create(true).truncate(truncate).open(path)
}

#[cfg(target_os = "linux")]
fn open_scratch_file(path: &Path) -> io::Result<(File, bool)> {
    use std::os::unix::fs::OpenOptionsExt;

    match OpenOptions::new().read(true).write(true).create(true).truncate(true).custom_flags(libc::O_DIRECT).open(path)
    {
        Ok(file) => Ok((file, true)),
        Err(err) if is_direct_io_unsupported(&err) => Ok((open_buffered(path, true)?, false)),
        Err(err) => Err(err),
    }
}

#[cfg(not(target_os = "linux"))]
fn open_scratch_file(path: &Path) -> io::Result<(File, bool)> {
    Ok((open_buffered(path, true)?, false))
}

#[cfg(unix)]
fn write_block_at(file: &mut File, buf: &[u8], offset: u64) -> io::Result<()> {
    use std::os::unix::fs::FileExt;
    file.write_all_at(buf, offset)
}

#[cfg(not(unix))]
fn write_block_at(file: &mut File, buf: &[u8], offset: u64) -> io::Result<()> {
    use std::io::{Seek, SeekFrom, Write};
    file.seek(SeekFrom::Start(offset))?;
    file.write_all(buf)
}

fn make_scratch_path(dir: &Path) -> PathBuf {
    let pid = std::process::id();
    let seq = u128::from(SCRATCH_SEQ.fetch_add(1, Ordering::Relaxed));
    let ts = now_unix_nanos().wrapping_add(seq);
    dir.join(format!(".podstat-fsync-probe.{pid}.{ts}"))
}

/// Opens the scratch file, writes real data blocks across `slots`, and syncs metadata once.
#[cfg(target_os = "linux")]
fn prepare_scratch_file(path: &Path, slots: usize, block: &AlignedBlock) -> io::Result<(File, bool)> {
    let (mut file, mut direct_io) = open_scratch_file(path)?;
    for slot in 0..slots {
        let offset = (slot * FSYNC_BLOCK_BYTES) as u64;
        if let Err(err) = write_block_at(&mut file, &block.0, offset) {
            if direct_io && is_direct_io_unsupported(&err) {
                drop(file);
                file = open_buffered(path, false)?;
                direct_io = false;
                write_block_at(&mut file, &block.0, offset)?;
                continue;
            }
            return Err(err);
        }
    }
    file.sync_all()?;
    Ok((file, direct_io))
}

#[cfg(not(target_os = "linux"))]
fn prepare_scratch_file(path: &Path, slots: usize, block: &AlignedBlock) -> io::Result<(File, bool)> {
    let (mut file, direct_io) = open_scratch_file(path)?;
    for slot in 0..slots {
        let offset = (slot * FSYNC_BLOCK_BYTES) as u64;
        write_block_at(&mut file, &block.0, offset)?;
    }
    file.sync_all()?;
    Ok((file, direct_io))
}

/// Runs the 4 KiB `O_DIRECT` + `fdatasync` scratch latency probe.
pub fn run_fsync_probe(cfg: &FsyncProbeConfig) -> io::Result<FsyncProbe> {
    let probe_start = Instant::now();
    let samples_target = cfg.samples.max(1);
    let slots = cfg.slots.clamp(1, 32);
    let budget = if cfg.max_wall_ms > 0 { Some(Duration::from_millis(cfg.max_wall_ms)) } else { None };

    let dir = resolve_scratch_dir(cfg.scratch_dir.as_deref());
    if !dir.exists() {
        fs::create_dir_all(&dir)?;
    }

    let fs_warning = detect_fs_warning(&dir);
    let scratch_path = make_scratch_path(&dir);

    // Declare the drop guard before the file handle so the handle closes first on Windows.
    let _guard = ScratchFileGuard { path: scratch_path.clone() };
    let mut block = AlignedBlock([0xA5; FSYNC_BLOCK_BYTES]);
    let (mut file, direct_io) = prepare_scratch_file(&scratch_path, slots, &block)?;

    let nonce = (now_unix_nanos() as u64) ^ u64::from(std::process::id());
    let mut latencies_ms = Vec::with_capacity(samples_target);

    for i in 0..samples_target {
        if i > 0
            && let Some(limit) = budget
            && probe_start.elapsed() >= limit
        {
            break;
        }
        let stamp = nonce.wrapping_add(i as u64).to_le_bytes();
        block.0[..8].copy_from_slice(&stamp);
        let offset = ((i % slots) * FSYNC_BLOCK_BYTES) as u64;

        let t0 = Instant::now();
        write_block_at(&mut file, &block.0, offset)?;
        file.sync_data()?;
        latencies_ms.push(t0.elapsed().as_secs_f64() * 1_000.0);
    }

    drop(file);

    let sorted = sorted_finite(&latencies_ms);
    let p50_ms = percentile_sorted(&sorted, 0.50);
    let p95_ms = percentile_sorted(&sorted, 0.95);
    let max_ms = sorted.last().copied().unwrap_or(0.0);

    Ok(FsyncProbe {
        path: dir.display().to_string(),
        block_bytes: FSYNC_BLOCK_BYTES,
        samples: latencies_ms.len(),
        direct_io,
        fs_warning,
        p50_ms,
        p95_ms,
        max_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fs_magic_flags_tmpfs_and_ramfs_only() {
        assert_eq!(warning_for_fs_magic(TMPFS_MAGIC), Some(TMPFS_WARNING.to_string()));
        assert_eq!(warning_for_fs_magic(RAMFS_MAGIC), Some(TMPFS_WARNING.to_string()));
        // Also test sign-extended 32-bit value for RAMFS_MAGIC.
        assert_eq!(warning_for_fs_magic(0xffff_ffff_8584_58f6), Some(TMPFS_WARNING.to_string()));
        // ext4 magic (0xEF53) must not warn.
        assert_eq!(warning_for_fs_magic(0xEF53), None);
    }

    #[test]
    fn fsync_probe_runs_and_cleans_up_scratch_file() {
        let unique = format!("podstat-fsync-test-{}-{}", std::process::id(), now_unix_nanos());
        let dir = std::env::temp_dir().join(unique);
        fs::create_dir_all(&dir).expect("create test scratch dir");

        let cfg = FsyncProbeConfig { scratch_dir: Some(dir.clone()), samples: 4, slots: 2, max_wall_ms: 2_000 };
        let res = run_fsync_probe(&cfg).expect("fsync probe succeeds");
        assert_eq!(res.block_bytes, FSYNC_BLOCK_BYTES);
        assert!(res.samples >= 1 && res.samples <= 4);
        assert!(res.p50_ms >= 0.0);
        assert!(res.p95_ms >= res.p50_ms);
        assert!(res.max_ms >= res.p95_ms);

        let leftover: Vec<_> = fs::read_dir(&dir).expect("read test scratch dir").filter_map(Result::ok).collect();
        let _ = fs::remove_dir_all(&dir);
        assert!(leftover.is_empty(), "fsync probe leaked scratch files: {leftover:?}");
    }
}

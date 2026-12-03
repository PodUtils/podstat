// SPDX-License-Identifier: 0BSD
//! Filesystem mount collection (`statvfs`) and attached block device inventory (`/sys/block/*`).

use podstat_schema::hostinfo::BlockDeviceInfo;
use podstat_schema::telemetry::MountSample;
use std::collections::BTreeMap;
#[cfg(target_os = "linux")]
use std::ffi::CString;
#[cfg(target_os = "linux")]
use std::fs;
#[cfg(target_os = "linux")]
use std::path::Path;

/// Raw mount table entry from `/proc/self/mountinfo` or `/proc/mounts`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawMount {
    pub device: String,
    pub mountpoint: String,
    pub fs_type: String,
}

/// Unescape octal escapes (`\040`, `\011`, `\012`, `\134`) used in Linux mount files.
pub fn unescape_mount_path(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 3 < bytes.len() {
            let d1 = bytes[i + 1];
            let d2 = bytes[i + 2];
            let d3 = bytes[i + 3];
            if (b'0'..=b'7').contains(&d1) && (b'0'..=b'7').contains(&d2) && (b'0'..=b'7').contains(&d3) {
                let val = ((d1 - b'0') << 6) | ((d2 - b'0') << 3) | (d3 - b'0');
                out.push(val);
                i += 4;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Parse `/proc/self/mountinfo` rows.
pub fn parse_mountinfo(text: &str) -> Vec<RawMount> {
    let mut out = Vec::new();
    for line in text.lines() {
        let Some((left, right)) = line.split_once(" - ") else {
            continue;
        };
        let left_cols: Vec<&str> = left.split_whitespace().collect();
        let right_cols: Vec<&str> = right.split_whitespace().collect();
        if left_cols.len() < 5 || right_cols.len() < 2 {
            continue;
        }
        out.push(RawMount {
            mountpoint: unescape_mount_path(left_cols[4]),
            fs_type: right_cols[0].to_string(),
            device: unescape_mount_path(right_cols[1]),
        });
    }
    out
}

/// Parse `/proc/mounts` rows as a fallback when `mountinfo` is unavailable.
pub fn parse_proc_mounts(text: &str) -> Vec<RawMount> {
    let mut out = Vec::new();
    for line in text.lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 3 {
            continue;
        }
        out.push(RawMount {
            device: unescape_mount_path(cols[0]),
            mountpoint: unescape_mount_path(cols[1]),
            fs_type: cols[2].to_string(),
        });
    }
    out
}

/// Return true if a filesystem represents real or pool storage rather than a kernel pseudo-FS.
pub fn is_real_filesystem(fs_type: &str, mountpoint: &str) -> bool {
    const EXCLUDED_FS: &[&str] = &[
        "proc",
        "sysfs",
        "devtmpfs",
        "devpts",
        "cgroup",
        "cgroup2",
        "pstore",
        "securityfs",
        "debugfs",
        "tracefs",
        "configfs",
        "fusectl",
        "hugetlbfs",
        "mqueue",
        "autofs",
        "rpc_pipefs",
        "nsfs",
        "efivarfs",
        "bpf",
        "tmpfs",
        "ramfs",
        "squashfs",
        "binfmt_misc",
        "selinuxfs",
        "fuse.portal",
        "fuse.gvfsd-fuse",
        "fuse.lxcfs",
        "overlay",
        "overlayfs",
        "nfs",
        "nfs4",
        "cifs",
        "smb3",
        "sshfs",
        "fuse.sshfs",
    ];
    const EXCLUDED_PREFIXES: &[&str] = &[
        "/proc/",
        "/sys/",
        "/dev/",
        "/run/docker/",
        "/var/lib/docker/overlay2/",
        "/var/lib/containers/storage/overlay/",
    ];
    if EXCLUDED_FS.contains(&fs_type) {
        return false;
    }
    if matches!(mountpoint, "/proc" | "/sys" | "/dev") || EXCLUDED_PREFIXES.iter().any(|p| mountpoint.starts_with(p)) {
        return false;
    }
    true
}

/// Filter out pseudo/network/overlay mounts and deduplicate non-pool bind mounts by `(device, fs_type)`.
pub fn filter_and_dedup_mounts(raw: Vec<RawMount>) -> Vec<RawMount> {
    let mut by_mp: BTreeMap<String, RawMount> = BTreeMap::new();
    for m in raw {
        if is_real_filesystem(&m.fs_type, &m.mountpoint) {
            by_mp.insert(m.mountpoint.clone(), m);
        }
    }

    let mut pools: Vec<RawMount> = Vec::new();
    let mut by_dev_fs: BTreeMap<(String, String), RawMount> = BTreeMap::new();
    for m in by_mp.into_values() {
        if is_pool_mount(&m.fs_type, &m.mountpoint) {
            pools.push(m);
            continue;
        }
        let key = (m.device.clone(), m.fs_type.clone());
        match by_dev_fs.get(&key) {
            Some(existing) if existing.mountpoint.len() <= m.mountpoint.len() => {}
            _ => {
                by_dev_fs.insert(key, m);
            }
        }
    }

    let mut out: Vec<RawMount> = by_dev_fs.into_values().collect();
    out.extend(pools);
    out.sort_by(|a, b| a.mountpoint.cmp(&b.mountpoint));
    out
}

/// Detect btrfs, ZFS, Incus, LXD, or Docker storage pool mounts.
pub fn is_pool_mount(fs_type: &str, mountpoint: &str) -> bool {
    matches!(fs_type, "btrfs" | "zfs")
        || mountpoint.contains("/var/lib/incus/")
        || mountpoint.contains("/var/lib/lxd/")
        || mountpoint.contains("/var/lib/docker/")
        || mountpoint.contains("/var/lib/containers/")
}

/// Classify block device transport from device name and optional sysfs canonical path.
pub fn classify_transport(name: &str, sysfs_path: Option<&str>) -> &'static str {
    if name.starts_with("nvme") {
        return "nvme";
    }
    if name.starts_with("vd") {
        return "virtio";
    }
    if name.starts_with("mmcblk") {
        return "mmc";
    }
    if let Some(path) = sysfs_path {
        let lower = path.to_ascii_lowercase();
        if lower.contains("/usb") {
            return "usb";
        }
        if lower.contains("/nvme") {
            return "nvme";
        }
        if lower.contains("/virtio") {
            return "virtio";
        }
        if lower.contains("/ata") {
            return "sata";
        }
        if lower.contains("/mmc") {
            return "mmc";
        }
        if lower.contains("/scsi") || lower.contains("/target") {
            return "scsi";
        }
    }
    if name.starts_with("sd") {
        return "scsi";
    }
    "unknown"
}

#[cfg(target_os = "linux")]
#[allow(clippy::unnecessary_cast)]
fn statvfs_mount(mount: &RawMount) -> Option<MountSample> {
    let c_path = CString::new(mount.mountpoint.as_str()).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c_path` is a valid NUL-terminated path and `st` is valid writable memory.
    let rc = unsafe { libc::statvfs(c_path.as_ptr(), &raw mut st) };
    if rc != 0 {
        return None;
    }
    let frsize = {
        let f = st.f_frsize as u64;
        if f > 0 { f } else { st.f_bsize as u64 }
    };
    let total_bytes = (st.f_blocks as u64).saturating_mul(frsize);
    let bfree_bytes = (st.f_bfree as u64).saturating_mul(frsize);
    let avail_bytes = (st.f_bavail as u64).saturating_mul(frsize);
    let used_bytes = total_bytes.saturating_sub(bfree_bytes);
    let used_pct =
        if total_bytes > 0 { ((used_bytes as f64) * 100.0 / (total_bytes as f64)).clamp(0.0, 100.0) } else { 0.0 };
    Some(MountSample {
        mountpoint: mount.mountpoint.clone(),
        fs_type: mount.fs_type.clone(),
        device: mount.device.clone(),
        total_bytes,
        avail_bytes,
        used_pct,
        total_inodes: st.f_files as u64,
        avail_inodes: st.f_favail as u64,
        is_pool: is_pool_mount(&mount.fs_type, &mount.mountpoint),
    })
}

/// Collect mounted real and pool filesystems using `/proc/self/mountinfo` and `libc::statvfs`.
#[cfg(target_os = "linux")]
pub fn collect_mounts() -> Vec<MountSample> {
    let raw = if let Ok(text) = fs::read_to_string("/proc/self/mountinfo") {
        parse_mountinfo(&text)
    } else if let Ok(text) = fs::read_to_string("/proc/mounts") {
        parse_proc_mounts(&text)
    } else {
        return Vec::new();
    };
    filter_and_dedup_mounts(raw).iter().filter_map(statvfs_mount).collect()
}

#[cfg(not(target_os = "linux"))]
pub fn collect_mounts() -> Vec<MountSample> {
    Vec::new()
}

#[cfg(target_os = "linux")]
fn read_sys_u64(path: &Path) -> Option<u64> {
    fs::read_to_string(path).ok()?.trim().parse::<u64>().ok()
}

#[cfg(target_os = "linux")]
fn read_sys_string(path: &Path) -> Option<String> {
    let s = fs::read_to_string(path).ok()?.trim().to_string();
    if s.is_empty() { None } else { Some(s) }
}

#[cfg(target_os = "linux")]
fn find_mount_for_dev<'a>(name: &str, mounts: &'a [MountSample]) -> Option<&'a MountSample> {
    let dev_path = format!("/dev/{name}");
    mounts.iter().find(|m| {
        m.device == dev_path
            || fs::canonicalize(&m.device)
                .ok()
                .is_some_and(|p| p.file_name().is_some_and(|f| f.to_string_lossy() == name))
    })
}

/// Scan `/sys/block/*` and child partitions, including unmounted raw block devices.
#[cfg(target_os = "linux")]
pub fn collect_block_devices(mounts: &[MountSample]) -> Vec<BlockDeviceInfo> {
    let Ok(entries) = fs::read_dir("/sys/block") else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| !super::is_virtual_block_name(n))
        .collect();
    names.sort();

    let mut out = Vec::new();
    for name in names {
        let dir = Path::new("/sys/block").join(&name);
        let size_bytes = read_sys_u64(&dir.join("size")).unwrap_or(0).saturating_mul(512);
        let canon = fs::canonicalize(&dir).ok().map(|p| p.to_string_lossy().into_owned());
        let transport = classify_transport(&name, canon.as_deref()).to_string();
        let rotational = read_sys_u64(&dir.join("queue/rotational")) == Some(1);
        let trim_supported = read_sys_u64(&dir.join("queue/discard_max_bytes")).is_some_and(|v| v > 0);
        let model = read_sys_string(&dir.join("device/model"));
        let serial = read_sys_string(&dir.join("device/serial"));
        let mnt = find_mount_for_dev(&name, mounts);

        out.push(BlockDeviceInfo {
            name: name.clone(),
            size_bytes,
            transport: transport.clone(),
            rotational,
            trim_supported,
            model,
            serial,
            mounted: mnt.is_some(),
            mountpoint: mnt.map(|m| m.mountpoint.clone()),
            fs_type: mnt.map(|m| m.fs_type.clone()),
            free_bytes: mnt.map(|m| m.avail_bytes),
            is_partition: false,
        });

        let Ok(children) = fs::read_dir(&dir) else {
            continue;
        };
        let mut parts: Vec<String> = children
            .flatten()
            .filter(|e| e.path().join("partition").exists())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        parts.sort();
        for part in parts {
            let pdir = dir.join(&part);
            let p_size = read_sys_u64(&pdir.join("size")).unwrap_or(0).saturating_mul(512);
            let pmnt = find_mount_for_dev(&part, mounts);
            out.push(BlockDeviceInfo {
                name: part,
                size_bytes: p_size,
                transport: transport.clone(),
                rotational,
                trim_supported,
                model: None,
                serial: None,
                mounted: pmnt.is_some(),
                mountpoint: pmnt.map(|m| m.mountpoint.clone()),
                fs_type: pmnt.map(|m| m.fs_type.clone()),
                free_bytes: pmnt.map(|m| m.avail_bytes),
                is_partition: true,
            });
        }
    }
    out
}

#[cfg(not(target_os = "linux"))]
pub fn collect_block_devices(_mounts: &[MountSample]) -> Vec<BlockDeviceInfo> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mountinfo_parsing_and_filtering() {
        let fixture = "\
22 1 0:20 / /proc rw,nosuid - proc proc rw
28 1 259:2 / / rw,relatime shared:1 - ext4 /dev/nvme0n1p2 rw
35 28 0:30 / /var/lib/incus/storage-pools/default rw shared:2 - btrfs /dev/nvme1n1 rw
40 28 8:16 / /mnt/my\\040data rw - xfs /dev/sdb rw
41 28 0:25 / /run rw - tmpfs tmpfs rw
42 28 0:26 / /data/scratch rw - tmpfs tmpfs rw
43 28 0:27 / /proc/cpuinfo rw - fuse.lxcfs lxcfs rw
44 28 0:28 / /var/lib/docker/overlay2/abc/merged rw - overlay overlay rw
45 28 0:29 / /dev/.incus-mounts rw - ext4 /dev/vda1 rw
46 28 0:31 / /mnt/shared rw - nfs4 10.0.0.1:/export rw
";
        let mounts = parse_mountinfo(fixture);
        assert_eq!(mounts.len(), 10);
        assert_eq!(mounts[3].mountpoint, "/mnt/my data");
        assert!(!is_real_filesystem(&mounts[0].fs_type, &mounts[0].mountpoint));
        assert!(is_real_filesystem(&mounts[1].fs_type, &mounts[1].mountpoint));
        assert!(is_pool_mount(&mounts[2].fs_type, &mounts[2].mountpoint));
        assert!(!is_real_filesystem(&mounts[4].fs_type, &mounts[4].mountpoint));
        assert!(!is_real_filesystem(&mounts[5].fs_type, &mounts[5].mountpoint));
        assert!(!is_real_filesystem(&mounts[6].fs_type, &mounts[6].mountpoint));
        assert!(!is_real_filesystem(&mounts[7].fs_type, &mounts[7].mountpoint));
        assert!(!is_real_filesystem(&mounts[8].fs_type, &mounts[8].mountpoint));
        assert!(!is_real_filesystem(&mounts[9].fs_type, &mounts[9].mountpoint));
        assert!(!is_real_filesystem("nfs", "/mnt/nfs"));
        assert!(!is_real_filesystem("squashfs", "/snap/core/1"));
        assert!(!is_real_filesystem("ext4", "/run/docker/netns/default"));
        assert!(!is_real_filesystem("ext4", "/var/lib/containers/storage/overlay/abc"));
    }

    #[test]
    fn bind_mount_dedup_keeps_shortest_and_preserves_pools() {
        let raw = vec![
            RawMount {
                device: "/dev/nvme0n1p2".into(),
                mountpoint: "/var/backups/root-bind".into(),
                fs_type: "ext4".into(),
            },
            RawMount { device: "/dev/nvme0n1p2".into(), mountpoint: "/".into(), fs_type: "ext4".into() },
            RawMount {
                device: "/dev/nvme1n1".into(),
                mountpoint: "/var/lib/incus/storage-pools/default".into(),
                fs_type: "btrfs".into(),
            },
            RawMount {
                device: "/dev/nvme1n1".into(),
                mountpoint: "/var/lib/incus/storage-pools/fast".into(),
                fs_type: "btrfs".into(),
            },
            RawMount { device: "lxcfs".into(), mountpoint: "/proc/meminfo".into(), fs_type: "fuse.lxcfs".into() },
            RawMount { device: "tmpfs".into(), mountpoint: "/tmp".into(), fs_type: "tmpfs".into() },
        ];
        let deduped = filter_and_dedup_mounts(raw);
        let paths: Vec<&str> = deduped.iter().map(|m| m.mountpoint.as_str()).collect();
        assert_eq!(paths, vec!["/", "/var/lib/incus/storage-pools/default", "/var/lib/incus/storage-pools/fast"]);
    }

    #[test]
    fn transport_classification_covers_all_buses() {
        assert_eq!(classify_transport("nvme0n1", None), "nvme");
        assert_eq!(classify_transport("vda", None), "virtio");
        assert_eq!(classify_transport("mmcblk0", None), "mmc");
        assert_eq!(
            classify_transport("sda", Some("/sys/devices/pci0000:00/0000:00:1f.2/ata1/host0/target0:0:0/block/sda")),
            "sata"
        );
        assert_eq!(classify_transport("sdb", Some("/sys/devices/pci0000:00/0000:00:14.0/usb2/2-1/block/sdb")), "usb");
        assert_eq!(classify_transport("sdc", None), "scsi");
    }
}

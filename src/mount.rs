//! Filesystem mount operations for the initrd boot process.
//!
//! Provides functions to mount pseudo-filesystems (proc, sys, devtmpfs),
//! find block devices by label, mount ext4/erofs filesystems, set up loop devices,
//! and perform switch_root.

use std::ffi::{CStr, CString, OsStr};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom};
use std::os::fd::FromRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};

// Mirror boot diagnostics, not authentication input or distro child output.
macro_rules! eprintln {
    ($($arg:tt)*) => {
        $crate::boot_eprintln!($($arg)*)
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StateFeatures {
    pub encrypt: bool,
    pub verity: bool,
}

/// Inspect filesystem capabilities before mounting, without changing STATE.
/// These flags are distinct from an inode's fscrypt policy/fs-verity state.
pub fn read_state_features(device: &Path) -> io::Result<StateFeatures> {
    let mut file = File::open(device)?;
    let mut superblock = [0u8; 104];
    file.seek(SeekFrom::Start(1024))?;
    file.read_exact(&mut superblock)?;
    if superblock[56..58] != [0x53, 0xef] {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "STATE has no ext superblock",
        ));
    }
    let incompat = u32::from_le_bytes(superblock[96..100].try_into().unwrap());
    let ro_compat = u32::from_le_bytes(superblock[100..104].try_into().unwrap());
    Ok(StateFeatures {
        encrypt: incompat & 0x10000 != 0,
        verity: ro_compat & 0x8000 != 0,
    })
}

#[cfg(test)]
mod state_feature_tests {
    use super::*;

    #[test]
    fn feature_probe_is_read_only_and_does_not_confuse_missing_with_policy() {
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("STATE");
        for (encrypt, verity) in [(false, false), (true, false), (false, true), (true, true)] {
            let mut bytes = vec![0u8; 2048];
            bytes[1080..1082].copy_from_slice(&[0x53, 0xef]);
            bytes[1120..1124]
                .copy_from_slice(&(if encrypt { 0x10000u32 } else { 0 }).to_le_bytes());
            bytes[1124..1128].copy_from_slice(&(if verity { 0x8000u32 } else { 0 }).to_le_bytes());
            fs::write(&image, &bytes).unwrap();
            assert_eq!(
                read_state_features(&image).unwrap(),
                StateFeatures { encrypt, verity }
            );
            assert_eq!(fs::read(&image).unwrap(), bytes);
            assert!(!dir.path().join("c").exists());
        }
        fs::write(&image, vec![0; 2048]).unwrap();
        assert!(read_state_features(&image).is_err());
    }
}

/// Mount a pseudo-filesystem (proc, sysfs, devtmpfs).
///
/// # Arguments
/// * `fstype` - Filesystem type string (e.g., "proc", "sysfs", "devtmpfs")
/// * `target` - Mount point path
pub fn mount_pseudo_fs(fstype: &str, target: &str) -> io::Result<()> {
    // Create target directory if it doesn't exist
    fs::create_dir_all(target)?;

    let source =
        CString::new(fstype).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    let target_c =
        CString::new(target).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    let fstype_c =
        CString::new(fstype).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;

    let flags = if fstype == "devtmpfs" {
        libc::MS_NOSUID | libc::MS_NOEXEC
    } else {
        libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC
    };
    let ret = unsafe {
        libc::mount(
            source.as_ptr(),
            target_c.as_ptr(),
            fstype_c.as_ptr(),
            flags,
            std::ptr::null(),
        )
    };

    if ret != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Find a block device by partition label or ext4 filesystem label.
///
/// Direct `/dev/...` paths are returned as-is. Otherwise this first checks
/// `/dev/disk/by-label/<label>`, then scans `/sys/class/block/` for ext4
/// filesystem labels and partition names.
///
/// If the label starts with "USB", retries up to 10 times (1s sleep).
pub fn find_partition_by_label(label: &str) -> io::Result<PathBuf> {
    if label.starts_with("/dev/") {
        return Ok(PathBuf::from(label));
    }

    let max_attempts = if label.starts_with("USB") { 10 } else { 1 };

    for attempt in 1..=max_attempts {
        if let Some(dev) = device_by_filesystem_label(label) {
            return Ok(dev);
        }

        if let Some(dev) = scan_sysfs_for_label(label) {
            return Ok(dev);
        }

        if attempt < max_attempts {
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
    }

    Err(io::Error::new(
        io::ErrorKind::NotFound,
        format!("block device with label '{}' not found", label),
    ))
}

/// Find a block device by a filesystem label path when userspace created one.
fn device_by_filesystem_label(label: &str) -> Option<PathBuf> {
    let label_path = Path::new("/dev/disk/by-label").join(label);
    if label_path.exists() {
        match fs::canonicalize(&label_path) {
            Ok(path) => return Some(path),
            Err(_) => return Some(label_path),
        }
    }
    None
}

/// Scan sysfs block devices for an ext4 filesystem label or partition label.
/// Returns `Some(PathBuf)` with the `/dev/<name>` path on match, `None` otherwise.
fn scan_sysfs_for_label(label: &str) -> Option<PathBuf> {
    let block_dir = Path::new("/sys/class/block");
    if !block_dir.exists() {
        return None;
    }

    let entries = fs::read_dir(block_dir).ok()?;
    for entry in entries.flatten() {
        let dev_name = entry.file_name();
        let dev_name_str = dev_name.to_string_lossy().to_string();
        let dev_path = PathBuf::from(format!("/dev/{}", dev_name_str));

        match read_ext4_label(&dev_path) {
            Ok(Some(fs_label)) if fs_label == label => return Some(dev_path),
            _ => {}
        }

        let uevent_path = entry.path().join("uevent");
        if let Ok(uevent) = fs::read_to_string(&uevent_path) {
            for line in uevent.lines() {
                if let Some(val) = line.strip_prefix("PARTNAME=") {
                    if val == label {
                        return Some(dev_path);
                    }
                }
            }
        }
    }

    None
}

fn read_uevent_value(path: &Path, key: &str) -> io::Result<Option<String>> {
    let uevent = fs::read_to_string(path)?;
    let prefix = format!("{}=", key);
    Ok(uevent
        .lines()
        .find_map(|line| line.strip_prefix(&prefix).map(str::to_owned)))
}

/// Read an ext2/3/4 filesystem volume name directly from the superblock.
fn read_ext4_label(device: &Path) -> io::Result<Option<String>> {
    let mut file = File::open(device)?;
    let mut superblock = [0u8; 136];
    file.seek(SeekFrom::Start(1024))?;
    file.read_exact(&mut superblock)?;

    if superblock[56] != 0x53 || superblock[57] != 0xef {
        return Ok(None);
    }

    let raw_label = &superblock[120..136];
    let end = raw_label
        .iter()
        .position(|&b| b == 0)
        .unwrap_or(raw_label.len());
    let label = String::from_utf8_lossy(&raw_label[..end])
        .trim()
        .to_string();
    if label.is_empty() {
        Ok(None)
    } else {
        Ok(Some(label))
    }
}

/// Get the parent disk name from a partition device name.
/// e.g., "sda1" -> "sda", "nvme0n1p101" -> "nvme0n1"
pub fn partition_parent_disk(partition_name: &str) -> Option<String> {
    let stripped = partition_name.trim_end_matches(|c: char| c.is_ascii_digit());
    let stripped = if stripped.ends_with('p')
        && stripped[..stripped.len() - 1].ends_with(|c: char| c.is_ascii_digit())
    {
        &stripped[..stripped.len() - 1]
    } else {
        stripped
    };
    if stripped.is_empty() {
        None
    } else {
        Some(stripped.to_string())
    }
}

/// Resolve a partition device path to its parent disk device path.
/// Uses sysfs (`/sys/class/block/` and `/sys/block/`) to find the parent disk.
pub fn resolve_parent_disk(partition_path: &Path) -> io::Result<Option<PathBuf>> {
    resolve_parent_disk_in(Path::new("/sys"), partition_path)
}

fn resolve_parent_disk_in(sys_root: &Path, partition_path: &Path) -> io::Result<Option<PathBuf>> {
    // Try to find the sysfs entry for this device
    let dev_name = partition_path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "cannot extract device name"))?;

    let sys_class_block = sys_root.join("class/block");
    let sys_block = sys_root.join("block");
    if !sys_block.exists() && !sys_class_block.exists() {
        return Ok(None);
    }

    // /sys/class/block entries are symlinks. Their resolved parent is the disk
    // for ordinary partitions such as sda1, nvme0n1p101, and mmcblk0p1.
    let part_sys = sys_class_block.join(dev_name);
    if part_sys.exists() && part_sys.join("partition").exists() {
        if let Ok(canonical) = fs::canonicalize(&part_sys) {
            if let Some(disk_name) = canonical
                .parent()
                .and_then(Path::file_name)
                .and_then(|name| name.to_str())
            {
                return Ok(Some(PathBuf::from(format!("/dev/{}", disk_name))));
            }
        }
    }

    // Search all block devices for one that contains this partition
    if sys_block.exists() {
        for entry in fs::read_dir(&sys_block)? {
            let entry = entry?;
            let disk_name = entry.file_name().to_string_lossy().to_string();
            let disk_sys = entry.path();

            // Check if this disk has the partition
            let part_path = disk_sys.join(dev_name);
            if part_path.exists() && part_path.join("partition").exists() {
                return Ok(Some(PathBuf::from(format!("/dev/{}", disk_name))));
            }
        }
    }

    // Fallback: use name-based heuristic
    if let Some(disk_name) = partition_parent_disk(dev_name) {
        let disk_dev = PathBuf::from(format!("/dev/{}", disk_name));
        if disk_dev.exists() {
            return Ok(Some(disk_dev));
        }
    }

    Ok(None)
}

fn trailing_partition_number(name: &str) -> u32 {
    let digits_start = name
        .bytes()
        .rposition(|b| !b.is_ascii_digit())
        .map_or(0, |idx| idx + 1);
    name[digits_start..].parse().unwrap_or(0)
}

fn sort_partitions_with_numbers<F>(partitions: &mut [PathBuf], mut read_num: F)
where
    F: FnMut(&Path) -> Option<u32>,
{
    partitions.sort_by_cached_key(|path| {
        let num = read_num(path).unwrap_or_else(|| {
            path.file_name()
                .and_then(|n| n.to_str())
                .map_or(0, trailing_partition_number)
        });
        (num, path.clone())
    });
}

/// List all partitions of a given disk as /dev/ paths.
pub fn list_disk_partitions(disk_path: &Path) -> io::Result<Vec<PathBuf>> {
    let disk_name = disk_path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "cannot extract disk name"))?;

    let mut partitions = Vec::new();
    let disk_sys = format!("/sys/block/{}", disk_name);

    if let Ok(entries) = fs::read_dir(&disk_sys) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            // A partition entry under /sys/block/<disk>/ has a "partition" file
            if entry.path().join("partition").exists() {
                partitions.push(PathBuf::from(format!("/dev/{}", name)));
            }
        }
    }

    sort_partitions_with_numbers(&mut partitions, |path| {
        let name = path.file_name()?.to_str()?;
        fs::read_to_string(Path::new(&disk_sys).join(name).join("partition"))
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
    });

    Ok(partitions)
}

/// Check if a block device has an ext4 filesystem by reading the superblock magic.
pub fn is_ext4(device: &Path) -> io::Result<bool> {
    let mut file = File::open(device)?;
    let mut magic = [0u8; 2];
    file.seek(SeekFrom::Start(1024 + 56))?;
    file.read_exact(&mut magic)?;
    Ok(magic == [0x53, 0xef])
}

/// Find a partition on a specific disk by label.
/// Scans only the partitions of the given disk.
pub fn find_partition_on_disk_by_label(
    disk_path: &Path,
    label: &str,
) -> io::Result<Option<PathBuf>> {
    let partitions = list_disk_partitions(disk_path)?;

    for part in &partitions {
        // Check ext4 superblock label
        if let Ok(Some(fs_label)) = read_ext4_label(part) {
            if fs_label == label {
                return Ok(Some(part.clone()));
            }
        }

        // Check partition name/label via uevent
        let part_name = part.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let uevent_path = format!(
            "/sys/block/{}/{}",
            disk_path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default(),
            part_name
        );
        let uevent_file = format!("{}/uevent", uevent_path);
        if let Ok(uevent) = fs::read_to_string(&uevent_file) {
            for line in uevent.lines() {
                if let Some(val) = line.strip_prefix("PARTNAME=") {
                    if val == label {
                        return Ok(Some(part.clone()));
                    }
                }
            }
        }

        // Also check /dev/disk/by-label symlink
        let label_path = Path::new("/dev/disk/by-label").join(label);
        if label_path.exists() {
            if let Ok(canonical) = fs::canonicalize(&label_path) {
                if canonical.ends_with(part) {
                    return Ok(Some(part.clone()));
                }
            }
        }
    }

    Ok(None)
}

/// Find partition N on a disk (by partition number).
pub fn find_partition_by_number(
    disk_path: &Path,
    partition_number: u32,
) -> io::Result<Option<PathBuf>> {
    let partitions = list_disk_partitions(disk_path)?;

    for part in &partitions {
        let part_name = part.file_name().and_then(|n| n.to_str()).unwrap_or("");

        let disk_name = disk_path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        let part_num_path = Path::new("/sys/block")
            .join(disk_name)
            .join(part_name)
            .join("partition");
        if let Ok(num_str) = fs::read_to_string(part_num_path) {
            if let Ok(num) = num_str.trim().parse::<u32>() {
                if num == partition_number {
                    return Ok(Some(part.clone()));
                }
            }
        }
    }

    Ok(None)
}

/// Find the boot disk by matching EFI boot device info against sysfs.
/// Returns (disk_path, partition_path) if found.
pub fn find_boot_disk(
    partition_guid: Option<&[u8; 16]>,
    partition_number: Option<u32>,
) -> io::Result<Option<(PathBuf, PathBuf)>> {
    let block_dir = Path::new("/sys/class/block");
    if !block_dir.exists() {
        return Ok(None);
    }

    let partition_guid = partition_guid.map(|g| {
        format!(
            "{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
            g[3], g[2], g[1], g[0], g[5], g[4], g[7], g[6], g[8], g[9], g[10], g[11], g[12], g[13], g[14], g[15]
        )
    });

    let mut number_matches = Vec::new();

    for entry in fs::read_dir(block_dir)? {
        let entry = entry?;
        let dev_name = entry.file_name().to_string_lossy().to_string();
        let dev_path = PathBuf::from(format!("/dev/{}", dev_name));
        let part_num_path = entry.path().join("partition");
        if !part_num_path.exists() {
            continue;
        }

        let actual_number = fs::read_to_string(part_num_path)
            .ok()
            .and_then(|value| value.trim().parse::<u32>().ok());
        if partition_number.is_some() && actual_number != partition_number {
            continue;
        }
        let Some(disk_path) = resolve_parent_disk(&dev_path)? else {
            continue;
        };

        if let Some(ref expected_guid) = partition_guid {
            let actual_guid = read_uevent_value(&entry.path().join("uevent"), "PARTUUID")?
                .map(|value| value.replace('-', "").to_lowercase());
            if actual_guid.as_ref() == Some(expected_guid) {
                eprintln!(
                    "initos: found boot disk {} partition {} by GPT partition GUID",
                    disk_path.display(),
                    dev_name
                );
                return Ok(Some((disk_path, dev_path)));
            }
        } else if partition_number.is_some() {
            number_matches.push((disk_path, dev_path));
        }
    }

    if number_matches.len() == 1 {
        Ok(number_matches.pop())
    } else {
        if number_matches.len() > 1 {
            eprintln!(
                "initos: partition number {:?} is ambiguous across {} disks",
                partition_number,
                number_matches.len()
            );
        }
        Ok(None)
    }
}

fn mount_filesystem_inner(
    device: &str,
    target: &str,
    fs_type: &str,
    flags: libc::c_ulong,
    options: Option<&str>,
) -> io::Result<()> {
    fs::create_dir_all(target)?;

    let source =
        CString::new(device).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    let target_c =
        CString::new(target).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    let fstype =
        CString::new(fs_type).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    let data = options
        .map(|opts| CString::new(opts).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e)))
        .transpose()?;

    let data_ptr = data.as_ref().map_or(std::ptr::null(), |c| c.as_ptr().cast());

    let ret = unsafe {
        libc::mount(
            source.as_ptr(),
            target_c.as_ptr(),
            fstype.as_ptr(),
            flags,
            data_ptr,
        )
    };

    if ret != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Mount a filesystem.
///
/// # Arguments
/// * `device` - Block device path (e.g., "/dev/sda1")
/// * `target` - Mount point path
/// * `fs_type` - Filesystem type (e.g., "ext4", "erofs")
pub fn mount_filesystem(
    device: &str,
    target: &str,
    fs_type: &str,
    readonly: bool,
) -> io::Result<()> {
    let flags = if readonly { libc::MS_RDONLY } else { 0 };
    mount_filesystem_inner(device, target, fs_type, flags, None)
}

/// Mount a filesystem with an explicit comma-separated option string.
pub fn mount_filesystem_with_options(
    device: &str,
    target: &str,
    fs_type: &str,
    readonly: bool,
    options: &str,
) -> io::Result<()> {
    let flags = if readonly { libc::MS_RDONLY } else { 0 };
    mount_filesystem_inner(device, target, fs_type, flags, Some(options))
}

/// Mount a filesystem with explicit kernel mount flags and optional option string.
pub fn mount_filesystem_with_flags(
    device: &str,
    target: &str,
    fs_type: &str,
    flags: libc::c_ulong,
    options: Option<&str>,
) -> io::Result<()> {
    mount_filesystem_inner(device, target, fs_type, flags, options)
}

/// Best-effort unmount, falling back to `MNT_DETACH` on `EBUSY`.
pub fn umount_best_effort(target: &str) {
    let Ok(target_c) = CString::new(target) else {
        return;
    };
    if unsafe { libc::umount2(target_c.as_ptr(), 0) } != 0
        && io::Error::last_os_error().raw_os_error() == Some(libc::EBUSY)
    {
        unsafe { libc::umount2(target_c.as_ptr(), libc::MNT_DETACH) };
    }
}

/// Bind mount an existing mounted path at another path.
pub fn bind_mount(source: &str, target: &str) -> io::Result<()> {
    fs::create_dir_all(target)?;

    let source_c =
        CString::new(source).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    let target_c =
        CString::new(target).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;

    let ret = unsafe {
        libc::mount(
            source_c.as_ptr(),
            target_c.as_ptr(),
            std::ptr::null(),
            libc::MS_BIND,
            std::ptr::null(),
        )
    };

    if ret != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

const LOOP_SET_FD: libc::c_ulong = 0x4C00;
const LOOP_CLR_FD: libc::c_ulong = 0x4C01;
const LOOP_SET_STATUS64: libc::c_ulong = 0x4C04;
const LOOP_GET_STATUS64: libc::c_ulong = 0x4C05;
const LO_FLAGS_AUTOCLEAR: u32 = 4;

#[repr(C)]
struct LoopInfo64 {
    lo_device: u64,
    lo_inode: u64,
    lo_rdevice: u64,
    lo_offset: u64,
    lo_sizelimit: u64,
    lo_number: u32,
    lo_encrypt_type: u32,
    lo_encrypt_key_size: u32,
    lo_flags: u32,
    lo_file_name: [u8; 64],
    lo_crypt_name: [u8; 64],
    lo_encrypt_key: [u8; 32],
    lo_init: [u64; 2],
}

impl LoopInfo64 {
    fn zeroed() -> Self {
        Self {
            lo_device: 0,
            lo_inode: 0,
            lo_rdevice: 0,
            lo_offset: 0,
            lo_sizelimit: 0,
            lo_number: 0,
            lo_encrypt_type: 0,
            lo_encrypt_key_size: 0,
            lo_flags: 0,
            lo_file_name: [0; 64],
            lo_crypt_name: [0; 64],
            lo_encrypt_key: [0; 32],
            lo_init: [0; 2],
        }
    }
}

/// Set up a loop device for an already-opened image file descriptor and mount it as erofs.
///
/// Using the caller's verified `File` avoids reopening the image path after signature
/// verification (closes path-swap TOCTOU) and retries `LOOP_SET_FD` on concurrent `EBUSY`.
pub fn mount_loop_file(img_file: &File, target: &str) -> io::Result<()> {
    fs::create_dir_all(target)?;

    const LOOP_CTL_GET_FREE: libc::c_ulong = 0x4C82;
    let ctrl_path = CString::new("/dev/loop-control").unwrap();
    let img_fd = img_file.as_raw_fd();

    let (loop_dev, loop_fd) = (|| -> io::Result<(String, libc::c_int)> {
        for _attempt in 0..8 {
            let ctrl_fd = unsafe { libc::open(ctrl_path.as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
            if ctrl_fd < 0 {
                return Err(io::Error::last_os_error());
            }
            let free_idx = unsafe { libc::ioctl(ctrl_fd, LOOP_CTL_GET_FREE as _) };
            unsafe { libc::close(ctrl_fd) };
            if free_idx < 0 {
                return Err(io::Error::last_os_error());
            }

            let loop_dev = format!("/dev/loop{}", free_idx);
            let loop_dev_c = CString::new(loop_dev.as_str())
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
            let loop_fd = unsafe { libc::open(loop_dev_c.as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
            if loop_fd < 0 {
                return Err(io::Error::last_os_error());
            }

            let ret = unsafe { libc::ioctl(loop_fd, LOOP_SET_FD as _, img_fd) };
            if ret == 0 {
                return Ok((loop_dev, loop_fd));
            }
            let err = io::Error::last_os_error();
            unsafe { libc::close(loop_fd) };
            if err.raw_os_error() == Some(libc::EBUSY) {
                continue;
            }
            return Err(err);
        }
        Err(io::Error::from_raw_os_error(libc::EBUSY))
    })()?;

    let mut info = LoopInfo64::zeroed();
    if unsafe { libc::ioctl(loop_fd, LOOP_GET_STATUS64 as _, &mut info as *mut LoopInfo64) } == 0 {
        info.lo_flags |= LO_FLAGS_AUTOCLEAR;
        let _ = unsafe {
            libc::ioctl(loop_fd, LOOP_SET_STATUS64 as _, &info as *const LoopInfo64)
        };
    }

    // Keep loop_fd open across mount so LO_FLAGS_AUTOCLEAR does not detach the
    // backing file before erofs takes a kernel reference.
    let res = mount_filesystem(&loop_dev, target, "erofs", true);
    if res.is_err() {
        unsafe { libc::ioctl(loop_fd, LOOP_CLR_FD as _, 0) };
    }
    unsafe { libc::close(loop_fd) };
    res
}

/// Set up a loop device for the given image path and mount it as erofs.
pub fn mount_loop(image_path: &str, target: &str) -> io::Result<()> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC)
        .open(image_path)?;
    mount_loop_file(&file, target)
}

fn open_dir_readonly(path: &CStr) -> io::Result<File> {
    let fd = unsafe {
        libc::open(
            path.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn is_ramfs_or_tmpfs(dir: &File) -> Option<libc::dev_t> {
    let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
    if unsafe { libc::fstat(dir.as_raw_fd(), st.as_mut_ptr()) } != 0 {
        return None;
    }
    let st = unsafe { st.assume_init() };
    let mut sfs = std::mem::MaybeUninit::<libc::statfs>::uninit();
    if unsafe { libc::fstatfs(dir.as_raw_fd(), sfs.as_mut_ptr()) } != 0 {
        return None;
    }
    const RAMFS_MAGIC: u64 = 0x8584_58f6;
    let sfs = unsafe { sfs.assume_init() };
    let ftype = sfs.f_type as u64;
    if ftype == RAMFS_MAGIC || ftype == (libc::TMPFS_MAGIC as u64) {
        Some(st.st_dev)
    } else {
        None
    }
}

/// Remove entries inside the initramfs root directory strictly staying on
/// `root_dev` so active mountpoints (`/sysroot`, `/proc`, `/sys`, `/dev`, `/z`)
/// and child mounts are never crossed or modified.
fn clean_dir_same_dev(dir: &File, root_dev: libc::dev_t) {
    let dup_fd = unsafe { libc::fcntl(dir.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
    if dup_fd < 0 {
        return;
    }
    let d = unsafe { libc::fdopendir(dup_fd) };
    if d.is_null() {
        unsafe { libc::close(dup_fd) };
        return;
    }
    let mut entries = Vec::new();
    loop {
        let dent = unsafe { libc::readdir(d) };
        if dent.is_null() {
            break;
        }
        let name = unsafe { CStr::from_ptr((*dent).d_name.as_ptr()) };
        let bytes = name.to_bytes();
        if bytes == b"." || bytes == b".." {
            continue;
        }
        entries.push(name.to_owned());
    }
    unsafe { libc::closedir(d) };

    for name in entries {
        let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
        if unsafe {
            libc::fstatat(
                dir.as_raw_fd(),
                name.as_ptr(),
                st.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        } != 0
        {
            continue;
        }
        let st = unsafe { st.assume_init() };
        if st.st_dev != root_dev {
            continue;
        }
        if (st.st_mode & libc::S_IFMT) == libc::S_IFDIR {
            let sub_fd = unsafe {
                libc::openat(
                    dir.as_raw_fd(),
                    name.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                )
            };
            if sub_fd >= 0 {
                let sub = unsafe { File::from_raw_fd(sub_fd) };
                clean_dir_same_dev(&sub, root_dev);
            }
            unsafe { libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), libc::AT_REMOVEDIR) };
        } else {
            unsafe { libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), 0) };
        }
    }
}

/// Switch root to the new filesystem and exec init with additional arguments.
pub fn switch_root_with_args(new_root: &str, init_path: &str, args: &[&str]) -> io::Result<()> {
    let new_root_c =
        CString::new(new_root).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    let init_c =
        CString::new(init_path).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    let arg_cstrings = args
        .iter()
        .map(|arg| CString::new(*arg).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e)))
        .collect::<io::Result<Vec<_>>>()?;
    let env_cstrings = current_environment()?;
    let dot = CString::new(".").unwrap();
    let slash = CString::new("/").unwrap();
    let old_root = open_dir_readonly(&slash).ok();
    let old_ramfs_dev = old_root.as_ref().and_then(is_ramfs_or_tmpfs);

    if unsafe { libc::chdir(new_root_c.as_ptr()) } != 0 {
        let err = io::Error::last_os_error();
        eprintln!("initos: chdir failed: {}", err);
        return Err(err);
    }

    let cleanup_old = match (old_root, old_ramfs_dev) {
        (Some(old_root), Some(old_dev)) => {
            let mut new_st = std::mem::MaybeUninit::<libc::stat>::uninit();
            if unsafe { libc::stat(dot.as_ptr(), new_st.as_mut_ptr()) } == 0 {
                let new_st = unsafe { new_st.assume_init() };
                if new_st.st_dev != old_dev {
                    Some((old_root, old_dev))
                } else {
                    None
                }
            } else {
                None
            }
        }
        _ => None,
    };

    let fstype_null: *const libc::c_char = std::ptr::null();
    if unsafe {
        libc::mount(
            dot.as_ptr(),
            slash.as_ptr(),
            fstype_null,
            libc::MS_MOVE,
            std::ptr::null(),
        )
    } != 0
    {
        let err = io::Error::last_os_error();
        eprintln!("initos: mount --move failed: {}", err);
        return Err(err);
    }

    // Free old initramfs contents only after MS_MOVE succeeds so failed
    // handoffs keep initrd emergency binaries intact.
    if let Some((old_root, old_dev)) = cleanup_old {
        clean_dir_same_dev(&old_root, old_dev);
    }

    if unsafe { libc::chroot(dot.as_ptr()) } != 0 {
        let err = io::Error::last_os_error();
        eprintln!("initos: chroot failed: {}", err);
        return Err(err);
    }

    if unsafe { libc::chdir(slash.as_ptr()) } != 0 {
        let err = io::Error::last_os_error();
        eprintln!("initos: post-chroot chdir / failed: {}", err);
        return Err(err);
    }

    let mut argv = Vec::with_capacity(args.len() + 2);
    argv.push(init_c.as_ptr());
    argv.extend(arg_cstrings.iter().map(|arg| arg.as_ptr()));
    argv.push(std::ptr::null());

    let mut envp = Vec::with_capacity(env_cstrings.len() + 1);
    envp.extend(env_cstrings.iter().map(|entry| entry.as_ptr()));
    envp.push(std::ptr::null());

    unsafe { libc::execve(init_c.as_ptr(), argv.as_ptr(), envp.as_ptr()) };

    let err = io::Error::last_os_error();
    eprintln!("initos: execve failed: {}", err);
    Err(err)
}

fn should_forward_env(key: &OsStr) -> bool {
    const STRIPPED_ENV: &[&[u8]] = &[
        b"KEY",
        b"FSCRYPT_KEY",
        b"INITOS_SECRET",
        b"ID",
        b"KEY_FILE",
        b"INITOS_PUB_KEY",
        b"ENV",
        b"LD_PRELOAD",
        b"LD_LIBRARY_PATH",
        b"INITOS_TEST_PROVISION",
        b"INITOS_TEST_PROVISION_VERITY",
        b"INITOS_TEST_PASSWORD_BUDGET_SECS",
        b"INITOS_EFI_PATH",
        b"INITOS_STATELESS",
        b"INITOS_INIT",
    ];
    let bytes = key.as_bytes();
    !STRIPPED_ENV.contains(&bytes)
}

fn current_environment() -> io::Result<Vec<CString>> {
    std::env::vars_os()
        .filter(|(key, _)| should_forward_env(key))
        .map(|(key, value)| {
            let mut entry = Vec::new();
            entry.extend_from_slice(key.as_os_str().as_bytes());
            entry.push(b'=');
            entry.extend_from_slice(value.as_os_str().as_bytes());
            CString::new(entry).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn partition_parent_names_cover_common_linux_devices() {
        assert_eq!(partition_parent_disk("sda1").as_deref(), Some("sda"));
        assert_eq!(
            partition_parent_disk("nvme0n1p101").as_deref(),
            Some("nvme0n1")
        );
        assert_eq!(
            partition_parent_disk("mmcblk0p102").as_deref(),
            Some("mmcblk0")
        );
    }

    #[test]
    fn ext4_detection_does_not_require_a_label() {
        let mut image = tempfile::NamedTempFile::new().unwrap();
        image.as_file_mut().set_len(2048).unwrap();
        image.seek(SeekFrom::Start(1024 + 56)).unwrap();
        image.write_all(&[0x53, 0xef]).unwrap();
        image.flush().unwrap();

        assert!(is_ext4(image.path()).unwrap());
    }

    #[test]
    fn reads_partuuid_from_partition_uevent() {
        let mut uevent = tempfile::NamedTempFile::new().unwrap();
        writeln!(
            uevent,
            "MAJOR=259\nPARTUUID=533f3dd0-2bc1-0545-b816-0d636099dad7"
        )
        .unwrap();
        assert_eq!(
            read_uevent_value(uevent.path(), "PARTUUID")
                .unwrap()
                .as_deref(),
            Some("533f3dd0-2bc1-0545-b816-0d636099dad7")
        );
    }

    #[test]
    fn partition_numeric_sort_handles_nvme_bus_numbers() {
        let mut parts = vec![
            PathBuf::from("/dev/nvme0n1p101"),
            PathBuf::from("/dev/nvme0n1p10"),
            PathBuf::from("/dev/nvme10n1p1"),
            PathBuf::from("/dev/nvme0n1p2"),
            PathBuf::from("/dev/nvme0n1p1"),
        ];
        sort_partitions_with_numbers(&mut parts, |_| None);
        assert_eq!(
            parts,
            vec![
                PathBuf::from("/dev/nvme0n1p1"),
                PathBuf::from("/dev/nvme10n1p1"),
                PathBuf::from("/dev/nvme0n1p2"),
                PathBuf::from("/dev/nvme0n1p10"),
                PathBuf::from("/dev/nvme0n1p101"),
            ]
        );

        // When sysfs partition numbers are available, they override name parsing.
        let mut custom = vec![PathBuf::from("/dev/foo9"), PathBuf::from("/dev/foo2")];
        sort_partitions_with_numbers(&mut custom, |path| match path.to_str()? {
            "/dev/foo9" => Some(1),
            "/dev/foo2" => Some(2),
            _ => None,
        });
        assert_eq!(
            custom,
            vec![PathBuf::from("/dev/foo9"), PathBuf::from("/dev/foo2")]
        );
    }

    #[test]
    fn loop_info64_matches_linux_uapi_layout() {
        assert_eq!(std::mem::size_of::<LoopInfo64>(), 232);
        assert_eq!(std::mem::offset_of!(LoopInfo64, lo_flags), 52);
    }

    #[test]
    fn clean_dir_same_dev_removes_nested_entries_and_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("keep"), b"keep").unwrap();

        fs::create_dir_all(dir.path().join("a/b")).unwrap();
        fs::write(dir.path().join("a/file1"), b"one").unwrap();
        fs::write(dir.path().join("a/b/file2"), b"two").unwrap();
        std::os::unix::fs::symlink(outside.path(), dir.path().join("a/link_dir")).unwrap();

        let dir_fd = File::open(dir.path()).unwrap();
        let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
        assert_eq!(unsafe { libc::fstat(dir_fd.as_raw_fd(), st.as_mut_ptr()) }, 0);
        let dev = unsafe { st.assume_init() }.st_dev;

        clean_dir_same_dev(&dir_fd, dev);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
        assert!(outside.path().join("keep").is_file());
    }

    #[test]
    fn switch_root_env_filter_strips_secrets_and_initrd_vars() {
        for stripped in [
            "KEY",
            "FSCRYPT_KEY",
            "INITOS_SECRET",
            "ID",
            "KEY_FILE",
            "INITOS_PUB_KEY",
            "ENV",
            "LD_PRELOAD",
            "LD_LIBRARY_PATH",
            "INITOS_TEST_PROVISION",
            "INITOS_TEST_PROVISION_VERITY",
            "INITOS_TEST_PASSWORD_BUDGET_SECS",
            "INITOS_EFI_PATH",
            "INITOS_STATELESS",
            "INITOS_INIT",
        ] {
            assert!(!should_forward_env(OsStr::new(stripped)), "{stripped}");
        }
        for preserved in [
            "PATH",
            "HOME",
            "TERM",
            "SYSTEMD_MASK",
            "MESH_INIT_FALLBACK_DIR",
            "INITOS_BOOT_DISK",
            "INITOS_BOOT_PARTITION",
            "INITOS_NIXOS_SYSTEM",
            "INITOS_NIXOS_DEBUG",
            "INITOS_MESH",
            "INITOS_LOCKED_RESCUE",
            "INITOS_ROOT",
            "INITOS_IMG",
            "INITOS_DATA",
            "INITOS_TEST_MODE",
        ] {
            assert!(should_forward_env(OsStr::new(preserved)), "{preserved}");
        }
    }

    #[test]
    fn resolve_parent_disk_uses_sys_class_block_symlink_fast_path() {
        let sys = tempfile::tempdir().unwrap();
        let disk_sys = sys.path().join("devices/pci0/nvme0n1");
        let part_sys = disk_sys.join("nvme0n1p101");
        fs::create_dir_all(&part_sys).unwrap();
        fs::write(part_sys.join("partition"), "101\n").unwrap();
        // Empty /sys/block forces the /sys/class/block symlink fast-path.
        fs::create_dir_all(sys.path().join("block")).unwrap();
        fs::create_dir_all(sys.path().join("class/block")).unwrap();
        std::os::unix::fs::symlink(
            &part_sys,
            sys.path().join("class/block/nvme0n1p101"),
        )
        .unwrap();

        assert_eq!(
            resolve_parent_disk_in(sys.path(), Path::new("/dev/nvme0n1p101")).unwrap(),
            Some(PathBuf::from("/dev/nvme0n1"))
        );
    }
}

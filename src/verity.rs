//! fs-verity digest measurement via FS_IOC_MEASURE_VERITY ioctl.
//!
//! Provides a function to retrieve the kernel-computed fs-verity Merkle tree
//! digest for a file that has fs-verity enabled.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};

// Use c_ulong to prevent sign extension on 64-bit systems.
// FS_IOC_MEASURE_VERITY is _IOWR('f', 134, struct fsverity_digest)
// 0xC0046686
const FS_IOC_MEASURE_VERITY: libc::c_ulong = 0xC004_6686;

// FS_IOC_ENABLE_VERITY is _IOW('f', 133, struct fsverity_enable_arg)
// 0x40806685
const FS_IOC_ENABLE_VERITY: libc::c_ulong = 0x4080_6685;

/// Matches the kernel's `struct fsverity_digest` from `linux/fsverity.h`.
#[repr(C)]
struct FsVerityDigest {
    digest_algorithm: u16,
    digest_size: u16,
    digest: [u8; 64],
}

#[repr(C)]
struct FsVerityEnableArg {
    version: u32,
    hash_algorithm: u32,
    block_size: u32,
    salt_size: u32,
    salt_ptr: u64,
    sig_size: u32,
    __reserved1: u32,
    sig_ptr: u64,
    __reserved2: [u64; 11],
}

/// Hash algorithm identifier from the kernel.
pub const FS_VERITY_HASH_ALG_SHA256: u16 = 1;

pub fn measure_verity<P: AsRef<Path>>(path: P) -> io::Result<(u16, Vec<u8>)> {
    let file = File::open(path.as_ref())?;
    measure_verity_fd(&file)
}

pub fn measure_verity_fd(file: &File) -> io::Result<(u16, Vec<u8>)> {
    let fd = file.as_raw_fd();
    let mut digest = FsVerityDigest {
        digest_algorithm: 0,
        digest_size: 64,
        digest: [0u8; 64],
    };

    let ret = unsafe { libc::ioctl(fd, FS_IOC_MEASURE_VERITY as _, &mut digest as *mut _) };
    if ret != 0 {
        return Err(io::Error::last_os_error());
    }

    let size = digest.digest_size as usize;
    if size > digest.digest.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid fs-verity digest size {size}"),
        ));
    }
    Ok((digest.digest_algorithm, digest.digest[..size].to_vec()))
}

/// Enable fs-verity on an open file descriptor.
/// The file must be opened read-only (O_RDONLY), and the underlying filesystem
/// must support fs-verity and be mounted read-write.
pub fn enable_verity_fd(file: &File) -> io::Result<()> {
    let fd = file.as_raw_fd();
    let mut arg = FsVerityEnableArg {
        version: 1, // FS_VERITY_VERSION_1
        hash_algorithm: FS_VERITY_HASH_ALG_SHA256 as u32,
        block_size: 4096,
        salt_size: 0,
        salt_ptr: 0,
        sig_size: 0,
        __reserved1: 0,
        sig_ptr: 0,
        __reserved2: [0; 11],
    };

    let ret = unsafe { libc::ioctl(fd, FS_IOC_ENABLE_VERITY as _, &mut arg as *mut _) };
    if ret != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Provision trusted installer objects without measuring or authenticating them.
pub fn provision_tree(path: &Path) -> io::Result<()> {
    provision_tree_with(path, &mut |file| match enable_verity_fd(file) {
        // Linux reports EEXIST when this inode already has verity enabled.
        Err(e) if e.raw_os_error() == Some(libc::EEXIST) => Ok(()),
        result => result,
    })
}

fn provision_tree_with(
    path: &Path,
    enable: &mut impl FnMut(&File) -> io::Result<()>,
) -> io::Result<()> {
    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_dir() {
            provision_tree_with(&entry.path(), enable)?;
        } else if kind.is_file() {
            enable(&File::open(entry.path())?)?;
        } else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("not a regular object: {}", entry.path().display()),
            ));
        }
    }
    Ok(())
}

/// Format a digest as a hex string (matches fsverity tooling output).
pub fn digest_to_hex(digest: &[u8]) -> String {
    digest.iter().map(|b| format!("{:02x}", b)).collect()
}

fn is_lower_hex(b: u8) -> bool {
    matches!(b, b'0'..=b'9' | b'a'..=b'f')
}

fn is_lower_hex_str(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(is_lower_hex)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BucketStat {
    ino: u64,
    ctime: i64,
    ctime_nsec: i64,
    mtime: i64,
    mtime_nsec: i64,
    size: u64,
}

impl BucketStat {
    fn from_path(path: &Path) -> io::Result<Self> {
        let meta = fs::symlink_metadata(path)?;
        Ok(Self {
            ino: meta.ino(),
            ctime: meta.ctime(),
            ctime_nsec: meta.ctime_nsec(),
            mtime: meta.mtime(),
            mtime_nsec: meta.mtime_nsec(),
            size: meta.size(),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct StoreSyncStats {
    checked_objects: usize,
    checked_buckets: usize,
    skipped_buckets: usize,
}

fn store_state_path(objects: &Path) -> Option<PathBuf> {
    (objects.file_name().and_then(|n| n.to_str()) == Some("objects"))
        .then(|| objects.parent().map(|p| p.join(".verity-ready")))
        .flatten()
}

fn load_bucket_state(marker: &Path) -> (BTreeMap<String, BucketStat>, bool) {
    let Ok(meta) = fs::symlink_metadata(marker) else {
        return (BTreeMap::new(), false);
    };
    if !meta.file_type().is_file() {
        return (BTreeMap::new(), false);
    }
    let Ok(text) = fs::read_to_string(marker) else {
        return (BTreeMap::new(), false);
    };
    let mut lines = text.lines();
    if lines.next() != Some("v2") {
        return (BTreeMap::new(), false);
    }
    let mut state = BTreeMap::new();
    for line in lines {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let (
            Some(bucket),
            Some(ino),
            Some(ctime),
            Some(ctime_nsec),
            Some(mtime),
            Some(mtime_nsec),
            Some(size),
            None,
        ) = (
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
        )
        else {
            return (BTreeMap::new(), false);
        };
        if !is_lower_hex_str(bucket, 2) {
            return (BTreeMap::new(), false);
        }
        let (Ok(ino), Ok(ctime), Ok(ctime_nsec), Ok(mtime), Ok(mtime_nsec), Ok(size)) = (
            ino.parse(),
            ctime.parse(),
            ctime_nsec.parse(),
            mtime.parse(),
            mtime_nsec.parse(),
            size.parse(),
        ) else {
            return (BTreeMap::new(), false);
        };
        let stat = BucketStat {
            ino,
            ctime,
            ctime_nsec,
            mtime,
            mtime_nsec,
            size,
        };
        if state.insert(bucket.to_string(), stat).is_some() {
            return (BTreeMap::new(), false);
        }
    }
    (state, true)
}

fn write_bucket_state(marker: &Path, state: &BTreeMap<String, BucketStat>) -> io::Result<()> {
    let parent = marker
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut content = String::from("v2\n");
    for (bucket, st) in state {
        content.push_str(&format!(
            "{bucket} {} {} {} {} {} {}\n",
            st.ino, st.ctime, st.ctime_nsec, st.mtime, st.mtime_nsec, st.size
        ));
    }
    let tmp = parent.join(format!(".verity-ready.tmp.{}", std::process::id()));
    let _ = fs::remove_file(&tmp);
    let write_res = (|| -> io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o644)
            .open(&tmp)?;
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = fs::rename(&tmp, marker) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

fn verify_and_enable_object(
    path: &Path,
    expected: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    let (alg, raw_digest) = match measure_verity_fd(&file) {
        Ok(v) => v,
        Err(e) if e.raw_os_error() == Some(libc::ENODATA) => {
            // O_RDONLY per kernel rule (a writable mapping returns ETXTBSY).
            match enable_verity_fd(&file) {
                Ok(()) => {}
                Err(en) if en.raw_os_error() == Some(libc::EEXIST) => {}
                Err(en) => {
                    return Err(format!("verity enable {}: {}", path.display(), en).into());
                }
            }
            measure_verity_fd(&file)?
        }
        Err(e) => return Err(format!("verity measure {}: {}", path.display(), e).into()),
    };
    if alg != FS_VERITY_HASH_ALG_SHA256 {
        return Err(format!(
            "verity store unsupported algorithm {} on {}",
            alg,
            path.display()
        )
        .into());
    }
    let measured = digest_to_hex(&raw_digest);
    if measured != expected {
        return Err(format!(
            "verity store digest mismatch: {} ({} != {})",
            path.display(),
            measured,
            expected
        )
        .into());
    }
    Ok(())
}

fn sync_store_verity_with<F>(
    objects: &Path,
    full: bool,
    mut verify_object: F,
) -> Result<StoreSyncStats, Box<dyn std::error::Error>>
where
    F: FnMut(&Path, &str) -> Result<(), Box<dyn std::error::Error>>,
{
    let mut buckets: Vec<(String, PathBuf)> = Vec::new();
    for entry in fs::read_dir(objects)? {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name();
        let Some(name) = name.to_str().filter(|name| is_lower_hex_str(name, 2)) else {
            // Only two-digit hex names belong to the CAS bucket namespace.
            continue;
        };
        if !entry.file_type()?.is_dir() {
            return Err(format!("verity store: invalid bucket entry: {}", path.display()).into());
        }
        buckets.push((name.to_string(), path));
    }
    buckets.sort_by(|a, b| a.0.cmp(&b.0));

    let state_path = store_state_path(objects);
    let (saved, marker_is_v2) = state_path
        .as_deref()
        .map(load_bucket_state)
        .unwrap_or_default();

    let mut new_state = BTreeMap::new();
    let mut stats = StoreSyncStats {
        checked_objects: 0,
        checked_buckets: 0,
        skipped_buckets: 0,
    };

    for (bucket_name, bucket_path) in buckets {
        let before = BucketStat::from_path(&bucket_path)?;
        if !full && marker_is_v2 && saved.get(&bucket_name) == Some(&before) {
            stats.skipped_buckets += 1;
            new_state.insert(bucket_name, before);
            continue;
        }
        for entry in fs::read_dir(&bucket_path)? {
            let entry = entry?;
            let path = entry.path();
            let kind = entry.file_type()?;
            if !kind.is_file() {
                return Err(format!("verity store: not a regular object: {}", path.display()).into());
            }
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default();
            if !is_lower_hex_str(name, 62) {
                return Err(
                    format!("verity store: not a digest-named object: {}", path.display()).into(),
                );
            }
            let expected = format!("{bucket_name}{name}");
            verify_object(&path, &expected)?;
            stats.checked_objects += 1;
        }
        stats.checked_buckets += 1;
        let after = BucketStat::from_path(&bucket_path)?;
        if after == before {
            new_state.insert(bucket_name, before);
        }
    }

    if let Some(marker) = &state_path {
        if new_state != saved || !marker_is_v2 {
            write_bucket_state(marker, &new_state)?;
        }
    }

    Ok(stats)
}

/// Enable + validate fs-verity on digest-named objects in a composefs store,
/// skipping unchanged `HH/` bucket directories recorded in `<parent>/.verity-ready`.
pub fn enable_store_verity(objects: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let stats = sync_store_verity_with(objects, false, verify_and_enable_object)?;
    crate::boot_eprintln!(
        "initos: composefs store verity enabled/validated ({} objects across {} buckets, {} unchanged buckets skipped)",
        stats.checked_objects,
        stats.checked_buckets,
        stats.skipped_buckets
    );
    Ok(())
}

/// Force a full re-validation/enabling walk over every bucket in a composefs object store.
pub fn enable_store_verity_full(objects: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let stats = sync_store_verity_with(objects, true, verify_and_enable_object)?;
    crate::boot_eprintln!(
        "initos: composefs store verity enabled/validated ({} objects across {} buckets, {} unchanged buckets skipped)",
        stats.checked_objects,
        stats.checked_buckets,
        stats.skipped_buckets
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verity_abi_layouts_match_kernel_uapi() {
        assert_eq!(std::mem::size_of::<FsVerityDigest>(), 68);
        assert_eq!(std::mem::offset_of!(FsVerityDigest, digest), 4);
        assert_eq!(std::mem::size_of::<FsVerityEnableArg>(), 128);
        assert_eq!(std::mem::offset_of!(FsVerityEnableArg, hash_algorithm), 4);
        assert_eq!(std::mem::offset_of!(FsVerityEnableArg, block_size), 8);
    }

    #[test]
    fn enable_store_verity_rejects_symlinks_and_bad_object_names() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("outside");
        std::fs::write(&target, b"data").unwrap();

        let store_link = dir.path().join("store-link");
        let bucket = store_link.join("ab");
        std::fs::create_dir_all(&bucket).unwrap();
        std::os::unix::fs::symlink(&target, bucket.join("c".repeat(62))).unwrap();
        assert!(enable_store_verity(&store_link).is_err());

        for (p, n) in [("ab", "C".repeat(62)), ("ab", "c".repeat(60))] {
            let store_bad = dir.path().join(format!("bad-{p}-{n}"));
            std::fs::create_dir_all(store_bad.join(p)).unwrap();
            std::fs::write(store_bad.join(p).join(n), b"x").unwrap();
            assert!(enable_store_verity(&store_bad).is_err());
        }

        // Extra non-bucket top-level entries are ignored rather than failing hard.
        for (p, n) in [("AB", "c".repeat(62)), ("abc", "c".repeat(61))] {
            let store_extra = dir.path().join(format!("extra-{p}-{n}"));
            std::fs::create_dir_all(store_extra.join(p)).unwrap();
            std::fs::write(store_extra.join(p).join(n), b"x").unwrap();
            assert!(enable_store_verity(&store_extra).is_ok());
        }
    }
}

/// Requires writable mounted STATE and root for fs-verity ioctls. Uses
/// per-bucket stat tracking in `<parent>/.verity-ready` so newly synced
/// buckets are verified incrementally while unchanged buckets are skipped.
pub(crate) fn prepare_boot_store(objects: &Path) -> Result<(), Box<dyn std::error::Error>> {
    if !objects.is_dir() {
        return Ok(());
    }
    enable_store_verity(objects)
}

#[cfg(test)]
mod boot_store_preparation_tests {
    use super::{prepare_boot_store, sync_store_verity_with};
    use std::ffi::CString;
    use std::fs;
    use std::os::unix::ffi::OsStrExt;

    #[test]
    fn marker_is_written_only_after_success_and_catches_new_entries() {
        let temp = tempfile::tempdir().unwrap();
        let objects = temp.path().join("objects");
        let marker = temp.path().join(".verity-ready");
        fs::create_dir(&objects).unwrap();
        fs::create_dir_all(objects.join("objects/ab")).unwrap();
        fs::write(objects.join("objects/ab/ignored"), b"not a CAS object").unwrap();
        fs::write(objects.join("ab"), b"not a bucket directory").unwrap();
        assert!(prepare_boot_store(&objects).is_err());
        assert!(!marker.exists());
        fs::remove_file(objects.join("ab")).unwrap();
        prepare_boot_store(&objects).unwrap();
        assert!(fs::read_to_string(&marker).unwrap().starts_with("v2\n"));
        // A readiness marker must not hide an invalid canonical bucket.
        fs::write(objects.join("ab"), b"not a bucket directory").unwrap();
        assert!(prepare_boot_store(&objects).is_err());
        fs::remove_file(objects.join("ab")).unwrap();
        fs::remove_file(&marker).unwrap();
        fs::create_dir(objects.join("ab")).unwrap();
        fs::write(objects.join("ab").join("invalid"), b"bad").unwrap();
        assert!(prepare_boot_store(&objects).is_err());
        assert!(!marker.exists());
    }

    #[test]
    fn incremental_bucket_sync_skips_unchanged_and_detects_rewound_mtime() {
        let temp = tempfile::tempdir().unwrap();
        let objects = temp.path().join("objects");
        let marker = temp.path().join(".verity-ready");
        let ab = objects.join("ab");
        let cd = objects.join("cd");
        fs::create_dir_all(&ab).unwrap();
        fs::create_dir_all(&cd).unwrap();
        let name_a1 = "1".repeat(62);
        let name_a2 = "2".repeat(62);
        let name_c1 = "3".repeat(62);
        fs::write(ab.join(&name_a1), b"a1").unwrap();
        fs::write(cd.join(&name_c1), b"c1").unwrap();

        // 1. Initial scan checks all buckets and writes v2 .verity-ready.
        let mut seen = Vec::new();
        let stats1 = sync_store_verity_with(&objects, false, |_, hex| {
            seen.push(hex.to_string());
            Ok(())
        })
        .unwrap();
        assert_eq!(stats1.checked_objects, 2);
        assert_eq!(stats1.checked_buckets, 2);
        assert_eq!(stats1.skipped_buckets, 0);
        assert!(fs::read_to_string(&marker).unwrap().starts_with("v2\n"));

        // 2. Unchanged store skips both buckets cleanly.
        seen.clear();
        let stats2 = sync_store_verity_with(&objects, false, |_, hex| {
            seen.push(hex.to_string());
            Ok(())
        })
        .unwrap();
        assert_eq!(stats2.checked_objects, 0);
        assert_eq!(stats2.checked_buckets, 0);
        assert_eq!(stats2.skipped_buckets, 2);
        assert!(seen.is_empty());

        // 3. Adding an object to ab/ rescans only ab/ and skips cd/.
        fs::write(ab.join(&name_a2), b"a2").unwrap();
        seen.clear();
        let stats3 = sync_store_verity_with(&objects, false, |_, hex| {
            seen.push(hex.to_string());
            Ok(())
        })
        .unwrap();
        assert_eq!(stats3.checked_objects, 2);
        assert_eq!(stats3.checked_buckets, 1);
        assert_eq!(stats3.skipped_buckets, 1);
        assert!(seen.iter().any(|h| h == &format!("ab{name_a2}")));

        // 4. Rewinding ab/'s mtime (like rsync without -O) still triggers rescan via ctime.
        let c_ab = CString::new(ab.as_os_str().as_bytes()).unwrap();
        let old = [
            libc::timespec {
                tv_sec: 1_000,
                tv_nsec: 0,
            },
            libc::timespec {
                tv_sec: 1_000,
                tv_nsec: 0,
            },
        ];
        let rc = unsafe { libc::utimensat(libc::AT_FDCWD, c_ab.as_ptr(), old.as_ptr(), 0) };
        assert_eq!(rc, 0, "utimensat failed: {}", std::io::Error::last_os_error());
        seen.clear();
        let stats4 = sync_store_verity_with(&objects, false, |_, hex| {
            seen.push(hex.to_string());
            Ok(())
        })
        .unwrap();
        assert_eq!(stats4.checked_objects, 2);
        assert_eq!(stats4.checked_buckets, 1);
        assert_eq!(stats4.skipped_buckets, 1);

        // 5. full=true rescans all buckets even when unchanged.
        let stats5 = sync_store_verity_with(&objects, true, |_, _| Ok(())).unwrap();
        assert_eq!(stats5.checked_objects, 3);
        assert_eq!(stats5.checked_buckets, 2);
        assert_eq!(stats5.skipped_buckets, 0);

        // 6. Legacy "1\n" marker triggers a full scan and upgrades marker to v2.
        fs::write(&marker, b"1\n").unwrap();
        let stats6 = sync_store_verity_with(&objects, false, |_, _| Ok(())).unwrap();
        assert_eq!(stats6.checked_objects, 3);
        assert_eq!(stats6.checked_buckets, 2);
        assert_eq!(stats6.skipped_buckets, 0);
        assert!(fs::read_to_string(&marker).unwrap().starts_with("v2\n"));
    }
}

#[cfg(test)]
mod provision_tests {
    use super::*;

    #[test]
    fn trusted_tree_does_not_require_digest_names_or_measurement() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("nested")).unwrap();
        std::fs::write(dir.path().join("nested/arbitrary-name"), b"trusted").unwrap();
        let mut count = 0;
        provision_tree_with(dir.path(), &mut |_| {
            count += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(count, 1);
    }

    #[test]
    fn provisioning_failure_is_not_ignored() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("object"), b"trusted").unwrap();
        let error = provision_tree_with(dir.path(), &mut |_| {
            Err(io::Error::from_raw_os_error(libc::EIO))
        })
        .unwrap_err();
        assert_eq!(error.raw_os_error(), Some(libc::EIO));
    }
}

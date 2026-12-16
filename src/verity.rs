//! fs-verity digest measurement, enabling, and CAS object-store verification.
//!
//! Delegates kernel ioctls and `.verity-ready` store synchronization to the
//! `fs-verity` crate (`ioctl` feature).

use std::fs::File;
use std::io;
use std::path::Path;

pub use fs_verity::provision_tree;
use fs_verity::{EnableOrMeasureError, EnableVerityError, MeasureVerityError, Sha256HashValue};

/// Hash algorithm identifier from the kernel.
pub const FS_VERITY_HASH_ALG_SHA256: u16 = 1;

fn map_measure_err(err: MeasureVerityError) -> io::Error {
    match err {
        MeasureVerityError::Io(e) => e,
        MeasureVerityError::VerityMissing => io::Error::from_raw_os_error(libc::ENODATA),
        MeasureVerityError::FilesystemNotSupported => io::Error::from_raw_os_error(libc::EOPNOTSUPP),
        other @ (MeasureVerityError::InvalidDigestSize { .. }
        | MeasureVerityError::InvalidDigestAlgorithm { .. }) => {
            io::Error::new(io::ErrorKind::InvalidData, other.to_string())
        }
    }
}

fn map_enable_err(err: EnableVerityError) -> io::Error {
    match err {
        EnableVerityError::Io(e) => e,
        EnableVerityError::AlreadyEnabled => io::Error::from_raw_os_error(libc::EEXIST),
        EnableVerityError::FilesystemNotSupported => io::Error::from_raw_os_error(libc::EOPNOTSUPP),
        EnableVerityError::FileOpenedForWrite => io::Error::from_raw_os_error(libc::ETXTBSY),
        other @ EnableVerityError::SignatureVerificationFailed => {
            io::Error::new(io::ErrorKind::PermissionDenied, other.to_string())
        }
    }
}

pub fn measure_verity<P: AsRef<Path>>(path: P) -> io::Result<(u16, Vec<u8>)> {
    let file = File::open(path.as_ref())?;
    measure_verity_fd(&file)
}

pub fn measure_verity_fd(file: &File) -> io::Result<(u16, Vec<u8>)> {
    fs_verity::measure_verity::<Sha256HashValue>(file)
        .map(|d| (FS_VERITY_HASH_ALG_SHA256, <[u8; 32]>::from(d).to_vec()))
        .map_err(map_measure_err)
}

/// Enable fs-verity on an open file descriptor.
/// The file must be opened read-only (O_RDONLY), and the underlying filesystem
/// must support fs-verity and be mounted read-write.
pub fn enable_verity_fd(file: &File) -> io::Result<()> {
    fs_verity::enable_verity_with_retry::<Sha256HashValue>(file).map_err(map_enable_err)
}

pub(crate) fn measure_or_enable_verity_sha256(file: &File) -> io::Result<[u8; 32]> {
    match fs_verity::measure_or_enable_verity::<Sha256HashValue>(file) {
        Ok(digest) => Ok(<[u8; 32]>::from(digest)),
        Err(EnableOrMeasureError::Enable(e)) => {
            crate::boot_eprintln!("initos: dynamically enabling fs-verity failed: {}", e);
            Err(map_enable_err(e))
        }
        Err(EnableOrMeasureError::Measure(e)) => Err(map_measure_err(e)),
    }
}

/// Format a digest as a hex string (matches fsverity tooling output).
pub fn digest_to_hex(digest: &[u8]) -> String {
    digest.iter().map(|b| format!("{:02x}", b)).collect()
}

/// Enable + validate fs-verity on digest-named objects in a composefs store,
/// skipping unchanged `HH/` bucket directories recorded in `<parent>/.verity-ready`.
pub fn enable_store_verity(objects: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let stats = fs_verity::enable_store_verity(objects).map_err(|e| format!("{e:#}"))?;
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
    let stats = fs_verity::enable_store_verity_full(objects).map_err(|e| format!("{e:#}"))?;
    crate::boot_eprintln!(
        "initos: composefs store verity enabled/validated ({} objects across {} buckets, {} unchanged buckets skipped)",
        stats.checked_objects,
        stats.checked_buckets,
        stats.skipped_buckets
    );
    Ok(())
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
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn digest_to_hex_formats_lowercase() {
        assert_eq!(digest_to_hex(&[0x00, 0x0f, 0xab, 0xff]), "000fabff");
    }

    #[test]
    fn prepare_boot_store_handles_missing_and_validates_buckets() {
        let temp = tempfile::tempdir().unwrap();
        let missing = temp.path().join("absent");
        prepare_boot_store(&missing).unwrap();

        let objects = temp.path().join("objects");
        let marker = temp.path().join(".verity-ready");
        fs::create_dir(&objects).unwrap();
        fs::write(objects.join("ab"), b"not a bucket directory").unwrap();
        assert!(prepare_boot_store(&objects).is_err());
        assert!(!marker.exists());

        fs::remove_file(objects.join("ab")).unwrap();
        prepare_boot_store(&objects).unwrap();
        assert!(fs::read_to_string(&marker).unwrap().starts_with("v2\n"));
    }

    #[test]
    fn enable_store_verity_and_provision_tree_reject_invalid_entries() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("outside");
        fs::write(&target, b"data").unwrap();

        let store_link = dir.path().join("store-link");
        let bucket = store_link.join("ab");
        fs::create_dir_all(&bucket).unwrap();
        std::os::unix::fs::symlink(&target, bucket.join("c".repeat(62))).unwrap();
        assert!(enable_store_verity(&store_link).is_err());

        let bad_name = dir.path().join("bad-name");
        fs::create_dir_all(bad_name.join("ab")).unwrap();
        fs::write(bad_name.join("ab").join("not-digest"), b"x").unwrap();
        assert!(enable_store_verity(&bad_name).is_err());

        let prov_link = dir.path().join("prov-link");
        fs::create_dir_all(&prov_link).unwrap();
        std::os::unix::fs::symlink(&target, prov_link.join("item")).unwrap();
        assert!(provision_tree(&prov_link).is_err());
    }
}

//! fscrypt kernel integration via raw ioctls.
//!
//! Provides FS_IOC_ADD_ENCRYPTION_KEY and FS_IOC_SET_ENCRYPTION_POLICY
//! without requiring the fscrypt CLI.

use std::fs::OpenOptions;
use std::io;
use std::os::unix::io::AsRawFd;

/// FS_IOC_ADD_ENCRYPTION_KEY = _IOWR('f', 0x17, struct fscrypt_add_key_arg)
const FS_IOC_ADD_ENCRYPTION_KEY: libc::c_ulong = 0xC050_6617;
/// FS_IOC_SET_ENCRYPTION_POLICY = _IOR('f', 19, struct fscrypt_policy_v1)
/// Works for v2 policies too — kernel checks version byte.
const FS_IOC_SET_ENCRYPTION_POLICY: libc::c_ulong = 0x800C_6613;
/// FS_IOC_GET_ENCRYPTION_POLICY_EX = _IOWR('f', 22, __u8[9]). The request
/// size field stays 9 (historical flexible union) and is independent of the
/// real argument struct: the kernel trusts arg.policy_size instead, so the
/// full 32-byte struct below is passed as the argument.
const FS_IOC_GET_ENCRYPTION_POLICY_EX: libc::c_ulong = 0xC009_6616;

const FSCRYPT_KEY_SPEC_TYPE_IDENTIFIER: u32 = 2;
const FSCRYPT_KEY_IDENTIFIER_SIZE: usize = 16;
const FSCRYPT_MODE_AES_256_XTS: u8 = 1;
const FSCRYPT_MODE_AES_256_CTS: u8 = 4;
const FSCRYPT_POLICY_V2: u8 = 2;
/// Pad filenames to 16 bytes (standard for ext4)
const FSCRYPT_POLICY_FLAGS_PAD_16: u8 = 0x02;

/// struct fscrypt_policy_v2 (uapi/linux/fscrypt.h): 24 bytes.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct FscryptPolicyV2 {
    version: u8,
    contents_encryption_mode: u8,
    filenames_encryption_mode: u8,
    flags: u8,
    __reserved: [u8; 4],
    master_key_identifier: [u8; FSCRYPT_KEY_IDENTIFIER_SIZE],
}

/// The C definition is a real union: __u8 version overlaps
/// struct fscrypt_policy_v2 v2 at offset 0, so the union is 24 bytes.
/// Mirrored with a repr(C) union of Copy fields; field reads are unsafe
/// (only valid after the kernel-selected version is checked).
#[repr(C)]
union FscryptPolicyUnion {
    version: u8,
    v2: FscryptPolicyV2,
}

#[repr(C)]
struct FscryptGetPolicyExArg {
    policy_size: u64,
    policy: FscryptPolicyUnion,
}

/// Preserve existing encrypted STATE: an unsupported ioctl or I/O failure must
/// never be mistaken for absent policy and authorize key/policy regeneration.
pub fn policy_identifier(dir: &str) -> Result<Option<Vec<u8>>, Box<dyn std::error::Error>> {
    let file = OpenOptions::new().read(true).open(dir)?;
    // Initialize through the largest union member so all 24 union bytes are
    // written (version overlaps the first v2 byte): no uninitialized bytes
    // are ever handed to the kernel.
    let mut arg = FscryptGetPolicyExArg {
        policy_size: std::mem::size_of::<FscryptPolicyV2>() as u64,
        policy: FscryptPolicyUnion {
            v2: FscryptPolicyV2::default(),
        },
    };
    let ret = unsafe {
        libc::ioctl(
            file.as_raw_fd(),
            FS_IOC_GET_ENCRYPTION_POLICY_EX as _,
            &mut arg as *mut FscryptGetPolicyExArg,
        )
    };
    if ret < 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ENODATA) {
            return Ok(None);
        }
        return Err(error.into());
    }
    // The kernel wrote the version byte; union field reads are unsafe.
    // Reading `version` is valid because the kernel wrote the whole policy.
    let version = unsafe { arg.policy.version };
    if version != FSCRYPT_POLICY_V2 {
        return Err("existing fscrypt policy is not v2; refusing to change it".into());
    }
    // The kernel reported a v2 policy, so the v2 layout is the real data.
    let policy = unsafe { arg.policy.v2 };
    Ok(Some(policy.master_key_identifier.to_vec()))
}

/// Add an encryption key to a filesystem's keyring via FS_IOC_ADD_ENCRYPTION_KEY.
///
/// `path` can be any path on the target filesystem (e.g., mountpoint or dir).
/// Returns the 16-byte key identifier assigned by the kernel.
pub fn add_key(path: &str, raw_key: &[u8]) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    // struct fscrypt_add_key_arg layout (80 bytes + raw key):
    //   key_spec.type_       (u32)  offset 0
    //   key_spec.__reserved  (u32)  offset 4
    //   key_spec.u           (32B)  offset 8  (identifier returned here)
    //   raw_size             (u32)  offset 40
    //   key_id               (u32)  offset 44
    //   __reserved           (32B)  offset 48
    //   raw[]                       offset 80
    let base_size = 80usize;
    let total = base_size + raw_key.len();
    let mut buf = vec![0u8; total];

    buf[0..4].copy_from_slice(&FSCRYPT_KEY_SPEC_TYPE_IDENTIFIER.to_ne_bytes());
    buf[40..44].copy_from_slice(&(raw_key.len() as u32).to_ne_bytes());
    buf[base_size..total].copy_from_slice(raw_key);

    let file = OpenOptions::new()
        .read(true)
        .open(path)
        .map_err(|e| format!("open {}: {}", path, e))?;

    let ret = unsafe {
        libc::ioctl(
            file.as_raw_fd(),
            FS_IOC_ADD_ENCRYPTION_KEY as _,
            buf.as_mut_ptr(),
        )
    };
    if ret < 0 {
        return Err(format!(
            "FS_IOC_ADD_ENCRYPTION_KEY on {}: {}",
            path,
            io::Error::last_os_error()
        )
        .into());
    }

    Ok(buf[8..8 + FSCRYPT_KEY_IDENTIFIER_SIZE].to_vec())
}

/// Check usability only AFTER the typed-password candidate matched the policy.
/// A cached TPM key's PRESENT status alone is not password authentication.
pub fn require_key_present(path: &str, identifier: &[u8]) -> Result<(), Box<dyn std::error::Error>> {
    if identifier.len() != FSCRYPT_KEY_IDENTIFIER_SIZE {
        return Err("invalid fscrypt v2 key identifier".into());
    }
    // fscrypt_get_key_status_arg: 40-byte key_spec, 24 reserved input bytes,
    // then status/flags/user_count and 13 reserved output words (128 bytes).
    let mut arg = [0u8; 128];
    arg[..4].copy_from_slice(&FSCRYPT_KEY_SPEC_TYPE_IDENTIFIER.to_ne_bytes());
    arg[8..24].copy_from_slice(identifier);
    let file = OpenOptions::new().read(true).open(path)?;
    if unsafe { libc::ioctl(file.as_raw_fd(), 0xC080_661Au32 as _, arg.as_mut_ptr()) } < 0 {
        return Err(io::Error::last_os_error().into());
    }
    if u32::from_ne_bytes(arg[64..68].try_into()?) != 2 {
        return Err("matching fscrypt key is not present".into());
    }
    Ok(())
}

/// Set a v2 fscrypt encryption policy on an empty directory.
///
/// Uses AES-256-XTS for contents and AES-256-CTS for filenames.
pub fn set_policy(dir: &str, key_identifier: &[u8]) -> Result<(), Box<dyn std::error::Error>> {
    if key_identifier.len() != FSCRYPT_KEY_IDENTIFIER_SIZE {
        return Err("invalid fscrypt v2 key identifier".into());
    }
    if policy_identifier(dir)?.is_some() {
        return Err(format!("directory {} is already encrypted", dir).into());
    }

    // struct fscrypt_policy_v2 layout (24 bytes)
    let mut policy = [0u8; 24];
    policy[0] = FSCRYPT_POLICY_V2;
    policy[1] = FSCRYPT_MODE_AES_256_XTS;
    policy[2] = FSCRYPT_MODE_AES_256_CTS;
    policy[3] = FSCRYPT_POLICY_FLAGS_PAD_16;
    policy[8..8 + FSCRYPT_KEY_IDENTIFIER_SIZE].copy_from_slice(key_identifier);

    let file = OpenOptions::new()
        .read(true)
        .open(dir)
        .map_err(|e| format!("open {}: {}", dir, e))?;

    let ret = unsafe {
        libc::ioctl(
            file.as_raw_fd(),
            FS_IOC_SET_ENCRYPTION_POLICY as _,
            policy.as_ptr(),
        )
    };
    if ret < 0 {
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(22) {
            return Err(format!(
                "FS_IOC_SET_ENCRYPTION_POLICY on {}: Invalid argument (check if kernel > 5.4 and filesystem supports fscrypt v2)",
                dir
            ).into());
        }
        return Err(format!("FS_IOC_SET_ENCRYPTION_POLICY on {}: {}", dir, err).into());
    }

    Ok(())
}

/// Format bytes as hex string (delegates to verity::digest_to_hex).
pub fn hex(bytes: &[u8]) -> String {
    crate::verity::digest_to_hex(bytes)
}

#[cfg(test)]
mod abi_tests {
    use super::*;

    #[test]
    fn get_policy_ex_arg_matches_kernel_abi() {
        // struct fscrypt_get_policy_ex_arg: u64 policy_size + 24-byte union.
        assert_eq!(std::mem::size_of::<FscryptGetPolicyExArg>(), 32);
        assert_eq!(std::mem::size_of::<FscryptPolicyV2>(), 24);
        assert_eq!(std::mem::size_of::<FscryptPolicyUnion>(), 24);
        // Union members overlap at offset 0 (real C union in the uapi).
        assert_eq!(std::mem::offset_of!(FscryptPolicyUnion, version), 0);
        assert_eq!(std::mem::offset_of!(FscryptPolicyUnion, v2), 0);
        assert_eq!(std::mem::align_of::<FscryptGetPolicyExArg>(), 8);
        assert_eq!(std::mem::offset_of!(FscryptGetPolicyExArg, policy), 8);
        // fscrypt_policy_v2: version/modes/flags + 4 reserved, then the
        // 16-byte master key identifier.
        assert_eq!(
            std::mem::offset_of!(FscryptPolicyV2, master_key_identifier),
            8
        );
        assert_eq!(FSCRYPT_KEY_IDENTIFIER_SIZE, 16);

        // _IOWR('f', 22, __u8[9]): direction R/W, type 'f', number 22,
        // historical size field 9 regardless of the real struct size.
        assert_eq!(FS_IOC_GET_ENCRYPTION_POLICY_EX, 0xC009_6616);
        // _IOC_NR is 8 bits; bits 8..16 carry the 'f' type.
        assert_eq!(FS_IOC_GET_ENCRYPTION_POLICY_EX & 0xFF, 22);
        assert_eq!((FS_IOC_GET_ENCRYPTION_POLICY_EX >> 8) & 0xFF, b'f' as u64);
        assert_eq!((FS_IOC_GET_ENCRYPTION_POLICY_EX >> 30) & 0x3, 3);
        assert_eq!((FS_IOC_GET_ENCRYPTION_POLICY_EX >> 16) & 0x3FFF, 9);
        // libc does not export FS_IOC_GET_ENCRYPTION_POLICY_EX on every
        // target, so the numeric encoding above is the portability contract.
    }

    #[test]
    fn set_policy_rejects_invalid_identifier_length() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_str().unwrap();
        for len in [0usize, 15, 17] {
            let err = set_policy(path, &vec![0u8; len]).unwrap_err().to_string();
            assert!(err.contains("invalid fscrypt v2 key identifier"), "{err}");
        }
    }
}

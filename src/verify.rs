//! Signature verification for fs-verity digests (delegating to `cfs-sig`).
//!
//! Provides functions to verify that a file's fs-verity digest was signed
//! by a trusted Ed25519 key (base64-encoded) or UEFI `db` RSA certificate.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use cfs_sig::verify::{verify_ed25519_digest, verify_rsa_digest_with_cert, VerifyError};

/// Construct a detached signature path `<path><suffix>` without altering filename extensions.
pub fn detached_sig_path(path: &Path, suffix: &str) -> PathBuf {
    let mut os = OsString::from(path.as_os_str());
    os.push(suffix);
    PathBuf::from(os)
}

/// Verify an Ed25519 signature over a 32-byte fs-verity digest.
///
/// # Arguments
/// * `digest` - The raw 32-byte digest bytes (e.g., from `measure_verity`)
/// * `signature_bytes` - The 64-byte Ed25519 signature
/// * `pub_key_b64` - Base64-encoded 32-byte Ed25519 public key
///
/// # Returns
/// * `Ok(true)` if the signature is valid
/// * `Ok(false)` if the signature is invalid
/// * `Err` if the digest, key, or signature bytes are malformed
pub fn verify_signature(
    digest: &[u8],
    signature_bytes: &[u8],
    pub_key_b64: &str,
) -> io::Result<bool> {
    let digest: [u8; 32] = digest.try_into().map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("fs-verity digest must be 32 bytes, got {}", digest.len()),
        )
    })?;
    match verify_ed25519_digest(&digest, signature_bytes, pub_key_b64) {
        Ok(()) => Ok(true),
        Err(VerifyError::InvalidSignature(_)) => Ok(false),
        Err(VerifyError::InvalidInput(msg)) => Err(io::Error::new(io::ErrorKind::InvalidData, msg)),
    }
}

/// Verify a file's fs-verity digest signature.
///
/// Reads the verity digest via ioctl and the signature from `{path}.sig`,
/// then verifies using the provided public key.
pub fn verify_image<P: AsRef<Path>>(img_path: P, pub_key_b64: &str) -> io::Result<bool> {
    let img = img_path.as_ref();
    let file = fs::File::open(img)?;
    verify_image_fd(&file, img, pub_key_b64)
}

/// Verify an already-opened file's fs-verity digest against `{img_path}.sig`
/// so callers can hand the same verified descriptor directly to mount setup.
pub fn verify_image_fd(file: &fs::File, img_path: &Path, pub_key_b64: &str) -> io::Result<bool> {
    let digest = crate::verity::measure_or_enable_verity_sha256(file)?;
    let sig_path = detached_sig_path(img_path, ".sig");
    let sig_bytes = fs::read(&sig_path)?;
    verify_signature(&digest, &sig_bytes, pub_key_b64)
}

/// Verify a file's fs-verity digest signature against RSA X.509 certs in UEFI db.
///
/// Signatures are read from `{path}.<key-id>.db.sig`, where `<key-id>` is the
/// first 16 hex chars of SHA-256(SubjectPublicKeyInfo DER) for the matching
/// UEFI db certificate.
pub fn verify_image_db<P: AsRef<Path>>(img_path: P, efi_base_path: &str) -> io::Result<bool> {
    let img = img_path.as_ref();
    let file = fs::File::open(img)?;
    verify_image_db_fd(&file, img, efi_base_path)
}

/// Verify an already-opened file's fs-verity digest against UEFI `db` certificates
/// so callers can mount the exact verified file descriptor.
pub fn verify_image_db_fd(
    file: &fs::File,
    img_path: &Path,
    efi_base_path: &str,
) -> io::Result<bool> {
    let digest = crate::verity::measure_or_enable_verity_sha256(file)?;
    let certs = crate::efi::read_db(efi_base_path)?;
    let rsa_certs: Vec<_> = certs
        .into_iter()
        .filter(|c| !c.rsa_pkcs1_der.is_empty())
        .collect();
    if rsa_certs.is_empty() {
        return Ok(false);
    }

    for cert in rsa_certs {
        let sig_path = detached_sig_path(img_path, &format!(".{}.db.sig", cert.key_id));
        let sig_bytes = match fs::read(&sig_path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        match verify_rsa_digest_with_cert(&digest, &sig_bytes, &cert) {
            Ok(()) => {
                eprintln!(
                    "initos: db signature verified with key_id={} CN={}",
                    cert.key_id, cert.cn
                );
                return Ok(true);
            }
            Err(VerifyError::InvalidSignature(_)) => continue,
            Err(VerifyError::InvalidInput(msg)) => {
                return Err(io::Error::new(io::ErrorKind::InvalidData, msg));
            }
        }
    }
    Ok(false)
}

/// Open `img_path` read-only and verify its fs-verity digest against `pub_key`
/// (Ed25519 `.sig`) when `Some`, or UEFI `db` (`.<key-id>.db.sig`) when
/// `require_verified` is `true`, returning the exact verified file descriptor.
pub fn open_and_verify_boot_image(
    img_path: &Path,
    pub_key: Option<&str>,
    require_verified: bool,
    efi_base_path: &str,
) -> Result<fs::File, Box<dyn std::error::Error>> {
    let file = fs::File::open(img_path)?;
    if let Some(key) = pub_key {
        if !verify_image_fd(&file, img_path, key)? {
            return Err(format!(
                "Ed25519 signature verification failed for {}",
                img_path.display()
            )
            .into());
        }
    } else if require_verified && !verify_image_db_fd(&file, img_path, efi_base_path)? {
        return Err(format!(
            "UEFI db signature verification failed for {}",
            img_path.display()
        )
        .into());
    }
    Ok(file)
}

/// Verify a pre-computed digest against a signature file.
pub fn verify_digest_with_sig_file<P: AsRef<Path>>(
    digest: &[u8],
    sig_path: P,
    pub_key_b64: &str,
) -> io::Result<bool> {
    let signature_bytes = fs::read(sig_path.as_ref())?;
    verify_signature(digest, &signature_bytes, pub_key_b64)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Helper to generate a keypair and sign data for testing.
    fn test_sign(data: &[u8]) -> (String, Vec<u8>) {
        use base64::Engine;
        use ed25519_dalek::{Signer, SigningKey};
        use rand::rngs::OsRng;

        let signing_key = SigningKey::generate(&mut OsRng);
        let verifying_key = signing_key.verifying_key();
        let pub_key_b64 =
            base64::engine::general_purpose::STANDARD.encode(verifying_key.as_bytes());

        let signature = signing_key.sign(data);
        (pub_key_b64, signature.to_bytes().to_vec())
    }

    #[test]
    fn test_verify_signature_valid() {
        let digest = b"test-digest-32-bytes-long-xxxxxx";
        let (pub_key_b64, sig_bytes) = test_sign(digest);

        let result = verify_signature(digest, &sig_bytes, &pub_key_b64).unwrap();
        assert!(result, "valid signature should verify");
    }

    #[test]
    fn test_verify_signature_invalid_sig() {
        let digest = b"test-digest-32-bytes-long-xxxxxx";
        let (_pub_key_b64, mut sig_bytes) = test_sign(digest);
        let (pub_key_b64, _) = test_sign(b"different-data");

        sig_bytes[0] ^= 0xFF;

        let result = verify_signature(digest, &sig_bytes, &pub_key_b64).unwrap();
        assert!(!result, "tampered signature should fail");
    }

    #[test]
    fn test_verify_signature_wrong_key() {
        let digest = b"test-digest-32-bytes-long-xxxxxx";
        let (_orig_key, sig_bytes) = test_sign(digest);
        let (wrong_key, _) = test_sign(b"other");

        let result = verify_signature(digest, &sig_bytes, &wrong_key).unwrap();
        assert!(!result, "wrong key should fail verification");
    }

    #[test]
    fn test_verify_signature_bad_key_b64() {
        let result = verify_signature(&[0u8; 32], &[0u8; 64], "not-base64!!!");
        assert!(result.is_err(), "bad base64 should return error");
    }

    #[test]
    fn test_verify_signature_wrong_key_length() {
        use base64::Engine;
        let short_key = base64::engine::general_purpose::STANDARD.encode(&[0xaa, 0xbb, 0xcc, 0xdd]);
        let result = verify_signature(&[0u8; 32], &[0u8; 64], &short_key);
        assert!(result.is_err(), "wrong key length should return error");
    }

    #[test]
    fn test_verify_signature_wrong_sig_length() {
        let (pub_key_b64, _) = test_sign(&[0u8; 32]);
        let result = verify_signature(&[0u8; 32], &[0u8; 32], &pub_key_b64);
        assert!(result.is_err(), "wrong sig length should return error");
    }

    #[test]
    fn test_verify_signature_rejects_non_32_byte_digest() {
        let (pub_key_b64, sig_bytes) = test_sign(b"data");
        let err = verify_signature(b"data", &sig_bytes, &pub_key_b64).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn test_verify_digest_with_sig_file() {
        use std::io::Write;

        let digest = b"hello-world-digest-for-testing!!";
        let (pub_key_b64, sig_bytes) = test_sign(digest);

        let dir = tempfile::tempdir().unwrap();
        let sig_path = dir.path().join("test.sig");
        let mut f = fs::File::create(&sig_path).unwrap();
        f.write_all(&sig_bytes).unwrap();

        let result = verify_digest_with_sig_file(digest, &sig_path, &pub_key_b64).unwrap();
        assert!(result, "should verify with sig file");
    }
}

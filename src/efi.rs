//! EFI variable reader — parse UEFI variables from sysfs.
//!
//! Reads raw EFI variable files from `/sys/firmware/efi/efivars/` and parses:
//! - `SecureBoot` → 0 or 1
//! - `BootCurrent` → boot entry number (u16)
//! - `db` (Signature Database) → list of X.509 certificates with public keys and SANs

use std::ffi::CString;
use std::fmt;
use std::fs;
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd};
use std::path::Path;

use base64::Engine;
use x509_cert::der::{Decode, Encode};

/// EFI global variable GUID.
const EFI_GLOBAL_GUID: &str = "8be4df61-93ca-11d2-aa0d-00e098032b8c";

/// Boot device information extracted from EFI variables.
#[derive(Debug, Clone)]
pub struct BootDeviceInfo {
    /// Partition number from the EFI Hard Drive device path (e.g., 101, 102).
    pub partition_number: u32,
    /// GPT partition GUID (16 bytes in EFI GUID byte order), or None for MBR/unknown.
    pub partition_guid: Option<[u8; 16]>,
    /// Partition format: 1 = MBR, 2 = GPT, 0 = Unknown.
    pub partition_format: u8,
}

impl BootDeviceInfo {
    /// Format the GPT partition GUID like Linux exposes it as PARTUUID.
    pub fn partition_guid_uuid(&self) -> Option<String> {
        self.partition_guid.map(|g| {
            format!(
                "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
                g[3], g[2], g[1], g[0], g[5], g[4], g[7], g[6], g[8], g[9], g[10], g[11], g[12], g[13], g[14], g[15]
            )
        })
    }
}

/// EFI Image Security Database GUID (used for db, dbx, dbt, dbr).
const EFI_IMAGE_SECURITY_DB_GUID: &str = "d719b2cb-3d3a-4596-a3bc-dad00e67656f";

/// EFI_CERT_X509_GUID: {a5c059a1-94e4-4aa7-87b5-ab155c2bf072}
const EFI_CERT_X509_GUID: [u8; 16] = [
    0xa1, 0x59, 0xc0, 0xa5, 0xe4, 0x94, 0xa7, 0x4a, 0x87, 0xb5, 0xab, 0x15, 0x5c, 0x2b, 0xf0, 0x72,
];

/// An X.509 certificate extracted from an EFI Signature List.
#[derive(Debug)]
pub struct EfiCert {
    /// First 16 lowercase hex chars of SHA-256(SubjectPublicKeyInfo DER).
    pub key_id: String,
    /// Base64-encoded RSA public key (PKCS#1 DER) from SubjectPublicKeyInfo.
    pub rsa_public_key_b64: String,
    /// Subject Common Name.
    pub cn: String,
    /// Subject Alternative Names (formatted strings like "DNS:example.com").
    pub sans: Vec<String>,
}

impl fmt::Display for EfiCert {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} CN={}", self.key_id, self.cn)?;
        if !self.sans.is_empty() {
            write!(f, " SAN={}", self.sans.join(","))?;
        }
        Ok(())
    }
}

/// Read raw EFI variable payload (strips 4-byte attribute header).
pub fn read_efi_var(name: &str, base_path: &str) -> io::Result<Vec<u8>> {
    let path = format!("{}/{}-{}", base_path, name, EFI_GLOBAL_GUID);
    read_efi_var_file(Path::new(&path))
}

/// Read raw EFI variable payload from a raw file (strips 4-byte attribute header).
pub fn read_efi_var_file(path: &Path) -> io::Result<Vec<u8>> {
    let data = fs::read(path)?;
    if data.len() < 4 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("EFI variable too short: {} bytes", data.len()),
        ));
    }
    // First 4 bytes are EFI variable attributes (uint32 LE), skip them
    Ok(data[4..].to_vec())
}

/// Read SecureBoot EFI variable. Returns 0 (disabled or absent) or 1 (enabled).
pub fn read_secure_boot(base_path: &str) -> io::Result<u8> {
    let name = format!("SecureBoot-{}", EFI_GLOBAL_GUID);
    let mut file = match fs::File::open(Path::new(base_path).join(&name)) {
        Ok(file) => file,
        Err(e) if e.raw_os_error() == Some(libc::ENOENT) => {
            // A missing pathname alone cannot distinguish unsupported Secure
            // Boot from an unavailable efivarfs. Verify the store and retry
            // relative to its open directory so the lookup uses that mount.
            let dir = fs::File::open(base_path)?;
            let mut sfs = std::mem::MaybeUninit::<libc::statfs>::uninit();
            if unsafe { libc::fstatfs(dir.as_raw_fd(), sfs.as_mut_ptr()) } != 0 {
                return Err(io::Error::last_os_error());
            }
            const EFIVARFS_MAGIC: u32 = 0xde5e_81e4;
            if unsafe { sfs.assume_init() }.f_type as u32 != EFIVARFS_MAGIC
                || !fs::metadata("/sys/firmware/efi")?.is_dir()
            {
                return Err(e);
            }
            let name = CString::new(name).expect("fixed EFI variable name");
            let fd = unsafe {
                libc::openat(
                    dir.as_raw_fd(),
                    name.as_ptr(),
                    libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
                )
            };
            if fd < 0 {
                let e = io::Error::last_os_error();
                if e.raw_os_error() == Some(libc::ENOENT) {
                    eprintln!("initos: EFI SecureBoot variable not found; treating it as disabled");
                    return Ok(0);
                }
                return Err(e);
            }
            unsafe { fs::File::from_raw_fd(fd) }
        }
        Err(e) => return Err(e),
    };
    // A read error on an existing variable (even ENOENT) is not absence.
    let mut data = Vec::new();
    file.read_to_end(&mut data)?;
    match data.as_slice() {
        [_, _, _, _, value @ (0 | 1)] => Ok(*value),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "SecureBoot must contain a four-byte attribute header and a single byte of 0 or 1",
        )),
    }
}

/// Read BootCurrent EFI variable. Returns the boot entry number.
pub fn read_boot_current(base_path: &str) -> io::Result<u16> {
    let payload = read_efi_var("BootCurrent", base_path)?;
    if payload.len() < 2 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("BootCurrent payload too short: {} bytes", payload.len()),
        ));
    }
    Ok(u16::from_le_bytes([payload[0], payload[1]]))
}

/// Read and parse the current BootOption EFI variable to extract full boot device info.
/// Returns partition number, GPT partition GUID or MBR signature, and partition format.
pub fn extract_boot_device_info(base_path: &str) -> io::Result<Option<BootDeviceInfo>> {
    let boot_current = match read_boot_current(base_path) {
        Ok(val) => val,
        Err(e) => {
            eprintln!("initos: failed to read BootCurrent: {}", e);
            return Ok(None);
        }
    };
    let boot_var_name = format!("Boot{:04X}", boot_current);
    let payload = match read_efi_var(&boot_var_name, base_path) {
        Ok(data) => data,
        Err(e) => {
            eprintln!(
                "initos: failed to read EFI variable {}: {}",
                boot_var_name, e
            );
            return Ok(None);
        }
    };

    if payload.len() < 6 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "Boot variable {} payload too short: {} bytes",
                boot_var_name,
                payload.len()
            ),
        ));
    }

    let file_path_list_len = u16::from_le_bytes([payload[4], payload[5]]) as usize;

    // Skip Description (null-terminated UTF-16 string starting at offset 6)
    let mut offset = 6;
    let mut found_null = false;
    while offset + 1 < payload.len() {
        let char_val = u16::from_le_bytes([payload[offset], payload[offset + 1]]);
        offset += 2;
        if char_val == 0 {
            found_null = true;
            break;
        }
    }

    if !found_null {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "Boot variable {} Description is not null-terminated",
                boot_var_name
            ),
        ));
    }

    // Now offset is at the start of FilePathList
    let file_path_list_end = offset + file_path_list_len;
    if file_path_list_end > payload.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "Boot variable {} FilePathList extends beyond payload ({} > {})",
                boot_var_name,
                file_path_list_end,
                payload.len()
            ),
        ));
    }

    let file_path_list = &payload[offset..file_path_list_end];
    let mut node_offset = 0;
    while node_offset + 4 <= file_path_list.len() {
        let node_type = file_path_list[node_offset];
        let node_subtype = file_path_list[node_offset + 1];
        let node_length = u16::from_le_bytes([
            file_path_list[node_offset + 2],
            file_path_list[node_offset + 3],
        ]) as usize;

        if node_length < 4 || node_offset + node_length > file_path_list.len() {
            break;
        }
        if node_type == 0x7f && node_subtype == 0xff {
            break;
        }

        if node_type == 4 && node_subtype == 1 && node_length >= 42 {
            // Hard Drive media device path is 42 bytes per UEFI spec (both MBR and GPT).
            let base = node_offset;
            let part_num = u32::from_le_bytes([
                file_path_list[base + 4],
                file_path_list[base + 5],
                file_path_list[base + 6],
                file_path_list[base + 7],
            ]);

            let mut partition_guid = None;
            let partition_format = file_path_list[base + 40];
            let signature_type = file_path_list[base + 41];
            if partition_format == 2 && signature_type == 2 {
                partition_guid = Some(
                    file_path_list[base + 24..base + 40]
                        .try_into()
                        .map_err(|_| {
                            io::Error::new(io::ErrorKind::InvalidData, "GUID extraction failed")
                        })?,
                );
            }

            return Ok(Some(BootDeviceInfo {
                partition_number: part_num,
                partition_guid,
                partition_format,
            }));
        }

        node_offset += node_length;
    }

    Ok(None)
}

/// Parse an EFI Signature List and extract X.509 certificates.
///
/// ESL binary format:
/// ```text
/// [16 bytes] SignatureType GUID
/// [4 bytes]  SignatureListSize (total including header)
/// [4 bytes]  SignatureHeaderSize (usually 0)
/// [4 bytes]  SignatureSize (per-signature, includes 16-byte owner GUID)
/// [SignatureHeaderSize bytes] SignatureHeader
/// Repeated signatures:
///   [16 bytes] SignatureOwner GUID
///   [SignatureSize - 16 bytes] DER X.509 certificate
/// ```
pub fn parse_esl(data: &[u8]) -> io::Result<Vec<EfiCert>> {
    let mut certs = Vec::new();
    let mut offset = 0;

    while offset + 28 <= data.len() {
        // Parse ESL header
        let sig_type = &data[offset..offset + 16];
        let list_size =
            u32::from_le_bytes(data[offset + 16..offset + 20].try_into().unwrap()) as usize;
        let header_size =
            u32::from_le_bytes(data[offset + 20..offset + 24].try_into().unwrap()) as usize;
        let sig_size =
            u32::from_le_bytes(data[offset + 24..offset + 28].try_into().unwrap()) as usize;

        if list_size == 0 {
            break;
        }
        if list_size < 28 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "malformed ESL: signature list at offset {} smaller than 28-byte header (size={})",
                    offset, list_size
                ),
            ));
        }
        let Some(sigs_end) = offset.checked_add(list_size) else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "malformed ESL: signature list size overflow",
            ));
        };
        if sigs_end > data.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "malformed ESL: signature list at offset {} extends past data size {}",
                    offset,
                    data.len()
                ),
            ));
        }

        if sig_type != EFI_CERT_X509_GUID {
            // Skip non-X.509 signature lists
            offset = sigs_end;
            continue;
        }

        let Some(sigs_start) = offset.checked_add(28).and_then(|v| v.checked_add(header_size))
        else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "malformed ESL: signature header size overflow",
            ));
        };
        if sig_size < 16 || sigs_start > sigs_end {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "malformed ESL: invalid X.509 list at offset {} header_size={} sig_size={}",
                    offset, header_size, sig_size
                ),
            ));
        }

        let cert_data_size = sig_size - 16; // subtract owner GUID

        let mut sig_offset = sigs_start;
        while let Some(next_sig_offset) = sig_offset.checked_add(sig_size) {
            if next_sig_offset > sigs_end {
                break;
            }
            // Skip 16-byte SignatureOwner GUID
            let der_start = sig_offset + 16;
            let der_end = der_start + cert_data_size;
            let der_bytes = &data[der_start..der_end];
            match parse_x509_cert(der_bytes) {
                Ok(cert) => certs.push(cert),
                Err(e) => {
                    eprintln!("efi: failed to parse X.509 cert: {}", e);
                }
            }
            sig_offset = next_sig_offset;
        }

        offset = sigs_end;
    }

    Ok(certs)
}

/// Read db (Signature Database) EFI variable. Returns parsed certificates.
pub fn read_db(base_path: &str) -> io::Result<Vec<EfiCert>> {
    let path = format!("{}/db-{}", base_path, EFI_IMAGE_SECURITY_DB_GUID);
    let data = std::fs::read(&path)?;
    if data.len() < 4 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("EFI variable too short: {} bytes", data.len()),
        ));
    }
    parse_esl(&data[4..])
}

/// Parse a DER-encoded X.509 certificate, extracting the public key and SANs.
fn parse_x509_cert(der_bytes: &[u8]) -> io::Result<EfiCert> {
    let cert = x509_cert::Certificate::from_der(der_bytes)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("DER parse: {}", e)))?;

    let tbs = &cert.tbs_certificate;

    // Extract SubjectPublicKeyInfo as DER
    let spki_der = tbs
        .subject_public_key_info
        .to_der()
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("SPKI DER: {}", e)))?;
    let key_id = public_key_id(&spki_der);

    // Extract Subject CN
    let cn = extract_cn(&tbs.subject);

    // Extract SANs from extensions
    let sans = extract_sans(tbs);

    const RSA_ENCRYPTION_OID: x509_cert::der::oid::ObjectIdentifier =
        x509_cert::der::oid::ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.1");
    let rsa_public_key_b64 = if tbs.subject_public_key_info.algorithm.oid == RSA_ENCRYPTION_OID {
        tbs.subject_public_key_info
            .subject_public_key
            .as_bytes()
            .map(|bytes| base64::engine::general_purpose::STANDARD.encode(bytes))
            .unwrap_or_default()
    } else {
        String::new()
    };

    Ok(EfiCert {
        key_id,
        rsa_public_key_b64,
        cn,
        sans,
    })
}

fn public_key_id(spki_der: &[u8]) -> String {
    use std::fmt::Write;

    use sha2::{Digest, Sha256};

    let digest = Sha256::digest(spki_der);
    let mut key_id = String::with_capacity(16);
    for b in &digest[..8] {
        let _ = write!(&mut key_id, "{:02x}", b);
    }
    key_id
}

/// Extract the Common Name from an X.509 Name (RDN sequence).
fn extract_cn(name: &x509_cert::name::Name) -> String {
    use x509_cert::der::asn1::{PrintableStringRef, Utf8StringRef};
    use x509_cert::der::oid::db::rfc4519::CN;
    for rdn in name.0.iter() {
        for atv in rdn.0.iter() {
            if atv.oid == CN {
                // Try UTF-8 first, then PrintableString
                if let Ok(s) = Utf8StringRef::try_from(&atv.value) {
                    return s.as_str().to_string();
                }
                if let Ok(s) = PrintableStringRef::try_from(&atv.value) {
                    return s.as_str().to_string();
                }
                // Fallback: raw bytes as lossy UTF-8
                return String::from_utf8_lossy(atv.value.value()).to_string();
            }
        }
    }
    String::new()
}

/// Extract Subject Alternative Names from TBS certificate extensions.
fn extract_sans(tbs: &x509_cert::TbsCertificate) -> Vec<String> {
    use x509_cert::der::Decode as _;
    use x509_cert::ext::pkix::name::GeneralName;
    use x509_cert::ext::pkix::SubjectAltName;

    let extensions = match &tbs.extensions {
        Some(exts) => exts,
        None => return Vec::new(),
    };

    // SAN OID: 2.5.29.17
    let san_oid = x509_cert::der::oid::db::rfc5280::ID_CE_SUBJECT_ALT_NAME;

    for ext in extensions.iter() {
        if ext.extn_id == san_oid {
            if let Ok(san) = SubjectAltName::from_der(ext.extn_value.as_bytes()) {
                return san
                    .0
                    .iter()
                    .map(|gn| match gn {
                        GeneralName::DnsName(dns) => format!("DNS:{}", dns.as_str()),
                        GeneralName::Rfc822Name(email) => format!("email:{}", email.as_str()),
                        GeneralName::UniformResourceIdentifier(uri) => {
                            format!("URI:{}", uri.as_str())
                        }
                        GeneralName::IpAddress(ip) => {
                            let bytes = ip.as_bytes();
                            if bytes.len() == 4 {
                                format!("IP:{}.{}.{}.{}", bytes[0], bytes[1], bytes[2], bytes[3])
                            } else if bytes.len() == 16 {
                                // IPv6
                                let mut parts = Vec::new();
                                for chunk in bytes.chunks(2) {
                                    parts.push(format!(
                                        "{:x}",
                                        u16::from_be_bytes([chunk[0], chunk[1]])
                                    ));
                                }
                                format!("IP:{}", parts.join(":"))
                            } else {
                                format!("IP:<{} bytes>", bytes.len())
                            }
                        }
                        _ => format!("{:?}", gn),
                    })
                    .collect();
            }
        }
    }

    Vec::new()
}

/// Read and display all EFI info. Returns formatted output string.
pub fn read_efi_info(base_path: &str) -> io::Result<String> {
    let mut out = String::new();

    match read_secure_boot(base_path) {
        Ok(val) => out.push_str(&format!("SecureBoot: {}\n", val)),
        Err(e) => out.push_str(&format!("SecureBoot: error: {}\n", e)),
    }

    match read_boot_current(base_path) {
        Ok(val) => out.push_str(&format!("BootCurrent: Boot{:04X}\n", val)),
        Err(e) => out.push_str(&format!("BootCurrent: error: {}\n", e)),
    }

    match read_db(base_path) {
        Ok(certs) => {
            for (i, cert) in certs.iter().enumerate() {
                out.push_str(&format!("db[{}]: {} CN={}\n", i, cert.key_id, cert.cn));
                if !cert.sans.is_empty() {
                    out.push_str(&format!("db[{}] SAN: {}\n", i, cert.sans.join(", ")));
                }
            }
        }
        Err(e) => out.push_str(&format!("db: error: {}\n", e)),
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn test_data_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/efi")
    }

    #[test]
    fn test_efi_secure_boot() {
        let path = test_data_dir().join("SecureBoot-8be4df61-93ca-11d2-aa0d-00e098032b8c");
        let payload = read_efi_var_file(&path).unwrap();
        assert_eq!(payload.len(), 1);
        assert_eq!(payload[0], 1, "test data should show SecureBoot enabled");
    }

    #[test]
    fn test_efi_boot_current() {
        let path = test_data_dir().join("BootCurrent-8be4df61-93ca-11d2-aa0d-00e098032b8c");
        let payload = read_efi_var_file(&path).unwrap();
        let val = u16::from_le_bytes([payload[0], payload[1]]);
        assert_eq!(val, 3, "test data should show BootCurrent = 3");
    }

    #[test]
    fn test_efi_db() {
        let path = test_data_dir().join("db-d719b2cb-3d3a-4596-a3bc-dad00e67656f");
        let payload = read_efi_var_file(&path).unwrap();
        let certs = parse_esl(&payload).unwrap();
        assert_eq!(certs.len(), 1, "test db should contain exactly 1 cert");
        let cert = &certs[0];
        assert!(
            cert.cn.contains("webinf.info"),
            "CN should contain webinf.info, got: {}",
            cert.cn
        );
        assert!(!cert.key_id.is_empty(), "key_id should not be empty");
        eprintln!("db cert: {}", cert);
    }

    #[test]
    fn test_efi_secure_boot_off_and_on() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir
            .path()
            .join("SecureBoot-8be4df61-93ca-11d2-aa0d-00e098032b8c");
        for value in [0, 1] {
            fs::write(&path, [6, 0, 0, 0, value]).unwrap();
            assert_eq!(
                read_secure_boot(dir.path().to_str().unwrap()).unwrap(),
                value
            );
        }
    }

    #[test]
    fn test_efi_secure_boot_malformed() {
        let dir = tempfile::tempdir().unwrap();
        let var_path = dir
            .path()
            .join("SecureBoot-8be4df61-93ca-11d2-aa0d-00e098032b8c");
        for data in [
            &[6, 0][..],
            &[6, 0, 0, 0],
            &[6, 0, 0, 0, 2],
            &[6, 0, 0, 0, 0, 1],
        ] {
            fs::write(&var_path, data).unwrap();
            let err = read_secure_boot(dir.path().to_str().unwrap()).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        }
    }

    #[test]
    fn test_efi_secure_boot_missing_without_efivarfs_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        for path in [dir.path().to_owned(), dir.path().join("unmounted")] {
            let err = read_secure_boot(path.to_str().unwrap()).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::NotFound);
        }
    }

    #[test]
    fn test_efi_extract_partition_id() {
        let dir = tempfile::tempdir().unwrap();
        let base_path = dir.path().to_str().unwrap().to_string();

        // 1. Write BootCurrent = 3 (attrs=6, value=3 u16)
        let mut boot_current_data = vec![0x06, 0x00, 0x00, 0x00]; // attributes
        boot_current_data.extend_from_slice(&3u16.to_le_bytes());
        let bc_path = dir
            .path()
            .join("BootCurrent-8be4df61-93ca-11d2-aa0d-00e098032b8c");
        std::fs::write(&bc_path, &boot_current_data).unwrap();

        // 2. Write Boot0003
        let mut boot_var_data = vec![0x06, 0x00, 0x00, 0x00]; // attributes
                                                              // Payload of EFI_LOAD_OPTION starts:
                                                              // Attributes (4 bytes):
        boot_var_data.extend_from_slice(&[0x01, 0x00, 0x00, 0x00]);
        // FilePathListLength (2 bytes): 42 bytes (length of Hard Drive device path)
        boot_var_data.extend_from_slice(&42u16.to_le_bytes());
        // Description (null-terminated UTF-16): e.g. "B" (0x42 0x00), "o" (0x6F 0x00), "o" (0x6F 0x00), "t" (0x74 0x00), null (0x00 0x00)
        boot_var_data
            .extend_from_slice(&[0x42, 0x00, 0x6F, 0x00, 0x6F, 0x00, 0x74, 0x00, 0x00, 0x00]);
        // FilePathList (42 bytes of Hard Drive device path):
        // Type: 4, SubType: 1
        boot_var_data.push(0x04);
        boot_var_data.push(0x01);
        // Length: 42 (0x002A)
        boot_var_data.extend_from_slice(&42u16.to_le_bytes());
        // PartitionNumber: 101 (0x00000065)
        boot_var_data.extend_from_slice(&101u32.to_le_bytes());
        // PartitionStart: 8 bytes
        boot_var_data.extend_from_slice(&[0u8; 8]);
        // PartitionSize: 8 bytes
        boot_var_data.extend_from_slice(&[0u8; 8]);
        // Signature: 16 bytes
        boot_var_data.extend_from_slice(&[0u8; 16]);
        // PartitionFormat: 2 (GPT)
        boot_var_data.push(0x02);
        // SignatureType: 2 (GUID)
        boot_var_data.push(0x02);

        let b0003_path = dir
            .path()
            .join("Boot0003-8be4df61-93ca-11d2-aa0d-00e098032b8c");
        std::fs::write(&b0003_path, &boot_var_data).unwrap();

        // Run extraction
        let part_id = extract_boot_device_info(&base_path)
            .unwrap()
            .map(|info| info.partition_number);
        assert_eq!(part_id, Some(101));
    }

    #[test]
    fn test_efi_extract_boot_device_info() {
        let dir = tempfile::tempdir().unwrap();
        let base_path = dir.path().to_str().unwrap().to_string();

        // 1. Write BootCurrent = 3
        let mut boot_current_data = vec![0x06, 0x00, 0x00, 0x00];
        boot_current_data.extend_from_slice(&3u16.to_le_bytes());
        let bc_path = dir
            .path()
            .join("BootCurrent-8be4df61-93ca-11d2-aa0d-00e098032b8c");
        std::fs::write(&bc_path, &boot_current_data).unwrap();

        // 2. Write Boot0003 with a known GUID
        let mut boot_var_data = vec![0x06, 0x00, 0x00, 0x00];
        boot_var_data.extend_from_slice(&[0x01, 0x00, 0x00, 0x00]);
        boot_var_data.extend_from_slice(&42u16.to_le_bytes());
        boot_var_data
            .extend_from_slice(&[0x42, 0x00, 0x6F, 0x00, 0x6F, 0x00, 0x74, 0x00, 0x00, 0x00]);
        boot_var_data.push(0x04);
        boot_var_data.push(0x01);
        boot_var_data.extend_from_slice(&42u16.to_le_bytes());
        boot_var_data.extend_from_slice(&101u32.to_le_bytes()); // partition number
        boot_var_data.extend_from_slice(&[0u8; 8]); // partition start
        boot_var_data.extend_from_slice(&[0u8; 8]); // partition size
                                                    // GPT partition GUID in EFI byte order.
        let partition_guid = [
            0xaa, 0x11, 0xbb, 0x22, 0xcc, 0x33, 0xdd, 0x44, 0xee, 0x55, 0xff, 0x66, 0x77, 0x88,
            0x99, 0x00,
        ];
        boot_var_data.extend_from_slice(&partition_guid);
        boot_var_data.push(0x02); // PartitionFormat: GPT
        boot_var_data.push(0x02); // SignatureType: GUID

        let b0003_path = dir
            .path()
            .join("Boot0003-8be4df61-93ca-11d2-aa0d-00e098032b8c");
        std::fs::write(&b0003_path, &boot_var_data).unwrap();

        // Run extraction
        let info = extract_boot_device_info(&base_path).unwrap().unwrap();
        assert_eq!(info.partition_number, 101);
        assert_eq!(info.partition_guid, Some(partition_guid));
        assert_eq!(info.partition_format, 2); // GPT
        assert_eq!(
            info.partition_guid_uuid().as_deref(),
            Some("22bb11aa-33cc-44dd-ee55-ff6677889900")
        );
    }

    #[test]
    fn test_parse_esl_rejects_truncated_and_invalid_lists() {
        // Non-X.509 list extending past data.len() must fail instead of overrunning.
        let mut overrun = vec![0u8; 28];
        overrun[16..20].copy_from_slice(&64u32.to_le_bytes());
        assert!(parse_esl(&overrun).is_err());

        // X.509 list with header_size extending past list_size must fail.
        let mut bad_header = vec![0u8; 32];
        bad_header[..16].copy_from_slice(&EFI_CERT_X509_GUID);
        bad_header[16..20].copy_from_slice(&32u32.to_le_bytes());
        bad_header[20..24].copy_from_slice(&16u32.to_le_bytes());
        bad_header[24..28].copy_from_slice(&20u32.to_le_bytes());
        assert!(parse_esl(&bad_header).is_err());

        // X.509 list extending past data.len() must fail.
        let mut x509_overrun = vec![0u8; 32];
        x509_overrun[..16].copy_from_slice(&EFI_CERT_X509_GUID);
        x509_overrun[16..20].copy_from_slice(&64u32.to_le_bytes());
        x509_overrun[24..28].copy_from_slice(&32u32.to_le_bytes());
        assert!(parse_esl(&x509_overrun).is_err());

        // Zero list_size terminates cleanly with 0 certs.
        let zero_list = vec![0u8; 28];
        assert!(parse_esl(&zero_list).unwrap().is_empty());

        // Short non-zero list_size (< 28 bytes) must fail rather than advance into its own header.
        for short_size in [1u32, 27u32] {
            let mut short_list = vec![0u8; 28];
            short_list[16..20].copy_from_slice(&short_size.to_le_bytes());
            assert!(parse_esl(&short_list).is_err(), "size={short_size}");

            short_list[..16].copy_from_slice(&EFI_CERT_X509_GUID);
            assert!(parse_esl(&short_list).is_err(), "x509 size={short_size}");
        }
    }

    #[test]
    fn test_efi_extract_boot_device_info_mbr_and_end_node() {
        let dir = tempfile::tempdir().unwrap();
        let base_path = dir.path().to_str().unwrap();

        let mut bc = vec![0x06, 0x00, 0x00, 0x00];
        bc.extend_from_slice(&4u16.to_le_bytes());
        std::fs::write(dir.path().join("BootCurrent-8be4df61-93ca-11d2-aa0d-00e098032b8c"), bc)
            .unwrap();

        let write_boot0004 = |nodes: &[u8]| {
            let mut data = vec![0x06, 0x00, 0x00, 0x00];
            data.extend_from_slice(&[0x01, 0x00, 0x00, 0x00]);
            data.extend_from_slice(&(nodes.len() as u16).to_le_bytes());
            data.extend_from_slice(&[0x42, 0x00, 0x00, 0x00]); // "B\0"
            data.extend_from_slice(nodes);
            std::fs::write(dir.path().join("Boot0004-8be4df61-93ca-11d2-aa0d-00e098032b8c"), data)
                .unwrap();
        };

        // End-of-Device-Path node stops parsing before any trailing HD node.
        let mut ended = vec![0x7f, 0xff, 0x04, 0x00];
        let mut mbr_hd = vec![0x04, 0x01];
        mbr_hd.extend_from_slice(&42u16.to_le_bytes());
        mbr_hd.extend_from_slice(&2u32.to_le_bytes()); // partition_number
        mbr_hd.extend_from_slice(&[0u8; 8]);
        mbr_hd.extend_from_slice(&[0u8; 8]);
        mbr_hd.extend_from_slice(&0x1234_5678u32.to_le_bytes()); // MBR signature
        mbr_hd.extend_from_slice(&[0u8; 12]);
        mbr_hd.push(0x01); // MBR
        mbr_hd.push(0x01); // signature type MBR
        ended.extend_from_slice(&mbr_hd);
        write_boot0004(&ended);
        assert!(extract_boot_device_info(base_path).unwrap().is_none());

        // Truncated 25-byte HD node is ignored rather than misreading offset 24 as partition_format.
        let mut bad_hd = vec![0x04, 0x01];
        bad_hd.extend_from_slice(&25u16.to_le_bytes());
        bad_hd.extend_from_slice(&[0u8; 21]);
        write_boot0004(&bad_hd);
        assert!(extract_boot_device_info(base_path).unwrap().is_none());

        // Standard 42-byte MBR HD media device path parses cleanly.
        write_boot0004(&mbr_hd);
        let info = extract_boot_device_info(base_path).unwrap().unwrap();
        assert_eq!(info.partition_number, 2);
        assert_eq!(info.partition_format, 1);
        assert_eq!(info.partition_guid, None);
    }

    #[test]
    #[ignore] // Run on EFI system: cargo test test_efi_live -- --ignored
    fn test_efi_live() {
        let info = read_efi_info("/sys/firmware/efi/efivars").unwrap();
        eprintln!("{}", info);
    }
}

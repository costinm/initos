//! initos — Unified init tool: TPM2 unseal, fscrypt, verified boot, image mount.
//!
//! Subcommands:
//!   (no args)              As PID 1: full boot sequence. Otherwise: help.
//!   init-c [STATE]         Provision/resume fscrypt STATE, age recovery and
//!                          TPM sealing (default STATE: /z)
//!   console-login [--user NAME]  Password-authenticated /dev/console shell;
//!                          default root recovery, --user drops to an
//!                          existing account after authentication
//!   unseal [--dev|--secure] [--handle HANDLE]
//!                          Unseal TPM2 key via PCR SHA256:7 policy
//!   lock_tpm               Extend PCR 7 to prevent further unsealing
//!   tpm_clear [--lockout]  Re-provision the TPM, destroying owner/endorsement data
//!   primary                Create a TPM2 primary key and persist it, required for seal.
//!   seal [--dev|--secure] [--handle HANDLE] [--secret-file PATH]
//!                          Seal a key to TPM2 with PCR SHA256:7 policy.
//!                          Secret read from --secret-file PATH, INITOS_SECRET env, or stdin.
//!   fscrypt <PATH>         Check FSCRYPT_KEY env or prompt for key + add to filesystem keyring (unlock)
//!   fscrypt-setup <DIR>    Check FSCRYPT_KEY env or prompt for key + add to keyring + set encryption policy
//!   boot                   Full initrd boot sequence (mount, verify, switch_root)
//!   nixos-boot             Activate and exec the selected NixOS generation
//!   mount_slot <IMG> <DIR> Verify and mount an EROFS slot image
//!   verify <IMG>           Verify fsverity digest + .sig signature of an image
//!   verity-enable [--full] <DIR>  Enable fs-verity on digest-named CAS objects
//!   verity-provision <DIR> Trusted install: enable only, without digest checks
//!   efi                    Read EFI variables (SecureBoot, BootCurrent, db)
//!   export-trust [OUT_DIR] Export UEFI db + /z/c/initos/trust keys to OUT_DIR
//!                          (default /run/trust/cfs)
//!   encrypt [ARGS]         Encrypt stdin using age to x25519 recipients (args).
//!   decrypt [FILE] [-i KEY] [-o OUT]
//!                          Decrypt file or stdin using age with identity from KEY_FILE, KEY, or CLI
//!   recovery-encrypt [PUB_KEY] [--secret-file PATH]
//!                          Encrypt a secret for root-key CA/mesh/disk recovery
//!                          (when a host root key is installed). Secret read from
//!                          --secret-file PATH, INITOS_SECRET env, or stdin.
//!
//! Environment for initrd boot:
//!   INITOS_IMG       image path (default: /initos/initos.erofs, boot mode)
//!   INITOS_DATA      partition label (default: STATE, boot mode)
//!   INITOS_BOOT_DISK       boot disk device (set during boot, e.g. /dev/nvme0n1)
//!   INITOS_BOOT_PARTITION  boot partition device (set during boot, e.g. /dev/nvme0n1p101)

use std::env;
use std::io::{self, Read, Write};
use std::process;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let result = if args.len() < 2 {
        // No args: PID 1 → boot, otherwise help
        if process::id() == 1 {
            initos::boot::cmd_boot()
        } else {
            initos::cmd::print_help();
            Ok(())
        }
    } else {
        match args[1].as_str() {
            "init-c" => {
                if args.len() > 3 {
                    eprintln!("Usage: initos init-c [STATE]");
                    process::exit(1);
                }
                initos::boot::detect_verified_boot_strict().and_then(|secure| {
                    initos::state::init_c(
                        std::path::Path::new(args.get(2).map(String::as_str).unwrap_or("/z")),
                        secure,
                    )
                })
            }
            // Compatibility for operator/policy callers of the old CLI.
            // Only initos-login implements authentication.
            "console-login" => {
                use std::os::unix::process::CommandExt;
                Err(std::process::Command::new("/opt/initos/bin/initos-login")
                    .args(&args[2..])
                    .exec()
                    .into())
            }
            "unseal" => match parse_unseal_args(&args[2..]) {
                Ok((mode, handle)) => cmd_unseal(mode, handle),
                Err(e) => {
                    eprintln!("{}", e);
                    eprintln!("Usage: initos unseal [--dev|--secure] [--handle HANDLE]");
                    process::exit(1);
                }
            },
            "lock_tpm" => cmd_lock_tpm(),
            "tpm_clear" => cmd_tpm_clear(&args[2..]),
            "primary" => cmd_primary(),
            "seal" => {
                let (mode, handle, secret_file) = match parse_seal_args(&args[2..]) {
                    Ok(parsed) => parsed,
                    Err(e) => {
                        eprintln!("{}", e);
                        eprintln!("Usage: initos seal [--dev|--secure] [--handle HANDLE] [--secret-file PATH]");
                        process::exit(1);
                    }
                };
                match read_secret_input(secret_file.as_deref()) {
                    Ok(mut secret) if !secret.is_empty() => {
                        let res = cmd_seal(&secret, mode, handle);
                        initos::cmd::zeroize_string(&mut secret);
                        res
                    }
                    Ok(mut secret) => {
                        initos::cmd::zeroize_string(&mut secret);
                        eprintln!("initos: seal secret is empty (provide via --secret-file PATH, INITOS_SECRET env, or stdin)");
                        process::exit(1);
                    }
                    Err(e) => {
                        eprintln!("initos: failed to read secret: {}", e);
                        process::exit(1);
                    }
                }
            }
            "fscrypt" => {
                if args.len() < 3 {
                    eprintln!("Usage: initos fscrypt <MOUNTPOINT>");
                    process::exit(1);
                }
                cmd_fscrypt(&args[2])
            }
            "fscrypt-setup" => {
                if args.len() < 3 {
                    eprintln!("Usage: initos fscrypt-setup <DIR>");
                    process::exit(1);
                }
                cmd_fscrypt_setup(&args[2])
            }
            "boot" => initos::boot::cmd_boot(),
            "nixos-boot" => {
                if args.len() != 2 {
                    eprintln!("Usage: initos nixos-boot");
                    process::exit(1);
                }
                initos::nixos_boot::boot()
            }
            "verify" => {
                if args.len() < 3 {
                    eprintln!("Usage: initos verify <IMAGE>");
                    process::exit(1);
                }
                cmd_verify(&args[2])
            }
            "verity-provision" => {
                if args.len() != 3 {
                    eprintln!("Usage: initos verity-provision <OBJECTS_DIR>");
                    process::exit(1);
                }
                initos::verity::provision_tree(std::path::Path::new(&args[2])).map_err(Into::into)
            }
            "verity-enable" => {
                match args[2..]
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .as_slice()
                {
                    ["--full", dir] if !dir.starts_with('-') => {
                        initos::verity::enable_store_verity_full(std::path::Path::new(dir)).map(
                            |()| eprintln!("initos: digest store enabled + validated: {}", dir),
                        )
                    }
                    [dir] if !dir.starts_with('-') => {
                        initos::verity::enable_store_verity(std::path::Path::new(dir)).map(|()| {
                            eprintln!("initos: digest store enabled + validated: {}", dir)
                        })
                    }
                    _ => {
                        eprintln!("Usage: initos verity-enable [--full] <OBJECTS_DIR>");
                        process::exit(1);
                    }
                }
            }
            "mount_slot" => {
                if args.len() < 4 {
                    eprintln!("Usage: initos mount_slot <IMAGE.erofs> <TARGET_DIR>");
                    process::exit(1);
                }
                cmd_mount_slot(&args[2], &args[3])
            }
            "efi" => cmd_efi(),
            "export-trust" => {
                if args.len() > 3 {
                    eprintln!("Usage: initos export-trust [OUT_DIR]");
                    process::exit(1);
                }
                let out_dir = args.get(2).map(String::as_str).unwrap_or("/run/trust/cfs");
                cmd_export_trust(out_dir)
            }
            "encrypt" => initos::cmd::cmd_encrypt(),
            "decrypt" => initos::cmd::cmd_decrypt(),
            "recovery-encrypt" => {
                let (pub_key, secret_file) = match parse_recovery_encrypt_args(&args[2..]) {
                    Ok(parsed) => parsed,
                    Err(e) => {
                        eprintln!("{}", e);
                        eprintln!(
                            "Usage: initos recovery-encrypt [PUB_KEY_B64] [--secret-file PATH]"
                        );
                        process::exit(1);
                    }
                };
                match read_secret_input(secret_file.as_deref()) {
                    Ok(mut secret) if !secret.is_empty() => {
                        let res = initos::cmd::cmd_recovery_encrypt(&secret, &pub_key);
                        initos::cmd::zeroize_string(&mut secret);
                        res
                    }
                    Ok(mut secret) => {
                        initos::cmd::zeroize_string(&mut secret);
                        eprintln!("initos: recovery secret is empty (provide via --secret-file PATH, INITOS_SECRET env, or stdin)");
                        process::exit(1);
                    }
                    Err(e) => {
                        eprintln!("initos: failed to read secret: {}", e);
                        process::exit(1);
                    }
                }
            }
            "help" | "--help" | "-h" => {
                initos::cmd::print_help();
                Ok(())
            }
            other => {
                eprintln!("Unknown command: {}", other);
                initos::cmd::print_help();
                process::exit(1);
            }
        }
    };
    if let Err(e) = result {
        eprintln!("initos: {}", e);
        process::exit(1);
    }
}

// ─── Subcommands ────────────────────────────────────────────────────────────

/// Clear the TPM using platform authorization, or lockout authorization.
fn cmd_tpm_clear(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let mut auth_handle = 0x4000_000C; // TPM_RH_PLATFORM
    for arg in args {
        match arg.as_str() {
            "--lockout" => auth_handle = 0x4000_000A, // TPM_RH_LOCKOUT
            _ => {
                eprintln!("Unknown argument: {}", arg);
                eprintln!("Usage: initos tpm_clear [--lockout]");
                process::exit(1);
            }
        }
    }
    eprintln!("initos: warning: clearing the TPM destroys owner/endorsement auths, NV indices and sealed objects");
    let mut dev = initos::tpm2::open()?;
    initos::tpm2::clear_tpm(&mut dev, auth_handle)?;
    eprintln!("initos: TPM cleared");
    Ok(())
}

/// Extend PCR 7 with random data to prevent other applications from unsealing
/// the key in the same boot session.
fn cmd_lock_tpm() -> Result<(), Box<dyn std::error::Error>> {
    let mut dev = initos::tpm2::open()?;
    initos::tpm2::pcr_extend(&mut dev, 7)?;
    eprintln!("initos: PCR 7 extended (sealed against further unseal)");
    Ok(())
}

/// Unseal and print to stdout.
fn cmd_unseal(mode: SealMode, handle: Option<u32>) -> Result<(), Box<dyn std::error::Error>> {
    let mut secret = match handle {
        Some(handle) => initos::state::unseal_key_from_handle(handle, mode.prefix(), mode.name())?,
        None => initos::state::unseal_key(mode.is_secure())?,
    };
    let write_res = io::stdout().write_all(&secret);
    initos::cmd::zeroize_bytes(&mut secret);
    write_res?;
    Ok(())
}

/// Fscrypt unlock: get key, add to filesystem keyring.
fn cmd_fscrypt(mountpoint: &str) -> Result<(), Box<dyn std::error::Error>> {
    let mut key = initos::cmd::get_fscrypt_key()?;
    let add_res = initos::fscrypt::add_key(mountpoint, &key);
    initos::cmd::zeroize_bytes(&mut key);
    let identifier = add_res?;
    eprintln!(
        "initos: fscrypt key added (id={}) on {}",
        initos::fscrypt::hex(&identifier),
        mountpoint
    );
    Ok(())
}

/// Fscrypt setup: get key (env or prompt), add to keyring, set v2 policy on empty directory.
fn cmd_fscrypt_setup(dir: &str) -> Result<(), Box<dyn std::error::Error>> {
    let mut key = initos::cmd::get_fscrypt_key()?;
    let add_res = initos::fscrypt::add_key(dir, &key);
    initos::cmd::zeroize_bytes(&mut key);
    let identifier = add_res?;
    eprintln!(
        "initos: fscrypt key added (id={})",
        initos::fscrypt::hex(&identifier)
    );

    initos::fscrypt::set_policy(dir, &identifier)?;
    eprintln!("initos: fscrypt policy set on {}", dir);
    Ok(())
}

/// Primary: create RSA-2048 storage primary key, persist at 0x81000000, save handle.
fn cmd_primary() -> Result<(), Box<dyn std::error::Error>> {
    let mut dev = initos::tpm2::open()?;

    let transient = initos::tpm2::create_primary(&mut dev)?;
    eprintln!("initos: primary transient=0x{:08X}", transient);

    let persistent = initos::tpm2::DEFAULT_PRIMARY_HANDLE;
    initos::tpm2::try_evict_persistent(&mut dev, persistent);
    let evict_res = initos::tpm2::evict_control(&mut dev, transient, persistent);
    let flush_res = initos::tpm2::flush_context(&mut dev, transient);
    evict_res?;
    flush_res?;
    eprintln!("initos: persisted primary at 0x{:08X}", persistent);
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
enum SealMode {
    Dev,
    Secure,
}

impl SealMode {
    fn is_secure(&self) -> bool {
        matches!(self, SealMode::Secure)
    }

    fn persistent_handle(&self) -> u32 {
        match self {
            SealMode::Dev => initos::tpm2::DEFAULT_SEALED_HANDLE_DEV,
            SealMode::Secure => initos::tpm2::DEFAULT_SEALED_HANDLE_SECURE,
        }
    }

    fn prefix(&self) -> &'static [u8] {
        match self {
            SealMode::Dev => b"devc:",
            SealMode::Secure => b"secc:",
        }
    }

    fn name(&self) -> &'static str {
        match self {
            SealMode::Dev => "dev",
            SealMode::Secure => "secure",
        }
    }
}

fn parse_unseal_args(args: &[String]) -> Result<(SealMode, Option<u32>), String> {
    let mut mode = None;
    let mut handle = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--secure" => mode = Some(SealMode::Secure),
            "--dev" => mode = Some(SealMode::Dev),
            "--handle" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "--handle requires a value".to_string())?;
                handle = Some(parse_tpm_handle(value)?);
            }
            other => return Err(format!("unexpected unseal argument: {}", other)),
        }
        i += 1;
    }
    Ok((mode.map_or_else(detect_seal_mode, Ok)?, handle))
}

fn parse_seal_args(args: &[String]) -> Result<(SealMode, Option<u32>, Option<String>), String> {
    let mut mode = None;
    let mut handle = None;
    let mut secret_file: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--secure" => mode = Some(SealMode::Secure),
            "--dev" => mode = Some(SealMode::Dev),
            "--handle" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "--handle requires a value".to_string())?;
                handle = Some(parse_tpm_handle(value)?);
            }
            "--secret-file" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "--secret-file requires a value".to_string())?;
                secret_file = Some(value.to_string());
            }
            value if value.starts_with('-') => {
                return Err(format!("unexpected seal argument: {}", value));
            }
            value => {
                return Err(format!(
                    "seal no longer accepts SECRET as a positional argument (visible in /proc/cmdline and shell history); use --secret-file PATH, INITOS_SECRET env, or stdin: got '{}'",
                    value
                ));
            }
        }
        i += 1;
    }

    Ok((mode.map_or_else(detect_seal_mode, Ok)?, handle, secret_file))
}

fn strip_trailing_line_endings(buf: &mut String) {
    while buf.ends_with('\n') || buf.ends_with('\r') {
        buf.pop();
    }
}

/// Read secret material from --secret-file PATH, INITOS_SECRET env, or stdin.
/// Never from argv — secrets on the command line are visible via /proc and shell history.
fn read_secret_input(secret_file: Option<&str>) -> Result<String, Box<dyn std::error::Error>> {
    if let Some(path) = secret_file {
        let mut buf = if path == "-" {
            let mut s = String::new();
            io::stdin().read_to_string(&mut s)?;
            s
        } else {
            std::fs::read_to_string(path)?
        };
        strip_trailing_line_endings(&mut buf);
        return Ok(buf);
    }
    if let Ok(secret) = env::var("INITOS_SECRET") {
        if !secret.is_empty() {
            return Ok(secret);
        }
    }
    let mut buf = String::new();
    io::stdin().read_to_string(&mut buf)?;
    strip_trailing_line_endings(&mut buf);
    Ok(buf)
}

fn parse_tpm_handle(value: &str) -> Result<u32, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err("TPM handle is empty".to_string());
    }

    let hex = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .unwrap_or(trimmed);
    if !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!("bad TPM handle '{}': expected hex", value));
    }

    let parsed =
        u32::from_str_radix(hex, 16).map_err(|e| format!("bad TPM handle '{}': {}", value, e))?;
    let handle = if !trimmed.starts_with("0x") && !trimmed.starts_with("0X") && hex.len() <= 4 {
        0x8100_0000 | parsed
    } else {
        parsed
    };
    if !(0x8100_0000..=0x81FF_FFFF).contains(&handle) {
        return Err(format!(
            "bad TPM handle 0x{:08X}: expected persistent handle 0x81000000..0x81FFFFFF",
            handle
        ));
    }
    Ok(handle)
}

fn parse_recovery_encrypt_args_with_env(
    args: &[String],
    env_pub_key: Option<String>,
) -> Result<(String, Option<String>), String> {
    let mut pub_key: Option<String> = None;
    let mut secret_file: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--secret-file" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "--secret-file requires a value".to_string())?;
                secret_file = Some(value.to_string());
            }
            value if value.starts_with('-') => {
                return Err(format!("unexpected recovery-encrypt argument: {}", value));
            }
            value => {
                if pub_key.is_some() {
                    return Err(
                        "recovery-encrypt accepts at most one PUB_KEY_B64 argument".to_string()
                    );
                }
                pub_key = Some(value.to_string());
            }
        }
        i += 1;
    }

    let pub_key = pub_key
        .or_else(|| env_pub_key.filter(|v| !v.is_empty()))
        .ok_or_else(|| "PUB_KEY_B64 argument or INITOS_PUB_KEY is required".to_string())?;
    Ok((pub_key, secret_file))
}

/// Parse recovery-encrypt args: optional PUB_KEY_B64 (positional) + --secret-file.
/// The secret itself is never taken from argv.
fn parse_recovery_encrypt_args(args: &[String]) -> Result<(String, Option<String>), String> {
    parse_recovery_encrypt_args_with_env(args, env::var("INITOS_PUB_KEY").ok())
}

fn detect_seal_mode_at(base_path: &str) -> Result<SealMode, String> {
    match initos::efi::read_secure_boot(base_path) {
        Ok(value) if value != 0 => {
            eprintln!("initos: EFI SecureBoot={} using secure TPM handle", value);
            Ok(SealMode::Secure)
        }
        Ok(value) => {
            eprintln!("initos: EFI SecureBoot={} using dev TPM handle", value);
            Ok(SealMode::Dev)
        }
        Err(e) => Err(format!(
            "failed to read EFI SecureBoot from {}: {} (pass --dev or --secure explicitly)",
            base_path, e
        )),
    }
}

fn detect_seal_mode() -> Result<SealMode, String> {
    let base_path =
        env::var("INITOS_EFI_PATH").unwrap_or_else(|_| "/sys/firmware/efi/efivars".to_string());
    detect_seal_mode_at(&base_path)
}

/// Seal: create policy digest, create sealed object, load, and persist at fixed handle.
fn cmd_seal(
    secret: &str,
    mode: SealMode,
    handle: Option<u32>,
) -> Result<(), Box<dyn std::error::Error>> {
    let primary = initos::tpm2::DEFAULT_PRIMARY_HANDLE;
    let persistent = handle.unwrap_or_else(|| mode.persistent_handle());
    eprintln!("initos: seal under primary=0x{:08X}", primary);

    let mut dev = initos::tpm2::open()?;
    initos::state::seal_to_handle(
        &mut dev,
        primary,
        secret.as_bytes(),
        mode.prefix(),
        persistent,
        true,
    )?;
    eprintln!(
        "initos: persisted {} sealed at 0x{:08X}",
        mode.name(),
        persistent
    );
    Ok(())
}

// ─── Verify / Mount ────────────────────────────────────────────────────────

/// Verify the fsverity digest + signature of an image.
///
/// Intentional trust order: when `INITOS_PUB_KEY` is set (e.g., via a signed
/// kernel config), Ed25519 verification takes priority over UEFI `db`.
fn cmd_verify(img: &str) -> Result<(), Box<dyn std::error::Error>> {
    let pub_key = env::var("INITOS_PUB_KEY").unwrap_or_default();
    initos::boot::verify_image_trusted(img, &pub_key, true)?;
    eprintln!("initos: VERIFIED OK: {}", img);
    Ok(())
}

/// Verify a slot payload image and mount it read-only via Linux >= 6.15 direct
/// file-backed EROFS (Design B: nvidia-compute.erofs -> /run/opengl-driver).
/// One atomic mechanism in Rust so shell/systemd glue only names image + target.
/// Verification follows the boot.rs trust rules: `INITOS_PUB_KEY` overrides
/// UEFI `db` when set; otherwise UEFI db applies in verified boot and
/// development mode passes through. Verification and mounting share one opened fd.
fn cmd_mount_slot(img: &str, target: &str) -> Result<(), Box<dyn std::error::Error>> {
    let pub_key = env::var("INITOS_PUB_KEY").unwrap_or_default();
    let verified_boot = initos::boot::detect_verified_boot_strict()?;
    let img_file = initos::boot::verify_image_trusted_open(img, &pub_key, verified_boot)?;

    if std::fs::read_to_string("/proc/mounts")
        .map(|mounts| {
            mounts
                .lines()
                .any(|l| l.split_whitespace().nth(1) == Some(target))
        })
        .unwrap_or(false)
    {
        eprintln!("initos: {} already mounted at {}", img, target);
        return Ok(());
    }

    std::fs::create_dir_all(target)?;
    initos::mount::mount_erofs_file(img_file, target).map_err(|e| -> Box<dyn std::error::Error> {
        format!("initos: mount {} at {}: {}", img, target, e).into()
    })?;
    eprintln!("initos: verified {} and mounted at {}", img, target);
    Ok(())
}

/// Read and display EFI variables.
fn cmd_efi() -> Result<(), Box<dyn std::error::Error>> {
    let base_path =
        env::var("INITOS_EFI_PATH").unwrap_or_else(|_| "/sys/firmware/efi/efivars".to_string());
    let info = initos::efi::read_efi_info(&base_path)?;
    print!("{}", info);
    Ok(())
}

/// Export UEFI db certs and encrypted STATE trust keys into `out_dir` (`/run/trust/cfs`).
fn cmd_export_trust(out_dir: &str) -> Result<(), Box<dyn std::error::Error>> {
    let efi_base =
        env::var("INITOS_EFI_PATH").unwrap_or_else(|_| "/sys/firmware/efi/efivars".to_string());
    let state_trust =
        env::var("INITOS_TRUST_DIR").unwrap_or_else(|_| "/z/c/initos/trust".to_string());
    let pub_key = env::var("INITOS_PUB_KEY").unwrap_or_default();
    let count = initos::boot::export_cfs_trust(
        std::path::Path::new(out_dir),
        &efi_base,
        Some(std::path::Path::new(&state_trust)),
        &pub_key,
    )?;
    if count == 0 {
        return Err("no trusted keys found in UEFI db or state trust directory".into());
    }
    eprintln!("initos: exported {count} trust key(s) to {out_dir}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_seal_mode_at_fails_closed_when_efivars_missing() {
        let dir = tempfile::tempdir().unwrap();
        assert!(detect_seal_mode_at(dir.path().to_str().unwrap()).is_err());

        let sb = dir
            .path()
            .join("SecureBoot-8be4df61-93ca-11d2-aa0d-00e098032b8c");
        std::fs::write(&sb, [6, 0, 0, 0, 0]).unwrap();
        assert_eq!(
            detect_seal_mode_at(dir.path().to_str().unwrap()).unwrap(),
            SealMode::Dev
        );
        std::fs::write(&sb, [6, 0, 0, 0, 1]).unwrap();
        assert_eq!(
            detect_seal_mode_at(dir.path().to_str().unwrap()).unwrap(),
            SealMode::Secure
        );
    }

    #[test]
    fn recovery_encrypt_parser_returns_err_instead_of_exiting() {
        assert!(parse_recovery_encrypt_args_with_env(&[], None).is_err());
        assert!(parse_recovery_encrypt_args_with_env(&[], Some(String::new())).is_err());
        assert!(parse_recovery_encrypt_args_with_env(&["-x".into()], Some("k".into())).is_err());
        assert_eq!(
            parse_recovery_encrypt_args_with_env(&["--secret-file".into(), "f".into()], Some("k".into()))
                .unwrap(),
            ("k".into(), Some("f".into()))
        );
    }

    #[test]
    fn strip_trailing_line_endings_preserves_spaces() {
        let mut s = "secret \t\r\n".to_string();
        strip_trailing_line_endings(&mut s);
        assert_eq!(s, "secret \t");
    }

    #[test]
    fn seal_and_unseal_parsers_accept_explicit_mode_without_efi() {
        assert_eq!(
            parse_unseal_args(&["--dev".into()]).unwrap(),
            (SealMode::Dev, None)
        );
        assert_eq!(
            parse_seal_args(&["--secure".into(), "--handle".into(), "1003".into()]).unwrap(),
            (SealMode::Secure, Some(0x8100_1003), None)
        );
        assert!(parse_seal_args(&["-x".into()]).is_err());
    }
}

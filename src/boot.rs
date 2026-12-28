//! PID 1 boot sequence and initrd image handling.
//!
//! Keep the installed boot contract in the notes repository in sync when changing boot
//! environment variables, paths, mount order, or switch-root behavior.

use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process;
use std::thread;
use std::time::{Duration, Instant};

use crate::boot_log;

// Mirror boot diagnostics, not authentication input or distro child output.
macro_rules! eprintln {
    ($($arg:tt)*) => {
        $crate::boot_eprintln!($($arg)*)
    };
}

#[path = "root_menu.rs"]
pub(crate) mod root_menu;
#[path = "boot_mesh.rs"]
mod boot_mesh;
#[path = "boot_handoff.rs"]
pub(crate) mod boot_handoff;

/// Ensure `/z/initos/<next>` exists without writing ephemeral links to `/z/initos`.
fn ensure_next_slot_dir(state: &Path, partition: Option<u32>) -> io::Result<()> {
    let base = state.join("initos");
    let next = match partition {
        Some(101) => "102",
        Some(102) => "101",
        _ => return Ok(()),
    };
    if !base.is_dir() {
        return Ok(());
    }
    let next_dir = base.join(next);
    if fs::symlink_metadata(&next_dir).is_err() {
        fs::create_dir(&next_dir)?;
    }
    Ok(())
}

fn publish_runtime_symlink(dir: &Path, name: &str, target: &Path) {
    let link = dir.join(name);
    match fs::remove_file(&link) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => {
            eprintln!("initos: could not clear {}: {e}", link.display());
            return;
        }
    }
    if let Err(err) = std::os::unix::fs::symlink(target, &link) {
        eprintln!("initos: could not link {} -> {}: {err}", link.display(), target.display());
    }
}

fn publish_boot_links(
    root: &Path,
    partition: Option<u32>,
    boot_partition: Option<&Path>,
    verified: bool,
) {
    let dir = root.join("run/initos");
    if let Err(err) = fs::create_dir_all(&dir) {
        eprintln!("initos: could not create {}: {err}", dir.display());
        return;
    }
    if verified {
        if let Err(err) = fs::write(dir.join("verified"), b"1\n") {
            eprintln!("initos: could not write verified: {err}");
        }
    }
    let Some((cur, next)) = (match partition {
        Some(101) => Some((101u32, 102u32)),
        Some(102) => Some((102u32, 101u32)),
        _ => None,
    }) else {
        return;
    };
    publish_runtime_symlink(&dir, "current", Path::new(&format!("/z/initos/{cur}")));
    publish_runtime_symlink(&dir, "next", Path::new(&format!("/z/initos/{next}")));
    for (name, val) in [
        ("current-bootnum", format!("0{cur}\n")),
        ("next-bootnum", format!("0{next}\n")),
    ] {
        if let Err(err) = fs::write(dir.join(name), val.as_bytes()) {
            eprintln!("initos: could not write {name}: {err}");
        }
    }
    if let Some(esp) = boot_partition {
        if let Some(prefix) = esp.to_string_lossy().strip_suffix(&cur.to_string()) {
            publish_runtime_symlink(&dir, "current-esp", esp);
            publish_runtime_symlink(&dir, "next-esp", Path::new(&format!("{prefix}{next}")));
        }
    }
}

fn is_lower_hex_key_id(name: &str) -> bool {
    name.len() == 16 && name.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Export validated CFS trust keys into `out_dir` (typically `/run/trust/cfs`) from:
/// 1. UEFI `db` RSA X.509 certificates (`efi_base_path`)
/// 2. `INITOS_PUB_KEY` (`pub_key`, when non-empty)
/// 3. Encrypted STATE trust directory (`state_trust_dir`, typically `/z/c/initos/trust`)
///
/// Leaves `out_dir` absent when zero valid keys are found so non-EFI systems are
/// not stuck with an empty `/run/trust/cfs` directory.
pub fn export_cfs_trust(
    out_dir: &Path,
    efi_base_path: &str,
    state_trust_dir: Option<&Path>,
    pub_key: &str,
) -> io::Result<usize> {
    use std::collections::BTreeMap;
    use std::io::{Read, Write};
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    const MAX_TRUST_KEY_BYTES: u64 = 65536;
    let mut keys: BTreeMap<String, (Vec<u8>, &'static str)> = BTreeMap::new();

    match crate::efi::read_db_der(efi_base_path) {
        Ok(certs) => {
            for (cert, der) in certs {
                if !cert.rsa_pkcs1_der.is_empty() && is_lower_hex_key_id(&cert.key_id) {
                    keys.insert(cert.key_id, (der, "uefi-db"));
                }
            }
        }
        Err(e) => {
            eprintln!("initos: could not read UEFI db from {efi_base_path}: {e}");
        }
    }

    let trimmed_pub = pub_key.trim();
    if !trimmed_pub.is_empty() {
        match cfs_sig::verify::parse_trusted_public_key(trimmed_pub.as_bytes()) {
            Ok(parsed) => {
                keys.entry(parsed.key_id().to_owned())
                    .or_insert_with(|| (format!("{trimmed_pub}\n").into_bytes(), "INITOS_PUB_KEY"));
            }
            Err(e) => {
                eprintln!("initos: ignoring invalid INITOS_PUB_KEY for cfs trust: {e}");
            }
        }
    }

    if let Some(dir) = state_trust_dir {
        let mut usable = true;
        if let Some(parent) = dir.parent() {
            if let Ok(meta) = fs::symlink_metadata(parent) {
                if meta.file_type().is_symlink() {
                    eprintln!(
                        "initos: warning: refusing symlinked state trust parent {}",
                        parent.display()
                    );
                    usable = false;
                }
            }
        }
        if usable {
            match fs::symlink_metadata(dir) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => usable = false,
                Err(e) => {
                    eprintln!(
                        "initos: warning: could not inspect state trust dir {}: {e}",
                        dir.display()
                    );
                    usable = false;
                }
                Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
                    eprintln!(
                        "initos: warning: refusing non-directory or symlinked state trust dir {}",
                        dir.display()
                    );
                    usable = false;
                }
                Ok(_) => {}
            }
        }
        if usable {
            let entries = fs::read_dir(dir)?;
            for entry in entries {
                let entry = match entry {
                    Ok(e) => e,
                    Err(e) => {
                        eprintln!("initos: warning: skipping unreadable trust entry: {e}");
                        continue;
                    }
                };
                let os_name = entry.file_name();
                let Some(name) = os_name.to_str() else {
                    eprintln!("initos: warning: skipping non-UTF-8 trust entry in {}", dir.display());
                    continue;
                };
                if !is_lower_hex_key_id(name) {
                    eprintln!("initos: warning: skipping invalid trust key filename: {name}");
                    continue;
                }
                let path = entry.path();
                let file = match fs::OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
                    .open(&path)
                {
                    Ok(f) => f,
                    Err(e) => {
                        eprintln!("initos: warning: skipping trust key {}: {e}", path.display());
                        continue;
                    }
                };
                let meta = match file.metadata() {
                    Ok(m) if m.is_file() => m,
                    _ => {
                        eprintln!("initos: warning: skipping non-regular trust key {}", path.display());
                        continue;
                    }
                };
                if meta.len() > MAX_TRUST_KEY_BYTES {
                    eprintln!("initos: warning: skipping oversized trust key {}", path.display());
                    continue;
                }
                let mut bytes = Vec::new();
                if let Err(e) = file.take(MAX_TRUST_KEY_BYTES + 1).read_to_end(&mut bytes) {
                    eprintln!("initos: warning: skipping unreadable trust key {}: {e}", path.display());
                    continue;
                }
                if bytes.len() as u64 > MAX_TRUST_KEY_BYTES {
                    eprintln!("initos: warning: skipping oversized trust key {}", path.display());
                    continue;
                }
                let parsed = match cfs_sig::verify::parse_trusted_public_key(&bytes) {
                    Ok(p) => p,
                    Err(e) => {
                        eprintln!("initos: warning: skipping invalid trust key {}: {e}", path.display());
                        continue;
                    }
                };
                if parsed.key_id() != name {
                    eprintln!(
                        "initos: warning: skipping trust key {} (content key_id={} != filename)",
                        path.display(),
                        parsed.key_id()
                    );
                    continue;
                }
                keys.entry(name.to_owned())
                    .or_insert((bytes, "state-trust"));
            }
        }
    }

    if keys.is_empty() {
        return Ok(0);
    }

    if let Ok(meta) = fs::symlink_metadata(out_dir) {
        if meta.file_type().is_symlink() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("refusing symlinked trust output dir: {}", out_dir.display()),
            ));
        }
    }
    fs::create_dir_all(out_dir)?;
    fs::set_permissions(out_dir, fs::Permissions::from_mode(0o755))?;

    for (key_id, (bytes, source)) in &keys {
        let tmp = out_dir.join(format!(".tmp.{key_id}"));
        let dest = out_dir.join(key_id);
        let write_res = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o644)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&tmp)
            .and_then(|mut f| f.write_all(bytes))
            .and_then(|()| fs::rename(&tmp, &dest));
        if let Err(e) = write_res {
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }
        eprintln!("initos: exported trust key {key_id} ({source})");
    }

    for entry in fs::read_dir(out_dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            continue;
        }
        let name = entry.file_name();
        if let Some(s) = name.to_str() {
            if s.starts_with(".tmp.") || keys.contains_key(s) {
                continue;
            }
        }
        fs::remove_file(entry.path())?;
    }

    Ok(keys.len())
}

// Update hints must never make an otherwise bootable root unavailable.
fn ensure_next_slot_dir_best_effort(state: &Path, partition: Option<u32>) {
    if let Err(e) = ensure_next_slot_dir(state, partition) {
        eprintln!("initos: {}", e);
    }
}

fn allow_dev_fallback(verified_boot: Option<bool>) -> bool {
    matches!(verified_boot, Some(false))
}

fn boot_objects(state_mount: &str) -> PathBuf {
    Path::new(state_mount).join("initos/boot-cfs/objects")
}

fn boot_image_candidates(state_mount: &str, name: &str, slot: Option<u32>) -> Vec<PathBuf> {
    let base = Path::new(state_mount).join("initos");
    match slot {
        Some(slot) => vec![base.join(slot.to_string()).join(name)],
        None => vec![base.join(name)],
    }
}

fn root_image_path(
    state_mount: &str,
    img: &str,
    slot: Option<u32>,
    verified_boot: bool,
) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let requested = Path::new(state_mount).join(img.trim_start_matches('/'));
    let name = requested.file_name().ok_or("root image has no file name")?;
    if let Some(slot) = slot {
        let base = if img.starts_with("/initos/") {
            Path::new(state_mount).join("initos").join(name)
        } else {
            requested.clone()
        };
        if let Some(path) = check_partitioned_image(&base, slot, verified_boot)? {
            return Ok(path);
        }
        if img.starts_with("/initos/") {
            return Err(format!(
                "slot {slot} boot image missing at {}",
                partitioned_image_path(&base, slot)
                    .unwrap_or(base)
                    .display()
            )
            .into());
        }
    }
    if img.starts_with("/initos/") {
        if let Some(path) = boot_image_candidates(state_mount, &name.to_string_lossy(), None)
            .into_iter()
            .find(|p| p.is_file())
        {
            return Ok(path);
        }
    }
    Ok(requested)
}

fn valid_mnt_stem(stem: &str) -> bool {
    !stem.is_empty()
        && !stem.starts_with('.')
        && !stem.contains('/')
        && !stem.contains('\0')
        && !matches!(stem, "initos" | "firmware" | "modules")
}

/// Stage the INITOS_IMG root image read-only under /mnt when it did not
/// win the root mount (a distro ROOTA is the live root). Composefs images
/// get the full metadata + digest-store overlay view (upperless, ro);
/// plain erofs images use direct file-backed EROFS mounting. This gives the
/// machine-local init script (or an operator) a verified, browsable OS image
/// to chroot into or cut over from, without changing what is actually booted.
///
/// Staging is NEVER fatal: a missing image, a bad signature or a mount
/// refusal only warns. Nothing executes from the staged view unless the
/// operator decides it should.
fn stage_root_image(
    state_mount: &str,
    root_mount: &str,
    live_root: Option<&std::path::Path>,
    verified_boot: bool,
    slot: Option<u32>,
    pub_key: &str,
) {
    let img = match env::var("INITOS_IMG") {
        Ok(v) if v != "/initos/initos.erofs" => v,
        _ => return,
    };
    let file_name = Path::new(img.trim_start_matches('/'))
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    if file_name.is_empty() {
        return;
    }
    let image = match boot_image_candidates(state_mount, &file_name, slot)
        .into_iter()
        .find(|p| p.is_file())
    {
        Some(p) => p,
        None => {
            eprintln!(
                "initos: INITOS_IMG {} not found on state - nothing staged",
                img
            );
            return;
        }
    };
    let image_str = match image.to_str() {
        Some(s) => s,
        None => return,
    };
    if live_root == Some(image.as_path()) {
        // INITOS_IMG won the root mount already - nothing to stage.
        return;
    }
    let image_file = match verify_image_trusted_open(image_str, pub_key, verified_boot) {
        Ok(file) => file,
        Err(e) => {
            eprintln!(
                "initos: staged image {} not verified - skipping staging: {}",
                image.display(),
                e
            );
            return;
        }
    };

    let stem = file_name.strip_suffix(".composefs").unwrap_or(&file_name);
    if !valid_mnt_stem(stem) {
        eprintln!(
            "initos: invalid staged image stem {:?} - skipping staging",
            stem
        );
        return;
    }
    let target = Path::new(root_mount).join("mnt").join(stem);
    if target.symlink_metadata().is_ok() {
        eprintln!(
            "initos: staged target {} already exists - skipping staging",
            target.display()
        );
        return;
    }
    let target_str = match target.to_str() {
        Some(s) => s,
        None => return,
    };

    let result = if file_name.ends_with(".composefs") {
        let objects = boot_objects(state_mount);
        if !objects.is_dir() {
            eprintln!(
                "initos: digest store missing at {} - cannot stage {}",
                objects.display(),
                image.display()
            );
            return;
        }
        crate::mount::mount_composefs_file(
            image_file,
            stem,
            &objects,
            target_str,
            verified_boot,
            true,
            None,
        )
    } else {
        crate::mount::mount_erofs_file(image_file, target_str)
    };
    match result {
        Ok(()) => eprintln!(
            "initos: staged root image {} read-only at {}",
            image.display(),
            target_str
        ),
        Err(e) => eprintln!(
            "initos: staging {} failed (non-critical): {}",
            image.display(),
            e
        ),
    }
}

/// Mount verified images, preserve host images under /mnt, and switch_root.
pub fn cmd_boot() -> Result<(), Box<dyn std::error::Error>> {
    boot_log::enable();
    // None  = EFI SecureBoot state could not be read (hard fail, no dev fallback)
    // Some(false) = SecureBoot disabled or absent (dev initrd fallback applies)
    // Some(true)  = SecureBoot enabled (verified mode, hard fail on errors)
    let verified_boot_mode: std::cell::Cell<Option<bool>> = std::cell::Cell::new(None);

    let boot_run = || -> Result<(), Box<dyn std::error::Error>> {
        // Keep PID 1's original fs_struct and mount namespace for firmware
        // lookup, while allowing MS_MOVE during normal and rescue handoffs.
        make_boot_mounts_private()?;
        for (fs, mp) in [
            ("proc", "/proc"),
            ("sysfs", "/sys"),
            ("efivarfs", "/sys/firmware/efi/efivars"),
            ("devtmpfs", "/dev"),
        ] {
            match crate::mount::mount_pseudo_fs(fs, mp) {
                Ok(_) => {}
                Err(e) => eprintln!("initos: failed to mount {} at {}: {}", fs, mp, e),
            };
        }
        boot_log::open_kmsg();
        let early_keys = root_menu::EarlyKeys::start();

        // INITOS_IMG / INITOS_DATA arrive as plain env vars: the kernel
        // exports unrecognized `NAME=value` boot args into init's
        // environment, and the loader's cmdline source is the
        // signature-checked config file.
        let img = env::var("INITOS_IMG").unwrap_or_else(|_| "/initos/initos.erofs".to_string());
        let data = env::var("INITOS_DATA").unwrap_or_else(|_| "STATE".to_string());
        let pub_key = env::var("INITOS_PUB_KEY").unwrap_or_default();

        let kernel = kernel_release().unwrap_or_else(|e| format!("unknown ({})", e));
        eprintln!(
            "initos: boot start pid={} kernel={} img={} data={}",
            process::id(),
            kernel,
            img,
            data
        );
        let verified_boot = detect_verified_boot_strict()?;
        verified_boot_mode.set(Some(verified_boot));

        let efi_base_path =
            env::var("INITOS_EFI_PATH").unwrap_or_else(|_| "/sys/firmware/efi/efivars".to_string());
        let boot_device_info = match crate::efi::extract_boot_device_info(&efi_base_path) {
            Ok(Some(info)) => {
                eprintln!(
                    "initos: boot device info: partition={}, partition_guid={:?}, format={}",
                    info.partition_number,
                    info.partition_guid_uuid(),
                    info.partition_format
                );
                Some(info)
            }
            Ok(None) => {
                eprintln!("initos: no boot device info could be extracted from EFI variables");
                None
            }
            Err(e) => {
                eprintln!("initos: error extracting boot device info: {}", e);
                None
            }
        };

        let boot_partition_id = boot_device_info.as_ref().map(|info| info.partition_number);

        // Find the boot disk and partition
        let (boot_disk, boot_partition) = if let Some(ref info) = boot_device_info {
            match crate::mount::find_boot_disk(
                info.partition_guid.as_ref(),
                Some(info.partition_number),
            ) {
                Ok(Some((disk, part))) => {
                    eprintln!(
                        "initos: boot disk={}, boot partition={}",
                        disk.display(),
                        part.display()
                    );
                    (Some(disk), Some(part))
                }
                Ok(None) => {
                    eprintln!(
                        "initos: could not find boot disk for partition {}",
                        info.partition_number
                    );
                    (None, None)
                }
                Err(e) => {
                    eprintln!("initos: error finding boot disk: {}", e);
                    (None, None)
                }
            }
        } else {
            (None, None)
        };

        // Set environment variables for boot disk and partition
        if let Some(ref disk) = boot_disk {
            env::set_var("INITOS_BOOT_DISK", disk.to_string_lossy().to_string());
        }
        if let Some(ref part) = boot_partition {
            env::set_var("INITOS_BOOT_PARTITION", part.to_string_lossy().to_string());
        }

        let dev = find_data_device(&data, boot_disk.as_ref().map(|v| &**v), verified_boot)?;
        eprintln!("initos: found data device: {:?}", dev);

        let state_mount = "/z";
        let features = match crate::mount::read_state_features(&dev) {
            Ok(features) => {
                if !features.encrypt || !features.verity {
                    eprintln!(
                        "initos: STATE missing ext4 features: encrypt={} verity={}; while unmounted, inspect with e2fsprogs tune2fs -l and enable missing features with tune2fs -O encrypt,verity (never mkfs). Initrd does not perform offline filesystem maintenance",
                        features.encrypt, features.verity
                    );
                }
                Some(features)
            }
            Err(e) => {
                eprintln!("initos: cannot inspect STATE feature flags: {}", e);
                None
            }
        };
        let dev_str = dev
            .to_str()
            .ok_or_else(|| format!("data device path is not valid UTF-8: {}", dev.display()))?;
        crate::mount::mount_filesystem(dev_str, state_mount, "ext4", false)?;
        if let Err(e) = boot_log::mounted_state() {
            eprintln!("initos: cannot pin mounted STATE for failure diagnostics: {e}");
        }
        eprintln!("initos: mounted data device at {}", state_mount);
        ensure_next_slot_dir_best_effort(Path::new(state_mount), boot_partition_id);
        // Copy-installed CAS objects need preparation before the first
        // verity=require mount, not a later OS oneshot.
        // A failed auxiliary-store preparation warns; mounts still enforce
        // verity=require and retain their existing critical/noncritical policy.
        let objects = boot_objects(state_mount);
        if let Err(e) = crate::verity::prepare_boot_store(&objects) {
            eprintln!("initos: boot store preparation failed (continuing): {}", e);
        }
        crate::state::require_state_encrypt(
            features,
            crate::state::skip_state_provision(
                Path::new(state_mount).join("c").exists(),
                env::var("INITOS_STATELESS").as_deref() == Ok("1"),
                env::var("INITOS_TEST_PROVISION").as_deref() == Ok("1"),
            ),
        )?;
        // Restore the console before it reads any recovery password.
        let boot_key = early_keys.take();
        if let Err(error) = crate::state::unlock_state_c(state_mount, verified_boot) {
            if !verified_boot {
                return Err(error);
            }
            // Only a published recovery ciphertext admits the age-only rescue
            // console. Fresh provisioning never published one, so the console
            // could never authenticate; the only path is a reboot that retries
            // provisioning from this same signed, verified initrd. Never an
            // unauthenticated shell.
            if crate::state::locked_state_rescue_possible(state_mount) {
                eprintln!(
                    "initos: STATE unlock failed: {}; attempting verified locked-state rescue",
                    error
                );
                // Only this failure admits rescue. Never turn a later signature
                // failure into execution of the image that failed verification.
                return boot_locked_state_rescue(
                    state_mount,
                    boot_partition_id,
                    boot_partition.as_deref(),
                    &pub_key,
                    boot_key,
                );
            }
            return Err(format!(
                "STATE unlock failed ({}) with no /z/initos/c.age: fresh provisioning did not complete; the rescue console only authenticates with the published recovery key, so rebooting is the only path and the verified initrd retries provisioning",
                error
            ).into());
        }

        // Test fixture provisioning only: the QEMU composefs integration
        // test creates its STATE image with mkfs.ext4 -d (which cannot
        // preserve fs-verity metadata). Production boot configs never set
        // INITOS_TEST_MODE; real installs provision the CAS before reboot.
        if verified_boot
            && env::var("INITOS_TEST_MODE").as_deref() == Ok("1")
            && env::var("INITOS_TEST_PROVISION_VERITY").as_deref() == Ok("1")
        {
            let objects = boot_objects(state_mount);
            crate::verity::enable_store_verity(&objects)?;
            eprintln!("initos: QEMU test fixture CAS provisioned before mount");
        }

        let root_mount = "/sysroot";
        // Never inherit a stale one-time generation from the boot environment.
        env::remove_var(crate::nixos_boot::SELECTED_SYSTEM);
        // Password recovery/provisioning has finished; never consume its input.
        let explicit_root = env::var("INITOS_ROOT").ok();
        let selected_root = root_menu::select(
            &Path::new(state_mount).join("c/roots"),
            boot_partition_id,
            explicit_root,
            boot_key,
        );
        if let Some(root_menu::Selection::Mesh | root_menu::Selection::Recovery) = selected_root {
            return boot_signed_sidecar(
                state_mount,
                boot_partition_id,
                boot_partition.as_deref(),
                selected_root == Some(root_menu::Selection::Recovery),
                verified_boot,
                &pub_key,
                boot_key,
            );
        }
        let selected_root = match selected_root {
            Some(root_menu::Selection::Root(name)) => Some(name),
            Some(root_menu::Selection::Generation { root, system }) => {
                env::set_var(crate::nixos_boot::SELECTED_SYSTEM, system);
                Some(root)
            }
            _ => None,
        };
        env::remove_var("INITOS_ROOT");
        if let Some(root) = &selected_root {
            env::set_var("INITOS_ROOT", root);
        }
        let root_image = mount_rootfs(
            state_mount,
            root_mount,
            &img,
            verified_boot,
            boot_partition_id,
            selected_root.as_deref(),
            &pub_key,
        )?;

        let new_state_mount = format!("{}/z", root_mount);
        crate::mount::bind_mount(state_mount, &new_state_mount)
            .map_err(|e| format!("binding {} at {}: {}", state_mount, new_state_mount, e))?;

        // Auxiliary payloads are deliberately non-fatal: firmware, kernel
        // modules, the /opt sidecar and the staged root image only enrich
        // the boot. A missing, unverified or unmountable one warns loudly
        // but never aborts - the critical path is state unlock, root mount,
        // system filesystems and the init handover below.
        if let Err(e) = mount_host_images(
            state_mount,
            root_mount,
            verified_boot,
            boot_partition_id,
            &pub_key,
        ) {
            eprintln!("initos: host image mounts incomplete (continuing): {}", e);
        }
        // Distro-independent component access: even when a distro root won
        // (encrypted NixOS/Debian root or a composefs OS image), the signed
        // boot sidecar is mounted at /mnt/initos so its tools remain
        // reachable without initrd patching distro unit files.
        let shared_opt = match bind_shared_opt(Path::new(state_mount), Path::new(root_mount)) {
            Ok(bound) => bound,
            Err(err) => {
                eprintln!("initos: could not bind shared /opt: {err}");
                false
            }
        };
        if let Err(e) = mount_sidecar(
            state_mount,
            root_mount,
            root_image.as_deref(),
            verified_boot,
            boot_partition_id,
            &pub_key,
            shared_opt,
        ) {
            eprintln!("initos: boot sidecar not available (continuing): {}", e);
        }
        // ROOTA hosts: make the INITOS_IMG payload visible at /mnt/<stem>
        // for the machine-local init script to inspect, chroot or cut over.
        stage_root_image(
            state_mount,
            root_mount,
            root_image.as_deref(),
            verified_boot,
            boot_partition_id,
            &pub_key,
        );
        bind_encrypted_state_paths(state_mount, root_mount);
        mount_system_filesystems(root_mount).map_err(|e| format!("system filesystems: {}", e))?;
        save_boot_key(root_mount, boot_key);
        publish_boot_links(
            Path::new(root_mount),
            boot_partition_id,
            boot_partition.as_deref(),
            verified_boot,
        );
        let efi_base =
            env::var("INITOS_EFI_PATH").unwrap_or_else(|_| "/sys/firmware/efi/efivars".to_string());
        let state_trust = Path::new(state_mount).join("c/initos/trust");
        if let Err(e) = export_cfs_trust(
            &Path::new(root_mount).join("run/trust/cfs"),
            &efi_base,
            Some(&state_trust),
            &pub_key,
        ) {
            eprintln!("initos: could not export cfs trust keys (continuing): {e}");
        }
        if let Err(e) = boot_handoff::shared_nix_links(Path::new(root_mount)) {
            eprintln!("initos: shared Nix runtime links incomplete (continuing): {e}");
        }

        let init = select_init(state_mount, root_mount, boot_partition_id)?;
        if init.systemd {
            boot_handoff::prepare_environment(Path::new(root_mount))?;
        }
        eprintln!(
            "initos: switching root to {} init={} args={:?}",
            root_mount, init.path, init.args
        );
        crate::mount::switch_root_with_args(root_mount, &init.path, &init.args)?;
        Ok(())
    };

    if let Err(e) = boot_run() {
        eprintln!("initos: boot failed: {}", e);
        boot_log::save_failure();
        if allow_dev_fallback(verified_boot_mode.get()) {
            let primary = select_dev_emergency_shell(Path::new("/"));
            let boot_error = e.to_string().replace('\0', "\\0");
            env::set_var("INITOS_BOOT_ERROR", &boot_error);
            eprintln!(
                "initos: executing insecure emergency shell: {} error={}",
                primary, boot_error
            );
            let interactive = std::ffi::CString::new("-i").unwrap();
            for dev_init_path in std::iter::once(primary).chain(
                DEV_EMERGENCY_SHELLS
                    .iter()
                    .copied()
                    .filter(|&p| p != primary),
            ) {
                let init_c = std::ffi::CString::new(dev_init_path).unwrap();
                let argv = [init_c.as_ptr(), interactive.as_ptr(), std::ptr::null()];
                unsafe { libc::execv(init_c.as_ptr(), argv.as_ptr()) };

                eprintln!(
                    "initos: failed to exec dev init fallback {}: {}",
                    dev_init_path,
                    std::io::Error::last_os_error()
                );
            }
            process::exit(1);
        } else {
            eprintln!(
                "initos: verified_boot={:?}, refusing dev initrd fallback; waiting 10 seconds before exit",
                verified_boot_mode.get()
            );
            std::thread::sleep(std::time::Duration::from_secs(10));
            process::exit(1);
        }
    }

    Ok(())
}

const DEV_EMERGENCY_SHELLS: [&str; 3] = [
    "/opt/busybox/bin/sh",
    "/mnt/initos/opt/busybox/bin/sh",
    "/bin/sh",
];

fn select_dev_emergency_shell(root: &Path) -> &'static str {
    DEV_EMERGENCY_SHELLS
        .iter()
        .copied()
        .find(|cand| {
            let path = root.join(cand.trim_start_matches('/'));
            path.metadata().is_ok_and(|m| m.is_file()) && is_executable(&path)
        })
        .unwrap_or(DEV_EMERGENCY_SHELLS[0])
}

fn make_boot_mounts_private() -> std::io::Result<()> {
    // CLONE_NEWNS would also unshare fs_struct (CLONE_FS), losing the
    // kernel's userspace_init_fs used for firmware reads after handoff.
    if unsafe {
        libc::mount(std::ptr::null(), c"/".as_ptr(), std::ptr::null(),
            libc::MS_REC | libc::MS_PRIVATE, std::ptr::null())
    } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// With locked STATE, ignore mutable init overrides and OS roots altogether.
/// The independently verified active-slot sidecar is the only rescue root.
fn save_boot_key(root: &str, key: Option<u8>) {
    let Some(key) = key else { return };
    let dir = Path::new(root).join("run/initos");
    if let Err(err) = fs::create_dir_all(&dir).and_then(|()| fs::write(dir.join("boot_key"), [key])) {
        eprintln!("initos: could not save boot key: {err}");
    }
}

fn boot_locked_state_rescue(
    state_mount: &str,
    boot_partition_id: Option<u32>,
    boot_partition: Option<&Path>,
    pub_key: &str,
    boot_key: Option<u8>,
) -> Result<(), Box<dyn std::error::Error>> {
    boot_signed_sidecar(
        state_mount,
        boot_partition_id,
        boot_partition,
        true,
        true,
        pub_key,
        boot_key,
    )
}

fn boot_signed_sidecar(
    state_mount: &str,
    boot_partition_id: Option<u32>,
    boot_partition: Option<&Path>,
    recovery: bool,
    verified_boot: bool,
    pub_key: &str,
    boot_key: Option<u8>,
) -> Result<(), Box<dyn std::error::Error>> {
    boot_signed_sidecar_at(
        state_mount,
        boot_partition_id,
        boot_partition,
        recovery,
        verified_boot,
        "/sysroot",
        pub_key,
        boot_key,
    )
}

#[allow(clippy::too_many_arguments)]
fn boot_signed_sidecar_at(
    state_mount: &str,
    boot_partition_id: Option<u32>,
    boot_partition: Option<&Path>,
    recovery: bool,
    verified_boot: bool,
    root: &str,
    pub_key: &str,
    boot_key: Option<u8>,
) -> Result<(), Box<dyn std::error::Error>> {
    let image = find_host_image(state_mount, "initos.erofs", boot_partition_id, verified_boot)?
        .ok_or("no signed sidecar available for recovery or mesh boot")?;
    let image = image.to_str().ok_or("invalid sidecar path")?;
    let image_file = verify_image_trusted_open(image, pub_key, verified_boot)?;
    crate::mount::mount_erofs_file(image_file, root)?;
    crate::mount::bind_mount(state_mount, &format!("{root}/z"))?;
    mount_system_filesystems(root)?;
    save_boot_key(root, boot_key);
    publish_boot_links(Path::new(root), boot_partition_id, boot_partition, verified_boot);
    let efi_base =
        env::var("INITOS_EFI_PATH").unwrap_or_else(|_| "/sys/firmware/efi/efivars".to_string());
    let state_trust_path = Path::new(state_mount).join("c/initos/trust");
    let state_trust = (!recovery && crate::state::c_is_unlocked(&Path::new(state_mount).join("c")))
        .then_some(state_trust_path.as_path());
    if let Err(e) = export_cfs_trust(
        &Path::new(root).join("run/trust/cfs"),
        &efi_base,
        state_trust,
        pub_key,
    ) {
        eprintln!("initos: could not export cfs trust keys (continuing): {e}");
    }
    // Recovery never depends on persistent home, even when STATE unlocked.
    if recovery || !crate::state::c_is_unlocked(&Path::new(state_mount).join("c")) {
        mount_fs_in_root(root, "tmpfs", "home", "tmpfs")?;
    }
    if !recovery {
        // The signed rescue image is read-only and may not provide /root or
        // /nix mountpoints. These conveniences must not prevent mesh PID 1.
        bind_encrypted_state_paths(state_mount, root);
    }
    // Recovery networking needs the same kernel modules and firmware policy as
    // normal boot; cmd_boot already ran prepare_boot_store right after STATE mount.
    if let Err(e) = mount_host_images(state_mount, root, verified_boot, boot_partition_id, pub_key)
    {
        eprintln!(
            "initos: rescue module/firmware mounts failed (continuing; network recovery may lack drivers - do not assume SSH works): {}",
            e
        );
    } else {
        eprintln!("initos: verified rescue modules and firmware mounted");
    }
    let init = if recovery {
        // No supervisor, mutable manifests, profiles, or persistent home.
        env::set_var("HOME", "/");
        env::set_var("PATH", "/opt/busybox/bin:/opt/initos/bin:/opt/ssh-mesh/bin");
        eprintln!("initos: verified local recovery; console requires recovery password");
        "/opt/initos/bin/initos-login"
    } else {
        boot_mesh::prepare(Path::new(root))?;
        eprintln!("initos: verified mesh boot; persistent manifests are operator-owned");
        boot_mesh::INIT
    };
    let args: &[&str] = if recovery && boot_key == Some(b'r') {
        &["--recovery-shell"]
    } else {
        &[]
    };
    eprintln!("initos: switching root to {root} init={init} args={args:?}");
    crate::mount::switch_root_with_args(root, init, args)?;
    Ok(())
}

fn fallback_boot_disk_part1(
    label: &str,
    boot_disk: Option<&Path>,
) -> io::Result<Option<PathBuf>> {
    let Some(disk) = boot_disk else {
        return Ok(None);
    };
    eprintln!(
        "initos: {} not found, trying partition 1 on boot disk {}",
        label,
        disk.display()
    );
    match crate::mount::find_partition_by_number(disk, 1) {
        Ok(Some(part1)) => {
            if crate::mount::is_ext4(&part1)? {
                eprintln!("initos: using fallback partition 1 (ext4): {:?}", part1);
                Ok(Some(part1))
            } else {
                eprintln!("initos: partition 1 is not ext4, not using as fallback");
                Ok(None)
            }
        }
        Ok(None) => {
            eprintln!("initos: partition 1 not found on boot disk");
            Ok(None)
        }
        Err(e) => {
            eprintln!("initos: error finding partition 1: {}", e);
            Ok(None)
        }
    }
}

fn find_data_device_with<FB, FG, FF>(
    boot_disk_budget: Duration,
    total_budget: Duration,
    poll_interval: Duration,
    has_boot_disk: bool,
    verified_boot: bool,
    mut probe_boot_disk: FB,
    mut probe_global: FG,
    mut probe_fallback_part1: FF,
) -> io::Result<PathBuf>
where
    FB: FnMut() -> io::Result<Option<PathBuf>>,
    FG: FnMut() -> io::Result<PathBuf>,
    FF: FnMut() -> io::Result<Option<PathBuf>>,
{
    let start = Instant::now();
    let total_deadline = start + total_budget;
    let boot_disk_deadline = std::cmp::min(start + boot_disk_budget, total_deadline);

    // Strategy 1: Bounded sub-budget on the boot disk so Strategy 2 still has
    // time to locate STATE elsewhere.
    if has_boot_disk {
        loop {
            match probe_boot_disk() {
                Ok(Some(dev)) => return Ok(dev),
                Ok(None) => {}
                Err(e) => eprintln!("initos: error scanning boot disk: {}", e),
            }
            let now = Instant::now();
            if now >= boot_disk_deadline {
                break;
            }
            thread::sleep(std::cmp::min(poll_interval, boot_disk_deadline - now));
        }
    }

    // Strategy 2: Global search for labeled partition (and re-check boot disk
    // in case it finished enumerating later within the total deadline).
    loop {
        if has_boot_disk {
            match probe_boot_disk() {
                Ok(Some(dev)) => return Ok(dev),
                Ok(None) => {}
                Err(e) => eprintln!("initos: error scanning boot disk: {}", e),
            }
        }
        match probe_global() {
            Ok(dev) => return Ok(dev),
            Err(e) => {
                let now = Instant::now();
                if now < total_deadline {
                    thread::sleep(std::cmp::min(poll_interval, total_deadline - now));
                    continue;
                }
                // Strategy 3: Unlabelled partition 1 fallback is dev-mode only.
                if verified_boot {
                    eprintln!(
                        "initos: verified_boot=true, refusing unlabelled partition 1 fallback"
                    );
                    return Err(e);
                }
                if let Some(part1) = probe_fallback_part1()? {
                    return Ok(part1);
                }
                return Err(e);
            }
        }
    }
}

fn find_data_device(label: &str, boot_disk: Option<&Path>, verified_boot: bool) -> io::Result<PathBuf> {
    if let Some(disk) = boot_disk {
        eprintln!(
            "initos: searching for {} on boot disk {}",
            label,
            disk.display()
        );
    }
    let mut logged_global = false;
    find_data_device_with(
        Duration::from_secs(5),
        Duration::from_secs(20),
        Duration::from_millis(500),
        boot_disk.is_some(),
        verified_boot,
        || match boot_disk {
            Some(disk) => crate::mount::find_partition_on_disk_by_label(disk, label),
            None => Ok(None),
        },
        || {
            if !logged_global {
                eprintln!("initos: waiting for {} data device (global search)", label);
                logged_global = true;
            }
            crate::mount::find_partition_by_label(label)
        },
        || fallback_boot_disk_part1(label, boot_disk),
    )
}

/// Mounts the root filesystem at `root_mount`. Returns `Some(path)` when
/// the root came from a boot image file (and which one), `None` for an
/// encrypted distro root or a composefs OS image - callers use that to
/// decide whether the boot sidecar still needs its own mount.
/// Only the flat menu registration is a persistent root. The removed
/// per-slot nested fallbacks (<part-id>/<name> under c/roots or roots) were
/// never menu-addressable; the menu supersedes them. Flat ROOT101/ROOT102
/// and ROOTA names and the overlay rw state (/z/c/roots/<stem>/rw) remain.
fn flat_root_registration(state_mount: &str, root_name: &str) -> PathBuf {
    Path::new(state_mount).join("c/roots").join(root_name)
}

fn mount_rootfs(
    state_mount: &str,
    root_mount: &str,
    img: &str,
    verified_boot: bool,
    boot_partition_id: Option<u32>,
    selected_root: Option<&str>,
    pub_key: &str,
) -> Result<Option<PathBuf>, Box<dyn std::error::Error>> {
    // The root menu is authoritative: only the flat /z/c/roots/<name>
    // registration mounts as a persistent root. The removed per-slot nested
    // fallbacks (<part-id>/<name>) were never menu-addressable.
    let root_name = selected_root.unwrap_or("ROOTA");
    let mut encrypted_root = None;
    {
        let default_root = flat_root_registration(state_mount, root_name);
        if default_root.exists() {
            encrypted_root = Some(default_root);
        }
    }

    // A composefs state directory is a choice, not a conventional root tree:
    // never bind its rw/upper/work metadata as the OS. Resolve its existing
    // image backend instead. Conventional trees (including empty roots) keep
    // the previous bind/handoff semantics.
    let backend_image = encrypted_root
        .as_deref()
        .map(|root| root_backend_image(state_mount, root, root_name, boot_partition_id))
        .transpose()?
        .flatten();
    if let Some(root_path) = encrypted_root.filter(|_| backend_image.is_none()) {
        let encrypted_root_str = root_path
            .to_str()
            .ok_or_else(|| format!("path is not valid UTF-8: {}", root_path.display()))?;
        eprintln!(
            "initos: mounting encrypted root {} at {}",
            root_path.display(),
            root_mount
        );
        crate::mount::recursive_bind_mount(encrypted_root_str, root_mount)?;
        return Ok(None);
    }

    let img_path = match backend_image {
        Some(image) => image,
        None => root_image_path(state_mount, img, boot_partition_id, verified_boot)?,
    };

    let img_path_str = img_path
        .to_str()
        .ok_or_else(|| format!("path is not valid UTF-8: {}", img_path.display()))?;

    // Composefs-backed root (e.g. a Debian/NixOS tree packed by
    // cfs): the metadata image + the shared digest store
    // under /z/initos/boot-cfs/objects form a read-only composefs view; a
    // writable via overlay upper - persistent under
    // /z/c/roots/<image-stem>/rw when state is unlocked, volatile tmpfs
    // otherwise (see mount_composefs_root below).
    if img_path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.ends_with(".composefs"))
    {
        mount_composefs_root(img_path_str, root_mount, state_mount, verified_boot, pub_key)?;
        return Ok(Some(img_path));
    }

    let img_file = verify_image_trusted_open(img_path_str, pub_key, verified_boot)?;
    crate::mount::mount_erofs_file(img_file, root_mount)?;
    eprintln!("initos: mounted root image at {}", root_mount);
    Ok(Some(img_path))
}

fn root_is_overlay_state(root: &Path) -> bool {
    root.join("rw").is_dir()
        && fs::read_dir(root).is_ok_and(|entries| {
            entries
                .filter_map(Result::ok)
                .all(|entry| entry.file_name() == "rw")
        })
}

fn root_backend_image(
    state_mount: &str,
    root: &Path,
    name: &str,
    slot: Option<u32>,
) -> Result<Option<PathBuf>, Box<dyn std::error::Error>> {
    let overlay = root_is_overlay_state(root);
    // An empty registration can refer to an image without a persistent upper.
    // Otherwise leave conventional root trees completely untouched.
    if !overlay && fs::read_dir(root)?.next().is_some() {
        return Ok(None);
    }
    let image = boot_image_candidates(state_mount, &format!("{name}.composefs"), slot)
        .into_iter()
        .find(|path| path.is_file());
    if overlay && image.is_none() {
        return Err(
            format!("root {name} contains overlay state but no matching boot image").into(),
        );
    }
    Ok(image)
}

#[cfg(test)]
mod root_backend_tests {
    use super::{root_backend_image, root_is_overlay_state};
    use std::fs;

    #[test]
    fn rw_metadata_is_not_a_root_tree_but_conventional_roots_are() {
        let temp = tempfile::tempdir().unwrap();
        assert!(!root_is_overlay_state(temp.path()));
        fs::create_dir_all(temp.path().join("rw/upper")).unwrap();
        fs::create_dir_all(temp.path().join("rw/work")).unwrap();
        assert!(root_is_overlay_state(temp.path()));
        fs::create_dir_all(temp.path().join("usr")).unwrap();
        assert!(!root_is_overlay_state(temp.path()));
    }

    #[test]
    fn empty_and_rw_registrations_resolve_images_not_metadata_as_root() {
        let temp = tempfile::tempdir().unwrap();
        let state = temp.path().to_str().unwrap();
        let root = temp.path().join("c/roots/debian");
        fs::create_dir_all(&root).unwrap();
        // Empty conventional roots preserve their previous bind behavior.
        assert_eq!(
            root_backend_image(state, &root, "debian", None).unwrap(),
            None
        );
        fs::create_dir_all(temp.path().join("initos/101")).unwrap();
        let image = temp.path().join("initos/101/debian.composefs");
        fs::write(&image, b"metadata").unwrap();
        assert_eq!(
            root_backend_image(state, &root, "debian", Some(101)).unwrap(),
            Some(image.clone())
        );
        fs::create_dir_all(root.join("rw/upper")).unwrap();
        assert_eq!(
            root_backend_image(state, &root, "debian", Some(101)).unwrap(),
            Some(image.clone())
        );
        fs::remove_file(image).unwrap();
        assert!(root_backend_image(state, &root, "debian", Some(101)).is_err());
        fs::create_dir(root.join("usr")).unwrap();
        assert_eq!(
            root_backend_image(state, &root, "debian", Some(101)).unwrap(),
            None
        );
    }
}

fn prepare_persistent_composefs_rw(persistent: &Path) -> io::Result<String> {
    fs::create_dir_all(persistent.join("upper"))?;
    fs::create_dir_all(persistent.join("work"))?;
    persistent
        .to_str()
        .map(str::to_string)
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("path is not valid UTF-8: {}", persistent.display()),
            )
        })
}

fn mount_composefs_root(
    image_str: &str,
    root_mount: &str,
    state_mount: &str,
    verified_boot: bool,
    pub_key: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let objects = boot_objects(state_mount);
    if !objects.is_dir() {
        return Err(format!(
            "composefs root: digest store missing at {}",
            objects.display()
        )
        .into());
    }

    let image_file = verify_image_trusted_open(image_str, pub_key, verified_boot)?;
    // The boot CAS was prepared before root selection (or by import).

    // Stage volatile rw helpers beside root_mount rather than underneath it so
    // switching into the overlay never hides submounts.
    let stage_parent = Path::new(root_mount).parent().unwrap_or_else(|| Path::new("/"));
    let stem = Path::new(image_str)
        .file_name()
        .and_then(|n| n.to_str())
        .map(|n| n.strip_suffix(".composefs").unwrap_or(n).to_string())
        .unwrap_or_else(|| "root".to_string());
    let persistent = Path::new(state_mount)
        .join("c/roots")
        .join(&stem)
        .join("rw");
    // Only persist writes inside the unlocked fscrypt subtree. When /c is
    // unlocked, failing to prepare persistent upper/work must fail closed
    // instead of silently switching to volatile tmpfs.
    let (rw, mounted_tmpfs) = if crate::state::c_is_unlocked(&Path::new(state_mount).join("c")) {
        let rw = prepare_persistent_composefs_rw(&persistent).map_err(|e| {
            format!(
                "failed to prepare persistent composefs rw dir {}: {}",
                persistent.display(),
                e
            )
        })?;
        eprintln!("initos: composefs root upper persistent at {}", rw);
        (rw, None)
    } else {
        let tmp_path = stage_parent.join(".initos-root-rw");
        let tmp = tmp_path
            .to_str()
            .ok_or_else(|| format!("path is not valid UTF-8: {}", tmp_path.display()))?
            .to_string();
        crate::mount::mount_filesystem_with_flags(
            "tmpfs",
            &tmp,
            "tmpfs",
            libc::MS_NOSUID | libc::MS_NODEV,
            Some("mode=0755"),
        )?;
        if let Err(e) = fs::create_dir_all(format!("{}/upper", tmp))
            .and_then(|()| fs::create_dir_all(format!("{}/work", tmp)))
        {
            crate::mount::umount_best_effort(&tmp);
            let _ = fs::remove_dir(&tmp);
            return Err(e.into());
        }
        eprintln!(
            "initos: /c is not unlocked; volatile tmpfs upper (persistent path {})",
            persistent.display()
        );
        (tmp.clone(), Some(tmp))
    };

    let upper = Path::new(&rw).join("upper");
    let work = Path::new(&rw).join("work");
    if let Err(e) = crate::mount::mount_composefs_file(
        image_file,
        "initos-composefs-root",
        &objects,
        root_mount,
        verified_boot,
        true,
        Some((&upper, &work)),
    ) {
        if let Some(ref tmp) = mounted_tmpfs {
            crate::mount::umount_best_effort(tmp);
            let _ = fs::remove_dir(tmp);
        }
        return Err(e.into());
    }
    eprintln!(
        "initos: mounted composefs root {} (objects {}, verity={})",
        image_str,
        objects.display(),
        verified_boot
    );
    Ok(())
}

/// Surface the optional boot sidecar (`initos.erofs`) read-only at
/// `<root>/mnt/initos` when present so recovery and optional `mesh-init`
/// tools remain available regardless of rootfs. A missing sidecar image only
/// warns; enabling `mesh-init.service` is handled offline by distro setup or
/// configuration, never by patching `/etc/systemd/system` in initrd.
///
/// Then each `/mnt/initos/opt/<pkg>` is bound into `<root>/opt/<pkg>` for
/// roots that do not carry it themselves (missing or empty dir). A distro
/// copy wins untouched. Shared STATE `/opt` and NixOS roots use `/mnt/initos`
/// directly instead of adding sidecar mounts under `/opt`.
fn mount_sidecar(
    state_mount: &str,
    root_mount: &str,
    root_image: Option<&Path>,
    verified_boot: bool,
    boot_partition_id: Option<u32>,
    pub_key: &str,
    shared_opt: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let sidecar = match find_host_image(
        state_mount,
        "initos.erofs",
        boot_partition_id,
        verified_boot,
    )? {
        Some(path) => path,
        None => {
            eprintln!(
                "initos: boot sidecar initos.erofs not found - continuing without /mnt/initos"
            );
            return Ok(());
        }
    };
    let sidecar_str = sidecar
        .to_str()
        .ok_or_else(|| format!("path is not valid UTF-8: {}", sidecar.display()))?;
    let sidecar_file = verify_image_trusted_open(sidecar_str, pub_key, verified_boot)?;
    if root_image == Some(sidecar.as_path()) {
        // The root IS the sidecar image; it is already mounted whole.
        return Ok(());
    }
    let target = Path::new(root_mount).join("mnt/initos");
    // Do not mount through a distro-controlled alias or an old lookup path.
    if boot_handoff::resolve(Path::new(root_mount), "/mnt/initos")? != target {
        return Err("sidecar mountpoint must not contain symlinks".into());
    }
    let target_str = target
        .to_str()
        .ok_or_else(|| format!("path is not valid UTF-8: {}", target.display()))?;
    fs::create_dir_all(target_str)?;
    crate::mount::mount_erofs_file(sidecar_file, target_str)?;
    eprintln!(
        "initos: mounted boot sidecar {} at {}",
        sidecar.display(),
        target_str
    );
    if !shared_opt {
        if let Err(e) = bind_sidecar_opt(root_mount, &target) {
            eprintln!("initos: sidecar /opt binds incomplete (continuing): {e}");
        }
    }
    Ok(())
}

fn is_nixos_managed_root(root: &Path) -> bool {
    root.join("nix/store").is_dir()
        || root.join("etc/NIXOS").symlink_metadata().is_ok()
        || root
            .join("etc/initos/nixos-profile")
            .symlink_metadata()
            .is_ok()
}

fn bind_sidecar_opt(root_mount: &str, target: &Path) -> Result<(), Box<dyn std::error::Error>> {
    if is_nixos_managed_root(Path::new(root_mount)) {
        eprintln!(
            "initos: NixOS root or nix store present - /opt is activation-owned, sidecar exposed at /mnt/initos only"
        );
        return Ok(());
    }

    let opt_src = target.join("opt");
    if !opt_src.is_dir() {
        return Ok(());
    }
    fs::create_dir_all(Path::new(root_mount).join("opt"))?;
    for entry in fs::read_dir(&opt_src)? {
        let name = entry?.file_name();
        let source = opt_src.join(&name);
        if !source.is_dir() {
            continue;
        }
        let display = name.to_string_lossy().to_string();
        let dest = Path::new(root_mount).join("opt").join(&name);
        let distro_provided = dest.is_dir()
            && fs::read_dir(&dest)
                .map(|mut rd| rd.next().is_some())
                .unwrap_or(false);
        if distro_provided {
            eprintln!(
                "initos: /opt/{} supplied by the distro root - no sidecar bind",
                display
            );
            continue;
        }
        let source_str = source
            .to_str()
            .ok_or_else(|| format!("path is not valid UTF-8: {}", source.display()))?;
        let dest_str = dest
            .to_str()
            .ok_or_else(|| format!("path is not valid UTF-8: {}", dest.display()))?;
        fs::create_dir_all(dest_str)?;
        crate::mount::bind_mount(source_str, dest_str)?;
        eprintln!("initos: bound /opt/{} from the boot sidecar", display);
    }
    Ok(())
}

struct SelectedInit {
    path: String,
    args: Vec<&'static str>,
    systemd: bool,
}

fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .map(|m| m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

fn select_init(
    state_mount: &str,
    root_mount: &str,
    boot_partition_id: Option<u32>,
) -> Result<SelectedInit, Box<dyn std::error::Error>> {
    if let Ok(init) = env::var("INITOS_INIT") {
        return Ok(SelectedInit {
            path: init,
            args: Vec::new(),
            systemd: false,
        });
    }

    // Only the actual numbered boot slot may supply a per-slot override.
    // Never consult the legacy global c/initos/init.
    let slot_init = boot_partition_id
        .filter(|id| matches!(id, 101 | 102))
        .map(|id| format!("c/initos/init-{id}"));
    for relative in slot_init
        .as_deref()
        .into_iter()
        .chain(std::iter::once("c/home/root/etc/init"))
    {
        let encrypted_init = Path::new(state_mount).join(relative);
        if encrypted_init.is_file() {
            if is_executable(&encrypted_init) {
                return Ok(SelectedInit {
                    path: format!("/z/{}", relative),
                    args: Vec::new(),
                    systemd: false,
                });
            }
            // Hand-copied overrides land without the exec bit surprisingly
            // often; skip them and say why rather than failing handoff.
            eprintln!(
                "initos: WARNING {} is not executable (chmod 755 it) - ignoring override",
                encrypted_init.display()
            );
        }
    }

    let init = boot_handoff::select(Path::new(root_mount))?;
    Ok(SelectedInit {
        path: init.path,
        args: if init.systemd { vec!["--system"] } else { Vec::new() },
        systemd: init.systemd,
    })
}

/// Use development mode only when EFI SecureBoot is disabled or genuinely absent.
/// An unavailable EFI variable store or an invalid value is still a boot error.
pub fn detect_verified_boot_strict() -> Result<bool, Box<dyn std::error::Error>> {
    let base_path =
        env::var("INITOS_EFI_PATH").unwrap_or_else(|_| "/sys/firmware/efi/efivars".to_string());
    let value = crate::efi::read_secure_boot(&base_path).map_err(|e| {
        format!(
            "failed to read EFI SecureBoot from {}: {} (refusing to boot without a verified-mode decision; enable Secure Boot or fix efivarfs)",
            base_path, e
        )
    })?;
    let enabled = value != 0;
    eprintln!("initos: EFI SecureBoot={} verified_boot={}", value, enabled);
    Ok(enabled)
}

fn run_host_image_steps<MF, MM, BF, BM, E1, E2, E3, E4>(
    mount_fw: MF,
    mount_mods: MM,
    bind_fw: BF,
    bind_mods: BM,
) -> Result<(), String>
where
    MF: FnOnce() -> Result<(), E1>,
    MM: FnOnce() -> Result<(), E2>,
    BF: FnOnce() -> Result<(), E3>,
    BM: FnOnce() -> Result<(), E4>,
    E1: std::fmt::Display,
    E2: std::fmt::Display,
    E3: std::fmt::Display,
    E4: std::fmt::Display,
{
    let mut errors = Vec::new();
    let fw_ok = match mount_fw() {
        Ok(()) => true,
        Err(e) => {
            errors.push(format!("firmware mount: {e}"));
            false
        }
    };
    let mods_ok = match mount_mods() {
        Ok(()) => true,
        Err(e) => {
            errors.push(format!("modules mount: {e}"));
            false
        }
    };
    if fw_ok {
        if let Err(e) = bind_fw() {
            errors.push(format!("firmware bind: {e}"));
        }
    }
    if mods_ok {
        if let Err(e) = bind_mods() {
            errors.push(format!("modules bind: {e}"));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}

fn mount_host_images(
    state_mount: &str,
    root_mount: &str,
    verified_boot: bool,
    boot_partition_id: Option<u32>,
    pub_key: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let root_mnt = Path::new(root_mount).join("mnt");
    let root_mnt_str = root_mnt
        .to_str()
        .ok_or_else(|| format!("path is not valid UTF-8: {}", root_mnt.display()))?;
    crate::mount::mount_filesystem_with_flags(
        "tmpfs",
        root_mnt_str,
        "tmpfs",
        libc::MS_NOSUID | libc::MS_NODEV,
        Some("mode=0755"),
    )?;

    // The slot id (from BootCurrent/Boot####) only selects the per-slot
    // image directory. Fallback boots (firmware default path, qemu's
    // fat-exported ESP) legitimately have no slot info - fall back to the
    // slotless default layout instead of failing. Signatures and verity
    // are enforced on every image either way; nothing about the trust
    // policy depends on the slot number.
    let slot = boot_partition_id;
    if slot.is_none() {
        eprintln!("initos: no boot partition id - using slotless default image paths");
    }

    run_host_image_steps(
        || {
            mount_slot_composefs_firmware(state_mount, root_mount, slot, verified_boot, pub_key)
                .or_else(|composefs_error| {
                    if verified_boot {
                        return Err(composefs_error);
                    }
                    let Some(development_tree) =
                        boot_image_candidates(state_mount, "firmware-objects/current", slot)
                            .into_iter()
                            .find(|p| p.is_dir())
                    else {
                        return Err(composefs_error);
                    };
                    let target = Path::new(root_mount).join("mnt/firmware");
                    let source_str = development_tree.to_str().ok_or_else(|| {
                        format!("path is not valid UTF-8: {}", development_tree.display())
                    })?;
                    let target_str = target.to_str().ok_or_else(|| {
                        format!("path is not valid UTF-8: {}", target.display())
                    })?;
                    eprintln!(
                        "initos: composefs unavailable in development mode ({}); binding firmware tree {}",
                        composefs_error,
                        development_tree.display()
                    );
                    crate::mount::bind_mount(source_str, target_str).map_err(Into::into)
                })
        },
        || -> Result<(), Box<dyn std::error::Error>> {
            let kernel = kernel_release()?;
            let modules = format!("modules-{}.erofs", kernel);
            let modules_target = format!("mnt/modules/{}", kernel);
            mount_host_image(
                state_mount,
                root_mount,
                &modules,
                &modules_target,
                verified_boot,
                boot_partition_id,
                pub_key,
            )
        },
        || bind_if_root_dir_exists(root_mount, "mnt/firmware", "lib/firmware"),
        || bind_if_root_dir_exists(root_mount, "mnt/modules", "lib/modules"),
    )
    .map_err(Into::into)
}

fn mount_slot_composefs_firmware(
    state_mount: &str,
    root_mount: &str,
    slot: Option<u32>,
    verified_boot: bool,
    pub_key: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let image = boot_image_candidates(state_mount, "firmware-light.composefs", slot)
        .into_iter()
        .find(|p| p.is_file())
        .ok_or_else(|| format!("slot {:?} light image is missing", slot))?;
    let objects = boot_objects(state_mount);
    if !image.is_file() || !objects.is_dir() {
        return Err(format!("slot {:?} light image or object directory is missing", slot).into());
    }
    let image_str = image
        .to_str()
        .ok_or_else(|| format!("path is not valid UTF-8: {}", image.display()))?;
    let image_file = verify_image_trusted_open(image_str, pub_key, verified_boot)?;

    let target = Path::new(root_mount).join("mnt/firmware");
    let target_str = target
        .to_str()
        .ok_or_else(|| format!("path is not valid UTF-8: {}", target.display()))?;

    // Secure Boot uses verity=require at mount. All backing objects are
    // enabled and digest-validated by import tools or first-boot preparation.
    crate::mount::mount_composefs_file(
        image_file,
        "firmware",
        &objects,
        target_str,
        verified_boot,
        false,
        None,
    )?;
    eprintln!(
        "initos: mounted slot {:?} composefs firmware {} using objects {}",
        slot,
        image.display(),
        objects.display()
    );
    Ok(())
}

fn shared_opt_paths(state: &Path, root: &Path) -> io::Result<Option<(PathBuf, PathBuf)>> {
    let source = state.join("c/opt");
    let target = root.join("opt");
    for path in [state.join("c"), source.clone(), target.clone()] {
        match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => return Ok(None),
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err),
        }
    }
    if fs::read_dir(&target)?.next().transpose()?.is_some() {
        return Ok(None);
    }
    Ok(Some((source, target)))
}

fn bind_shared_opt(state: &Path, root: &Path) -> Result<bool, Box<dyn std::error::Error>> {
    let Some((source, target)) = shared_opt_paths(state, root)? else {
        return Ok(false);
    };
    bind_if_both_dirs_exist(&source, &target)?;
    Ok(true)
}

fn encrypted_state_binds(state_mount: &Path, root_mount: &Path) -> [(PathBuf, PathBuf); 4] {
    [
        (state_mount.join("c/home"), root_mount.join("home")),
        (state_mount.join("c/home/root"), root_mount.join("root")),
        (
            state_mount.join("c/home/bluetooth"),
            root_mount.join("var/lib/bluetooth"),
        ),
        (state_mount.join("c/nix"), root_mount.join("nix")),
    ]
}

fn bind_encrypted_state_paths(state_mount: &str, root_mount: &str) {
    for (source, target) in encrypted_state_binds(Path::new(state_mount), Path::new(root_mount)) {
        optional_bind(&source, &target, bind_if_both_dirs_exist);
    }
    // The store bind above replaces the root's whole /nix with the shared
    // host tree (STATE c/nix), including /nix/var/nix/profiles. Init selection
    // never consults that shared profile: each root supplies /sbin/init or a
    // conventional systemd path, unless an operator override owns handoff.
}

fn optional_bind(
    source: &Path,
    target: &Path,
    bind: impl FnOnce(&Path, &Path) -> Result<(), Box<dyn std::error::Error>>,
) -> bool {
    match bind(source, target) {
        Ok(()) => true,
        Err(e) => {
            eprintln!(
                "initos: optional bind source={} target={} failed (continuing): {}",
                source.display(), target.display(), e
            );
            false
        }
    }
}

#[cfg(test)]
mod optional_bind_tests {
    use super::*;

    #[test]
    fn shared_opt_requires_real_empty_mountpoint() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        let root = dir.path().join("root");
        let source = state.join("c/opt");
        let target = root.join("opt");
        fs::create_dir_all(&source).unwrap();
        fs::create_dir_all(&root).unwrap();
        assert!(shared_opt_paths(&state, &root).unwrap().is_none());
        std::os::unix::fs::symlink(&source, &target).unwrap();
        assert!(shared_opt_paths(&state, &root).unwrap().is_none());
        fs::remove_file(&target).unwrap();
        fs::create_dir(&target).unwrap();
        assert_eq!(shared_opt_paths(&state, &root).unwrap(), Some((source, target.clone())));
        fs::write(target.join("distro-tool"), "").unwrap();
        assert!(shared_opt_paths(&state, &root).unwrap().is_none());
    }

    #[test]
    fn selected_mesh_root_missing_optional_mountpoint_is_nonfatal() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        let root = dir.path().join("signed-mesh");
        fs::create_dir_all(state.join("c/home/root")).unwrap();
        fs::create_dir_all(&root).unwrap();
        // Force a real target creation failure without CAP_SYS_ADMIN.
        fs::write(root.join("home"), b"not a mountpoint").unwrap();
        assert!(!optional_bind(&state.join("c/home"), &root.join("home"), bind_if_both_dirs_exist));
        // The complete production loop also attempts /root and /nix and returns
        // without aborting mesh preparation after the failed bind.
        fs::write(root.join("root"), b"not a mountpoint").unwrap();
        bind_encrypted_state_paths(state.to_str().unwrap(), root.to_str().unwrap());
        let mut attempted = false;
        assert!(optional_bind(&state, &root, |_, _| { attempted = true; Ok(()) }));
        assert!(attempted);
    }

    #[test]
    fn bluetooth_state_bind_creates_missing_target_and_rejects_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        let root = dir.path().join("root");
        let binds = encrypted_state_binds(&state, &root);
        assert!(binds.contains(&(
            state.join("c/home/bluetooth"),
            root.join("var/lib/bluetooth")
        )));

        // Missing source skips without creating /var/lib/bluetooth on target.
        fs::create_dir_all(&root).unwrap();
        bind_if_both_dirs_exist(&state.join("c/home/bluetooth"), &root.join("var/lib/bluetooth"))
            .unwrap();
        assert!(!root.join("var/lib/bluetooth").exists());

        // Symlinked target (even dangling or pointing to a directory) is handled non-fatally
        // and never replaced.
        fs::create_dir_all(state.join("c/home/bluetooth")).unwrap();
        fs::create_dir_all(root.join("var/lib")).unwrap();
        std::os::unix::fs::symlink("/home/bluetooth", root.join("var/lib/bluetooth")).unwrap();
        assert!(!optional_bind(
            &state.join("c/home/bluetooth"),
            &root.join("var/lib/bluetooth"),
            bind_if_both_dirs_exist
        ));
        assert_eq!(
            fs::read_link(root.join("var/lib/bluetooth")).unwrap(),
            Path::new("/home/bluetooth")
        );

        // Missing /var/lib/bluetooth parent dirs can be created on a writable rootfs;
        // bind_if_both_dirs_exist only fails later at mount(2) without CAP_SYS_ADMIN.
        fs::remove_file(root.join("var/lib/bluetooth")).unwrap();
        fs::remove_dir_all(root.join("var")).unwrap();
        assert!(!optional_bind(
            &state.join("c/home/bluetooth"),
            &root.join("var/lib/bluetooth"),
            bind_if_both_dirs_exist
        ));
        assert!(fs::symlink_metadata(root.join("var/lib/bluetooth"))
            .unwrap()
            .is_dir());
    }
}

fn bind_if_both_dirs_exist(source: &Path, target: &Path) -> Result<(), Box<dyn std::error::Error>> {
    if !source.is_dir() {
        eprintln!(
            "initos: skipping bind {} (source missing)",
            source.display()
        );
        return Ok(());
    }
    match fs::symlink_metadata(target) {
        Ok(meta) if meta.is_dir() => {}
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(format!(
                "bind target {} is a symlink; refusing to bind through it",
                target.display()
            )
            .into());
        }
        Ok(_) => {
            return Err(format!(
                "bind target {} exists and is not a directory",
                target.display()
            )
            .into());
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            // Conventional roots are writable at this point, so missing
            // mountpoints (including /var/lib/bluetooth) are created rather than
            // silently skipped: a staged NixOS root must get /nix (shared store
            // bind) or its /sbin/init store path cannot exec. On a read-only
            // root the creation fails and the bind is reported as an actionable
            // provider bug instead of a quiet skip that would leave /nix or /z
            // absent after handoff.
            if let Err(e) = fs::create_dir_all(target) {
                return Err(format!(
                    "bind target {} missing and could not be created ({}): the root must provide this mountpoint (see docs/3-root-nixos.md)",
                    target.display(),
                    e
                )
                .into());
            }
            eprintln!(
                "initos: created missing state bind mountpoint {}",
                target.display()
            );
        }
        Err(e) => {
            return Err(format!(
                "failed to inspect bind target {} ({})",
                target.display(),
                e
            )
            .into());
        }
    }

    let source_str = source
        .to_str()
        .ok_or_else(|| format!("path is not valid UTF-8: {}", source.display()))?;
    let target_str = target
        .to_str()
        .ok_or_else(|| format!("path is not valid UTF-8: {}", target.display()))?;
    eprintln!(
        "initos: binding {} to {}",
        source.display(),
        target.display()
    );
    crate::mount::recursive_bind_mount(source_str, target_str)?;
    Ok(())
}

fn bind_if_root_dir_exists(
    root_mount: &str,
    source_rel: &str,
    target_rel: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let source = Path::new(root_mount).join(source_rel);
    if !source.is_dir() {
        return Ok(());
    }
    let target = boot_handoff::resolve(Path::new(root_mount), target_rel)?;

    if !target.is_dir() {
        eprintln!(
            "initos: {} not found in rootfs, skipping bind mount",
            target.display()
        );
        return Ok(());
    }

    let source_str = source
        .to_str()
        .ok_or_else(|| format!("path is not valid UTF-8: {}", source.display()))?;
    let target_str = target
        .to_str()
        .ok_or_else(|| format!("path is not valid UTF-8: {}", target.display()))?;
    eprintln!(
        "initos: binding {} to {}",
        source.display(),
        target.display()
    );
    crate::mount::recursive_bind_mount(source_str, target_str)?;
    Ok(())
}

fn mount_system_filesystems(root_mount: &str) -> Result<(), Box<dyn std::error::Error>> {
    mount_pseudo_in_root(root_mount, "proc", "proc")?;
    mount_pseudo_in_root(root_mount, "sysfs", "sys")?;
    mount_optional_pseudo_in_root(root_mount, "efivarfs", "sys/firmware/efi/efivars")?;
    mount_pseudo_in_root(root_mount, "devtmpfs", "dev")?;
    mount_fs_in_root(root_mount, "devpts", "dev/pts", "devpts")?;
    mount_fs_in_root(root_mount, "tmpfs", "dev/shm", "tmpfs")?;
    mount_fs_in_root(root_mount, "tmpfs", "run", "tmpfs")?;
    mount_fs_in_root(root_mount, "none", "sys/fs/cgroup", "cgroup2")?;
    mount_fs_in_root(root_mount, "tmpfs", "tmp", "tmpfs")?;
    Ok(())
}

fn mount_optional_pseudo_in_root(
    root_mount: &str,
    fs_type: &str,
    target_rel: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let target = Path::new(root_mount).join(target_rel);
    let target_str = target
        .to_str()
        .ok_or_else(|| format!("path is not valid UTF-8: {}", target.display()))?;
    eprintln!("initos: mounting {} at {}", fs_type, target.display());
    if let Err(e) = crate::mount::mount_pseudo_fs(fs_type, target_str) {
        eprintln!(
            "initos: failed to mount {} at {}: {}",
            fs_type,
            target.display(),
            e
        );
    }
    Ok(())
}

fn mount_pseudo_in_root(
    root_mount: &str,
    fs_type: &str,
    target_rel: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let target = Path::new(root_mount).join(target_rel);
    let target_str = target
        .to_str()
        .ok_or_else(|| format!("path is not valid UTF-8: {}", target.display()))?;
    eprintln!("initos: mounting {} at {}", fs_type, target.display());
    crate::mount::mount_pseudo_fs(fs_type, target_str)?;
    Ok(())
}

fn system_fs_mount_spec(
    target_rel: &str,
    fs_type: &str,
) -> (libc::c_ulong, Option<&'static str>) {
    match (target_rel, fs_type) {
        ("dev/pts", "devpts") => (
            libc::MS_NOSUID | libc::MS_NOEXEC,
            Some("gid=5,mode=620,ptmxmode=0666"),
        ),
        ("dev/shm", "tmpfs") => (
            libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC,
            Some("mode=1777"),
        ),
        ("run", "tmpfs") => (libc::MS_NOSUID | libc::MS_NODEV, Some("mode=0755")),
        ("tmp", "tmpfs") => (libc::MS_NOSUID | libc::MS_NODEV, Some("mode=1777")),
        ("home", "tmpfs") => (libc::MS_NOSUID | libc::MS_NODEV, Some("mode=0755")),
        ("sys/fs/cgroup", "cgroup2") => (libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC, None),
        _ => (0, None),
    }
}

fn mount_fs_in_root(
    root_mount: &str,
    source: &str,
    target_rel: &str,
    fs_type: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let target = Path::new(root_mount).join(target_rel);
    let target_str = target
        .to_str()
        .ok_or_else(|| format!("path is not valid UTF-8: {}", target.display()))?;
    eprintln!("initos: mounting {} at {}", fs_type, target.display());
    let (flags, options) = system_fs_mount_spec(target_rel, fs_type);
    crate::mount::mount_filesystem_with_flags(source, target_str, fs_type, flags, options)?;
    Ok(())
}

fn mount_host_image(
    state_mount: &str,
    root_mount: &str,
    image_name: &str,
    target_rel: &str,
    verified_boot: bool,
    boot_partition_id: Option<u32>,
    pub_key: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let Some(image_path) =
        find_host_image(state_mount, image_name, boot_partition_id, verified_boot)?
    else {
        eprintln!("initos: {} not found, skipping mount", image_name);
        return Ok(());
    };

    let image_path_str = image_path
        .to_str()
        .ok_or_else(|| format!("path is not valid UTF-8: {}", image_path.display()))?;
    let image_file = verify_image_trusted_open(image_path_str, pub_key, verified_boot)?;

    let target = Path::new(root_mount).join(target_rel);
    let target_str = target
        .to_str()
        .ok_or_else(|| format!("path is not valid UTF-8: {}", target.display()))?;
    eprintln!(
        "initos: mounting {} at {}",
        image_path.display(),
        target.display()
    );
    crate::mount::mount_erofs_file(image_file, target_str)?;
    eprintln!(
        "initos: mounted {} at {}",
        image_path.display(),
        target.display()
    );
    Ok(())
}

fn partitioned_image_path(path: &Path, part_id: u32) -> Option<PathBuf> {
    let parent = path.parent()?;
    let file_name = path.file_name()?;
    Some(parent.join(part_id.to_string()).join(file_name))
}

fn check_partitioned_image(
    orig_path: &Path,
    part_id: u32,
    verified_boot: bool,
) -> Result<Option<PathBuf>, Box<dyn std::error::Error>> {
    if let Some(part_path) = partitioned_image_path(orig_path, part_id) {
        let mut sig_exists = false;

        let sig_path1 = crate::verify::detached_sig_path(&part_path, ".sig");
        if sig_path1.exists() {
            sig_exists = true;
        } else if let Some(parent) = part_path.parent() {
            if let Ok(entries) = std::fs::read_dir(parent) {
                let file_name_str = part_path.file_name().unwrap().to_string_lossy();
                let sig_suffix = format!("{}.", file_name_str);
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    if name.starts_with(&sig_suffix) && name.ends_with(".sig") {
                        sig_exists = true;
                        break;
                    }
                }
            }
        }

        if part_path.exists() {
            if sig_exists || !verified_boot {
                eprintln!(
                    "initos: partitioned image{} found at {}",
                    if sig_exists { " and signature" } else { "" },
                    part_path.display()
                );
                return Ok(Some(part_path));
            }
            return Err(format!(
                "partitioned image {} exists but has no signature (Secure Boot requires signatures)",
                part_path.display()
            ).into());
        }
    }
    Ok(None)
}

fn find_host_image(
    state_mount: &str,
    image_name: &str,
    boot_partition_id: Option<u32>,
    verified_boot: bool,
) -> Result<Option<PathBuf>, Box<dyn std::error::Error>> {
    let base = Path::new(state_mount).join("initos").join(image_name);
    if let Some(part_id) = boot_partition_id {
        return check_partitioned_image(&base, part_id, verified_boot);
    }

    Ok(base.exists().then_some(base))
}

fn kernel_release() -> Result<String, Box<dyn std::error::Error>> {
    match fs::read_to_string("/proc/sys/kernel/osrelease") {
        Ok(release) => Ok(release.trim().to_string()),
        Err(_) => {
            let mut uts = std::mem::MaybeUninit::<libc::utsname>::uninit();
            if unsafe { libc::uname(uts.as_mut_ptr()) } != 0 {
                return Err(io::Error::last_os_error().into());
            }
            let uts = unsafe { uts.assume_init() };
            let bytes: Vec<u8> = uts
                .release
                .iter()
                .take_while(|&&c| c != 0)
                .map(|&c| c as u8)
                .collect();
            Ok(String::from_utf8(bytes)?)
        }
    }
}

/// Verify an image using Ed25519 if a public key is provided.
pub fn verify_image_if_key(img: &str, pub_key: &str) -> Result<(), Box<dyn std::error::Error>> {
    if pub_key.trim().is_empty() {
        return Ok(());
    }
    verify_image_trusted_open(img, pub_key, false).map(|_| ())
}

/// Verify an image file and return its already-opened handle so callers can
/// mount the exact verified inode without reopening the path.
///
/// Intentional trust order: when `pub_key` (`INITOS_PUB_KEY`) is non-empty
/// (including from a signed kernel config), Ed25519 verification takes
/// priority over UEFI `db`. Otherwise UEFI `db` is enforced when `verified_boot`
/// is true, and development mode (`verified_boot == false`) skips verification.
pub fn verify_image_trusted_open(
    img: &str,
    pub_key: &str,
    verified_boot: bool,
) -> Result<fs::File, Box<dyn std::error::Error>> {
    let efi_base_path =
        env::var("INITOS_EFI_PATH").unwrap_or_else(|_| "/sys/firmware/efi/efivars".to_string());
    let key = (!pub_key.trim().is_empty()).then_some(pub_key);
    if key.is_some() {
        eprintln!("initos: verifying image {} with Ed25519 pub key", img);
    } else if verified_boot {
        eprintln!("initos: verifying image {} with UEFI db", img);
    }
    let file = crate::verify::open_and_verify_boot_image(
        Path::new(img),
        key,
        verified_boot,
        &efi_base_path,
    )?;
    if key.is_some() {
        eprintln!("initos: image signature verified OK");
    } else if verified_boot {
        eprintln!("initos: image db signature verified OK");
    }
    Ok(file)
}

/// Verify an image using `INITOS_PUB_KEY` (if non-empty, taking priority over
/// UEFI `db`) or UEFI `db` when `verified_boot` is true.
pub fn verify_image_trusted(
    img: &str,
    pub_key: &str,
    verified_boot: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    verify_image_trusted_open(img, pub_key, verified_boot).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    #[test]
    #[ignore = "requires a private mount namespace and CAP_SYS_ADMIN"]
    fn runtime_tmpfs_is_trusted_while_tmp_stays_shared() {
        use std::os::unix::fs::MetadataExt;
        let root = tempdir().unwrap();
        for (path, mode) in [("run", 0o755), ("tmp", 0o1777)] {
            mount_fs_in_root(root.path().to_str().unwrap(), "tmpfs", path, "tmpfs").unwrap();
            let target = root.path().join(path);
            let meta = fs::metadata(&target).unwrap();
            assert_eq!(meta.mode() & 0o7777, mode, "{path}");
            assert_eq!(meta.uid(), 0, "{path}");
            let target = std::ffi::CString::new(target.to_str().unwrap()).unwrap();
            assert_eq!(unsafe { libc::umount(target.as_ptr()) }, 0);
        }
    }

    #[test]
    fn ensure_next_slot_dir_creates_inactive_slot_only() {
        let dir = tempdir().unwrap();
        ensure_next_slot_dir(dir.path(), Some(101)).unwrap();
        assert!(!dir.path().join("initos").exists());

        let base = dir.path().join("initos");
        fs::create_dir(&base).unwrap();
        for (active, next) in [(101, "102"), (102, "101")] {
            ensure_next_slot_dir(dir.path(), Some(active)).unwrap();
            ensure_next_slot_dir(dir.path(), Some(active)).unwrap();
            assert!(base.join(next).is_dir());
            for name in [".current", ".next", "current", "next"] {
                assert!(!base.join(name).exists());
            }
        }
        ensure_next_slot_dir(dir.path(), None).unwrap();
        ensure_next_slot_dir(dir.path(), Some(103)).unwrap();
    }

    #[test]
    fn publish_boot_links_writes_run_initos_state() {
        let dir = tempdir().unwrap();
        publish_boot_links(
            dir.path(),
            Some(101),
            Some(Path::new("/dev/nvme0n1p101")),
            true,
        );
        let run_dir = dir.path().join("run/initos");
        assert_eq!(fs::read_to_string(run_dir.join("verified")).unwrap(), "1\n");
        assert_eq!(fs::read_link(run_dir.join("current")).unwrap(), Path::new("/z/initos/101"));
        assert_eq!(fs::read_link(run_dir.join("next")).unwrap(), Path::new("/z/initos/102"));
        assert_eq!(fs::read_to_string(run_dir.join("current-bootnum")).unwrap(), "0101\n");
        assert_eq!(fs::read_to_string(run_dir.join("next-bootnum")).unwrap(), "0102\n");
        assert_eq!(fs::read_link(run_dir.join("current-esp")).unwrap(), Path::new("/dev/nvme0n1p101"));
        assert_eq!(fs::read_link(run_dir.join("next-esp")).unwrap(), Path::new("/dev/nvme0n1p102"));

        let unverified = tempdir().unwrap();
        publish_boot_links(unverified.path(), Some(102), None, false);
        let u_dir = unverified.path().join("run/initos");
        assert!(!u_dir.join("verified").exists());
        assert_eq!(fs::read_link(u_dir.join("current")).unwrap(), Path::new("/z/initos/102"));
        assert_eq!(fs::read_link(u_dir.join("next")).unwrap(), Path::new("/z/initos/101"));
        assert_eq!(fs::read_to_string(u_dir.join("current-bootnum")).unwrap(), "0102\n");
        assert_eq!(fs::read_to_string(u_dir.join("next-bootnum")).unwrap(), "0101\n");
        assert!(!u_dir.join("next-esp").exists());
    }

    #[test]
    fn development_fallback_matrix() {
        assert!(allow_dev_fallback(Some(false)));
        assert!(!allow_dev_fallback(Some(true)));
        assert!(!allow_dev_fallback(None));
    }

    #[test]
    fn canonical_boot_store_ignores_legacy_img_and_os_store() {
        let dir = tempdir().unwrap();
        let state = dir.path().to_str().unwrap();
        let legacy = dir.path().join("img/composefs/objects");
        let current = dir.path().join("initos/boot-cfs/objects");
        fs::create_dir_all(&legacy).unwrap();
        fs::create_dir_all(dir.path().join("composefs/objects")).unwrap();
        assert_eq!(boot_objects(state), current);
        fs::create_dir_all(&current).unwrap();
        assert_eq!(boot_objects(state), current);
    }

    #[test]
    fn canonical_images_prefer_slot_and_ignore_legacy_img() {
        let dir = tempdir().unwrap();
        let state = dir.path().to_str().unwrap();
        let name = "initos.erofs";
        let legacy = dir.path().join("img/101");
        let current = dir.path().join("initos/101");
        for slot in [&legacy, &current] {
            fs::create_dir_all(slot).unwrap();
            fs::write(slot.join(name), b"image").unwrap();
            fs::write(slot.join("initos.erofs.sig"), b"signature").unwrap();
        }
        assert_eq!(
            root_image_path(state, "/initos/initos.erofs", Some(101), true).unwrap(),
            current.join(name)
        );
        // /img/ is not special-cased to /initos/.
        assert_eq!(
            root_image_path(state, "/img/initos.erofs", None, false).unwrap(),
            dir.path().join("img").join(name)
        );
        assert_eq!(
            find_host_image(state, name, Some(101), true).unwrap(),
            Some(current.join(name))
        );
        let candidates = boot_image_candidates(state, name, Some(101));
        assert_eq!(candidates, vec![current.join(name)]);

        fs::remove_file(current.join("initos.erofs.sig")).unwrap();
        // Missing signature on slot fails closed in verified mode.
        assert!(root_image_path(state, "/initos/initos.erofs", Some(101), true).is_err());
        fs::remove_file(current.join(name)).unwrap();
        // Numbered slot must never fall back to legacy img/101 or flat /initos/.
        fs::write(dir.path().join("initos").join(name), b"flat").unwrap();
        assert_eq!(
            find_host_image(state, name, Some(101), true).unwrap(),
            None
        );
        assert!(root_image_path(state, "/initos/initos.erofs", Some(101), true).is_err());
        assert_eq!(
            find_host_image(state, name, None, false).unwrap(),
            Some(dir.path().join("initos").join(name))
        );
        fs::remove_file(dir.path().join("initos").join(name)).unwrap();
        fs::write(dir.path().join("img").join(name), b"legacy flat").unwrap();
        assert_eq!(
            find_host_image(state, name, None, false).unwrap(),
            None
        );
    }

    #[test]
    fn migration_does_not_rewrite_custom_root_image_paths() {
        let dir = tempdir().unwrap();
        let state = dir.path().to_str().unwrap();
        let custom = dir.path().join("custom/root.erofs");
        fs::create_dir_all(custom.parent().unwrap()).unwrap();
        fs::write(&custom, b"custom").unwrap();
        assert_eq!(
            root_image_path(state, "/custom/root.erofs", None, false).unwrap(),
            custom
        );
        let slot = dir.path().join("custom/102");
        fs::create_dir_all(&slot).unwrap();
        fs::write(slot.join("root.erofs"), b"custom slot").unwrap();
        fs::write(slot.join("root.erofs.sig"), b"signature").unwrap();
        assert_eq!(
            root_image_path(state, "/custom/root.erofs", Some(102), true).unwrap(),
            slot.join("root.erofs")
        );
    }

    #[test]
    fn select_init_slot_override_matches_boot_partition_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempdir().unwrap();
        let state = dir.path().to_str().unwrap();
        let current = dir.path().join("c/home/root/etc/init");
        let legacy = dir.path().join("c/initos/init");
        let slot101 = dir.path().join("c/initos/init-101");
        let slot102 = dir.path().join("c/initos/init-102");
        let unknown = dir.path().join("c/initos/init-103");
        let unnumbered = dir.path().join("c/initos/init-0");
        let distro = dir.path().join("sbin/init");
        for path in [
            &current, &legacy, &slot101, &slot102, &unknown, &unnumbered, &distro,
        ] {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, b"#!/bin/sh\n").unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        // Per-root generation opt-in belongs to the distro launcher. It must
        // never let generic handoff bypass the slot or shared operator hook.
        fs::create_dir_all(dir.path().join("etc/initos")).unwrap();
        fs::write(
            dir.path().join("etc/initos/nixos-profile"),
            b"/nix/var/nix/profiles/initos/fixture\n",
        )
        .unwrap();
        for slot in [101, 102] {
            assert_eq!(
                select_init(state, state, Some(slot)).unwrap().path,
                format!("/z/c/initos/init-{slot}")
            );
        }
        for slot in [None, Some(0), Some(103)] {
            assert_eq!(
                select_init(state, state, slot).unwrap().path,
                "/z/c/home/root/etc/init"
            );
        }
        // A non-executable or directory override cannot hide the shared hook,
        // nor may the other slot's executable take its place.
        fs::set_permissions(&slot101, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(
            select_init(state, state, Some(101)).unwrap().path,
            "/z/c/home/root/etc/init"
        );
        fs::remove_file(&slot101).unwrap();
        fs::create_dir(&slot101).unwrap();
        assert_eq!(
            select_init(state, state, Some(101)).unwrap().path,
            "/z/c/home/root/etc/init"
        );
        fs::remove_dir(&slot101).unwrap();
        fs::remove_file(&slot102).unwrap();
        fs::write(&slot101, b"#!/bin/sh\n").unwrap();
        fs::set_permissions(&slot101, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            select_init(state, state, Some(102)).unwrap().path,
            "/z/c/home/root/etc/init"
        );
        fs::remove_file(&slot101).unwrap();
        // Missing matching hooks retain the canonical shared override.
        for slot in [Some(101), Some(102)] {
            assert_eq!(
                select_init(state, state, slot).unwrap().path,
                "/z/c/home/root/etc/init"
            );
        }
        fs::set_permissions(&current, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(
            select_init(state, state, Some(101)).unwrap().path,
            "/sbin/init"
        );
        fs::remove_file(&current).unwrap();
        // The executable legacy global hook is never a fallback.
        for slot in [Some(101), Some(102), None, Some(0), Some(103)] {
            assert_eq!(select_init(state, state, slot).unwrap().path, "/sbin/init");
        }
    }

    #[test]
    fn mesh_rescue_init_preserves_distro_precedence() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempdir().unwrap();
        let root = dir.path().to_str().unwrap();
        let path = dir.path().join("opt/ssh-mesh/bin/mesh-init");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, b"#!/bin/sh\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        // Mutable distro /opt must never supply the recovery executable.
        assert!(select_init(root, root, None).is_err());
        let distro = dir.path().join("sbin/init");
        fs::create_dir_all(distro.parent().unwrap()).unwrap();
        fs::write(&distro, b"#!/bin/sh\n").unwrap();
        fs::set_permissions(&distro, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(select_init(root, root, None).unwrap().path, "/sbin/init");
    }

    #[test]
    fn test_partitioned_image_path() {
        let path = Path::new("/foo/bar/image.erofs");
        let result = partitioned_image_path(path, 101).unwrap();
        assert_eq!(result, Path::new("/foo/bar/101/image.erofs"));
    }

    #[test]
    fn test_check_partitioned_image_exists_and_signed() {
        let dir = tempdir().unwrap();
        let base_path = dir.path();

        let orig_img = base_path.join("modules-test.erofs");

        // 1. Create a partitioned directory, image, and signature
        let part_dir = base_path.join("101");
        fs::create_dir(&part_dir).unwrap();

        let part_img = part_dir.join("modules-test.erofs");
        fs::write(&part_img, b"test image").unwrap();

        let part_sig = part_dir.join("modules-test.erofs.sig");
        fs::write(&part_sig, b"test signature").unwrap();

        // 2. Check check_partitioned_image (dev mode: no sig requirement)
        let result = check_partitioned_image(&orig_img, 101, false).unwrap();
        assert_eq!(result, Some(part_img.clone()));

        // 3. Without signature in dev mode, still select the slot image without flat fallback
        fs::remove_file(&part_sig).unwrap();
        assert_eq!(
            check_partitioned_image(&orig_img, 101, false).unwrap(),
            Some(part_img.clone())
        );

        // 3b. Without signature in verified mode, it should error
        assert!(check_partitioned_image(&orig_img, 101, true).is_err());

        // 4. Without image, it should return None
        fs::write(&part_sig, b"test signature").unwrap();
        fs::remove_file(&part_img).unwrap();
        assert!(check_partitioned_image(&orig_img, 101, false)
            .unwrap()
            .is_none());
    }

    #[test]
    fn bind_sidecar_opt_skips_shared_store_nixos_before_nix_bind() {
        let dir = tempdir().unwrap();
        let sidecar = dir.path().join("sidecar");
        fs::create_dir_all(sidecar.join("opt/initos/bin")).unwrap();

        let nixos_marker = dir.path().join("nixos-marker");
        fs::create_dir_all(nixos_marker.join("etc")).unwrap();
        fs::write(nixos_marker.join("etc/NIXOS"), b"").unwrap();
        assert!(is_nixos_managed_root(&nixos_marker));
        bind_sidecar_opt(nixos_marker.to_str().unwrap(), &sidecar).unwrap();
        assert!(!nixos_marker.join("opt").exists());

        let nixos_profile = dir.path().join("nixos-profile");
        fs::create_dir_all(nixos_profile.join("etc/initos")).unwrap();
        fs::write(
            nixos_profile.join("etc/initos/nixos-profile"),
            b"/nix/var/nix/profiles/initos/ROOTA\n",
        )
        .unwrap();
        assert!(is_nixos_managed_root(&nixos_profile));
        bind_sidecar_opt(nixos_profile.to_str().unwrap(), &sidecar).unwrap();
        assert!(!nixos_profile.join("opt").exists());

        let debian = dir.path().join("debian");
        fs::create_dir_all(debian.join("nix")).unwrap();
        assert!(!is_nixos_managed_root(&debian));
    }

    #[test]
    fn test_find_host_image_partitioned_first() {
        let dir = tempdir().unwrap();
        let base_path = dir.path();

        // Setup legacy img directory (must be ignored).
        let legacy_dir = base_path.join("img");
        fs::create_dir(&legacy_dir).unwrap();
        fs::write(legacy_dir.join("modules-test.erofs"), b"legacy").unwrap();

        // Setup canonical initos image path.
        let initos_dir = base_path.join("initos");
        fs::create_dir(&initos_dir).unwrap();
        let default_img = initos_dir.join("modules-test.erofs");
        fs::write(&default_img, b"default image").unwrap();

        // Setup partitioned image path.
        let part_dir = initos_dir.join("101");
        fs::create_dir(&part_dir).unwrap();
        let part_img = part_dir.join("modules-test.erofs");
        fs::write(&part_img, b"partitioned image").unwrap();
        let part_sig = part_dir.join("modules-test.erofs.sig");
        fs::write(&part_sig, b"sig").unwrap();

        let state_mount = base_path.to_str().unwrap();

        // With partition ID 101, it should find the partitioned one (dev mode)
        let found = find_host_image(state_mount, "modules-test.erofs", Some(101), false)
            .unwrap()
            .unwrap();
        assert_eq!(found, part_img);

        // Without partition ID, it should fall back to default
        let found_default = find_host_image(state_mount, "modules-test.erofs", None, false)
            .unwrap()
            .unwrap();
        assert_eq!(found_default, default_img);
    }

    #[test]
    fn test_find_host_image_prefers_nix_store_slot_link_layout() {
        let dir = tempdir().unwrap();
        let slot_dir = dir.path().join("initos/102");
        fs::create_dir_all(&slot_dir).unwrap();
        let slot_image = slot_dir.join("modules-test.erofs");
        fs::write(&slot_image, b"slot image").unwrap();
        fs::write(slot_dir.join("modules-test.erofs.sig"), b"signature").unwrap();

        let found = find_host_image(
            dir.path().to_str().unwrap(),
            "modules-test.erofs",
            Some(102),
            false,
        )
        .unwrap();

        assert_eq!(found, Some(slot_image));
    }

    #[test]
    fn distro_without_sidecar_keeps_its_own_init() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempdir().unwrap();
        let state = dir.path().join("state");
        let root = dir.path().join("root");
        fs::create_dir_all(state.join("initos/101")).unwrap();
        fs::create_dir_all(root.join("sbin")).unwrap();
        fs::write(root.join("sbin/init"), b"#!/bin/sh\n").unwrap();
        fs::set_permissions(root.join("sbin/init"), fs::Permissions::from_mode(0o755)).unwrap();
        mount_sidecar(state.to_str().unwrap(), root.to_str().unwrap(), None, true, Some(101), "", false)
            .unwrap();
        assert_eq!(select_init(state.to_str().unwrap(), root.to_str().unwrap(), Some(101)).unwrap().path, "/sbin/init");
    }

    #[test]
    fn select_init_rejects_directories_even_with_distro_marker() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempdir().unwrap();
        let state = dir.path().join("state");
        fs::create_dir_all(state.join("c/home/root/etc/init")).unwrap();
        let root = dir.path().join("root");
        // A directory (exec bits set, as directories are) is never an init.
        fs::create_dir_all(root.join("sbin/init")).unwrap();
        fs::set_permissions(root.join("sbin/init"), fs::Permissions::from_mode(0o755)).unwrap();
        // A distro marker does not change generic init selection.
        fs::create_dir_all(root.join("etc")).unwrap();
        fs::write(root.join("etc/NIXOS"), b"").unwrap();
        let error = match select_init(state.to_str().unwrap(), root.to_str().unwrap(), None) {
            Ok(init) => panic!("unexpectedly selected init {}", init.path),
            Err(error) => error,
        };
        let error = error.to_string();
        assert!(error.contains("no executable distro init"), "{error}");
    }

    #[test]
    fn select_init_uses_sbin_init_regardless_of_distro_marker_or_profile() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempdir().unwrap();
        let state = dir.path().join("state");
        fs::create_dir_all(&state).unwrap();
        let root = dir.path().join("ROOT102");
        let mkexec = |rel: &str| {
            let path = root.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, b"#!/bin/sh\n").unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        };
        fs::create_dir_all(root.join("etc")).unwrap();
        fs::write(root.join("etc/NIXOS"), b"").unwrap();
        // Profiles are not implicit init candidates, even on a marked root.
        mkexec("nix/var/nix/profiles/system/init");
        mkexec("nix/var/nix/profiles/system/bin/init");
        assert!(select_init(state.to_str().unwrap(), root.to_str().unwrap(), None).is_err());
        mkexec("sbin/init");
        let init = select_init(state.to_str().unwrap(), root.to_str().unwrap(), None).unwrap();
        assert_eq!(init.path, "/sbin/init");
        assert!(!init.systemd);
        assert!(init.args.is_empty());
        fs::remove_dir_all(root.join("nix")).unwrap();
        assert_eq!(
            select_init(state.to_str().unwrap(), root.to_str().unwrap(), None)
                .unwrap()
                .path,
            "/sbin/init"
        );
    }

    #[test]
    fn select_init_global_store_profile_never_hijacks_a_debian_root() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempdir().unwrap();
        let state = dir.path().join("state");
        fs::create_dir_all(&state).unwrap();
        // Debian root: after the shared-store bind, a system profile left
        // in the shared store (another root's, or the host's own nix) is
        // visible at /nix/var/nix/profiles. It must not be selected:
        // Debian keeps its own /sbin/init.
        let root = dir.path().join("ROOTA");
        let mkexec = |rel: &str| {
            let path = root.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, b"#!/bin/sh\n").unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        };
        mkexec("sbin/init");
        mkexec("nix/var/nix/profiles/system/init");
        assert_eq!(
            select_init(state.to_str().unwrap(), root.to_str().unwrap(), None)
                .unwrap()
                .path,
            "/sbin/init"
        );
    }

    #[test]
    fn flat_root_registration_has_no_nested_slot_fallback() {
        let dir = tempdir().unwrap();
        let state = dir.path().to_str().unwrap();
        for name in ["ROOTA", "ROOT101", "ROOT102"] {
            assert_eq!(
                flat_root_registration(state, name),
                dir.path().join("c/roots").join(name),
                "flat registration must ignore legacy <part-id>/ROOTA nesting"
            );
        }
    }

    #[test]
    fn find_data_device_with_bounds_strategy1_and_guards_fallback() {
        let mut boot_calls = 0usize;
        let mut global_calls = 0usize;
        let mut fallback_calls = 0usize;
        let dev = find_data_device_with(
            Duration::from_millis(10),
            Duration::from_millis(60),
            Duration::from_millis(5),
            true,
            true,
            || {
                boot_calls += 1;
                Ok(None)
            },
            || {
                global_calls += 1;
                Ok(PathBuf::from("/dev/vda2"))
            },
            || {
                fallback_calls += 1;
                Ok(Some(PathBuf::from("/dev/sda1")))
            },
        )
        .unwrap();
        assert_eq!(dev, PathBuf::from("/dev/vda2"));
        assert!(boot_calls >= 1);
        assert_eq!(global_calls, 1);
        assert_eq!(fallback_calls, 0);

        // Verified boot refuses unlabelled part1 fallback after Strategy 2 fails.
        let mut fb_verified = 0usize;
        assert!(find_data_device_with(
            Duration::from_millis(1),
            Duration::from_millis(2),
            Duration::from_millis(1),
            true,
            true,
            || Ok(None),
            || Err(io::Error::new(io::ErrorKind::NotFound, "no label")),
            || {
                fb_verified += 1;
                Ok(Some(PathBuf::from("/dev/sda1")))
            },
        )
        .is_err());
        assert_eq!(fb_verified, 0);

        // Dev mode allows Strategy 3 fallback.
        let part1 = find_data_device_with(
            Duration::from_millis(1),
            Duration::from_millis(2),
            Duration::from_millis(1),
            true,
            false,
            || Ok(None),
            || Err(io::Error::new(io::ErrorKind::NotFound, "no label")),
            || Ok(Some(PathBuf::from("/dev/sda1"))),
        )
        .unwrap();
        assert_eq!(part1, PathBuf::from("/dev/sda1"));
    }

    #[test]
    fn host_image_steps_continue_modules_when_firmware_fails() {
        let mut mounted_mods = false;
        let mut bound_fw = false;
        let mut bound_mods = false;
        let err = run_host_image_steps(
            || Err("missing firmware"),
            || {
                mounted_mods = true;
                Ok::<(), &str>(())
            },
            || {
                bound_fw = true;
                Ok::<(), &str>(())
            },
            || {
                bound_mods = true;
                Ok::<(), &str>(())
            },
        )
        .unwrap_err();
        assert!(err.contains("missing firmware"), "{err}");
        assert!(!bound_fw);
        assert!(mounted_mods);
        assert!(bound_mods);
    }

    #[test]
    fn composefs_mnt_stem_and_persistent_rw_checks() {
        for bad in ["", ".", "..", ".hidden", "a/b", "a\0b", "initos", "firmware", "modules"] {
            assert!(!valid_mnt_stem(bad), "{bad:?}");
        }
        for good in ["debian", "nixos", "root-a"] {
            assert!(valid_mnt_stem(good), "{good:?}");
        }

        let dir = tempdir().unwrap();
        let good_rw = dir.path().join("good/rw");
        assert_eq!(
            prepare_persistent_composefs_rw(&good_rw).unwrap(),
            good_rw.to_str().unwrap()
        );
        assert!(good_rw.join("upper").is_dir());
        assert!(good_rw.join("work").is_dir());

        let blocked = dir.path().join("blocked");
        fs::write(&blocked, b"file").unwrap();
        assert!(prepare_persistent_composefs_rw(&blocked.join("rw")).is_err());
    }

    #[test]
    fn system_fs_mount_specs_apply_expected_flags_and_modes() {
        assert_eq!(
            system_fs_mount_spec("dev/pts", "devpts"),
            (
                libc::MS_NOSUID | libc::MS_NOEXEC,
                Some("gid=5,mode=620,ptmxmode=0666")
            )
        );
        assert_eq!(
            system_fs_mount_spec("dev/shm", "tmpfs"),
            (
                libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC,
                Some("mode=1777")
            )
        );
        assert_eq!(
            system_fs_mount_spec("run", "tmpfs"),
            (libc::MS_NOSUID | libc::MS_NODEV, Some("mode=0755"))
        );
        assert_eq!(
            system_fs_mount_spec("tmp", "tmpfs"),
            (libc::MS_NOSUID | libc::MS_NODEV, Some("mode=1777"))
        );
        assert_eq!(
            system_fs_mount_spec("home", "tmpfs"),
            (libc::MS_NOSUID | libc::MS_NODEV, Some("mode=0755"))
        );
        assert_eq!(
            system_fs_mount_spec("sys/fs/cgroup", "cgroup2"),
            (libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC, None)
        );
    }

    #[test]
    fn select_dev_emergency_shell_prefers_initrd_then_sidecar_then_distro() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempdir().unwrap();
        assert_eq!(select_dev_emergency_shell(dir.path()), "/opt/busybox/bin/sh");

        let distro = dir.path().join("bin/sh");
        fs::create_dir_all(distro.parent().unwrap()).unwrap();
        fs::write(&distro, b"#!/bin/sh\n").unwrap();
        fs::set_permissions(&distro, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(select_dev_emergency_shell(dir.path()), "/bin/sh");

        let sidecar = dir.path().join("mnt/initos/opt/busybox/bin/sh");
        fs::create_dir_all(sidecar.parent().unwrap()).unwrap();
        fs::write(&sidecar, b"#!/bin/sh\n").unwrap();
        fs::set_permissions(&sidecar, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            select_dev_emergency_shell(dir.path()),
            "/mnt/initos/opt/busybox/bin/sh"
        );

        let initrd = dir.path().join("opt/busybox/bin/sh");
        fs::create_dir_all(initrd.parent().unwrap()).unwrap();
        fs::write(&initrd, b"#!/bin/sh\n").unwrap();
        fs::set_permissions(&initrd, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(select_dev_emergency_shell(dir.path()), "/opt/busybox/bin/sh");
    }

    #[test]
    fn export_cfs_trust_merges_uefi_db_and_state_trust_and_prunes_stale() {
        use base64::Engine;
        use ed25519_dalek::SigningKey;
        use rand::rngs::OsRng;
        use std::os::unix::fs::PermissionsExt;

        let dir = tempdir().unwrap();
        let efi_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/efi");
        let state_trust = dir.path().join("c/initos/trust");
        let out_dir = dir.path().join("run/trust/cfs");
        fs::create_dir_all(&state_trust).unwrap();

        let sk = SigningKey::generate(&mut OsRng);
        let raw = sk.verifying_key().to_bytes();
        let ed_id = cfs_sig::verify::public_key_id(&raw);
        let ed_b64 = format!("{}\n", base64::engine::general_purpose::STANDARD.encode(raw));
        fs::write(state_trust.join(&ed_id), ed_b64.as_bytes()).unwrap();

        // Misnamed key and symlink must be skipped.
        let other_raw = SigningKey::generate(&mut OsRng).verifying_key().to_bytes();
        fs::write(state_trust.join("0000000000000000"), other_raw).unwrap();
        let linked_id = cfs_sig::verify::public_key_id(&other_raw);
        let outside = dir.path().join("outside-key");
        fs::write(&outside, other_raw).unwrap();
        std::os::unix::fs::symlink(&outside, state_trust.join(&linked_id)).unwrap();

        let count = export_cfs_trust(&out_dir, efi_dir.to_str().unwrap(), Some(&state_trust), "")
            .unwrap();
        assert_eq!(count, 2);

        let (db_cert, _) = &crate::efi::read_db_der(efi_dir.to_str().unwrap()).unwrap()[0];
        for id in [&db_cert.key_id, &ed_id] {
            let exported = out_dir.join(id);
            let mode = fs::metadata(&exported).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o644);
            let parsed =
                cfs_sig::verify::parse_trusted_public_key(&fs::read(&exported).unwrap()).unwrap();
            assert_eq!(parsed.key_id(), id.as_str());
        }
        assert!(!out_dir.join("0000000000000000").exists());
        assert!(!out_dir.join(&linked_id).exists());

        // Removing the state key and re-running prunes it from out_dir.
        fs::remove_file(state_trust.join(&ed_id)).unwrap();
        let count2 = export_cfs_trust(&out_dir, efi_dir.to_str().unwrap(), Some(&state_trust), "")
            .unwrap();
        assert_eq!(count2, 1);
        assert!(out_dir.join(&db_cert.key_id).exists());
        assert!(!out_dir.join(&ed_id).exists());
    }

    #[test]
    fn export_cfs_trust_skips_empty_dir_when_no_keys() {
        let dir = tempdir().unwrap();
        let out_dir = dir.path().join("run/trust/cfs");
        let missing = dir.path().join("missing");
        let count =
            export_cfs_trust(&out_dir, missing.to_str().unwrap(), Some(&missing), "").unwrap();
        assert_eq!(count, 0);
        assert!(!out_dir.exists());
    }

    #[test]
    fn export_cfs_trust_refuses_symlinked_state_trust_dir() {
        use ed25519_dalek::SigningKey;
        use rand::rngs::OsRng;

        let dir = tempdir().unwrap();
        let real_trust = dir.path().join("real-trust");
        fs::create_dir_all(&real_trust).unwrap();
        let raw = SigningKey::generate(&mut OsRng).verifying_key().to_bytes();
        let ed_id = cfs_sig::verify::public_key_id(&raw);
        fs::write(real_trust.join(&ed_id), raw).unwrap();

        let state_link = dir.path().join("trust-link");
        std::os::unix::fs::symlink(&real_trust, &state_link).unwrap();
        let out_dir = dir.path().join("run/trust/cfs");
        let missing = dir.path().join("missing-efi");

        let count =
            export_cfs_trust(&out_dir, missing.to_str().unwrap(), Some(&state_link), "").unwrap();
        assert_eq!(count, 0);
        assert!(!out_dir.exists());
    }
}

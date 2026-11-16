//! PID 1 boot sequence and initrd image handling.
//!
//! Keep docs/boot_sequence.md in sync with this module when changing boot
//! environment variables, paths, mount order, or switch-root behavior.

use std::env;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process;
use std::thread;
use std::time::{Duration, Instant};

const DEV_TPM_PREFIX: &[u8] = b"devc:";
const SECURE_TPM_PREFIX: &[u8] = b"secc:";

// TODO: remove legacy img paths after all hosts have migrated.
fn boot_objects(state_mount: &str) -> PathBuf {
    let current = Path::new(state_mount).join("initos/boot-cfs/objects");
    if current.is_dir() {
        current
    } else {
        Path::new(state_mount).join("img/composefs/objects")
    }
}

fn boot_image_candidates(state_mount: &str, name: &str, slot: Option<u32>) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    // TODO: remove legacy img paths after all hosts have migrated.
    for base in ["initos", "img"] {
        let base = Path::new(state_mount).join(base);
        if let Some(slot) = slot {
            candidates.push(base.join(slot.to_string()).join(name));
        }
        candidates.push(base.join(name));
    }
    candidates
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
        // TODO: remove the legacy img lookup after all hosts migrate.
        let mut bases = vec![Path::new(state_mount).join("initos").join(name)];
        if img.starts_with("/img/") || img.starts_with("/initos/") {
            bases.push(Path::new(state_mount).join("img").join(name));
        } else {
            bases.push(requested.clone());
        }
        for base in bases {
            if let Some(path) = check_partitioned_image(&base, slot, verified_boot)? {
                return Ok(path);
            }
        }
    }
    if img.starts_with("/img/") || img.starts_with("/initos/") {
        if let Some(path) = boot_image_candidates(state_mount, &name.to_string_lossy(), None)
            .into_iter()
            .find(|p| p.is_file())
        {
            return Ok(path);
        }
    }
    Ok(requested)
}

/// Unseal the key from TPM and return raw bytes.
pub fn unseal_key(secure_boot: bool) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let (handle, prefix, mode) = if secure_boot {
        (
            crate::tpm2::DEFAULT_SEALED_HANDLE_SECURE,
            SECURE_TPM_PREFIX,
            "secure",
        )
    } else {
        (
            crate::tpm2::DEFAULT_SEALED_HANDLE_DEV,
            DEV_TPM_PREFIX,
            "dev",
        )
    };
    unseal_key_from_handle(handle, prefix, mode)
}

pub fn unseal_key_from_handle(
    handle: u32,
    prefix: &[u8],
    mode: &str,
) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    eprintln!("initos: unseal handle=0x{:08X}", handle);
    let mut dev = crate::tpm2::open()?;
    let session = crate::tpm2::start_policy_session(&mut dev)?;
    crate::tpm2::policy_pcr(&mut dev, session)?;
    let digest = crate::tpm2::policy_get_digest(&mut dev, session)?;
    eprintln!(
        "initos: unseal policy digest ({} bytes): {}",
        digest.len(),
        crate::tpm2::hex(&digest)
    );
    let secret = strip_tpm_prefix(
        crate::tpm2::unseal(&mut dev, handle, session)?,
        prefix,
        mode,
    )?;
    eprintln!("initos: unsealed {} {} bytes", mode, secret.len());

    Ok(secret)
}

/// Full initrd boot sequence (PID 1): mount pseudo-fs, find STATE, verify images,
/// Stage the INITOS_IMG root image read-only under /mnt when it did not
/// win the root mount (a distro ROOTA is the live root). Composefs images
/// get the full metadata + digest-store overlay view (upperless, ro);
/// plain erofs images are loop-mounted. This gives the machine-local init
/// script (or an operator) a verified, browsable OS image to chroot into
/// or cut over from, without changing what is actually booted.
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
) {
    let img = match env::var("INITOS_IMG") {
        Ok(v) if v != "/img/initos.erofs" && v != "/initos/initos.erofs" => v,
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
    if let Err(e) = verify_image_trusted(image_str, "", verified_boot) {
        eprintln!(
            "initos: staged image {} not verified - skipping staging: {}",
            image.display(),
            e
        );
        return;
    }

    let stem = file_name.trim_end_matches(".composefs");
    let target = Path::new(root_mount).join("mnt").join(stem);
    let target_str = match target.to_str() {
        Some(s) => s,
        None => return,
    };

    let result = if file_name.ends_with(".composefs") {
        let objects = boot_objects(state_mount);
        let objects_str = match objects.to_str() {
            Some(s) if objects.is_dir() => s,
            _ => {
                eprintln!(
                    "initos: digest store missing at {} - cannot stage {}",
                    objects.display(),
                    image.display()
                );
                return;
            }
        };
        // Metadata loop under the /mnt tmpfs: it pivots with the new root
        // and stays visible in mountinfo for debugging the staged view.
        let meta = format!("{}/mnt/.initos-stage/{}", root_mount, stem);
        let options = format!(
            "metacopy=on,redirect_dir=on,xino=auto,lowerdir={}::{}{}",
            meta,
            objects_str,
            if verified_boot { ",verity=require" } else { "" }
        );
        crate::mount::mount_loop(image_str, &meta).and_then(|()| {
            crate::mount::mount_filesystem_with_options(
                "overlay", target_str, "overlay", true, &options,
            )
        })
    } else {
        crate::mount::mount_loop(image_str, target_str)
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

/// Best-effort: mount any signed composefs image from the OS store's refs
/// (/z/composefs/images/refs/*.composefs) read-only at /mnt/<stem>. The OS
/// store is provisioned and signed at staging time (initos-remote-recovery /
/// setup-nixos); boot never mutates it. Non-fatal: a missing, unverified or
/// unmountable image only warns. Images already exposed by stage_root_image
/// (same stem) are skipped.
fn mount_os_store_images(state_mount: &str, root_mount: &str, verified_boot: bool) {
    let refs = Path::new(state_mount).join("composefs/images/refs");
    let Ok(entries) = fs::read_dir(&refs) else {
        return; // no OS store on this host - nothing to mount
    };
    let objects = Path::new(state_mount).join("composefs/objects");
    if !objects.is_dir() {
        eprintln!(
            "initos: OS store has no objects dir ({}) - skipping image mounts",
            objects.display()
        );
        return;
    }
    let objects_str = match objects.to_str() {
        Some(s) => s.to_string(),
        None => return,
    };
    let _ = objects_str;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.ends_with(".composefs") {
            continue; // signature sidecars live next to the images
        }
        let stem = name.trim_end_matches(".composefs").to_string();
        let image = entry.path();
        let image_str = match image.to_str() {
            Some(s) => s.to_string(),
            None => continue,
        };
        let target = format!("{}/mnt/{}", root_mount, stem);
        if Path::new(&target).exists() {
            continue; // already staged under this name
        }
        let meta = format!("{}/mnt/.os-meta/{}", root_mount, stem);
        let res = (|| -> Result<(), Box<dyn std::error::Error>> {
            if let Err(e) = verify_image_trusted(&image_str, "", verified_boot) {
                return Err(format!("not verified: {}", e).into());
            }
            crate::mount::mount_loop(&image_str, &meta)?;
            let options = format!(
                "metacopy=on,redirect_dir=on,xino=auto,lowerdir={}::{}{}",
                meta,
                objects_str,
                if verified_boot { ",verity=require" } else { "" }
            );
            crate::mount::mount_filesystem_with_options(
                "composefs",
                &target,
                "overlay",
                true,
                &options,
            )
            .map_err(|e| -> Box<dyn std::error::Error> { Box::new(e) })
        })();
        match res {
            Ok(()) => eprintln!(
                "initos: mounted OS store image {} at {} (best effort)",
                name, target
            ),
            Err(e) => eprintln!(
                "initos: OS store image {} not mounted ({}): {}",
                name, target, e
            ),
        }
    }
}

/// loop-mount, preserve host images under /mnt, and switch_root.
pub fn cmd_boot() -> Result<(), Box<dyn std::error::Error>> {
    // None  = EFI SecureBoot state could not be read (hard fail, no dev fallback)
    // Some(false) = SecureBoot explicitly disabled (dev initrd fallback applies)
    // Some(true)  = SecureBoot enabled (verified mode, hard fail on errors)
    let verified_boot_mode: std::cell::Cell<Option<bool>> = std::cell::Cell::new(None);

    let boot_run = || -> Result<(), Box<dyn std::error::Error>> {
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

        // INITOS_IMG / INITOS_DATA arrive as plain env vars: the kernel
        // exports unrecognized `NAME=value` boot args into init's
        // environment, and the loader's cmdline source is the
        // signature-checked config file.
        let img = env::var("INITOS_IMG").unwrap_or_else(|_| "/initos/initos.erofs".to_string());
        let data = env::var("INITOS_DATA").unwrap_or_else(|_| "STATE".to_string());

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

        let dev = find_data_device(&data, boot_disk.as_ref().map(|v| &**v))?;
        eprintln!("initos: found data device: {:?}", dev);

        let state_mount = "/z";
        crate::mount::mount_filesystem(dev.to_str().unwrap(), state_mount, "ext4", false)?;
        eprintln!("initos: mounted data device at {}", state_mount);
        unlock_state_c(state_mount, verified_boot)?;

        // Test fixture provisioning only: the QEMU composefs integration
        // test creates its STATE image with mkfs.ext4 -d (which cannot
        // preserve fs-verity metadata). Production boot configs never set
        // INITOS_TEST_MODE; real installs provision the CAS before reboot.
        if verified_boot
            && env::var("INITOS_TEST_MODE").as_deref() == Ok("1")
            && env::var("INITOS_TEST_PROVISION_VERITY").as_deref() == Ok("1")
        {
            let objects = boot_objects(state_mount);
            enable_store_verity(&objects)?;
            eprintln!("initos: QEMU test fixture CAS provisioned before mount");
        }

        let root_mount = "/sysroot";
        let root_image = mount_rootfs(
            state_mount,
            root_mount,
            &img,
            verified_boot,
            boot_partition_id,
        )?;

        let new_state_mount = format!("{}/z", root_mount);
        crate::mount::bind_mount(state_mount, &new_state_mount)
            .map_err(|e| format!("binding {} at {}: {}", state_mount, new_state_mount, e))?;

        // Auxiliary payloads are deliberately non-fatal: firmware, kernel
        // modules, the /opt sidecar and the staged root image only enrich
        // the boot. A missing, unverified or unmountable one warns loudly
        // but never aborts - the critical path is state unlock, root mount,
        // system filesystems and the init handover below.
        if let Err(e) = mount_host_images(state_mount, root_mount, verified_boot, boot_partition_id)
        {
            eprintln!("initos: host image mounts incomplete (continuing): {}", e);
        }
        // Distro-independent component access: even when a distro root won
        // (encrypted NixOS/Debian root or a composefs OS image), the signed
        // boot sidecar is mounted at /mnt/initos so its verified tools are
        // always reachable, and hosts that do not carry /opt payloads
        // themselves get them bind-mounted from it.
        if let Err(e) = mount_sidecar(
            state_mount,
            root_mount,
            root_image.as_deref(),
            verified_boot,
            boot_partition_id,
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
        );
        mount_os_store_images(state_mount, root_mount, verified_boot);
        if let Err(e) = bind_encrypted_state_paths(state_mount, root_mount) {
            eprintln!("initos: state path binds incomplete (continuing): {}", e);
        }
        mount_system_filesystems(root_mount).map_err(|e| format!("system filesystems: {}", e))?;

        let init =
            select_init(state_mount, root_mount).map_err(|e| format!("init selection: {}", e))?;
        eprintln!(
            "initos: switching root to {} init={} args={:?}",
            root_mount, init.path, init.args
        );
        crate::mount::switch_root_with_args(root_mount, &init.path, &init.args)?;
        Ok(())
    };

    if let Err(e) = boot_run() {
        eprintln!("initos: boot failed: {}", e);
        let allow_dev_fallback = matches!(verified_boot_mode.get(), Some(false));
        if allow_dev_fallback {
            let dev_init_path = "/opt/initos/bin/initos-initrd";
            let boot_error = e.to_string().replace('\0', "\\0");
            env::set_var("INITOS_BOOT_ERROR", &boot_error);
            eprintln!(
                "initos: executing initrd fallback: {} error={}",
                dev_init_path, boot_error
            );
            let init_c = std::ffi::CString::new(dev_init_path).unwrap();
            let argv = [init_c.as_ptr(), std::ptr::null()];
            unsafe { libc::execv(init_c.as_ptr(), argv.as_ptr()) };

            eprintln!(
                "initos: failed to exec dev init fallback: {}",
                std::io::Error::last_os_error()
            );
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

fn find_data_device(label: &str, boot_disk: Option<&Path>) -> io::Result<PathBuf> {
    let deadline = Instant::now() + Duration::from_secs(20);

    // Strategy 1: Look for labeled partition on the boot disk
    if let Some(disk) = boot_disk {
        eprintln!(
            "initos: searching for {} on boot disk {}",
            label,
            disk.display()
        );
        loop {
            if Instant::now() >= deadline {
                break;
            }
            match crate::mount::find_partition_on_disk_by_label(disk, label) {
                Ok(Some(dev)) => {
                    eprintln!("initos: found {} on boot disk: {:?}", label, dev);
                    return Ok(dev);
                }
                Ok(None) => {}
                Err(e) => {
                    eprintln!("initos: error scanning boot disk for {}: {}", label, e);
                }
            }
            thread::sleep(Duration::from_millis(500));
        }
    }

    // Strategy 2: Global search for labeled partition (existing behavior)
    eprintln!("initos: waiting for {} data device (global search)", label);
    loop {
        match crate::mount::find_partition_by_label(label) {
            Ok(dev) => return Ok(dev),
            Err(e) if Instant::now() < deadline => {
                let last_error = e;
                thread::sleep(Duration::from_secs(1));
                if Instant::now() >= deadline {
                    // Strategy 3: Fall back to partition 1 on boot disk if it's ext4
                    if let Some(disk) = boot_disk {
                        eprintln!(
                            "initos: {} not found, trying partition 1 on boot disk {}",
                            label,
                            disk.display()
                        );
                        match crate::mount::find_partition_by_number(disk, 1) {
                            Ok(Some(part1)) => {
                                if crate::mount::is_ext4(&part1)? {
                                    eprintln!(
                                        "initos: using fallback partition 1 (ext4): {:?}",
                                        part1
                                    );
                                    return Ok(part1);
                                } else {
                                    eprintln!(
                                        "initos: partition 1 is not ext4, not using as fallback"
                                    );
                                }
                            }
                            Ok(None) => {
                                eprintln!("initos: partition 1 not found on boot disk");
                            }
                            Err(e) => {
                                eprintln!("initos: error finding partition 1: {}", e);
                            }
                        }
                    }
                    return Err(last_error);
                }
            }
            Err(e) => {
                // Strategy 3: Fall back to partition 1 on boot disk if it's ext4
                if let Some(disk) = boot_disk {
                    eprintln!(
                        "initos: {} not found, trying partition 1 on boot disk {}",
                        label,
                        disk.display()
                    );
                    match crate::mount::find_partition_by_number(disk, 1) {
                        Ok(Some(part1)) => {
                            if crate::mount::is_ext4(&part1)? {
                                eprintln!("initos: using fallback partition 1 (ext4): {:?}", part1);
                                return Ok(part1);
                            } else {
                                eprintln!("initos: partition 1 is not ext4, not using as fallback");
                            }
                        }
                        Ok(None) => {
                            eprintln!("initos: partition 1 not found on boot disk");
                        }
                        Err(e) => {
                            eprintln!("initos: error finding partition 1: {}", e);
                        }
                    }
                }
                return Err(e);
            }
        }
    }
}

/// Mounts the root filesystem at `root_mount`. Returns `Some(path)` when
/// the root came from a boot image file (and which one), `None` for an
/// encrypted distro root or a composefs OS image - callers use that to
/// decide whether the boot sidecar still needs its own mount.
fn mount_rootfs(
    state_mount: &str,
    root_mount: &str,
    img: &str,
    verified_boot: bool,
    boot_partition_id: Option<u32>,
) -> Result<Option<PathBuf>, Box<dyn std::error::Error>> {
    let root_name = env::var("INITOS_ROOT").unwrap_or_else(|_| "ROOTA".to_string());

    // ROOTA remains the default root for distro hosts: a new boot env can
    // ship INITOS_IMG pointing at a composefs OS image without risking the
    // machine - the image is staged read-only under /mnt (see
    // stage_root_image) and the machine-local init script (/z/c/home/system/etc/init)
    // decides whether to chroot or switch into it. Only hosts without a
    // ROOTA (stateless/QEMU boots) get INITOS_IMG as the actual root.
    let mut encrypted_root = None;
    {
        if let Some(part_id) = boot_partition_id {
            let part_root = Path::new(state_mount)
                .join("c/roots")
                .join(part_id.to_string())
                .join(&root_name);
            if part_root.exists() {
                encrypted_root = Some(part_root);
            } else {
                let part_root_alt = Path::new(state_mount)
                    .join("roots")
                    .join(part_id.to_string())
                    .join(&root_name);
                if part_root_alt.exists() {
                    encrypted_root = Some(part_root_alt);
                }
            }
        }
    }

    if encrypted_root.is_none() {
        let default_root = Path::new(state_mount).join("c/roots").join(&root_name);
        if default_root.exists() {
            encrypted_root = Some(default_root);
        }
    }

    if let Some(root_path) = encrypted_root {
        let encrypted_root_str = root_path
            .to_str()
            .ok_or_else(|| format!("path is not valid UTF-8: {}", root_path.display()))?;
        eprintln!(
            "initos: mounting encrypted root {} at {}",
            root_path.display(),
            root_mount
        );
        recursive_bind_mount(encrypted_root_str, root_mount)?;
        return Ok(None);
    }

    let img_path = root_image_path(state_mount, img, boot_partition_id, verified_boot)?;

    let img_path_str = img_path
        .to_str()
        .ok_or_else(|| format!("path is not valid UTF-8: {}", img_path.display()))?;

    // Composefs-backed root (e.g. a Debian/NixOS tree packed by
    // mkcomposefs/cfsctl): the metadata image + the shared digest store
    // under /z/initos/boot-cfs/objects form a read-only composefs view; a
    // writable via overlay upper - persistent under
    // /z/c/roots/<image-stem>/rw when state is unlocked, volatile tmpfs
    // otherwise (see mount_composefs_root below).
    if img_path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.ends_with(".composefs"))
    {
        mount_composefs_root(img_path_str, root_mount, state_mount, verified_boot)?;
        return Ok(Some(img_path));
    }

    verify_image_trusted(img_path_str, "", verified_boot)?;
    crate::mount::mount_loop(img_path_str, root_mount)?;
    eprintln!("initos: mounted root image at {}", root_mount);
    Ok(Some(img_path))
}

/// Enable + validate fs-verity on every object of a composefs digest store.
/// Object files are named HH/<62-hex>; the sha is the file's own fs-verity
/// digest, so this doubles as an integrity check of the store contents.
/// Idempotent: already-enabled files are only measured.
pub fn enable_store_verity(objects: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let mut stack = vec![objects.to_path_buf()];
    let mut count = 0usize;
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir)? {
            let path = entry?.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default()
                .to_string();
            let parent = path
                .parent()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
                .unwrap_or_default()
                .to_string();
            let expected = format!("{}{}", parent, name);
            if expected.len() != 64 || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(format!(
                    "verity store: not a digest-named object: {}",
                    path.display()
                )
                .into());
            }
            let file = fs::File::open(&path)?;
            let measured = match crate::verity::measure_verity_fd(&file) {
                Ok((_alg, digest)) => crate::verity::digest_to_hex(&digest),
                Err(_) => {
                    // O_RDONLY per kernel rule (a writable mapping returns ETXTBSY).
                    crate::verity::enable_verity_fd(&file)
                        .map_err(|e| format!("verity enable {}: {}", path.display(), e))?;
                    let (_alg, digest) = crate::verity::measure_verity_fd(&file)?;
                    crate::verity::digest_to_hex(&digest)
                }
            };
            if measured != expected {
                return Err(format!(
                    "verity store digest mismatch: {} ({} != {})",
                    path.display(),
                    measured,
                    expected
                )
                .into());
            }
            count += 1;
        }
    }
    eprintln!(
        "initos: composefs root store verity enabled/validated ({} objects)",
        count
    );
    Ok(())
}

fn mount_composefs_root(
    image_str: &str,
    root_mount: &str,
    state_mount: &str,
    verified_boot: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let objects = boot_objects(state_mount);
    if !objects.is_dir() {
        return Err(format!(
            "composefs root: digest store missing at {}",
            objects.display()
        )
        .into());
    }
    let objects_str = objects
        .to_str()
        .ok_or_else(|| format!("path is not valid UTF-8: {}", objects.display()))?;

    verify_image_trusted(image_str, "", verified_boot)?;
    // Object verity is provisioned during install/import. PID 1 must not
    // recursively walk or mutate the CAS during boot.

    // Persistent writable upper on the unlocked state: /z/c/roots/<stem>/rw
    // (<stem> from the metadata image name: debian.composefs ->
    // /z/c/roots/debian/rw). Writes survive reboots and image swaps
    // (the lower is replaceable; the state is not). No /c (stateless dev
    // boot) -> volatile tmpfs upper, never block the boot itself.
    let meta = format!("{}/.initos-root-meta", root_mount);
    let stem = Path::new(image_str)
        .file_name()
        .and_then(|n| n.to_str())
        .map(|n| n.trim_end_matches(".composefs").to_string())
        .unwrap_or_else(|| "root".to_string());
    let persistent = Path::new(state_mount)
        .join("c/roots")
        .join(&stem)
        .join("rw");
    // Only persist writes inside the unlocked fscrypt subtree. If the host
    // has no /c (USB/stateless boot), do not accidentally create an
    // unencrypted /z/c tree; use a volatile upper instead.
    let rw = if c_is_unlocked(&Path::new(state_mount).join("c")) {
        match (
            fs::create_dir_all(persistent.join("upper")),
            fs::create_dir_all(persistent.join("work")),
        ) {
            (Ok(_), Ok(_)) => {
                let p = persistent
                    .to_str()
                    .ok_or_else(|| format!("path is not valid UTF-8: {}", persistent.display()))?;
                eprintln!("initos: composefs root upper persistent at {}", p);
                p.to_string()
            }
            _ => {
                let tmp = format!("{}/.initos-root-rw", root_mount);
                crate::mount::mount_filesystem("tmpfs", &tmp, "tmpfs", false)?;
                fs::create_dir_all(format!("{}/upper", tmp))?;
                fs::create_dir_all(format!("{}/work", tmp))?;
                eprintln!(
                    "initos: no writable state at {} - volatile tmpfs upper",
                    persistent.display()
                );
                tmp
            }
        }
    } else {
        let tmp = format!("{}/.initos-root-rw", root_mount);
        crate::mount::mount_filesystem("tmpfs", &tmp, "tmpfs", false)?;
        fs::create_dir_all(format!("{}/upper", tmp))?;
        fs::create_dir_all(format!("{}/work", tmp))?;
        eprintln!(
            "initos: /c is not unlocked; volatile tmpfs upper (persistent path {})",
            persistent.display()
        );
        tmp
    };
    crate::mount::mount_loop(image_str, &meta)?;

    let options = format!(
        "metacopy=on,redirect_dir=on,xino=auto,lowerdir={}::{},upperdir={}/upper,workdir={}/work{}",
        meta,
        objects_str,
        rw,
        rw,
        if verified_boot { ",verity=require" } else { "" }
    );
    crate::mount::mount_filesystem_with_options(
        "initos-composefs-root",
        root_mount,
        "overlay",
        false,
        &options,
    )?;
    eprintln!(
        "initos: mounted composefs root {} (objects {}, verity={})",
        image_str, objects_str, verified_boot
    );
    Ok(())
}

/// Always surface the signed boot sidecar (initos.erofs: the initos CLI,
/// sidecar scripts, busybox, the mesh stack, boot units under
/// /opt/initos/lib/systemd/system) by mounting it at <root>/mnt/initos -
/// even when a distro root won switch_root, so hosts never need to bake
/// these components into their own images. A missing sidecar image only
/// warns (dev environments vary); a corrupt one fails the boot exactly
/// like any other payload under Secure Boot (verify_image_trusted).
///
/// Then each /mnt/initos/opt/<pkg> is bound into <root>/opt/<pkg> for
/// roots that do not carry it themselves (missing or empty dir). A distro
/// copy wins untouched; a NixOS root (has /nix/store) skips the binds
/// entirely - its activation script owns /opt/initos and /opt/busybox and
/// would fight the mounts - the /mnt/initos view alone is what it needs.
fn mount_sidecar(
    state_mount: &str,
    root_mount: &str,
    root_image: Option<&Path>,
    verified_boot: bool,
    boot_partition_id: Option<u32>,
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
    if root_image == Some(sidecar.as_path()) {
        // The root IS the sidecar image; it is already mounted whole.
        return Ok(());
    }
    let sidecar_str = sidecar
        .to_str()
        .ok_or_else(|| format!("path is not valid UTF-8: {}", sidecar.display()))?;
    verify_image_trusted(sidecar_str, "", verified_boot)?;

    let target = Path::new(root_mount).join("mnt/initos");
    let target_str = target
        .to_str()
        .ok_or_else(|| format!("path is not valid UTF-8: {}", target.display()))?;
    fs::create_dir_all(target_str)?;
    crate::mount::mount_loop(sidecar_str, target_str)?;
    eprintln!(
        "initos: mounted boot sidecar {} at {}",
        sidecar.display(),
        target_str
    );

    if Path::new(root_mount).join("nix/store").is_dir() {
        eprintln!("initos: nix store in root - /opt is activation-owned, sidecar exposed at /mnt/initos only");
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
) -> Result<SelectedInit, Box<dyn std::error::Error>> {
    if let Ok(init) = env::var("INITOS_INIT") {
        return Ok(SelectedInit {
            path: init,
            args: Vec::new(),
        });
    }

    // TODO: remove c/initos/init after all hosts have migrated.
    for relative in ["c/home/system/etc/init", "c/initos/init"] {
        let encrypted_init = Path::new(state_mount).join(relative);
        if encrypted_init.is_file() {
            if is_executable(&encrypted_init) {
                return Ok(SelectedInit {
                    path: format!("/z/{}", relative),
                    args: Vec::new(),
                });
            }
            // Hand-copied overrides land without the exec bit surprisingly
            // often; executing them later would wedge every slot at once
            // because the file is shared STATE-side. Skip and say why.
            eprintln!(
                "initos: WARNING {} is not executable (chmod 755 it) - ignoring override",
                encrypted_init.display()
            );
        }
    }

    for candidate in ["/nix/var/nix/profiles/system/bin/init", "/sbin/init"] {
        let path = Path::new(root_mount).join(candidate.trim_start_matches('/'));
        if path.is_file() {
            if !is_executable(&path) {
                eprintln!("initos: {} is not executable - skipping", candidate);
                continue;
            }
            return Ok(SelectedInit {
                path: candidate.to_string(),
                args: Vec::new(),
            });
        }
    }

    let systemd = "/lib/systemd/systemd";
    if resolve_root_path(root_mount, systemd.trim_start_matches('/'))?.is_file() {
        return Ok(SelectedInit {
            path: systemd.to_string(),
            args: vec!["--system"],
        });
    }

    for candidate in [
        "/opt/initos/bin/initos-init",
        // sidecar-rescue: a distro root without its own /opt/initos can
        // still boot through the verified sidecar mount.
        "/mnt/initos/opt/initos/bin/initos-init",
    ] {
        if Path::new(root_mount)
            .join(candidate.trim_start_matches('/'))
            .is_file()
        {
            return Ok(SelectedInit {
                path: candidate.to_string(),
                args: Vec::new(),
            });
        }
    }

    Err("no init found: checked /z/c/home/system/etc/init, /z/c/initos/init (legacy), /opt/initos/bin/initos-init, /sbin/init, /lib/systemd/systemd, /mnt/initos/opt/initos/bin/initos-init".into())
}

fn unlock_state_c(
    state_mount: &str,
    verified_boot: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let c_dir = Path::new(state_mount).join("c");
    if !c_dir.exists() {
        return Ok(());
    }

    if c_is_unlocked(&c_dir) {
        if verified_boot {
            return Err(format!(
                "{} is already unlocked before initrd unlock",
                c_dir.display()
            )
            .into());
        }
        eprintln!("initos: {} is already unlocked", c_dir.display());
        return Ok(());
    }

    let c_age = Path::new(state_mount).join("initos/c.age");
    if Path::new("/dev/tpmrm0").exists() {
        match unlock_c_with_tpm(&c_dir, verified_boot) {
            Ok(()) => return Ok(()),
            Err(e) => eprintln!("initos: TPM /c unlock failed: {}", e),
        }
    }

    unlock_c_with_password(&c_dir, &c_age)
}

fn c_is_unlocked(c_dir: &Path) -> bool {
    c_dir.join("home").is_dir()
}

fn unlock_c_with_tpm(c_dir: &Path, verified_boot: bool) -> Result<(), Box<dyn std::error::Error>> {
    let fscrypt_key = unseal_key(verified_boot)?;
    add_fscrypt_key(c_dir, &fscrypt_key)?;
    if !c_is_unlocked(c_dir) {
        return Err(format!("{} did not unlock with TPM", c_dir.display()).into());
    }
    eprintln!("initos: unlocked {} using TPM", c_dir.display());

    // Anti-replay: extend PCR 7 so the sealed secret cannot be unsealed again
    // in this boot session. Errors are non-fatal — the secret is already in
    // the fscrypt keyring and a failed extend only means a second unseal might
    // still succeed this boot.
    match crate::tpm2::open() {
        Ok(mut dev) => match crate::tpm2::pcr_extend(&mut dev, 7) {
            Ok(()) => eprintln!("initos: PCR 7 extended (sealed against further unseal)"),
            Err(e) => eprintln!("initos: PCR 7 extend failed (non-fatal): {}", e),
        },
        Err(e) => eprintln!(
            "initos: cannot reopen TPM for PCR extend (non-fatal): {}",
            e
        ),
    }

    Ok(())
}

fn unlock_c_with_password(c_dir: &Path, c_age: &Path) -> Result<(), Box<dyn std::error::Error>> {
    for attempt in 1..=3 {
        let prompt = if c_age.exists() {
            "Enter host unlock password: "
        } else {
            "Enter crypt password: "
        };
        let pass = crate::cmd::read_secret(prompt)?;
        if pass.is_empty() {
            continue;
        }

        let key_result = if c_age.exists() {
            decrypt_age_with_key_file(c_age, pass.as_bytes())
        } else {
            Ok(pass.into_bytes())
        };

        match key_result.and_then(|key| {
            add_fscrypt_key(c_dir, &key)?;
            if !c_is_unlocked(c_dir) {
                return Err(format!("{} did not unlock", c_dir.display()).into());
            }
            Ok(())
        }) {
            Ok(()) => {
                eprintln!("initos: unlocked {} using password", c_dir.display());
                return Ok(());
            }
            Err(e) if attempt < 3 => {
                eprintln!(
                    "initos: failed to unlock {}, try again: {}",
                    c_dir.display(),
                    e
                )
            }
            Err(e) => return Err(e),
        }
    }

    Err(format!("failed to unlock {}", c_dir.display()).into())
}

fn add_fscrypt_key(dir: &Path, raw_key: &[u8]) -> Result<(), Box<dyn std::error::Error>> {
    // NOTE: repeat-padding caps entropy at the shortest input (see cmd::get_fscrypt_key).
    // Acceptable because the primary path is a TPM-sealed installer-generated key,
    // not a user-typed passphrase.
    if raw_key.is_empty() {
        return Err("fscrypt key is empty".into());
    }

    let mut key = vec![0u8; 64];
    for i in 0..64 {
        key[i] = raw_key[i % raw_key.len()];
    }

    let dir = dir
        .to_str()
        .ok_or_else(|| format!("path is not valid UTF-8: {}", dir.display()))?;
    crate::fscrypt::add_key(dir, &key)?;
    Ok(())
}

fn decrypt_age_with_key_file(
    path: &Path,
    key_material: &[u8],
) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let cipher = fs::read(path)?;
    decrypt_age_with_key(&cipher, key_material)
}

fn decrypt_age_with_key(
    cipher: &[u8],
    key_material: &[u8],
) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    use std::str::FromStr;

    let key_string = String::from_utf8_lossy(key_material).trim().to_string();
    let mut identities: Vec<Box<dyn age::Identity>> = Vec::new();

    if !key_string.is_empty() {
        identities.push(Box::new(age::scrypt::Identity::new(
            key_string.clone().into(),
        )));
        if let Ok(identity) = age::x25519::Identity::from_str(&key_string) {
            identities.push(Box::new(identity));
        }
    }

    if identities.is_empty() {
        return Err("age decrypt key is empty".into());
    }

    let decryptor = age::Decryptor::new(std::io::Cursor::new(cipher))
        .map_err(|e| format!("decryptor: {}", e))?;
    let mut reader = decryptor
        .decrypt(identities.iter().map(|i| &**i as &dyn age::Identity))
        .map_err(|e| format!("decrypt: {}", e))?;

    let mut result = Vec::new();
    reader.read_to_end(&mut result)?;
    Ok(result)
}

fn strip_tpm_prefix(
    secret: Vec<u8>,
    prefix: &[u8],
    mode: &str,
) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    secret
        .strip_prefix(prefix)
        .map(|stripped| stripped.to_vec())
        .ok_or_else(|| format!("TPM {} secret has wrong prefix", mode).into())
}

pub fn detect_verified_boot() -> bool {
    let base_path =
        env::var("INITOS_EFI_PATH").unwrap_or_else(|_| "/sys/firmware/efi/efivars".to_string());
    match crate::efi::read_secure_boot(&base_path) {
        Ok(value) => {
            let enabled = value != 0;
            eprintln!("initos: EFI SecureBoot={} verified_boot={}", value, enabled);
            enabled
        }
        Err(e) => {
            eprintln!(
                "initos: failed to read EFI SecureBoot from {}, verified_boot=false: {}",
                base_path, e
            );
            false
        }
    }
}

/// Like `detect_verified_boot`, but fails hard if the EFI SecureBoot variable
/// cannot be read. Used by the PID 1 boot path: a missing/unreadable SecureBoot
/// variable is treated as a configuration error rather than silently falling
/// back to development mode. When the variable is present and reports SecureBoot
/// disabled, development mode is used (with the existing dev-initrd fallback).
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

fn mount_host_images(
    state_mount: &str,
    root_mount: &str,
    verified_boot: bool,
    boot_partition_id: Option<u32>,
) -> Result<(), Box<dyn std::error::Error>> {
    let root_mnt = Path::new(root_mount).join("mnt");
    let root_mnt_str = root_mnt
        .to_str()
        .ok_or_else(|| format!("path is not valid UTF-8: {}", root_mnt.display()))?;
    crate::mount::mount_filesystem("tmpfs", root_mnt_str, "tmpfs", false)?;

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
    if let Err(composefs_error) =
        mount_slot_composefs_firmware(state_mount, root_mount, slot, verified_boot)
    {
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
        let source_str = development_tree
            .to_str()
            .ok_or_else(|| format!("path is not valid UTF-8: {}", development_tree.display()))?;
        let target_str = target
            .to_str()
            .ok_or_else(|| format!("path is not valid UTF-8: {}", target.display()))?;
        eprintln!(
            "initos: composefs unavailable in development mode ({}); binding firmware tree {}",
            composefs_error,
            development_tree.display()
        );
        crate::mount::bind_mount(source_str, target_str)?;
    }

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
    )?;
    bind_host_image_mounts(root_mount)?;
    Ok(())
}

fn mount_slot_composefs_firmware(
    state_mount: &str,
    root_mount: &str,
    slot: Option<u32>,
    verified_boot: bool,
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
    verify_image_trusted(image_str, "", verified_boot)?;

    let metadata = Path::new(root_mount).join("mnt/.firmware-composefs");
    let target = Path::new(root_mount).join("mnt/firmware");
    let metadata_str = metadata
        .to_str()
        .ok_or_else(|| format!("path is not valid UTF-8: {}", metadata.display()))?;
    let target_str = target
        .to_str()
        .ok_or_else(|| format!("path is not valid UTF-8: {}", target.display()))?;
    let objects_str = objects
        .to_str()
        .ok_or_else(|| format!("path is not valid UTF-8: {}", objects.display()))?;

    crate::mount::mount_loop(image_str, metadata_str)?;
    // Secure Boot uses verity=require at mount. All backing objects are
    // enabled and digest-validated by install/import tools, not on boot.
    let options = if verified_boot {
        format!(
            "metacopy=on,redirect_dir=on,lowerdir={}::{},verity=require",
            metadata_str, objects_str
        )
    } else {
        format!(
            "metacopy=on,redirect_dir=on,lowerdir={}::{}",
            metadata_str, objects_str
        )
    };
    crate::mount::mount_filesystem_with_options(
        "composefs",
        target_str,
        "overlay",
        true,
        &options,
    )?;
    eprintln!(
        "initos: mounted slot {:?} composefs firmware {} using objects {}",
        slot,
        image.display(),
        objects.display()
    );
    Ok(())
}

fn bind_encrypted_state_paths(
    state_mount: &str,
    root_mount: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    bind_if_both_dirs_exist(
        &Path::new(state_mount).join("c/home"),
        &Path::new(root_mount).join("home"),
    )?;
    bind_if_both_dirs_exist(
        &Path::new(state_mount).join("c/home/root"),
        &Path::new(root_mount).join("root"),
    )?;
    bind_if_both_dirs_exist(
        &Path::new(state_mount).join("c/nix"),
        &Path::new(root_mount).join("nix"),
    )?;
    Ok(())
}

fn bind_if_both_dirs_exist(source: &Path, target: &Path) -> Result<(), Box<dyn std::error::Error>> {
    if !source.is_dir() || !target.is_dir() {
        eprintln!(
            "initos: skipping bind {} to {} (source or target missing)",
            source.display(),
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
    recursive_bind_mount(source_str, target_str)?;
    Ok(())
}

fn bind_host_image_mounts(root_mount: &str) -> Result<(), Box<dyn std::error::Error>> {
    bind_if_root_dir_exists(root_mount, "mnt/firmware", "lib/firmware")?;
    bind_if_root_dir_exists(root_mount, "mnt/modules", "lib/modules")?;
    Ok(())
}

fn bind_if_root_dir_exists(
    root_mount: &str,
    source_rel: &str,
    target_rel: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let source = Path::new(root_mount).join(source_rel);
    let target = resolve_root_path(root_mount, target_rel)?;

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
    recursive_bind_mount(source_str, target_str)?;
    Ok(())
}

fn recursive_bind_mount(source: &str, target: &str) -> io::Result<()> {
    fs::create_dir_all(target)?;

    let source_c = std::ffi::CString::new(source)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    let target_c = std::ffi::CString::new(target)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;

    let ret = unsafe {
        libc::mount(
            source_c.as_ptr(),
            target_c.as_ptr(),
            std::ptr::null(),
            libc::MS_BIND | libc::MS_REC,
            std::ptr::null(),
        )
    };

    if ret != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn resolve_root_path(root_mount: &str, rel_path: &str) -> io::Result<PathBuf> {
    let root = Path::new(root_mount);
    let mut resolved = root.to_path_buf();

    for component in Path::new(rel_path).components() {
        let std::path::Component::Normal(part) = component else {
            continue;
        };

        let candidate = resolved.join(part);
        match fs::read_link(&candidate) {
            Ok(link) if link.is_absolute() => {
                let rel_link = link.strip_prefix("/").map_err(|e| {
                    io::Error::new(io::ErrorKind::InvalidData, format!("bad symlink: {}", e))
                })?;
                resolved = root.join(rel_link);
            }
            Ok(link) => {
                resolved = resolved.join(link);
            }
            Err(e) if e.kind() == io::ErrorKind::InvalidInput => {
                resolved = candidate;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                resolved = candidate;
            }
            Err(e) => return Err(e),
        }
    }

    Ok(resolved)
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
    crate::mount::mount_filesystem(source, target_str, fs_type, false)?;
    Ok(())
}

fn mount_host_image(
    state_mount: &str,
    root_mount: &str,
    image_name: &str,
    target_rel: &str,
    verified_boot: bool,
    boot_partition_id: Option<u32>,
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
    verify_image_trusted(image_path_str, "", verified_boot)?;

    let target = Path::new(root_mount).join(target_rel);
    let target_str = target
        .to_str()
        .ok_or_else(|| format!("path is not valid UTF-8: {}", target.display()))?;
    eprintln!(
        "initos: mounting {} at {}",
        image_path.display(),
        target.display()
    );
    crate::mount::mount_loop(image_path_str, target_str)?;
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

        let sig_path1 = part_path.with_extension(
            part_path
                .extension()
                .map(|e| format!("{}.sig", e.to_string_lossy()))
                .unwrap_or_else(|| "sig".to_string()),
        );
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
            if sig_exists {
                eprintln!(
                    "initos: partitioned image and signature found at {}",
                    part_path.display()
                );
                return Ok(Some(part_path));
            }
            if verified_boot {
                return Err(format!(
                    "partitioned image {} exists but has no signature (Secure Boot requires signatures)",
                    part_path.display()
                ).into());
            }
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
    if let Some(part_id) = boot_partition_id {
        // TODO: remove legacy img paths after all hosts have migrated.
        let candidates = [
            Path::new(state_mount).join("initos").join(image_name),
            Path::new(state_mount).join("img").join(image_name),
            Path::new("/img").join(image_name),
            Path::new("/data/img").join(image_name),
        ];
        for cand in &candidates {
            if let Some(part_path) = check_partitioned_image(cand, part_id, verified_boot)? {
                return Ok(Some(part_path));
            }
        }
    }

    Ok([
        Path::new(state_mount).join("initos").join(image_name),
        Path::new(state_mount).join("img").join(image_name),
        Path::new("/img").join(image_name),
        Path::new("/data/img").join(image_name),
    ]
    .into_iter()
    .find(|path| path.exists()))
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
    if pub_key.is_empty() {
        return Ok(());
    }

    eprintln!("initos: verifying image {} with Ed25519 pub key", img);
    let valid = crate::verify::verify_image(img, pub_key)?;
    if !valid {
        return Err("image signature verification FAILED".into());
    }
    eprintln!("initos: image signature verified OK");
    Ok(())
}

pub fn verify_image_trusted(
    img: &str,
    pub_key: &str,
    verified_boot: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    if !pub_key.is_empty() {
        return verify_image_if_key(img, pub_key);
    }

    if verified_boot {
        let efi_base_path =
            env::var("INITOS_EFI_PATH").unwrap_or_else(|_| "/sys/firmware/efi/efivars".to_string());
        eprintln!("initos: verifying image {} with UEFI db", img);
        let valid = crate::verify::verify_image_db(img, &efi_base_path)?;
        if !valid {
            return Err("image db signature verification FAILED".into());
        }
        eprintln!("initos: image db signature verified OK");
        return Ok(());
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn migration_boot_store_prefers_new_and_falls_back() {
        let dir = tempdir().unwrap();
        let state = dir.path().to_str().unwrap();
        let legacy = dir.path().join("img/composefs/objects");
        let current = dir.path().join("initos/boot-cfs/objects");
        fs::create_dir_all(&legacy).unwrap();
        assert_eq!(boot_objects(state), legacy);
        fs::create_dir_all(&current).unwrap();
        assert_eq!(boot_objects(state), current);
        // The OS store is intentionally not a boot-store fallback.
        fs::remove_dir(&current).unwrap();
        fs::remove_dir(&legacy).unwrap();
        fs::create_dir_all(dir.path().join("composefs/objects")).unwrap();
        assert_eq!(boot_objects(state), legacy);
    }

    #[test]
    fn migration_images_prefer_new_slot_and_fall_back_to_legacy() {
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
        for requested in ["/img/initos.erofs", "/initos/initos.erofs"] {
            assert_eq!(
                root_image_path(state, requested, Some(101), true).unwrap(),
                current.join(name)
            );
        }
        assert_eq!(
            find_host_image(state, name, Some(101), true).unwrap(),
            Some(current.join(name))
        );
        let candidates = boot_image_candidates(state, name, Some(101));
        assert_eq!(
            candidates.into_iter().find(|p| p.is_file()),
            Some(current.join(name))
        );

        fs::remove_file(current.join("initos.erofs.sig")).unwrap();
        // A broken new slot must not silently downgrade to a legacy slot.
        assert!(root_image_path(state, "/img/initos.erofs", Some(101), true).is_err());
        fs::remove_file(current.join(name)).unwrap();
        assert_eq!(
            root_image_path(state, "/initos/initos.erofs", Some(101), true).unwrap(),
            legacy.join(name)
        );
        assert_eq!(
            find_host_image(state, name, Some(101), true).unwrap(),
            Some(legacy.join(name))
        );
        fs::write(dir.path().join("initos").join(name), b"flat").unwrap();
        assert_eq!(
            root_image_path(state, "/img/initos.erofs", None, false).unwrap(),
            dir.path().join("initos").join(name)
        );
        assert_eq!(
            find_host_image(state, name, None, false).unwrap(),
            Some(dir.path().join("initos").join(name))
        );
        fs::remove_file(dir.path().join("initos").join(name)).unwrap();
        fs::write(dir.path().join("img").join(name), b"legacy flat").unwrap();
        assert_eq!(
            root_image_path(state, "/initos/initos.erofs", None, false).unwrap(),
            dir.path().join("img").join(name)
        );
        assert_eq!(
            find_host_image(state, name, None, false).unwrap(),
            Some(dir.path().join("img").join(name))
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
    fn migration_init_override_prefers_new_and_falls_back() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempdir().unwrap();
        let state = dir.path().to_str().unwrap();
        let current = dir.path().join("c/home/system/etc/init");
        let legacy = dir.path().join("c/initos/init");
        for path in [&current, &legacy] {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, b"#!/bin/sh\n").unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        assert_eq!(
            select_init(state, state).unwrap().path,
            "/z/c/home/system/etc/init"
        );
        fs::set_permissions(&current, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(select_init(state, state).unwrap().path, "/z/c/initos/init");
        fs::remove_file(&current).unwrap();
        assert_eq!(select_init(state, state).unwrap().path, "/z/c/initos/init");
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

        // 3. Without signature in dev mode, it should return None (fall back)
        fs::remove_file(&part_sig).unwrap();
        assert!(check_partitioned_image(&orig_img, 101, false)
            .unwrap()
            .is_none());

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
    fn test_find_host_image_partitioned_first() {
        let dir = tempdir().unwrap();
        let base_path = dir.path();

        // Setup default image path.
        let img_dir = base_path.join("img");
        fs::create_dir(&img_dir).unwrap();
        let default_img = img_dir.join("modules-test.erofs");
        fs::write(&default_img, b"default image").unwrap();

        // Setup partitioned image path.
        let part_dir = img_dir.join("101");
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
}
